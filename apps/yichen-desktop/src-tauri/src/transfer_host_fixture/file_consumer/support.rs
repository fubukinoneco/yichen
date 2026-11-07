use super::*;
use serde::de::DeserializeOwned;
use yichen_contracts::{CommandResponseEnvelope, LocalFileEntryView, LocalFileListPage, LocalFileListRequest,
    LocalFilePublishedEntrySelector, LocalFileEnterPublishedEntryRequest,
    SystemFilePickerMode, SystemFilePickerRegisterRequest, SystemFilePickerRequest};

pub(super) fn succeeded<T>(response: CommandResponseEnvelope<T>, step: &str) -> T {
    match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => panic!("{step}: {}", error.code),
    }
}

pub(super) fn picker_request(path: &Path, directory: bool) -> SystemFilePickerRegisterRequest {
    SystemFilePickerRegisterRequest {
        component_scope: None,
        request: SystemFilePickerRequest { request_id: ipc::random_hex(16).unwrap(),
            mode: if directory { SystemFilePickerMode::Directories } else { SystemFilePickerMode::Files },
            multiple: false, recursive: false, title: None, filters: vec![],
            purpose: if directory { "local_files.download" } else { "local_files.upload" }.into() },
        selected_paths: vec![path.to_string_lossy().into_owned()],
    }
}

pub(super) fn select(member: &NativeApp, path: &Path, directory: bool) -> String {
    let picker = member.app.state::<crate::file_picker::DesktopFilePickerState>();
    let request = picker_request(path, directory);
    request.validate().unwrap();
    member.app.state::<DesktopIdentityState>().check_interconnect_scope(&member.scope).unwrap();
    let selection = succeeded(picker.handle_register(test_command(
        crate::file_picker::SYSTEM_FILE_PICKER_REGISTER_COMMAND, "owned registry selection", request),
        Some(&member.scope.native.owner_person_id)).unwrap(), "native picker registry");
    picker.bind_native_selection_epoch(&selection, &member.scope.native.owner_person_id, &member.scope.epoch).unwrap();
    member.app.state::<DesktopIdentityState>().check_interconnect_scope(&member.scope).unwrap();
    assert_eq!(selection.items.len(), 1);
    let item = selection.items[0].item_ref.clone();
    assert_ne!(item, path.to_string_lossy(), "only an opaque ref reaches transfer IPC");
    item
}

pub(super) fn install_client_context(member: &NativeApp, owned_root: &Path, known: &mut KnownWorkspaceConnection) {
    let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(owned_root)).unwrap();
    assert!(member.app.manage(crate::mode::DesktopModeState::new(&layout).unwrap()));
    assert!(member.app.manage(crate::workspace_directory::DesktopWorkspaceState::default()));
    assert!(member.app.manage(crate::file_picker::DesktopFilePickerState::default()));
    member.app.state::<DesktopPostgresState>().activate_workspace(member.scope.profile.workspace_database_key()).unwrap();
    connect_projection(member, known);
}

pub(super) fn connect_projection(member: &NativeApp, known: &mut KnownWorkspaceConnection) {
    let (entry, page, updated) = authenticate_known_workspace_scoped(&member.app.state::<DesktopIdentityState>(),
        &member.app.state::<DesktopInterconnectState>(), known, &member.scope).unwrap();
    if updated != *known {
        WorkspaceConnectionStore::replace_if_current(&member.scope.profile, known, updated.clone()).unwrap();
        *known = updated;
    }
    member.app.state::<crate::workspace_directory::DesktopWorkspaceState>().install_remote_projection(
        &member.scope.native.personal_workspace_id, entry, page).unwrap();
    member.app.state::<crate::workspace_directory::DesktopWorkspaceState>().switch(
        &member.scope.native.personal_workspace_id, &known.workspace_id).unwrap();
}

pub(super) fn until(budget: &Budget, timeout: Duration, description: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + budget.limit(timeout);
    while !ready() {
        assert!(Instant::now() < deadline, "bounded fixture wait: {description}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(super) fn original_binding(member: &NativeApp, operation: &str) -> yichen_local_files::NativeFileTransferRequestBinding {
    let domain = captured_owner_domain(member.app.handle(), &member.scope).unwrap();
    domain.manager.lookup_native_transfer_request(&domain.actor, operation).unwrap()
}

pub(super) fn preparation(member: &NativeApp, operation: &str) -> yichen_local_files::DownloadReceiverPreparation {
    let domain = captured_owner_domain(member.app.handle(), &member.scope).unwrap();
    domain.manager.lookup_download_preparation(&domain.actor, operation).unwrap()
}

pub(super) fn lifecycle(member: &NativeApp, operation: &str) -> yichen_local_files::ReceiverRetirementReceipt {
    let domain = captured_owner_domain(member.app.handle(), &member.scope).unwrap();
    let preparation = domain.manager.lookup_download_preparation(&domain.actor, operation).unwrap();
    domain.manager.lookup_receiver_retirement(&domain.actor, operation, &preparation.staging_id).unwrap()
}

pub(super) fn client_joined(member: &NativeApp, operation: &str) -> bool {
    member.app.state::<DesktopInterconnectState>().file_transfers.fixture_execution(operation)
        .is_some_and(|(running, _, _)| !running)
}

pub(super) fn upload(member: &NativeApp, request: &yichen_contracts::WorkspaceTransferUploadRequest)
    -> yichen_contracts::WorkspaceTransferTaskView {
    succeeded(commands::handle_upload(member.app.handle(), test_command("workspace.transfer.upload",
        "actual picker upload", request.clone())).unwrap(), "actual picker upload")
}

pub(super) fn download(member: &NativeApp, request: &yichen_contracts::WorkspaceTransferDownloadRequest)
    -> yichen_contracts::WorkspaceTransferTaskView {
    succeeded(commands::handle_download(member.app.handle(), test_command("workspace.transfer.download",
        "actual selected destination", request.clone())).unwrap(), "actual selected destination")
}

pub(super) fn file_read<T: DeserializeOwned>(member: &NativeApp, known: &mut KnownWorkspaceConnection,
    operation: &str, arguments: Value) -> T {
    try_file_read(member, known, operation, arguments).unwrap()
}

pub(super) fn try_file_read<T: DeserializeOwned>(member: &NativeApp, known: &mut KnownWorkspaceConnection,
    operation: &str, arguments: Value) -> Result<T, String> {
    let request = file_request(&known.workspace_id, operation, arguments);
    request.validate().unwrap();
    let result = invoke_known_server_resource_scoped(&member.app.state::<DesktopIdentityState>(),
        &member.app.state::<DesktopInterconnectState>(), known, request, &member.scope).map_err(str::to_owned)?;
    control::apply_update(&member.app.state::<DesktopIdentityState>(),
        &member.app.state::<DesktopInterconnectState>(), &member.scope, known, result.projection_update).unwrap();
    let data = result.resource_result.map_err(|error| error.code)?.data;
    serde_json::from_value(data).map_err(|_| "remote.response_invalid".to_owned())
}

pub(super) fn file_request(workspace_id: &str, operation: &str, arguments: Value) -> WorkspaceRemoteResourceRequest {
    WorkspaceRemoteResourceRequest { workspace_id: workspace_id.into(),
        content_id: file_service::CONTENT_ID.into(), operation: operation.into(), effect: RemoteRequestEffect::ReadOnly,
        idempotency_key: None, arguments }
}

pub(super) fn directory_request(anchor: &str) -> LocalFileEnterPublishedEntryRequest {
    LocalFileEnterPublishedEntryRequest { selector: LocalFilePublishedEntrySelector::Directory {
        directory_anchor: anchor.into() } }
}

pub(super) fn list_request(parent: &str) -> LocalFileListRequest {
    LocalFileListRequest { directory_ref: parent.into(), cursor: None, page_size: yichen_contracts::LOCAL_FILE_REMOTE_PAGE_MAX }
}

pub(super) fn remote_root(member: &NativeApp, known: &mut KnownWorkspaceConnection, anchor: &str) -> LocalFileEntryView {
    file_read(member, known, file_service::ENTER_PUBLISHED_ENTRY,
        serde_json::to_value(directory_request(anchor)).unwrap())
}

pub(super) fn host_io_sample(host: &NativeApp, context: &ServerHostContext,
    identity: &yichen_contracts::UnifiedTransferIdentity) -> Value {
    let runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let domain = captured_owner_domain(host.app.handle(), &host.scope).unwrap();
    let worker = domain.manager.native_worker_snapshot().unwrap();
    json!({ "task": runtime.fixture_task_io_snapshot(identity).unwrap(),
        "worker_aggregate": { "active_reads": worker.active_reads, "active_write": worker.active_write,
            "queued_reads": worker.queued_reads, "queued_writes": worker.queued_writes,
            "retained_objects": worker.retained_objects } })
}

pub(super) fn remote_file(host: &NativeApp, member: &NativeApp, known: &mut KnownWorkspaceConnection,
    context: &ServerHostContext, uploaded: &yichen_contracts::UnifiedTransferIdentity,
    parent: &str, name: &str, receipt_observed: (Instant, u64), budget: &Budget) -> (LocalFileEntryView, Value) {
    let deadline = Instant::now() + budget.limit(Duration::from_secs(5));
    const BUSY_BACKOFF_MS: [u64; 5] = [100, 200, 400, 800, 1_000];
    let initial = host_io_sample(host, context, uploaded);
    println!("T3 completed upload before signed listing: {initial}");
    let mut released_at = io_released(&initial).then(|| (receipt_observed.0.elapsed().as_millis(), ipc::unix_time_ms().unwrap()));
    let first_list_utc = ipc::unix_time_ms().unwrap();
    let mut first_result = None;
    let mut busy_codes = Vec::new();
    let mut attempts = 0_u32;
    loop {
        assert!(Instant::now() < deadline, "actual completed sink exceeded its bounded visibility budget");
        attempts += 1;
        let mut request = list_request(parent);
        let mut cursors = std::collections::BTreeSet::new();
        let mut retry = false;
        for page_index in 0..4 {
            let page: LocalFileListPage = match try_file_read(member, known, file_service::LIST,
                serde_json::to_value(&request).unwrap()) {
                Ok(page) => page,
                Err(code) if code == "local_files.unavailable" => {
                    let io = host_io_sample(host, context, uploaded);
                    println!("T3 signed uploaded-file metadata busy: code={code} attempt={attempts} io={io}");
                    if first_result.is_none() { first_result = Some(json!({ "error_code": code })); }
                    if released_at.is_none() && io_released(&io) {
                        released_at = Some((receipt_observed.0.elapsed().as_millis(), ipc::unix_time_ms().unwrap()));
                    }
                    busy_codes.push(code); retry = true; break;
                }
                Err(code) => panic!("real signed uploaded-file listing refused: {code}"),
            };
            assert_eq!(page.directory_ref, parent);
            let names = page.entries.iter().map(|entry| entry.display_name.as_str()).collect::<Vec<_>>();
            println!("T3 signed uploaded-file page: page={page_index} entries={} next_cursor_present={} names={names:?}",
                page.entries.len(), page.next_cursor.is_some());
            if first_result.is_none() { first_result = Some(json!({ "entry_count": page.entries.len(),
                "next_cursor_present": page.next_cursor.is_some(), "names": names })); }
            if let Some(entry) = page.entries.into_iter().find(|entry| entry.display_name == name) {
                let released = host_io_sample(host, context, uploaded);
                assert!(io_released(&released),
                    "Completed alone is not proof that its sink/range/finish tail was released: {released}");
                let visible_utc = ipc::unix_time_ms().unwrap();
                let elapsed_ms = receipt_observed.0.elapsed().as_millis();
                let released_at = released_at.unwrap_or((elapsed_ms, visible_utc));
                println!("T3 completed receipt to actual sink release and signed visibility: elapsed_ms={elapsed_ms} reaper_tick_ms=500 sample={released}");
                return (entry, json!({ "receipt_observation_to_visibility_ms": elapsed_ms,
                    "receipt_observed_utc_unix_ms": receipt_observed.1, "first_list_utc_unix_ms": first_list_utc,
                    "release_observed_after_receipt_ms": released_at.0, "release_observed_utc_unix_ms": released_at.1,
                    "visible_utc_unix_ms": visible_utc, "first_list_result": first_result,
                    "reaper_tick_ms": 500, "attempts": attempts, "busy_codes": busy_codes,
                    "before_listing": initial, "after_visible": released }));
            }
            let Some(cursor) = page.next_cursor else {
                panic!("real signed listing omitted uploaded file with no remaining cursor; sample={}", host_io_sample(host, context, uploaded));
            };
            assert!(cursors.insert(cursor.clone()), "real signed list cursor cannot repeat");
            request.cursor = Some(cursor);
        }
        assert!(retry, "the fixture's finite four-page list did not contain its own uploaded file");
        assert!(Instant::now() < deadline, "actual completed sink did not become readable within its bounded release budget");
        let delay = BUSY_BACKOFF_MS.get(attempts as usize - 1).expect("typed busy retry count exceeded its six-attempt bound");
        assert!(Instant::now() + Duration::from_millis(*delay) < deadline, "typed busy exhausted its original five-second budget");
        std::thread::sleep(Duration::from_millis(*delay));
    }
}

fn io_released(sample: &Value) -> bool {
    let task = &sample["task"];
    task["handle_present"] == false || (task["held_io"] == false
        && task["finish_running"] == false && task["range_idle"] == true)
}

pub(super) fn query(member: &NativeApp, identity: &yichen_contracts::UnifiedTransferIdentity)
    -> yichen_contracts::WorkspaceTransferTaskView {
    succeeded(super::super::super::super::workspace_transfer_commands::handle_query(member.app.handle(), test_command(
        "workspace.transfer.query", "original task", yichen_contracts::WorkspaceTransferTaskRequest {
            workspace_id: identity.source_id.clone(), identity: identity.clone() })).unwrap(), "original task query")
}

pub(super) fn ticket_count(client: &mut postgres::Client, identity: &yichen_contracts::UnifiedTransferIdentity) -> i64 {
    client.query_one("SELECT count(*)::bigint FROM yichen_transfer.task_tickets WHERE source_id=$1 AND transfer_id=$2",
        &[&identity.source_id, &identity.transfer_id]).unwrap().get(0)
}

pub(super) fn wait_terminal(member: &NativeApp, identity: &yichen_contracts::UnifiedTransferIdentity, budget: &Budget)
    -> yichen_contracts::WorkspaceTransferTaskView {
    let deadline = Instant::now() + budget.limit(Duration::from_secs(30));
    loop {
        let task = query(member, identity);
        if matches!(task.task.state, UnifiedTransferState::Completed | UnifiedTransferState::Failed
            | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked) { return task; }
        assert!(Instant::now() < deadline, "original task did not settle: {:?}", task.task.state);
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub(super) fn current_original(member: &NativeApp, known: &mut KnownWorkspaceConnection,
    identity: &yichen_contracts::UnifiedTransferIdentity) -> yichen_contracts::TransferTaskStatus {
    task(member.action(known, Action::Query { identity: identity.clone() }).unwrap())
}

pub(super) fn assert_completed(member: &NativeApp, identity: &yichen_contracts::UnifiedTransferIdentity,
    expected: &[u8], budget: &Budget) -> yichen_contracts::WorkspaceTransferTaskView {
    let task = wait_terminal(member, identity, budget);
    assert_eq!(task.task.state, UnifiedTransferState::Completed, "original task has a physical receipt");
    assert_eq!(task.task.verified_bytes, expected.len() as u64);
    let receipt = task.receipt.as_ref().expect("safe real receipt projected by IPC");
    assert_eq!(receipt.size_bytes, expected.len() as u64);
    assert_eq!(receipt.sha256, hex(&Sha256::digest(expected)));
    task
}
