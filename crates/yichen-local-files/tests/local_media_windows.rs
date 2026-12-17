#![cfg(all(windows, feature = "read-diagnostics"))]

use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Component, Path, PathBuf, Prefix},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use yichen_contracts::*;
use yichen_file_native::NativeDirectory;
use yichen_local_files::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_transfer::core::{CoreError, TransferSource};

#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

fn unique() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("fresh owned fixture");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn local_actor(authorization: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner {
        owner_id: authorization.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(),
        device_id: authorization.device.clone(),
    }
}

fn qualify(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    view: &LocalFileViewLease,
    entry: &LocalFileEntryView,
    now: u64,
) -> LocalFileEntryView {
    let outcome = manager
        .qualify_display_entries(
            actor,
            view,
            &LocalFileQualificationRequest {
                selectors: vec![
                    entry
                        .display_selector
                        .clone()
                        .expect("native display selector"),
                ],
            },
            now,
        )
        .expect("qualify current owned row")
        .remove(0);
    match outcome {
        LocalFileQualificationOutcome::Qualified { entry, .. } => entry,
        _ => panic!("owned current readable fixture row must qualify"),
    }
}

fn enter_media_directory(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    files: &Path,
    now: u64,
) -> LocalFileViewDirectory {
    let approved = PathBuf::from("I:\\yichen\\.validation\\r5-20261013\\owned-drive")
        .canonicalize()
        .expect("existing approved owned directory");
    assert_eq!(files.parent().unwrap().canonicalize().unwrap(), approved);
    let mut components = files.components();
    assert!(matches!(components.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(b'I') | Prefix::VerbatimDisk(b'I'))));
    assert!(matches!(components.next(), Some(Component::RootDir)));
    let mut route = components
        .map(|component| match component {
            Component::Normal(name) => name.to_str().expect("owned ASCII route").to_owned(),
            _ => panic!("no alternate source selector"),
        })
        .collect::<Vec<_>>();
    assert_eq!(route.len(), 5);
    assert_eq!(
        &route[..4],
        &["yichen", ".validation", "r5-20261013", "owned-drive"]
    );
    route.push("media-current".into());
    let view = manager.open_browse_view(actor, now).unwrap();
    let choice = manager
        .discover_roots_in_browse_view(actor, &view, now)
        .unwrap()
        .into_iter()
        .find(|choice| choice.label == "I:\\")
        .expect("formal readonly physical I: source");
    let directory = manager
        .enter_choice_in_browse_view(actor, &choice.root_id, &view, now)
        .unwrap();
    let mut current = LocalFileViewDirectory {
        view,
        directory,
        resolved_root: None,
    };
    for (index, name) in route.iter().enumerate() {
        let at = now + index as u64 + 1;
        let mut cursor = None;
        let mut selected = None;
        for _ in 0..16 {
            let page = manager
                .list_in_browse_view(
                    actor,
                    &LocalFileListRequest {
                        directory_ref: current.directory.entry_ref.clone(),
                        cursor,
                        page_size: 64,
                    },
                    &current.view,
                    at,
                )
                .unwrap();
            selected = page
                .entries
                .into_iter()
                .find(|entry| &entry.display_name == name);
            if selected.is_some() {
                break;
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        let selected = qualify(
            manager,
            actor,
            &current.view,
            &selected.expect("exact owned route"),
            at,
        );
        current = manager
            .navigate_browse_directory(actor, &current.view, &selected.entry_ref, at)
            .unwrap();
    }
    current
}

fn list_media(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    directory: &LocalFileViewDirectory,
    now: u64,
) -> Vec<LocalFileEntryView> {
    let page = manager
        .list_in_browse_view(
            actor,
            &LocalFileListRequest {
                directory_ref: directory.directory.entry_ref.clone(),
                cursor: None,
                page_size: 64,
            },
            &directory.view,
            now,
        )
        .unwrap();
    assert!(page.next_cursor.is_none());
    assert_eq!(
        page.entries.len(),
        3,
        "only the three fresh owned media fixtures"
    );
    page.entries
}

fn wav_bytes() -> Vec<u8> {
    let samples = [0i16, 1024, -1024, 0];
    let length = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + length as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + length).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&8_000u32.to_le_bytes());
    bytes.extend_from_slice(&16_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&length.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn wait_writer_release(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => {
                drop(file);
                return;
            }
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("owned source sharing fence was not released: {error}"),
        }
    }
}

struct WorkerCleanup(Option<LocalFileNativeLifecycle>);
impl WorkerCleanup {
    fn finish(mut self) {
        let lifecycle = self.0.take().unwrap();
        lifecycle.request_stop();
        assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
        assert!(lifecycle.actual_exit(), "normal worker must actually exit");
        println!("FILE_MEDIA_BROWSE phase=worker_stop actual_exit=true");
    }
}
impl Drop for WorkerCleanup {
    fn drop(&mut self) {
        if let Some(lifecycle) = self.0.take() {
            lifecycle.request_stop();
            if !lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5))
                || !lifecycle.actual_exit()
            {
                eprintln!("FILE_MEDIA_BROWSE failure_cleanup worker_exit_not_confirmed=true");
            }
        }
    }
}

#[test]
#[ignore = "owned isolated PG and normal worker; readonly I: browse to fresh fixture only, no App, resource module or existing account"]
fn file_media_browse_fences_hold_current_bytes_reject_stale_authority_and_release() {
    let worker =
        PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("prepared normal worker"));
    assert!(worker.is_absolute() && worker.is_file());
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PG runtime"));
    assert!(runtime.join("bin/initdb.exe").is_file() && runtime.join("bin/postgres.exe").is_file());
    let fixture = fixture::Fixture::for_display_browse_readonly_i();
    let media = fixture.files.join("media-current");
    fs::create_dir(&media).unwrap();
    let bytes = wav_bytes();
    for name in ["accepted.wav", "changed.wav", "cancelled.wav"] {
        fs::write(media.join(name), &bytes).unwrap();
    }
    // Settle only the two known constructed directories' metadata frontier.
    for path in [&media, &fixture.files] {
        drop(NativeDirectory::open_trusted(path).unwrap());
    }
    let owner = local_actor(&fixture.authorization);
    let manager = Arc::new(
        LocalFileManager::new_with_worker(
            fixture.store(),
            fixture.authorization.clone(),
            fixture.binding(),
            FileWorkerConfig::production(worker),
        )
        .unwrap(),
    );
    let cleanup = WorkerCleanup(Some(manager.native_lifecycle()));
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let first = enter_media_directory(&manager, &owner, &fixture.files, 1010);
    let second = enter_media_directory(&manager, &owner, &fixture.files, 1020);
    let rows = list_media(&manager, &owner, &first, 1030);
    let pending_rows = list_media(&manager, &owner, &second, 1030);
    let displayed = rows
        .iter()
        .find(|entry| entry.display_name == "accepted.wav")
        .unwrap();
    let accepted = qualify(&manager, &owner, &first.view, displayed, 1031);
    let changed = qualify(
        &manager,
        &owner,
        &first.view,
        rows.iter()
            .find(|entry| entry.display_name == "changed.wav")
            .unwrap(),
        1031,
    );
    let cancelled = qualify(
        &manager,
        &owner,
        &second.view,
        pending_rows
            .iter()
            .find(|entry| entry.display_name == "cancelled.wav")
            .unwrap(),
        1031,
    );

    let ((mut source, pending), preparation) = yichen_file_worker::observe_worker_reads(|| {
        let limits = FileTransferLimits::default();
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &owner,
                    &first.view,
                    &displayed.entry_ref,
                    &displayed.revision,
                    limits,
                    1040
                )
                .err(),
            Some(FileError::Denied)
        );
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &owner,
                    &second.view,
                    &accepted.entry_ref,
                    &accepted.revision,
                    limits,
                    1040
                )
                .err(),
            Some(FileError::Denied)
        );
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &owner,
                    &first.view,
                    &accepted.entry_ref,
                    "not-current-revision",
                    limits,
                    1040
                )
                .err(),
            Some(FileError::Conflict)
        );
        let foreign = TrustedFileActor::LocalOwner {
            owner_id: fixture.authorization.owner_person.clone(),
            personal_workspace_id: "personal-fixture".into(),
            device_id: "other-device".into(),
        };
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &foreign,
                    &first.view,
                    &accepted.entry_ref,
                    &accepted.revision,
                    limits,
                    1040
                )
                .err(),
            Some(FileError::Denied)
        );
        let member = TrustedFileActor::ServerMember {
            workspace_id: fixture.authorization.workspace.clone(),
            session_id: "4".repeat(32),
            member_id: fixture.authorization.member.clone(),
            device_id: fixture.authorization.device.clone(),
            connection_epoch: 1,
        };
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &member,
                    &first.view,
                    &accepted.entry_ref,
                    &accepted.revision,
                    limits,
                    1040
                )
                .err(),
            Some(FileError::Denied)
        );
        let mut stale_page = first.view.clone();
        stale_page.page_generation += 1;
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &owner,
                    &stale_page,
                    &accepted.entry_ref,
                    &accepted.revision,
                    limits,
                    1040
                )
                .err(),
            Some(FileError::StaleReference)
        );
        let source = manager
            .transfer_source_in_browse_view(
                &owner,
                &first.view,
                &accepted.entry_ref,
                &accepted.revision,
                limits,
                1041,
            )
            .unwrap();
        source.qualify_browse_media_open(&first.view, 1042).unwrap();
        assert_eq!(
            source.qualify_browse_media_open(&second.view, 1042),
            Err(FileError::Denied)
        );
        let pending = manager
            .transfer_source_in_browse_view(
                &owner,
                &second.view,
                &cancelled.entry_ref,
                &cancelled.revision,
                limits,
                1042,
            )
            .unwrap();
        (source, pending)
    });
    assert_eq!(
        preparation.commands.range_reads, 0,
        "browse acceptance is metadata-only"
    );
    let snapshot = source.describe().unwrap();
    assert_eq!(snapshot.total_bytes, bytes.len() as u64);
    assert_eq!(snapshot.object.domain, "system.local_file_manager");
    assert_eq!(snapshot.object.object_id, accepted.entry_ref);
    assert_eq!(snapshot.object.version, accepted.revision);
    assert_eq!(
        source.visible_display_name_for(&owner).unwrap(),
        "accepted.wav"
    );
    println!(
        "FILE_MEDIA_BROWSE phase=prepare current_view_entry_revision=true wrong_view_actor_generation_revision_denied=true range_reads=0"
    );

    manager
        .close_browse_view(&owner, &second.view, 1043)
        .unwrap();
    assert_eq!(
        pending.qualify_browse_media_open(&second.view, 1044),
        Err(FileError::StaleReference)
    );
    drop(pending);
    wait_writer_release(&media.join("cancelled.wav"));
    source.qualify_browse_media_open(&first.view, 1044).unwrap();
    println!(
        "FILE_MEDIA_BROWSE phase=close_before_final_accept rejected=true pending_source_released=true other_view_preserved=true"
    );

    fs::write(media.join("changed.wav"), b"new owned version").unwrap();
    let ((), rejected) = yichen_file_worker::observe_worker_reads(|| {
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &owner,
                    &first.view,
                    &changed.entry_ref,
                    &changed.revision,
                    FileTransferLimits::default(),
                    1045
                )
                .err(),
            Some(FileError::Conflict)
        );
        fixture
            .authorization
            .source_live
            .store(false, Ordering::Release);
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &owner,
                    &first.view,
                    &accepted.entry_ref,
                    &accepted.revision,
                    FileTransferLimits::default(),
                    1046
                )
                .err(),
            Some(FileError::Denied)
        );
        assert_eq!(
            source.qualify_browse_media_open(&first.view, 1046),
            Err(FileError::Denied)
        );
        assert_eq!(
            source.qualify_current_read(&snapshot.object),
            Err(FileError::Denied)
        );
        assert_eq!(
            source.read_chunk(&snapshot.object, 0, 4),
            Err(CoreError::AuthorizationDenied)
        );
        fixture
            .authorization
            .source_live
            .store(true, Ordering::Release);
    });
    assert_eq!(
        rejected.commands.range_reads, 0,
        "changed/revoked sources cannot issue body reads"
    );
    wait_writer_release(&media.join("changed.wav"));
    let (actual, reads) = yichen_file_worker::observe_worker_reads(|| {
        source
            .read_chunk(&snapshot.object, 0, bytes.len() as u32)
            .unwrap()
    });
    assert_eq!(
        actual, bytes,
        "actual WAV bytes pass through the held controlled source"
    );
    assert_eq!(reads.commands.range_reads, 1);
    println!(
        "FILE_MEDIA_BROWSE phase=current_read actual_bytes={} range_reads=1 changed_version_denied=true fixture_source_revocation_denied_before_body=true",
        actual.len()
    );

    let late = 1031 + 300_001;
    let ((), expired) = yichen_file_worker::observe_worker_reads(|| {
        assert_eq!(
            manager
                .transfer_source_in_browse_view(
                    &owner,
                    &first.view,
                    &accepted.entry_ref,
                    &accepted.revision,
                    FileTransferLimits::default(),
                    late
                )
                .err(),
            Some(FileError::StaleReference)
        );
        assert_eq!(
            source.qualify_browse_media_open(&first.view, late),
            Err(FileError::StaleReference)
        );
    });
    assert_eq!(expired.commands.range_reads, 0);
    let replacement = manager
        .replace_browse_page(&owner, &first.view, late + 1)
        .unwrap();
    assert_eq!(
        source.qualify_browse_media_open(&first.view, late + 2),
        Err(FileError::StaleReference)
    );
    assert_eq!(
        source.qualify_browse_media_open(&replacement, late + 2),
        Err(FileError::Denied)
    );
    manager
        .close_browse_view(&owner, &replacement, late + 3)
        .unwrap();
    assert_eq!(
        source.qualify_browse_media_open(&replacement, late + 4),
        Err(FileError::StaleReference)
    );
    source.qualify_current_read(&snapshot.object).unwrap();
    let (retained, retained_reads) = yichen_file_worker::observe_worker_reads(|| {
        source.read_chunk(&snapshot.object, 12, 16).unwrap()
    });
    assert_eq!(retained, bytes[12..28]);
    assert_eq!(
        retained_reads.commands.range_reads, 1,
        "accepted source follows current source authority, not expired/replaced/closed display rows"
    );
    assert_eq!(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(media.join("accepted.wav"))
            .err()
            .and_then(|error| error.raw_os_error()),
        Some(32),
        "held source keeps its real no-write sharing fence"
    );
    drop(source);
    wait_writer_release(&media.join("accepted.wav"));
    fs::rename(media.join("accepted.wav"), media.join("released.wav")).unwrap();
    println!(
        "FILE_MEDIA_BROWSE phase=expiry_replace_close new_acceptance_denied=true accepted_source_read_retained=true held_sharing_fence=true source_drop_writer_and_rename_released=true"
    );

    let mut client = fixture.connect_file();
    let roots = client
        .query("SELECT binding_json FROM yichen_local_files.roots", &[])
        .unwrap();
    assert_eq!(roots.len(), 1);
    let root: RootBinding = serde_json::from_value(roots[0].get(0)).unwrap();
    assert_eq!(
        root.host_path_utf16,
        "I:\\".encode_utf16().collect::<Vec<_>>()
    );
    assert!(!root.published && root.private_control.is_none());
    let reservations: i64 = client
        .query_one(
            "SELECT count(*) FROM yichen_local_files.private_control_reservations",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(reservations, 0);
    drop(client);
    cleanup.finish();
    drop(manager);
    println!(
        "FILE_MEDIA_BROWSE {}",
        serde_json::json!({
            "scope": "local-file browse acceptance fences and existing held TransferSource only",
            "fixture_root": fixture.root, "files": fixture.files, "wav_bytes": bytes.len(),
            "physical_root_private_control": false, "fixture_current_source_revocation_only": true,
            "resource_module_used": false, "desktop_protocol_or_decoder_or_playback_verified": false,
            "worker_actual_exit": true, "postgres_cleanup": "original fixture normal stop on drop"
        })
    );
}
