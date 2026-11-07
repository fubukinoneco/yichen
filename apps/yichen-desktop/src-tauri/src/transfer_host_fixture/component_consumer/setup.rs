use super::*;

pub(super) struct Inputs {
    pub(super) root: PathBuf,
    pub(super) runtime: PathBuf,
    pub(super) program: PathBuf,
    pub(super) catalog: Vec<u8>,
}

pub(super) fn preflight() -> Inputs {
    let (workspace, runtime, program) = file_projection_fixture::preflight();
    let manifest: Value = serde_json::from_slice(
        &fs::read(program.join("runtime/file-worker/file-worker-manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["build"]["protocol_version"],
        yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION
    );
    assert!(
        program.join("yichen-desktop.exe").is_file(),
        "the original real program root supplies the owned Workbench asset layout; it is not launched"
    );
    let catalog_path =
        workspace.join("apps/yichen-remote-client/frontend/dist/component-author/catalog.json");
    let catalog = fs::read(&catalog_path)
        .expect("the actual thin author catalog must be built before this fixture");
    let value: Value = serde_json::from_slice(&catalog).unwrap();
    assert!(
        value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["component_id"] == COMPONENT),
        "a fabricated empty or alternate renderer catalog cannot make a component ready"
    );
    let approved = workspace.join(".validation/component-consumer-20261009");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("actual-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(
        root.parent(),
        Some(approved.canonicalize().unwrap().as_path())
    );
    println!(
        "small_component_owned_root={} process_id={} userdata_bytes={} upload_bytes={} revoked_upload_bytes={} no_os_dialog=true no_ui=true no_model=true",
        root.display(),
        std::process::id(),
        USERDATA_BYTES.len(),
        UPLOAD_BYTES,
        REVOKED_UPLOAD_BYTES
    );
    Inputs {
        root,
        runtime,
        program,
        catalog,
    }
}

pub(super) fn install_original_component_ports(host: &NativeApp, root: &Path, program: &Path) {
    let layout =
        DataRootLayout::initialize(&program.join("yichen-desktop.exe"), Some(root)).unwrap();
    let identities = layout.directory(yichen_runtime::DataDirectory::Identities);
    assert!(host.app.manage(
        crate::component_user_data::DesktopComponentUserDataState::new(identities.clone()).unwrap()
    ));
    assert!(
        host.app
            .manage(crate::annotation_store::DesktopAnnotationStoreState::new(identities).unwrap())
    );
    assert!(
        host.app.manage(
            crate::workbench_assets::DesktopWorkbenchAssetState::new(
                layout.clone(),
                Arc::new(yichen_files::ControlledFileRegistry::default())
            )
            .unwrap()
        )
    );
    assert!(
        host.app
            .manage(crate::component_llm_workbench::DesktopComponentLlmWorkbenchState::default())
    );
    assert!(
        host.app
            .manage(crate::llm_workbench::DesktopLlmWorkbenchState::new(layout))
    );
    // Binding metadata is not sidecar activation or proof of a remote grant.
}

pub(super) fn publish_original_component(
    host: &NativeApp,
    initialized: &ServerInitializationResult,
    context: &Arc<ServerHostContext>,
) -> (
    PostgresServerAuthorizationStore,
    TrustedLocalOwnerContext,
    String,
) {
    let components = host.app.state::<DesktopComponentState>();
    let snapshot = components.catalog_snapshot().unwrap();
    let version = snapshot
        .components
        .iter()
        .find(|summary| summary.component_id == COMPONENT)
        .unwrap()
        .component_version
        .clone();
    let published: BTreeSet<_> = [COMPONENT.to_owned()].into_iter().collect();
    let service = components.remote_instance_service();
    let definitions = crate::remote_component_ports::with_captured_ports(
        host.app.handle(),
        &host.scope,
        |ports| {
            let mut catalog = crate::workspace_page::server_content_catalog_with_standard_tools(
                snapshot.components.clone(),
                &service,
                ports,
            );
            catalog
                .components
                .retain(|slot| slot.component_id == COMPONENT);
            assert_eq!(
                catalog.components.len(),
                1,
                "the original actual bound support must admit this component"
            );
            context.page_store.replace_catalog(catalog).unwrap();
            service.authorization_definitions_with_standard_tools(&published, ports)
        },
    )
    .unwrap();
    context
        .page_store
        .set_content_enabled(
            &initialized.workspace.workspace_id,
            COMPONENT,
            true,
            ipc::unix_time_ms().unwrap(),
        )
        .unwrap();
    let owner = TrustedLocalOwnerContext::from_trusted_host(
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
        ServerAuthorizationCatalog::new(definitions, vec![]).unwrap(),
    );
    authorization
        .initialize(
            &owner,
            &ipc::random_hex(16).unwrap(),
            &ipc::random_hex(16).unwrap(),
            ipc::unix_time_ms().unwrap(),
        )
        .unwrap();
    (authorization, owner, version)
}

pub(super) fn grant_original_member_use(
    authorization: &PostgresServerAuthorizationStore,
    owner: &TrustedLocalOwnerContext,
    member: &str,
) {
    let actor = ServerAuthorizationActor::LocalOwner(owner.clone());
    let current = authorization
        .load_member_authorization(&actor, member, ipc::unix_time_ms().unwrap())
        .unwrap();
    let mut snapshot = current.snapshot;
    // Versions are read from the original live owner snapshot, never fixture grants.
    let view = authorization
        .management_snapshot(&actor, ipc::unix_time_ms().unwrap())
        .unwrap();
    let definition = view
        .permissions
        .iter()
        .find(|definition| definition.permission_id == format!("component:{COMPONENT}:use"))
        .unwrap();
    assert!(
        definition.available,
        "only the original published and bound adapter receives a grant"
    );
    snapshot.grants.push(ServerPermissionGrant {
        permission_id: definition.permission_id.clone(),
        definition_version: definition.definition_version,
        security_epoch: definition.security_epoch,
    });
    snapshot.validate().unwrap();
    authorization
        .write(
            &actor,
            &ServerAuthorizationWriteRequest {
                operation_id: ipc::random_hex(16).unwrap(),
                trace_id: TraceContext::root(
                    ipc::random_hex(16).unwrap(),
                    ipc::random_hex(8).unwrap(),
                )
                .unwrap()
                .trace_id,
                mutation: ServerAuthorizationMutation::EditMember {
                    member_id: member.into(),
                    expected_revision: current.revision,
                    snapshot,
                },
            },
            ipc::unix_time_ms().unwrap(),
        )
        .unwrap();
}

pub(super) fn native_instance(host: &NativeApp) -> ComponentInstanceRecord {
    let components = host.app.state::<DesktopComponentState>();
    let created = succeeded(
        components
            .handle_create(
                test_command(
                    crate::component_host::COMPONENT_INSTANCE_CREATE_COMMAND,
                    "owned native original component",
                    ComponentInstanceCreateRequest {
                        catalog: components.catalog_snapshot().unwrap().catalog,
                        component_id: COMPONENT.into(),
                    },
                ),
                Some((
                    host.scope.native.owner_person_id.clone(),
                    host.scope.native.personal_workspace_id.clone(),
                )),
            )
            .unwrap(),
        "original native component creation",
    );
    created.instance.unwrap()
}

pub(super) fn native_write(
    host: &NativeApp,
    local: &ComponentInstanceRecord,
    member: Option<NativeMemberComponentProjectionSelector>,
    bytes: &[u8],
) {
    let request = serde_json::from_value(json!({"contract_version":1,"component_id":COMPONENT,
        "instance_id":local.instance_id,"relative_path":USERDATA_PATH,"bytes":bytes,"member_projection":member})).unwrap();
    let outcome = crate::component_user_data::component_user_data_atomic_replace(
        host.app.state::<DesktopIdentityState>(),
        host.app.state::<DesktopComponentState>(),
        host.app
            .state::<crate::component_user_data::DesktopComponentUserDataState>(),
        test_command(
            crate::component_user_data::COMPONENT_USER_DATA_ATOMIC_REPLACE_COMMAND,
            "original local data write",
            request,
        ),
    )
    .unwrap();
    assert!(succeeded(outcome, "original local data write").applied);
}

pub(super) fn native_read(
    host: &NativeApp,
    local: &ComponentInstanceRecord,
    member: Option<NativeMemberComponentProjectionSelector>,
) -> Option<Vec<u8>> {
    let request = serde_json::from_value(json!({"contract_version":1,"component_id":COMPONENT,
        "instance_id":local.instance_id,"relative_path":USERDATA_PATH,"member_projection":member}))
    .unwrap();
    succeeded(
        crate::component_user_data::component_user_data_read(
            host.app.state::<DesktopIdentityState>(),
            host.app.state::<DesktopComponentState>(),
            host.app
                .state::<crate::component_user_data::DesktopComponentUserDataState>(),
            test_command(
                crate::component_user_data::COMPONENT_USER_DATA_READ_COMMAND,
                "original owner data read",
                request,
            ),
        )
        .unwrap(),
        "original owner data read",
    )
    .bytes
}

pub(super) fn import_original_client(issuer: &NativeApp, root: &Path) -> OwnedClient {
    let public_identity = issuer
        .app
        .state::<DesktopIdentityState>()
        .with_current_interconnect_material(&issuer.scope, |identity, _, _| {
            Ok(identity.identity().clone())
        })
        .unwrap();
    OwnedClient::import(
        &root.join("thin-data"),
        &issuer
            .scope
            .profile
            .paths()
            .identity_directory()
            .join("formal.yid"),
        "small-consumer-member",
        "small-consumer-member isolated formal identity passphrase",
        &public_identity,
    )
}

pub(super) fn connect_original_client(
    client: &OwnedClient,
    invitation: &str,
    authentication: yichen_contracts::ServerAccountAuthentication,
) -> String {
    let expected = client.client.snapshot().unwrap().scope_epoch;
    let workspace = client.client.add_source(&expected, invitation).unwrap();
    let yichen_contracts::ServerAccountAuthentication::Password {
        account_name,
        password,
    } = authentication
    else {
        panic!("the actual additional native device uses the original password account login");
    };
    client
        .client
        .login(&client.selected(&workspace), account_name, password)
        .unwrap();
    let snapshot = client.client.snapshot().unwrap();
    let source = snapshot
        .sources
        .iter()
        .find(|source| source.workspace_id == workspace)
        .unwrap();
    assert!(
        source.status == yichen_remote_client::ConnectionStatus::Connected,
        "the original account login must connect the captured source"
    );
    // Unlike the older forum helper, this consumer does not require another module.
    workspace
}
