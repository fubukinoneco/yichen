// Normal account/TLS file metadata routes. The mapped source is seeded only
// in the isolated fixture DB; no OS drive mapping or byte task is created.
use super::*;
use serde::{de::DeserializeOwned, Serialize};
use yichen_contracts::{
    LocalFileAvailability, LocalFileDirectoryBindingRequest, LocalFileDirectoryCatalogState,
    LocalFileDirectoryTarget, LocalFileDirectoryTargetsRequest, LocalFileEffectState,
    LocalFileEnterPublishedEntryRequest, LocalFileEntryView, LocalFileListPage,
    LocalFileListRequest, LocalFilePublishedEntriesPage, LocalFilePublishedEntriesRequest,
    LocalFilePublishedEntrySelector, ServerAuthorizationMutation, ServerAuthorizationWriteRequest,
    ServerFileAction, ServerFileAuthorizationRule, WorkspaceFixedModuleKind,
    WorkspaceModuleServiceMode, WorkspacePageAvailability, LOCAL_FILE_REMOTE_PAGE_MAX,
};
use yichen_server::ServerAuthorizationError;

const ROOT_ID: &str = "metadata-source";
const ROOT_NAME: &str = "Source root";
const BROWSE_NAME: &str = "Shared browse";
const READ_NAME: &str = "Shared reading";
const CREATE_NAME: &str = "Shared inbox";

struct Inputs {
    initialize: String,
    initialize_trace: String,
    configure: String,
    publish_browse: String,
    publish_read: String,
    publish_create: String,
    publish_hidden: String,
    publish_root: String,
    reject_root_rule: String,
    reject_root_rule_trace: String,
    allow: String,
    allow_trace: String,
    deny: String,
    deny_trace: String,
}

impl Inputs {
    fn new() -> Self {
        let inputs = Self {
            initialize: ipc::random_hex(16).unwrap(),
            initialize_trace: TraceContext::root(
                ipc::random_hex(16).unwrap(),
                ipc::random_hex(8).unwrap(),
            )
            .unwrap()
            .trace_id,
            configure: ipc::random_hex(16).unwrap(),
            publish_browse: ipc::random_hex(16).unwrap(),
            publish_read: ipc::random_hex(16).unwrap(),
            publish_create: ipc::random_hex(16).unwrap(),
            publish_hidden: ipc::random_hex(16).unwrap(),
            publish_root: ipc::random_hex(16).unwrap(),
            reject_root_rule: ipc::random_hex(16).unwrap(),
            reject_root_rule_trace: TraceContext::root(
                ipc::random_hex(16).unwrap(),
                ipc::random_hex(8).unwrap(),
            )
            .unwrap()
            .trace_id,
            allow: ipc::random_hex(16).unwrap(),
            allow_trace: TraceContext::root(
                ipc::random_hex(16).unwrap(),
                ipc::random_hex(8).unwrap(),
            )
            .unwrap()
            .trace_id,
            deny: ipc::random_hex(16).unwrap(),
            deny_trace: TraceContext::root(
                ipc::random_hex(16).unwrap(),
                ipc::random_hex(8).unwrap(),
            )
            .unwrap()
            .trace_id,
        };
        RegistrationInputs::new();
        // These synthetic refs prove grammar only. The test never uses them as
        // runtime grants, sessions or filesystem capabilities.
        for (operation, name) in [
            (&inputs.publish_browse, BROWSE_NAME),
            (&inputs.publish_read, READ_NAME),
            (&inputs.publish_create, CREATE_NAME),
            (&inputs.publish_hidden, "Hidden bookmark"),
            (&inputs.publish_root, ROOT_NAME),
        ] {
            LocalFileDirectoryBindingRequest {
                operation_id: operation.clone(),
                directory_ref: "a".repeat(64),
                expected_revision: "b".repeat(64),
                display_name: name.into(),
            }
            .validate()
            .unwrap();
        }
        let workspace = "1".repeat(32);
        let session = "2".repeat(32);
        page_request(&workspace, &session)
            .validate_wire_size()
            .unwrap();
        for (operation, arguments) in [
            (
                file_service::PUBLISHED_ENTRIES,
                serde_json::to_value(entries_request()).unwrap(),
            ),
            (
                file_service::DIRECTORY_TARGETS,
                serde_json::to_value(LocalFileDirectoryTargetsRequest {
                    after: None,
                    page_size: LOCAL_FILE_REMOTE_PAGE_MAX,
                })
                .unwrap(),
            ),
            (
                file_service::ENTER_PUBLISHED_ENTRY,
                serde_json::to_value(LocalFileEnterPublishedEntryRequest {
                    selector: LocalFilePublishedEntrySelector::Directory {
                        directory_anchor: format!("loc:{}:{:016x}", "a".repeat(64), 1),
                    },
                })
                .unwrap(),
            ),
            (
                file_service::LIST,
                serde_json::to_value(list_request(&"a".repeat(64))).unwrap(),
            ),
        ] {
            let resource = resource_request(&workspace, operation, arguments);
            file_service::required_capability(&resource).unwrap();
            RemoteRequestEnvelope {
                protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
                trace: TraceContext::root(
                    ipc::random_hex(16).unwrap(),
                    ipc::random_hex(8).unwrap(),
                )
                .unwrap(),
                request_id: ipc::random_hex(16).unwrap(),
                workspace_id: workspace.clone(),
                scope: RemoteRequestScope::Session {
                    session_id: session.clone(),
                },
                operation: WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.into(),
                effect: RemoteRequestEffect::ReadOnly,
                client_time_unix_ms: ipc::unix_time_ms().unwrap(),
                payload: serde_json::to_value(resource).unwrap(),
                idempotency: None,
            }
            .validate_wire_size()
            .unwrap();
        }
        inputs
    }
}

fn page_request(workspace: &str, session: &str) -> RemoteRequestEnvelope<Value> {
    RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(ipc::random_hex(16).unwrap(), ipc::random_hex(8).unwrap())
            .unwrap(),
        request_id: ipc::random_hex(16).unwrap(),
        workspace_id: workspace.into(),
        scope: RemoteRequestScope::Session {
            session_id: session.into(),
        },
        operation: "workspace.page.get".into(),
        effect: RemoteRequestEffect::ReadOnly,
        client_time_unix_ms: ipc::unix_time_ms().unwrap(),
        payload: json!({}),
        idempotency: None,
    }
}

fn current_page(
    member: &NativeApp,
    known: &KnownWorkspaceConnection,
    context: &ServerHostContext,
) -> WorkspacePageDeclaration {
    let identity = member.app.state::<DesktopIdentityState>();
    let runtime = member.app.state::<DesktopInterconnectState>();
    let session = runtime
        .cached_remote_session(
            &known.workspace_id,
            &member.scope.native.owner_person_id,
            &member.scope.native.device_id,
            &context.license.claims.tls_certificate_sha256,
            ipc::unix_time_ms().unwrap(),
        )
        .unwrap()
        .expect("normal account flow cached its actual session");
    let pinned = yichen_interconnect::verify_known_server_license(&context.license).unwrap();
    let mut connection = super::super::super::control_pool_adapter::checkout(
        &identity,
        &runtime,
        &member.scope,
        &pinned,
        &context.license,
        &session,
        yichen_interconnect::ControlLane::LegacyResource,
    )
    .unwrap();
    let page = page_on_connection(&mut connection, &known.workspace_id, &session.session_id);
    connection.finish_success();
    page
}

fn page_on_connection(
    connection: &mut RemoteTlsConnection,
    workspace: &str,
    session: &str,
) -> WorkspacePageDeclaration {
    let response = exchange_raw(
        connection,
        RemoteWireRequest::Session {
            request: Box::new(page_request(workspace, session)),
        },
    )
    .unwrap();
    let RemoteWireResponse::Session { response } = response else {
        panic!("expected original page session response");
    };
    let data = match response.outcome {
        RemoteResponseOutcome::Succeeded { data } => data,
        RemoteResponseOutcome::Failed { error } => panic!("normal page.get: {}", error.code),
    };
    assert!(response.idempotency.is_none());
    let page: WorkspacePageDeclaration = serde_json::from_value(data).unwrap();
    page.validate().unwrap();
    page
}

fn assert_legacy_account_page(
    member: &NativeApp,
    known: &KnownWorkspaceConnection,
    context: &ServerHostContext,
) {
    let identity = member.app.state::<DesktopIdentityState>();
    let mut hello = build_hello_scoped(
        &identity,
        &member.scope,
        &known.workspace_id,
        RemoteHandshakeIntent::MemberAuthentication,
    )
    .unwrap();
    hello
        .requested_capabilities
        .retain(|capability| capability != file_service::METADATA_CAPABILITY);
    hello.validate().unwrap();
    let pin = yichen_interconnect::verify_known_server_license(&context.license).unwrap();
    let client = RemoteTlsClient::new(&pin, RemoteTransportTimeouts::default()).unwrap();
    let mut connection = client
        .connect_candidates(&context.license.claims.candidate_addresses)
        .unwrap();
    let authenticated = authenticate_connection_scoped(
        &identity,
        &member.scope,
        &mut connection,
        &context.license,
        hello,
        encoded_device_license_scoped(&identity, &member.scope).unwrap(),
        known.member_card.clone(),
        None,
        load_server_account_authentication(&member.scope, known).unwrap(),
    )
    .unwrap();
    assert!(!file_service::supports_metadata(
        &authenticated.session.granted_capabilities
    ));
    for page in [
        authenticated.workspace_page,
        page_on_connection(
            &mut connection,
            &known.workspace_id,
            &authenticated.session.session_id,
        ),
    ] {
        assert!(file_service::legacy_page_parses(&page));
        assert!(!page
            .fixed_modules
            .iter()
            .any(|module| module.kind == WorkspaceFixedModuleKind::LocalFiles));
        for id in ["server.conversation", "server.forum"] {
            assert!(page
                .fixed_modules
                .iter()
                .any(|module| module.module_id == id));
        }
    }
    // Bypass the new client's feature precheck only in this test: the original
    // authenticated wire must reject unsupported routes before file activation.
    let resource = resource_request(
        &known.workspace_id,
        file_service::PUBLISHED_ENTRIES,
        serde_json::to_value(entries_request()).unwrap(),
    );
    let mut request = page_request(&known.workspace_id, &authenticated.session.session_id);
    request.operation = WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.into();
    request.payload = serde_json::to_value(resource).unwrap();
    request.validate_wire_size().unwrap();
    let response = exchange_raw(
        &mut connection,
        RemoteWireRequest::Session {
            request: Box::new(request),
        },
    )
    .unwrap();
    let error = match response {
        RemoteWireResponse::Failure { error } => error,
        RemoteWireResponse::Session { response } => match response.outcome {
            RemoteResponseOutcome::Failed { error } => error,
            RemoteResponseOutcome::Succeeded { .. } => {
                panic!("unnegotiated metadata route must not be accepted")
            }
        },
        _ => panic!("unnegotiated metadata returned a different wire operation"),
    };
    assert_eq!(error.code, "remote.capability_forbidden");
    connection.shutdown().unwrap();
}

fn resource_request(
    workspace: &str,
    operation: &str,
    arguments: Value,
) -> WorkspaceRemoteResourceRequest {
    let request = WorkspaceRemoteResourceRequest {
        workspace_id: workspace.into(),
        content_id: file_service::CONTENT_ID.into(),
        operation: operation.into(),
        effect: RemoteRequestEffect::ReadOnly,
        idempotency_key: None,
        arguments,
    };
    request.validate().unwrap();
    request
}

fn invoke_file(
    member: &NativeApp,
    known: &mut KnownWorkspaceConnection,
    operation: &str,
    arguments: impl Serialize,
) -> Result<Value, ErrorEnvelope> {
    let resource = resource_request(
        &known.workspace_id,
        operation,
        serde_json::to_value(arguments).unwrap(),
    );
    let result = invoke_known_server_resource_scoped(
        &member.app.state::<DesktopIdentityState>(),
        &member.app.state::<DesktopInterconnectState>(),
        known,
        resource,
        &member.scope,
    )
    .unwrap_or_else(|code| panic!("file metadata caller: {code}"));
    control::apply_update(&member.app.state::<DesktopIdentityState>(),
        &member.app.state::<DesktopInterconnectState>(), &member.scope, known, result.projection_update).unwrap();
    result.resource_result.map(|result| result.data)
}

fn read<T: DeserializeOwned>(
    member: &NativeApp,
    known: &mut KnownWorkspaceConnection,
    operation: &str,
    arguments: impl Serialize,
) -> T {
    let data = invoke_file(member, known, operation, arguments)
        .unwrap_or_else(|error| panic!("file metadata route: {}", error.code));
    serde_json::from_value(data).expect("bounded typed file metadata result")
}

fn entries_request() -> LocalFilePublishedEntriesRequest {
    LocalFilePublishedEntriesRequest {
        after: None,
        page_size: LOCAL_FILE_REMOTE_PAGE_MAX,
    }
}

fn list_request(reference: &str) -> LocalFileListRequest {
    LocalFileListRequest {
        directory_ref: reference.into(),
        cursor: None,
        page_size: LOCAL_FILE_REMOTE_PAGE_MAX,
    }
}

fn assert_service(page: &WorkspacePageDeclaration) {
    assert_eq!(page.kind, WorkspaceEntryKind::Server);
    assert!(page
        .fixed_modules
        .iter()
        .any(|module| module.module_id == file_service::CONTENT_ID
            && module.kind == WorkspaceFixedModuleKind::LocalFiles
            && module.availability == WorkspacePageAvailability::Available
            && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)));
    for id in ["server.conversation", "server.forum"] {
        assert!(
            page.fixed_modules
                .iter()
                .any(|module| module.module_id == id),
            "optional files do not replace existing services"
        );
    }
}

fn rule(
    id: &str,
    target: &LocalFileDirectoryTarget,
    allow: Vec<ServerFileAction>,
    deny: Vec<ServerFileAction>,
    descendants: bool,
) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule {
        rule_id: id.into(),
        root_id: target.root_id.clone(),
        root_security_generation: target.root_security_generation,
        definition_version: target.definition_version,
        directory_anchor: target.directory_anchor.clone(),
        include_descendants: descendants,
        allow,
        deny,
    }
}

pub(super) fn preflight() -> (PathBuf, PathBuf, PathBuf) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    let runtime = std::env::var_os("YICHEN_POSTGRES_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace.join("var/vendor/postgresql-17.10-windows-x86_64"));
    let worker = std::env::var_os("YICHEN_FILE_WORKER_EXE").map(PathBuf::from);
    let program = worker
        .as_ref()
        .map(|path| {
            assert!(
                path.is_absolute(),
                "normal worker must have an absolute path"
            );
            path.parent()
                .and_then(std::path::Path::parent)
                .and_then(std::path::Path::parent)
                .expect("normal fixed runtime/file-worker layout")
                .to_path_buf()
        })
        .unwrap_or_else(|| {
            workspace.join(if cfg!(debug_assertions) {
                "target/debug"
            } else {
                "target/release"
            })
        });
    let config = yichen_file_worker::FileWorkerConfig::production_from_program_root(&program)
        .expect("absolute contained normal program-root worker");
    if let Some(worker) = worker {
        assert_eq!(
            worker.canonicalize().unwrap(),
            config.executable.canonicalize().unwrap(),
            "override must be the fixed program-root executable"
        );
    }
    for file in [
        "bin/postgres.exe",
        "bin/initdb.exe",
        "bin/pg_ctl.exe",
        "bin/pg_isready.exe",
        "bin/psql.exe",
        "bin/createdb.exe",
        "bin/dropdb.exe",
        "share/postgres.bki",
    ] {
        assert!(
            runtime.join(file).is_file(),
            "prepared synthetic PG prerequisite absent"
        );
    }
    for file in [
        "runtime/file-worker/yichen-file-worker.exe",
        "runtime/file-worker/file-worker-manifest.json",
    ] {
        assert!(
            program.join(file).is_file(),
            "normal fixed file-worker prerequisite absent"
        );
    }
    let manifest: Value = serde_json::from_slice(
        &fs::read(program.join("runtime/file-worker/file-worker-manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["runtime_id"], "yichen-file-worker");
    let build: yichen_file_worker::FileWorkerBuildInfo =
        serde_json::from_value(manifest["build"].clone()).unwrap();
    assert!(
        build.matches_host(true),
        "normal worker must match this fixture host build"
    );
    (
        workspace,
        runtime.canonicalize().unwrap(),
        program.canonicalize().unwrap(),
    )
}

#[test]
fn signed_file_fixture_static_inputs_use_current_dto_and_wire_grammar() {
    Inputs::new();
}

#[test]
#[ignore = "normal isolated Windows Wry/account/TLS/PG and production file worker; read-only metadata only, no provider/UI/fault/stress/SMB"]
fn real_host_account_tls_file_service_cold_page_and_current_actor_metadata() {
    let inputs = Inputs::new();
    let registrations = RegistrationInputs::new();
    let (workspace, runtime, program) = preflight();
    let approved = workspace.join(".validation/transfer-host-20261008");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("file-service-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(
        root.parent(),
        Some(approved.canonicalize().unwrap().as_path())
    );
    let started = ipc::unix_time_ms().unwrap();
    println!(
        "T3 file-service start utc_unix_ms={started}; step=normal owned account/TLS metadata; retained={}",
        root.display()
    );
    let mut host = NativeApp::with_file_worker(
        &root.join("host-data"),
        &runtime,
        "file-service-host",
        "a",
        &program,
    );
    let mut member = NativeApp::with_file_worker(
        &root.join("member-data"),
        &runtime,
        "file-service-member",
        "b",
        &program,
    );
    // Serving local_files must not require a writable conversation media cache.
    let media_cache = host.scope.profile.paths().personal_workspace_directory()
        .join("conversation-media-snapshots");
    assert!(media_cache.parent().unwrap().canonicalize().unwrap().starts_with(&root));
    fs::File::create_new(&media_cache).unwrap();
    let (initialized, context) = start_host(&host, &root);
    assert!(media_cache.is_file());
    let local_owner = TrustedLocalOwnerContext::from_trusted_host(
        initialized.workspace.workspace_id.clone(),
        host.scope.native.owner_person_id.clone(),
        host.scope.native.device_id.clone(),
    )
    .unwrap();
    let authorization = PostgresServerAuthorizationStore::new(
        host.app
            .state::<DesktopPostgresState>()
            .connect_primary_server_database(&host.app.state::<DesktopIdentityState>())
            .unwrap(),
        ServerAuthorizationCatalog::new(vec![], vec![]).unwrap(),
    );
    authorization
        .initialize(
            &local_owner,
            &inputs.initialize,
            &inputs.initialize_trace,
            ipc::unix_time_ms().unwrap(),
        )
        .unwrap();
    let (mut known, authentication_page, _) =
        bootstrap::join_with_page(&host, &member, &initialized, &context, &registrations);
    assert_service(&authentication_page);
    assert_service(&current_page(&member, &known, &context));
    assert_legacy_account_page(&member, &known, &context);
    let captured = context
        .file_source
        .as_ref()
        .expect("listener captured its independent file service");
    assert_eq!(
        captured.fixture_call_counts(),
        (0, 0),
        "cold auth/page.get never invoke file factory/catalog dispatch"
    );
    assert_eq!(
        host.app
            .state::<DesktopLocalFilesState>()
            .fixture_lifecycle_token_count(),
        0,
        "with empty cache, no file manager/native lifecycle was created for navigation"
    );
    let empty: LocalFilePublishedEntriesPage = read(
        &member,
        &mut known,
        file_service::PUBLISHED_ENTRIES,
        entries_request(),
    );
    assert!(empty.entries.is_empty());
    assert!(empty.next_after.is_none());
    assert_eq!(captured.fixture_call_counts(), (1, 1));
    assert_eq!(
        host.app
            .state::<DesktopLocalFilesState>()
            .fixture_lifecycle_token_count(),
        1,
        "explicit entries, not login, first creates this scope's single file owner"
    );

    let domain = captured_owner_domain(host.app.handle(), &host.scope).unwrap();
    let worker = domain.manager.native_worker_snapshot().unwrap();
    assert!(
        worker.process.operating_system_pid.is_some(),
        "normal fixed binary, not in-process fixture, serves metadata"
    );
    let lifecycle = domain.manager.native_lifecycle();
    let files = root.join("owned-files");
    fs::create_dir(&files).unwrap();
    for name in ["browse", "reading", "inbox", "hidden", "unpublished"] {
        fs::create_dir(files.join(name)).unwrap();
    }
    fs::write(
        files.join("reading/body.bin"),
        b"metadata fixture owned bytes",
    )
    .unwrap();
    fs::write(files.join("inbox/private.bin"), b"not list-authorized").unwrap();
    let connected = yichen_file_native::ConnectedRoot {
        path: files.clone(),
        source: files.as_os_str().into(),
        label: files.display().to_string(),
        network: false,
    };
    let binding = domain
        .manager
        .configure_root(
            &domain.actor,
            &inputs.configure,
            ROOT_ID,
            &connected,
            false,
            None,
            false,
        )
        .unwrap();
    let (mut fixture_db, extra_db) = host
        .app
        .state::<DesktopPostgresState>()
        .connect_local_file_owner_clients_for_scope(&host.scope)
        .unwrap();
    drop(extra_db);
    assert_eq!(fixture_db.execute(
        "UPDATE yichen_local_files.roots SET binding_json = jsonb_set(binding_json, '{source_kind}', $3::jsonb, true) WHERE root_id = $1 AND security_generation = $2",
        &[&ROOT_ID, &i64::try_from(binding.security_generation).unwrap(), &serde_json::to_value(yichen_local_files::RootSourceKind::MappedDrive).unwrap()],
    ).unwrap(), 1, "only this fixture's exact owned source becomes mapped");
    drop(fixture_db);
    let owner_root = domain
        .manager
        .enter_root(&domain.actor, ROOT_ID, ipc::unix_time_ms().unwrap())
        .unwrap();
    let selection = domain
        .manager
        .list(
            &domain.actor,
            &list_request(&owner_root.entry_ref),
            ipc::unix_time_ms().unwrap(),
        )
        .unwrap();
    let selected = |name: &str| {
        selection
            .entries
            .iter()
            .find(|entry| entry.display_name == name)
            .unwrap()
            .clone()
    };
    let register = |entry: &LocalFileEntryView, operation: &str, display: &str| {
        let receipt = tauri::async_runtime::block_on(
            crate::local_file_commands::local_files_register_directory_binding(
                host.app.handle().clone(),
                LocalFileDirectoryBindingRequest {
                    operation_id: operation.into(),
                    directory_ref: entry.entry_ref.clone(),
                    expected_revision: entry.revision.clone(),
                    display_name: display.into(),
                },
            ),
        )
        .unwrap();
        assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
        assert_eq!(
            receipt.catalog_state,
            LocalFileDirectoryCatalogState::Confirmed
        );
        receipt.target.unwrap()
    };
    let owner_browse = selected("browse");
    let owner_reading = selected("reading");
    let browse_target = register(&owner_browse, &inputs.publish_browse, BROWSE_NAME);
    let reading_target = register(&owner_reading, &inputs.publish_read, READ_NAME);
    let inbox_target = register(&selected("inbox"), &inputs.publish_create, CREATE_NAME);
    let hidden_target = register(
        &selected("hidden"),
        &inputs.publish_hidden,
        "Hidden bookmark",
    );
    let root_target = register(&owner_root, &inputs.publish_root, ROOT_NAME);
    assert_eq!(
        root_target.root_security_generation, binding.security_generation,
        "root-directory registration does not rebind the physical source or invalidate its children"
    );
    let actor = ServerAuthorizationActor::LocalOwner(local_owner);
    let member_id = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let current = authorization
        .load_member_authorization(&actor, &member_id, ipc::unix_time_ms().unwrap())
        .unwrap();

    // The obsolete root-only grant has valid wire syntax but is not legal for
    // a current loc binding. Reject it without changing the member revision.
    let mut invalid = current.snapshot.clone();
    invalid.file_rules.push(rule(
        "non-inheriting-root",
        &root_target,
        vec![ServerFileAction::List],
        vec![],
        false,
    ));
    invalid.validate().unwrap();
    assert_eq!(
        authorization
            .write(
                &actor,
                &ServerAuthorizationWriteRequest {
                    operation_id: inputs.reject_root_rule.clone(),
                    trace_id: inputs.reject_root_rule_trace.clone(),
                    mutation: ServerAuthorizationMutation::EditMember {
                        member_id: member_id.clone(),
                        expected_revision: current.revision,
                        snapshot: invalid,
                    },
                },
                ipc::unix_time_ms().unwrap(),
            )
            .err(),
        Some(ServerAuthorizationError::Denied),
        "loc rules cannot grant List to the source root without inheritance"
    );

    // Keep List grants on sibling subtrees. Granting the source root would
    // fold reading into its ancestor entry and disclose the create-only inbox.
    let mut snapshot = current.snapshot;
    snapshot.file_rules.extend([
        rule(
            "browse",
            &browse_target,
            vec![ServerFileAction::List],
            vec![],
            true,
        ),
        rule(
            "reading",
            &reading_target,
            vec![ServerFileAction::List, ServerFileAction::ReadPreview],
            vec![],
            true,
        ),
        rule(
            "inbox-create-only",
            &inbox_target,
            vec![ServerFileAction::CreateFile],
            vec![],
            true,
        ),
    ]);
    snapshot.validate().unwrap();
    let allow = ServerAuthorizationWriteRequest {
        operation_id: inputs.allow.clone(),
        trace_id: inputs.allow_trace.clone(),
        mutation: ServerAuthorizationMutation::EditMember {
            member_id: member_id.clone(),
            expected_revision: current.revision,
            snapshot,
        },
    };
    authorization
        .write(&actor, &allow, ipc::unix_time_ms().unwrap())
        .unwrap();

    let entries: LocalFilePublishedEntriesPage = read(
        &member,
        &mut known,
        file_service::PUBLISHED_ENTRIES,
        entries_request(),
    );
    let mut names: Vec<_> = entries
        .entries
        .iter()
        .map(|entry| entry.display_name.as_str())
        .collect();
    names.sort();
    let mut expected = vec![BROWSE_NAME, READ_NAME];
    expected.sort();
    assert_eq!(names, expected);
    assert!(entries
        .entries
        .iter()
        .all(|entry| entry.availability == LocalFileAvailability::Unchecked));
    assert!(entries.next_after.is_none());
    let json = serde_json::to_value(&entries).unwrap();
    assert!(!serde_json::to_string(&json)
        .unwrap()
        .contains("owned-files"));
    for entry in json["entries"].as_array().unwrap() {
        for private in [
            "entry_ref",
            "path",
            "revision",
            "byte_length",
            "allowed_actions",
        ] {
            assert!(entry.get(private).is_none());
        }
    }
    assert_eq!(
        invoke_file(
            &member,
            &mut known,
            file_service::DIRECTORY_TARGETS,
            LocalFileDirectoryTargetsRequest {
                after: None,
                page_size: LOCAL_FILE_REMOTE_PAGE_MAX
            }
        )
        .err()
        .map(|error| error.code),
        Some("local_files.denied".into()),
        "ordinary discovery never exposes management targets"
    );
    let selector_for = |target: &LocalFileDirectoryTarget| {
        LocalFilePublishedEntrySelector::Directory {
            directory_anchor: target.directory_anchor.clone(),
        }
    };
    let [_, reading] = [
        (BROWSE_NAME, &browse_target, &owner_browse.entry_ref),
        (READ_NAME, &reading_target, &owner_reading.entry_ref),
    ]
    .map(|(alias, target, owner_ref)| {
        let published = entries
            .entries
            .iter()
            .find(|entry| entry.display_name == alias)
            .unwrap();
        assert_eq!(published.selector, selector_for(target));
        let entry: LocalFileEntryView = read(
            &member,
            &mut known,
            file_service::ENTER_PUBLISHED_ENTRY,
            LocalFileEnterPublishedEntryRequest {
                selector: published.selector.clone(),
            },
        );
        assert_eq!(entry.display_name, alias);
        assert_ne!(
            &entry.entry_ref, owner_ref,
            "explicit enter issues the actual member's new ref, never borrows owner capability"
        );
        entry
    });
    let listing: LocalFileListPage = read(
        &member,
        &mut known,
        file_service::LIST,
        list_request(&reading.entry_ref),
    );
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].display_name, "body.bin");
    assert_eq!(
        invoke_file(
            &member,
            &mut known,
            file_service::LIST,
            list_request(&owner_reading.entry_ref)
        )
        .err()
        .map(|error| error.code),
        Some("local_files.denied".into()),
        "another actor's valid native ref stays denied"
    );
    for (target, reason) in [
        (&inbox_target, "CreateFile alone does not authorize entry"),
        (&root_target, "child rules do not authorize entry to the source root"),
        (&hidden_target, "registering a directory does not authorize entry"),
    ] {
        assert_eq!(
            invoke_file(
                &member,
                &mut known,
                file_service::ENTER_PUBLISHED_ENTRY,
                LocalFileEnterPublishedEntryRequest {
                    selector: selector_for(target),
                }
            )
            .err()
            .map(|error| error.code),
            Some("local_files.denied".into()),
            "{reason}"
        );
    }
    let current = authorization
        .load_member_authorization(&actor, &member_id, ipc::unix_time_ms().unwrap())
        .unwrap();
    let mut snapshot = current.snapshot;
    snapshot.file_rules.push(rule(
        "reading-deny",
        &reading_target,
        vec![],
        vec![ServerFileAction::List, ServerFileAction::ReadPreview],
        true,
    ));
    snapshot.validate().unwrap();
    let deny = ServerAuthorizationWriteRequest {
        operation_id: inputs.deny.clone(),
        trace_id: inputs.deny_trace.clone(),
        mutation: ServerAuthorizationMutation::EditMember {
            member_id,
            expected_revision: current.revision,
            snapshot,
        },
    };
    authorization
        .write(&actor, &deny, ipc::unix_time_ms().unwrap())
        .unwrap();
    let after: LocalFilePublishedEntriesPage = read(
        &member,
        &mut known,
        file_service::PUBLISHED_ENTRIES,
        entries_request(),
    );
    assert_eq!(after.entries.len(), 1);
    assert_eq!(after.entries[0].display_name, BROWSE_NAME);
    assert_eq!(after.entries[0].selector, selector_for(&browse_target));
    assert!(after.next_after.is_none());
    assert_eq!(
        invoke_file(
            &member,
            &mut known,
            file_service::LIST,
            list_request(&reading.entry_ref)
        )
        .err()
        .map(|error| error.code),
        Some("local_files.denied".into()),
        "current revoke is not bypassed by an earlier page or ref"
    );
    let journal = host
        .app
        .state::<DesktopPostgresState>()
        .transfers_for_workspace(host.scope.profile.workspace_database_key())
        .unwrap();
    assert!(
        journal
            .shared_canonical_tasks(&known.workspace_id, 0, 128)
            .unwrap()
            .is_empty(),
        "read-only metadata never mints a byte task"
    );
    let counts = captured.fixture_call_counts();
    assert_eq!(
        host.app
            .state::<DesktopLocalFilesState>()
            .fixture_lifecycle_token_count(),
        1
    );
    let account_memory_calls = member.account_lease.as_ref().unwrap().routed_calls();
    assert!(account_memory_calls >= 3);
    host.assert_no_sidecar();
    member.assert_no_sidecar();
    drop(journal);
    drop(authorization);
    drop(domain);
    require_success(
        &host
            .app
            .state::<DesktopIdentityState>()
            .handle_logout(test_command(
                crate::auth::IDENTITY_LOGOUT_COMMAND,
                "file-service-scope-change",
                yichen_contracts::IdentityLogoutRequest {},
            ))
            .unwrap()
            .outcome,
        "normal owner logout",
    );
    assert_eq!(
        captured.checked_scope().err(),
        Some("remote.request_context_changed"),
        "source epoch is a global fence, not optional file health"
    );
    drop(context);
    member.finish();
    host.finish();
    assert!(
        lifecycle.actual_exit(),
        "original normal terminal joins file native before owned PG stops"
    );
    let ended = ipc::unix_time_ms().unwrap();
    fs::write(root.join("file-service-results.json"), serde_json::to_vec_pretty(&json!({
        "started_at_unix_ms": started, "ended_at_unix_ms": ended,
        "scope": "actual no-window Wry/account/pinned TLS + production file worker; metadata only",
        "source_fixture": "owned local subtree; mapped kind seeded in isolated test DB, no OS drive mapping",
        "cold_login_page_factory_calls": 0, "cold_login_page_catalog_dispatches": 0, "cold_file_lifecycle_tokens": 0,
        "legacy_cap_auth_page_typed_compatible": true, "unnegotiated_metadata_denied": true,
        "empty_entries_initialize_once": true, "total_factory_calls": counts.0, "total_catalog_dispatches": counts.1,
        "published_public_aliases": expected, "public_directory_refs_actor_bound": true, "non_recursive_loc_rule_denied": true,
        "create_only_hidden_and_enter_denied": true, "ungranted_source_root_hidden_and_enter_denied": true,
        "ordinary_targets_denied": true, "current_deny_hides_entry_and_refused_list": true, "canonical_byte_tasks": 0,
        "account_memory_calls": account_memory_calls, "provider_started": false, "source_epoch_change_denied": true,
        "native_actual_exit_before_owned_pg_stop": lifecycle.actual_exit(), "pg_pidfile_after_stop": false,
        "ui_peer_smb_fault_stress": "not_verified"
    })).unwrap()).unwrap();
    println!("T3 file-service end utc_unix_ms={ended}; step=normal owned terminal complete");
}
