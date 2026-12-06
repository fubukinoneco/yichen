use super::*;
use crate::auth::{
    IDENTITY_CONFIRM_BACKUP_COMMAND, IDENTITY_CREATE_COMMAND, IDENTITY_LOGOUT_COMMAND,
};
use crate::component_host::{
    COMPONENT_INSTANCE_CONTROL_COMMAND, COMPONENT_INSTANCE_CREATE_COMMAND,
};
use crate::private_tool_host::{
    AuthorizedExecution, GenericTransportRequest, NativeRootBinding, PrivateToolBinding,
    PrivateToolDeclaration, PrivateToolOperation, PrivateToolResultSubmission,
};
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, ComponentInstanceControlAction,
    ComponentInstanceControlRequest, ComponentInstanceCreateRequest, ComponentInstanceRecord,
    IdentityBackupConfirmRequest, IdentityCreateRequest, IdentityLogoutRequest,
};
use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, SecretBytes,
};
use yichen_runtime::{DataDirectory, DataRootLayout};

#[cfg(windows)]
#[test]
fn s0151_raw_component_owner_refuses_real_junctions() {
    use std::os::windows::{fs::MetadataExt, process::CommandExt};

    const UNSAFE: &str = "component.user_data_path_unsafe";
    const PLAIN_COMPONENT: &str = "yichen.s0151_normal";
    const LINKED_COMPONENT: &str = "yichen.s0151_linked";
    const ORIGINAL: &[u8] = b"unrelated owner data must not change";
    const REPARSE_POINT: u32 = 0x400;

    let fixture = std::env::temp_dir().join(format!(
        "yichen-s0151-{}",
        crate::ipc::random_hex(12).unwrap()
    ));
    fs::create_dir(&fixture).unwrap();
    let identities = fixture.join("identities");
    let unrelated = fixture.join("unrelated");
    fs::create_dir(&identities).unwrap();
    fs::create_dir(&unrelated).unwrap();
    let protected = unrelated.join("marker.txt");
    fs::write(&protected, ORIGINAL).unwrap();

    let owner = "a".repeat(64);
    let state = DesktopComponentUserDataState::new(identities).unwrap();
    state
        .atomic_replace(&owner, PLAIN_COMPONENT, "nested/control.txt", b"normal")
        .unwrap();
    let ordinary = PathBuf::from(state.blank_data_path(&owner, PLAIN_COMPONENT, false).unwrap());
    let nested = ordinary.join("nested/junction");
    let component_link = ordinary.with_file_name(LINKED_COMPONENT);

    for link in [&nested, &component_link] {
        let output = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(link.components().collect::<PathBuf>())
            .arg(unrelated.components().collect::<PathBuf>())
            .creation_flags(0x0800_0000)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_ne!(
            fs::symlink_metadata(link).unwrap().file_attributes() & REPARSE_POINT,
            0
        );
    }

    let depth = "nested/junction/marker.txt";
    let read = state.read(&owner, PLAIN_COMPONENT, depth);
    let list = state.list(&owner, PLAIN_COMPONENT, "nested");
    let replace = state.atomic_replace(&owner, PLAIN_COMPONENT, depth, b"must not write");
    let delete_leaf = state.delete(&owner, PLAIN_COMPONENT, "nested/junction");
    let delete_parent = state.delete(&owner, PLAIN_COMPONENT, "nested");
    let linked_root = state.blank_data_path(&owner, LINKED_COMPONENT, false);
    let linked_root_write =
        state.atomic_replace(&owner, LINKED_COMPONENT, "marker.txt", b"must not write");

    for link in [&nested, &component_link] {
        if let Ok(meta) = fs::symlink_metadata(link) {
            assert_ne!(meta.file_attributes() & REPARSE_POINT, 0);
            fs::remove_dir(link).unwrap();
        }
    }
    assert_eq!(read.expect_err("read followed a junction"), UNSAFE);
    assert_eq!(list.expect_err("list included a junction"), UNSAFE);
    assert_eq!(replace, Err(UNSAFE));
    assert_eq!(delete_leaf, Err(UNSAFE));
    assert_eq!(delete_parent, Err(UNSAFE));
    assert_eq!(linked_root, Err(UNSAFE));
    assert_eq!(linked_root_write, Err(UNSAFE));
    assert_eq!(fs::read(&protected).unwrap(), ORIGINAL);
    assert_eq!(
        state
            .read(&owner, PLAIN_COMPONENT, "nested/control.txt")
            .unwrap()
            .bytes
            .as_deref(),
        Some(b"normal".as_slice())
    );
}

fn resource() -> ComponentUserDataLoanResourceDeclaration {
    ComponentUserDataLoanResourceDeclaration {
        resource_ref: "job:original".to_owned(),
        kind: ComponentUserDataLoanResourceKind::Directory,
        relative_path: "jobs/original".to_owned(),
        operations: vec![
            ComponentUserDataLoanOperation::Read,
            ComponentUserDataLoanOperation::List,
            ComponentUserDataLoanOperation::AtomicReplace,
        ],
        delivery_read_paths: vec!["jobs/original/head-0.json".to_owned()],
    }
}

#[test]
fn declaration_keeps_exact_namespace_operations_and_private_field_boundary() {
    let (resources, _) = validate_resources(vec![resource()]).unwrap();
    let declared = &resources["job:original"];
    assert!(declared.contains("jobs/original/chunks/file.bin"));
    assert!(!declared.contains("jobs/original-copy/file.bin"));
    assert!(!declared.allows_path(
        ComponentUserDataLoanOperation::AtomicReplace,
        "jobs/original"
    ));
    assert!(declared.allows_path(ComponentUserDataLoanOperation::List, "jobs/original"));
    for path in [
        "",
        "/absolute",
        "../outside",
        "jobs/../outside",
        "jobs\\original",
        "jobs/__yichen_backup_1.tmp",
    ] {
        let mut draft = resource();
        draft.relative_path = path.to_owned();
        assert!(validate_resources(vec![draft]).is_err(), "{path}");
    }
    let mut wire = serde_json::to_value(resource()).unwrap();
    wire["owner_person_id"] = serde_json::json!("another-owner");
    assert!(serde_json::from_value::<ComponentUserDataLoanResourceDeclaration>(wire).is_err());
    let mut duplicate = resource();
    duplicate
        .operations
        .push(ComponentUserDataLoanOperation::Read);
    assert!(validate_resources(vec![duplicate]).is_err());
    let mut sibling = resource();
    sibling
        .delivery_read_paths
        .push("jobs/sibling/result.json".to_owned());
    assert!(validate_resources(vec![sibling]).is_err());
    let mut no_read = resource();
    no_read.operations = vec![ComponentUserDataLoanOperation::Delete];
    no_read.delivery_read_paths.clear();
    assert!(validate_resources(vec![no_read]).is_err());
}

#[test]
fn pending_dynamic_targets_are_exact_bounded_and_never_grant_write_only_reads() {
    let (resources, mut lifecycle) = validate_resources(vec![resource()]).unwrap();
    let declared = &resources["job:original"];
    lifecycle
        .reserve_delivery_path(declared, "jobs/original/chunks/unknown-commit.bin")
        .unwrap();
    assert!(
        lifecycle.delivery_paths["job:original"]
            .contains("jobs/original/chunks/unknown-commit.bin")
    );
    for index in 2..MAX_DELIVERY_PATHS_PER_RESOURCE {
        lifecycle
            .reserve_delivery_path(declared, &format!("jobs/original/chunks/{index}.bin"))
            .unwrap();
    }
    assert_eq!(
        lifecycle.reserve_delivery_path(declared, "jobs/original/chunks/over-budget.bin"),
        Err(DELIVERY_CAPACITY)
    );
    assert!(
        !lifecycle.delivery_paths["job:original"].contains("jobs/original/chunks/over-budget.bin")
    );
    lifecycle.phase = LoanPhase::DeliveryOnly;
    assert_eq!(
        lifecycle.reserve_delivery_path(declared, "jobs/original/new.bin"),
        Err(RELEASED)
    );

    let mut write_only = resource();
    write_only.operations = vec![ComponentUserDataLoanOperation::AtomicReplace];
    write_only.delivery_read_paths.clear();
    let (resources, mut lifecycle) = validate_resources(vec![write_only]).unwrap();
    lifecycle
        .reserve_delivery_path(&resources["job:original"], "jobs/original/private.bin")
        .unwrap();
    assert!(lifecycle.delivery_paths["job:original"].is_empty());
}

#[test]
fn delivery_global_capacity_is_rejected_before_a_new_target_is_reserved() {
    let declarations = (0..8)
        .map(|index| {
            let mut declaration = resource();
            declaration.resource_ref = format!("resource:{index}");
            declaration.delivery_read_paths = (0..512)
                .map(|file| format!("jobs/original/{index}-{file}.bin"))
                .collect();
            declaration
        })
        .collect();
    let (resources, mut lifecycle) = validate_resources(declarations).unwrap();
    assert_eq!(
        lifecycle
            .delivery_paths
            .values()
            .map(BTreeSet::len)
            .sum::<usize>(),
        MAX_DELIVERY_PATHS_PER_LOAN
    );
    assert_eq!(
        lifecycle.reserve_delivery_path(&resources["resource:0"], "jobs/original/new.bin"),
        Err(DELIVERY_CAPACITY)
    );
    assert!(!lifecycle.delivery_paths["resource:0"].contains("jobs/original/new.bin"));
}

struct FileFixture(std::path::PathBuf);
fn file_fixture_base() -> std::path::PathBuf {
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.validation/cu-loan");
    fs::create_dir_all(&base).unwrap();
    base.canonicalize().unwrap()
}
impl FileFixture {
    fn new() -> Self {
        let root = file_fixture_base().join(ipc::random_hex(12).unwrap());
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl Drop for FileFixture {
    fn drop(&mut self) {
        let root = self.0.canonicalize().unwrap();
        let base = file_fixture_base();
        assert!(root.starts_with(&base) && root != base);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn replacement_denied_before_commit_never_moves_the_existing_file() {
    let fixture = FileFixture::new();
    fs::write(fixture.0.join("document.json"), b"old").unwrap();
    assert_eq!(
        atomic_replace_in_root_with_commit(&fixture.0, "document.json", b"new", || Err::<(), _>(
            "synthetic.revoked"
        )),
        Err("synthetic.revoked")
    );
    assert_eq!(fs::read(fixture.0.join("document.json")).unwrap(), b"old");
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[test]
fn successful_single_step_publication_never_creates_or_cleans_a_backup() {
    let fixture = FileFixture::new();
    fs::write(fixture.0.join("document.json"), b"old").unwrap();
    let historical = fixture.0.join("__yichen_backup_historical.tmp");
    fs::write(&historical, b"unknown historical recovery bytes").unwrap();
    atomic_replace_in_root(&fixture.0, "document.json", b"new").unwrap();
    assert_eq!(fs::read(fixture.0.join("document.json")).unwrap(), b"new");
    assert_eq!(
        fs::read(&historical).unwrap(),
        b"unknown historical recovery bytes"
    );
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
    assert_eq!(
        list_from_root(Some(&fixture.0), "").unwrap().entries.len(),
        1
    );
    assert!(checked_path(historical.file_name().unwrap().to_str().unwrap()).is_err());
}

#[test]
fn single_step_publication_creates_a_missing_target_without_recovery_artifacts() {
    let fixture = FileFixture::new();
    atomic_replace_in_root(&fixture.0, "created.json", b"created bytes").unwrap();
    assert_eq!(
        fs::read(fixture.0.join("created.json")).unwrap(),
        b"created bytes"
    );
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn immutable_publication_never_overwrites_a_record_created_after_the_missing_check() {
    for competing in [
        b"different confirmed record".as_slice(),
        b"future version record".as_slice(),
    ] {
        let fixture = FileFixture::new();
        let path = "handoff-finalization/immutable.json";
        assert!(!fixture.0.join(path).exists());
        let result = atomic_replace_in_root_with_publish(
            &fixture.0,
            path,
            b"this attempt",
            || {
                fs::write(fixture.0.join(path), competing).unwrap();
                Ok(())
            },
            |source, target| publish_component_user_data_file(source, target, false),
        );
        assert_eq!(result, Err("component.user_data_write_outcome_unknown"));
        assert_eq!(fs::read(fixture.0.join(path)).unwrap(), competing);
        let pending: Vec<_> = fs::read_dir(fixture.0.join("handoff-finalization"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("__yichen_write_")
            })
            .collect();
        assert_eq!(pending.len(), 1);
        assert_eq!(fs::read(&pending[0]).unwrap(), b"this attempt");
    }
}

#[cfg(windows)]
#[test]
fn real_windows_sharing_denial_keeps_the_original_and_the_attempted_bytes() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = FileFixture::new();
    let target = fixture.0.join("document.json");
    fs::write(&target, b"old").unwrap();
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&target)
        .unwrap();
    let result = atomic_replace_in_root(&fixture.0, "document.json", b"new");
    drop(locked);
    assert_eq!(result, Err("component.user_data_write_outcome_unknown"));
    assert_eq!(fs::read(target).unwrap(), b"old");
    let pending: Vec<_> = fs::read_dir(&fixture.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("__yichen_write_")
        })
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(fs::read(&pending[0]).unwrap(), b"new");
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
}

#[test]
fn single_step_publication_failure_preserves_the_original_target_and_attempted_bytes() {
    let fixture = FileFixture::new();
    fs::write(fixture.0.join("document.json"), b"old").unwrap();
    let mut calls = 0;
    let result = atomic_replace_in_root_with_publish(
        &fixture.0,
        "document.json",
        b"new",
        || Ok(()),
        |from, to| {
            calls += 1;
            assert_eq!(fs::read(from).unwrap(), b"new");
            assert_eq!(fs::read(to).unwrap(), b"old");
            Err(std::io::Error::other(
                "injected publication failure before effect",
            ))
        },
    );
    assert_eq!(result, Err("component.user_data_write_outcome_unknown"));
    assert_eq!(calls, 1, "never replay an uncertain publication");
    assert_eq!(fs::read(fixture.0.join("document.json")).unwrap(), b"old");
    let pending: Vec<_> = fs::read_dir(&fixture.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("__yichen_write_")
        })
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(fs::read(&pending[0]).unwrap(), b"new");
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
}

#[test]
fn publication_error_after_actual_replace_is_unknown_without_rollback_or_replay() {
    let fixture = FileFixture::new();
    fs::write(fixture.0.join("document.json"), b"old").unwrap();
    let historical = fixture.0.join("__yichen_backup_historical.tmp");
    fs::write(&historical, b"historical-owned-by-another-attempt").unwrap();
    let mut calls = 0;
    let result = atomic_replace_in_root_with_publish(
        &fixture.0,
        "document.json",
        b"new",
        || Ok(()),
        |from, to| {
            calls += 1;
            publish_component_user_data_file(from, to, true)?;
            Err(std::io::Error::other(
                "injected error after real publication",
            ))
        },
    );
    assert_eq!(result, Err("component.user_data_write_outcome_unknown"));
    assert_eq!(calls, 1);
    assert_eq!(fs::read(fixture.0.join("document.json")).unwrap(), b"new");
    assert_eq!(
        fs::read(&historical).unwrap(),
        b"historical-owned-by-another-attempt"
    );
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
    assert_eq!(
        read_from_root(Some(&fixture.0), "document.json")
            .unwrap()
            .bytes
            .unwrap(),
        b"new"
    );
}

#[derive(Default)]
struct MemorySecrets(Mutex<BTreeMap<String, Vec<u8>>>);
impl ProtectedSecretStore for MemorySecrets {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.0.lock().unwrap();
        if values.contains_key(reference.as_str()) {
            return Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::AlreadyExists,
            ));
        }
        values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn load(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError> {
        let values = self.0.lock().unwrap();
        let bytes = values.get(reference.as_str()).ok_or_else(|| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
        })?;
        SecretBytes::from_bytes(bytes.clone()).map_err(|_| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
        })
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0
            .lock()
            .unwrap()
            .remove(reference.as_str())
            .map(|_| ())
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
    }
}

fn command<T>(name: &str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(
        ipc::fresh_trace().unwrap(),
        ipc::random_hex(12).unwrap(),
        name,
        payload,
    )
    .unwrap()
}

pub(crate) struct NativeFixture {
    pub(crate) identity: DesktopIdentityState,
    pub(crate) scope: AuthenticatedInterconnectScope,
    pub(crate) components: DesktopComponentState,
    pub(crate) user_data: DesktopComponentUserDataState,
    pub(crate) instance: ComponentInstanceRecord,
    _files: FileFixture,
}

#[cfg(windows)]
fn session_change_during_accepted_loan_io(after_publication: bool) {
    use crate::llm_workbench::NativeSessionFixture;
    let fixture = NativeFixture::new();
    let mut managed = NativeSessionFixture::start(&fixture.scope);
    let original_session = managed.session();
    let broker = PrivateToolHost::new();
    let caller = NativeCallerScope::new(
        &fixture.scope.native.owner_person_id,
        &fixture.scope.native.personal_workspace_id,
        PrivateToolCallerKind::Component,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
    )
    .unwrap();
    let authority =
        NativeResultAuthority::from_authenticated_window(caller.clone(), "main").unwrap();
    let loan = broker
        .borrow_with_session(
            caller,
            PrivateToolDeclaration {
                task_port_ref: "port.session-fence".to_owned(),
                caller_idempotency_key: "session-fence-1".to_owned(),
                declaration_sha256: "a".repeat(64),
                bindings: vec![PrivateToolBinding {
                    package_id: "caller.tools".to_owned(),
                    package_version: 1,
                    package_digest: "b".repeat(64),
                    handler_ref: "caller.write".to_owned(),
                    host_operation: "llm.workbench.tool_packages.call".to_owned(),
                    max_result_bytes: 16384,
                }],
            },
            Some(original_session.clone()),
            || Ok(()),
        )
        .unwrap();
    let cap = fixture.capture(loan.loan_id());
    let target = "jobs/original/session-fence.bin";
    fixture
        .user_data
        .atomic_replace(
            &fixture.scope.native.owner_person_id,
            &fixture.instance.component_id,
            target,
            b"original bytes",
        )
        .unwrap();
    broker.begin_submission(&loan).unwrap();
    let root = NativeRootBinding {
        parent_request_id: "private-tool:session-fence".to_owned(),
        root_execution_id: "root.session-fence".to_owned(),
        public_execution_ref: "task:session-fence".to_owned(),
        external_task_ref: None,
    };
    broker.bind_root(&loan, root.clone()).unwrap();
    let execution = AuthorizedExecution::new(
        root.clone(),
        &root.root_execution_id,
        1,
        Some("owner-epoch-1".to_owned()),
    )
    .unwrap();
    let request = GenericTransportRequest {
        schema_version: "1.0".to_owned(),
        operation: PrivateToolOperation::Execute,
        package_id: "caller.tools".to_owned(),
        package_version: 1,
        package_digest: "b".repeat(64),
        handler_ref: "caller.write".to_owned(),
        host_operation: "llm.workbench.tool_packages.call".to_owned(),
        attempt_ref: "attempt.session-fence".to_owned(),
        idempotency_key: "attempt.session-fence-1".to_owned(),
        effect_receipt_ref: None,
        current_owner_epoch: Some("owner-epoch-1".to_owned()),
        arguments: serde_json::json!({}),
        execution_id: root.root_execution_id.clone(),
        generation: 1,
        step_id: "step.session-fence".to_owned(),
        controller_request_sha256: "c".repeat(64),
        timeout_ms: 30000,
        request_sha256: "d".repeat(64),
    };
    let mut observed = None;
    let _ = broker.invoke(&loan, &execution, request, |call| {
        let wire = serde_json::to_value(call).unwrap();
        let access = cap
            .authorize_private_call(
                &broker,
                &authority,
                &wire,
                ComponentUserDataLoanOperation::AtomicReplace,
                "job:original",
                target,
            )
            .unwrap();
        let result = cap.with_access(
            &fixture.identity,
            &fixture.components,
            &access,
            ComponentUserDataLoanOperation::AtomicReplace,
            |_| {
                let root = cap
                    .state
                    .user_data
                    .existing_component_root(
                        &fixture.scope.native.owner_person_id,
                        &fixture.instance.component_id,
                    )?
                    .unwrap();
                if after_publication {
                    atomic_replace_in_root(&root, target, b"published bytes")?;
                    managed.restart();
                } else {
                    atomic_replace_in_root_with_commit(&root, target, b"must not publish", || {
                        managed.restart();
                        let lifecycle = cap.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                        cap.check_access_phase(&access, &lifecycle)?;
                        Ok(lifecycle)
                    })?;
                }
                Ok(ComponentUserDataMutationResult { applied: true })
            },
        );
        observed = Some(result);
        assert!(original_session.require_current().is_err());
        managed.session().require_current().unwrap();
        assert!(
            cap.atomic_replace(
                &fixture.identity,
                &fixture.components,
                &access,
                b"old proof cannot write again"
            )
            .is_err()
        );
        Err("fixture interrupted after the original accepted IO".to_owned())
    });
    let result = observed.expect("the original accepted resource operation ran");
    if after_publication {
        assert!(matches!(
            result,
            Err("component.user_data_write_outcome_unknown")
        ));
    } else {
        assert!(matches!(
            result,
            Err("llm.workbench.task_interrupted_by_restart")
        ));
    }
    let expected: &[u8] = if after_publication {
        b"published bytes"
    } else {
        b"original bytes"
    };
    assert_eq!(
        fixture
            .user_data
            .read(
                &fixture.scope.native.owner_person_id,
                &fixture.instance.component_id,
                target
            )
            .unwrap()
            .bytes
            .unwrap(),
        expected
    );
}

#[cfg(windows)]
#[test]
fn real_native_session_generation_change_before_commit_fences_publication() {
    session_change_during_accepted_loan_io(false);
}

#[cfg(windows)]
#[test]
fn real_native_session_generation_change_after_publication_is_unknown_not_no_effect() {
    session_change_during_accepted_loan_io(true);
}

impl NativeFixture {
    pub(crate) fn new() -> Self {
        let files = FileFixture::new();
        let layout = DataRootLayout::initialize(
            &std::env::current_exe().unwrap(),
            Some(&files.0.join("data")),
        )
        .unwrap();
        let user_data =
            DesktopComponentUserDataState::new(layout.directory(DataDirectory::Identities))
                .unwrap();
        let identity = DesktopIdentityState::new_with_secret_store_for_test(
            layout,
            "a".repeat(64),
            Box::<MemorySecrets>::default(),
        );
        let created = identity
            .handle_create(command(
                IDENTITY_CREATE_COMMAND,
                IdentityCreateRequest {
                    account_name: "loan_fixture".into(),
                    display_name: "Synthetic loan owner".into(),
                    device_name: "Synthetic native file test".into(),
                    passphrase: "Synthetic loan fixture passphrase".into(),
                },
            ))
            .unwrap();
        assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
        assert!(matches!(
            identity
                .handle_confirm_backup(command(
                    IDENTITY_CONFIRM_BACKUP_COMMAND,
                    IdentityBackupConfirmRequest {}
                ))
                .unwrap()
                .outcome,
            CommandOutcome::Succeeded { .. }
        ));
        let scope = identity
            .authenticated_interconnect_scope()
            .unwrap()
            .unwrap();
        let components = DesktopComponentState::new().unwrap();
        let created = components
            .handle_create(
                command(
                    COMPONENT_INSTANCE_CREATE_COMMAND,
                    ComponentInstanceCreateRequest {
                        catalog: components.catalog_snapshot().unwrap().catalog,
                        component_id: "yichen.research_reader".to_owned(),
                    },
                ),
                Some((
                    scope.native.owner_person_id.clone(),
                    scope.native.personal_workspace_id.clone(),
                )),
            )
            .unwrap();
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("synthetic component");
        };
        Self {
            identity,
            scope,
            components,
            user_data,
            instance: data.instance.unwrap(),
            _files: files,
        }
    }
    pub(crate) fn control(
        &self,
        action: ComponentInstanceControlAction,
        expected_revision: u64,
    ) -> ComponentInstanceRecord {
        let response = self
            .components
            .handle_instance_control(
                command(
                    COMPONENT_INSTANCE_CONTROL_COMMAND,
                    ComponentInstanceControlRequest {
                        instance_id: self.instance.instance_id.clone(),
                        expected_revision,
                        action,
                    },
                ),
                Some((
                    self.scope.native.owner_person_id.clone(),
                    self.scope.native.personal_workspace_id.clone(),
                )),
            )
            .unwrap();
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("native control");
        };
        data.instance
    }
    pub(crate) fn capture(&self, loan_id: &str) -> ComponentUserDataLoan {
        ComponentUserDataLoan::capture(
            &self.user_data,
            &self.components,
            &self.scope,
            &self.instance.component_id,
            &self.instance.instance_id,
            loan_id,
            vec![resource()],
        )
        .unwrap()
    }

    pub(crate) fn data_root(&self) -> &std::path::Path {
        &self._files.0
    }
}

#[test]
fn owner_resource_projection_is_captured_bounded_metadata_and_never_revives_a_grant() {
    let fixture = NativeFixture::new();
    let mut directory = resource();
    directory.resource_ref = "a:directory".to_owned();
    directory.operations = vec![
        ComponentUserDataLoanOperation::Read,
        ComponentUserDataLoanOperation::List,
    ];
    let mut file = ComponentUserDataLoanResourceDeclaration {
        resource_ref: "z:file".to_owned(),
        kind: ComponentUserDataLoanResourceKind::File,
        relative_path: "jobs/frozen.bin".to_owned(),
        operations: vec![
            ComponentUserDataLoanOperation::Read,
            ComponentUserDataLoanOperation::AtomicReplace,
        ],
        delivery_read_paths: vec!["jobs/frozen.bin".to_owned()],
    };
    let loan_id = "projection.original";
    let owner = ComponentUserDataOwnerLoan::capture(
        &fixture.user_data,
        &fixture.components,
        &fixture.scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
        loan_id,
        vec![file.clone(), directory.clone()],
    )
    .unwrap();
    let caller = owner.loan.state.caller.clone();
    directory.relative_path = "claims/changed-after-capture".to_owned();
    directory
        .operations
        .push(ComponentUserDataLoanOperation::Delete);
    file.relative_path = "C:/not-a-grant".to_owned();
    file.operations.clear();
    let captured = owner.resource_projection(loan_id, &caller).unwrap();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].resource_ref, "a:directory");
    assert_eq!(
        captured[0].kind,
        ComponentUserDataLoanResourceKind::Directory
    );
    assert_eq!(captured[0].relative_path, "jobs/original");
    assert_eq!(
        captured[0].operations,
        vec![
            ComponentUserDataLoanOperation::List,
            ComponentUserDataLoanOperation::Read
        ]
    );
    assert_eq!(captured[1].resource_ref, "z:file");
    assert_eq!(captured[1].kind, ComponentUserDataLoanResourceKind::File);
    assert_eq!(captured[1].relative_path, "jobs/frozen.bin");
    assert_eq!(
        captured[1].operations,
        vec![
            ComponentUserDataLoanOperation::AtomicReplace,
            ComponentUserDataLoanOperation::Read
        ]
    );
    let json = serde_json::to_value(&captured).unwrap();
    for item in json.as_array().unwrap() {
        let object = item.as_object().unwrap();
        assert_eq!(object.len(), 4);
        assert!(object.keys().all(|key| {
            ["resource_ref", "kind", "relative_path", "operations"].contains(&key.as_str())
        }));
        assert!(!Path::new(object["relative_path"].as_str().unwrap()).is_absolute());
    }
    let mut client_copy = captured.clone();
    client_copy[0]
        .operations
        .push(ComponentUserDataLoanOperation::AtomicReplace);
    client_copy[1].relative_path = "jobs/sibling.bin".to_owned();
    assert_eq!(
        owner.resource_projection(loan_id, &caller).unwrap(),
        captured
    );
    assert!(
        owner
            .resource_projection("projection.foreign", &caller)
            .is_err()
    );
    for (person, workspace, component, instance) in [
        (
            "f".repeat(64),
            fixture.scope.native.personal_workspace_id.clone(),
            fixture.instance.component_id.clone(),
            fixture.instance.instance_id.clone(),
        ),
        (
            fixture.scope.native.owner_person_id.clone(),
            "workspace.foreign".to_owned(),
            fixture.instance.component_id.clone(),
            fixture.instance.instance_id.clone(),
        ),
        (
            fixture.scope.native.owner_person_id.clone(),
            fixture.scope.native.personal_workspace_id.clone(),
            "yichen.foreign".to_owned(),
            fixture.instance.instance_id.clone(),
        ),
        (
            fixture.scope.native.owner_person_id.clone(),
            fixture.scope.native.personal_workspace_id.clone(),
            fixture.instance.component_id.clone(),
            "instance.foreign".to_owned(),
        ),
    ] {
        let foreign = NativeCallerScope::new(
            &person,
            &workspace,
            PrivateToolCallerKind::Component,
            &component,
            &instance,
        )
        .unwrap();
        assert!(owner.resource_projection(loan_id, &foreign).is_err());
    }
    owner.release().unwrap();
    assert!(owner.loan.state.lifecycle.lock().unwrap().phase == LoanPhase::Released);
    assert_eq!(
        owner.resource_projection(loan_id, &caller).unwrap(),
        captured
    );
    assert!(owner.loan.state.lifecycle.lock().unwrap().phase == LoanPhase::Released);
}

#[test]
fn real_owner_file_cap_keeps_unknown_targets_across_suspend_and_precise_retired_readback() {
    let fixture = NativeFixture::new();
    let broker = PrivateToolHost::new();
    let caller = NativeCallerScope::new(
        &fixture.scope.native.owner_person_id,
        &fixture.scope.native.personal_workspace_id,
        PrivateToolCallerKind::Component,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
    )
    .unwrap();
    let authority =
        NativeResultAuthority::from_authenticated_window(caller.clone(), "main").unwrap();
    let loan = broker
        .borrow(
            caller,
            PrivateToolDeclaration {
                task_port_ref: "port.test".to_owned(),
                caller_idempotency_key: "submission-1".to_owned(),
                declaration_sha256: "a".repeat(64),
                bindings: vec![PrivateToolBinding {
                    package_id: "caller.tools".to_owned(),
                    package_version: 1,
                    package_digest: "b".repeat(64),
                    handler_ref: "caller.write".to_owned(),
                    host_operation: "llm.workbench.tool_packages.call".to_owned(),
                    max_result_bytes: 16_384,
                }],
            },
            || Ok(()),
        )
        .unwrap();
    let cap = fixture.capture(loan.loan_id());
    let mut execution_delete = resource();
    execution_delete
        .operations
        .push(ComponentUserDataLoanOperation::Delete);
    assert!(
        ComponentUserDataLoan::capture(
            &fixture.user_data,
            &fixture.components,
            &fixture.scope,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            loan.loan_id(),
            vec![execution_delete]
        )
        .is_err()
    );
    let owner = ComponentUserDataOwnerLoan::capture(
        &fixture.user_data,
        &fixture.components,
        &fixture.scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
        loan.loan_id(),
        vec![resource()],
    )
    .unwrap();
    broker.begin_submission(&loan).unwrap();
    let root = NativeRootBinding {
        parent_request_id: "private-tool:resource-test".to_owned(),
        root_execution_id: "root-resource".to_owned(),
        public_execution_ref: "task:resource-test".to_owned(),
        external_task_ref: None,
    };
    broker.bind_root(&loan, root.clone()).unwrap();
    let execution = AuthorizedExecution::new(
        root.clone(),
        &root.root_execution_id,
        7,
        Some("owner-epoch-1".to_owned()),
    )
    .unwrap();
    let request = GenericTransportRequest {
        schema_version: "1.0".to_owned(),
        operation: PrivateToolOperation::Execute,
        package_id: "caller.tools".to_owned(),
        package_version: 1,
        package_digest: "b".repeat(64),
        handler_ref: "caller.write".to_owned(),
        host_operation: "llm.workbench.tool_packages.call".to_owned(),
        attempt_ref: "attempt-1".to_owned(),
        idempotency_key: "attempt-idempotency-1".to_owned(),
        effect_receipt_ref: None,
        current_owner_epoch: Some("owner-epoch-1".to_owned()),
        arguments: serde_json::json!({}),
        execution_id: root.root_execution_id.clone(),
        generation: 7,
        step_id: "step-1".to_owned(),
        controller_request_sha256: "c".repeat(64),
        timeout_ms: 1000,
        request_sha256: "d".repeat(64),
    };
    let target = "jobs/original/chunks/new.bin";
    let mut original = None;
    let response = broker.invoke(&loan, &execution, request, |call| {
        original = Some(call.clone());
        let wire = serde_json::to_value(call).unwrap();
        let fenced = fixture.capture(loan.loan_id());
        let fenced_path = "jobs/original/post-write-fence.bin";
        let fenced_access = fenced
            .authorize_private_call(
                &broker,
                &authority,
                &wire,
                ComponentUserDataLoanOperation::AtomicReplace,
                "job:original",
                fenced_path,
            )
            .unwrap();
        let fenced_result = fenced.with_access(
            &fixture.identity,
            &fixture.components,
            &fenced_access,
            ComponentUserDataLoanOperation::AtomicReplace,
            |_| {
                let root = fenced.state.user_data.ensure_component_root(
                    &fixture.scope.native.owner_person_id,
                    &fixture.instance.component_id,
                )?;
                atomic_replace_in_root(&root, fenced_path, b"published before the fence")?;
                fenced.release()?;
                Ok(ComponentUserDataMutationResult { applied: true })
            },
        );
        assert!(matches!(
            fenced_result,
            Err("component.user_data_write_outcome_unknown")
        ));
        assert_eq!(
            fixture
                .user_data
                .read(
                    &fixture.scope.native.owner_person_id,
                    &fixture.instance.component_id,
                    fenced_path
                )
                .unwrap()
                .bytes
                .unwrap(),
            b"published before the fence"
        );
        assert!(
            owner
                .loan
                .authorize_private_call(
                    &broker,
                    &authority,
                    &wire,
                    ComponentUserDataLoanOperation::Read,
                    "job:original",
                    target
                )
                .is_err(),
            "an owner-only namespace is never a model tool grant"
        );
        let sibling_loan = broker
            .borrow(
                cap.state.caller.clone(),
                call.declaration.clone(),
                || Ok(()),
            )
            .unwrap();
        let sibling = fixture.capture(sibling_loan.loan_id());
        assert!(
            sibling
                .authorize_private_call(
                    &broker,
                    &authority,
                    &wire,
                    ComponentUserDataLoanOperation::Read,
                    "job:original",
                    target
                )
                .is_err()
        );
        broker.release_unadmitted(&sibling_loan).unwrap();
        sibling.release().unwrap();
        assert!(
            cap.authorize_private_call(
                &broker,
                &authority,
                &wire,
                ComponentUserDataLoanOperation::AtomicReplace,
                "job:original",
                "jobs/sibling/file.bin"
            )
            .is_err()
        );
        let write = cap
            .authorize_private_call(
                &broker,
                &authority,
                &wire,
                ComponentUserDataLoanOperation::AtomicReplace,
                "job:original",
                target,
            )
            .unwrap();
        assert!(
            cap.atomic_replace(
                &fixture.identity,
                &fixture.components,
                &write,
                &vec![0; MAX_FILE_BYTES + 1]
            )
            .is_err()
        );
        assert!(
            !cap.state.lifecycle.lock().unwrap().delivery_paths["job:original"].contains(target)
        );
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let component_root = fixture
                .user_data
                .existing_component_root(
                    &fixture.scope.native.owner_person_id,
                    &fixture.instance.component_id,
                )
                .unwrap()
                .unwrap();
            let link = component_root.join("jobs/original/chunks");
            let unrelated = fixture._files.0.join("unrelated");
            fs::create_dir(&unrelated).unwrap();
            fs::write(unrelated.join("new.bin"), b"unrelated caller bytes").unwrap();
            let output = std::process::Command::new("cmd.exe")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(&unrelated)
                .creation_flags(0x0800_0000)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let rejected_write = cap.atomic_replace(
                &fixture.identity,
                &fixture.components,
                &write,
                b"must never reach the junction target",
            );
            let read = cap
                .authorize_private_call(
                    &broker,
                    &authority,
                    &wire,
                    ComponentUserDataLoanOperation::Read,
                    "job:original",
                    target,
                )
                .unwrap();
            let rejected_read = cap.read(&fixture.identity, &fixture.components, &read);
            let list = cap
                .authorize_private_call(
                    &broker,
                    &authority,
                    &wire,
                    ComponentUserDataLoanOperation::List,
                    "job:original",
                    "jobs/original/chunks",
                )
                .unwrap();
            let rejected_list = cap.list(&fixture.identity, &fixture.components, &list);
            // Unlink the exact owned junction before asserting or recursively cleaning the fixture.
            fs::remove_dir(&link).unwrap();
            assert!(matches!(
                rejected_write,
                Err("component.user_data_path_unsafe")
            ));
            assert!(matches!(
                rejected_read,
                Err("component.user_data_path_unsafe")
            ));
            assert!(matches!(
                rejected_list,
                Err("component.user_data_path_unsafe")
            ));
            assert_eq!(
                fs::read(unrelated.join("new.bin")).unwrap(),
                b"unrelated caller bytes"
            );
            assert!(
                !cap.state.lifecycle.lock().unwrap().delivery_paths["job:original"]
                    .contains(target)
            );
        }
        cap.atomic_replace(
            &fixture.identity,
            &fixture.components,
            &write,
            b"real generated bytes",
        )
        .unwrap();
        let listing = cap
            .authorize_private_call(
                &broker,
                &authority,
                &wire,
                ComponentUserDataLoanOperation::List,
                "job:original",
                "jobs/original",
            )
            .unwrap();
        assert_eq!(
            cap.list(&fixture.identity, &fixture.components, &listing)
                .unwrap()
                .entries[0]
                .name,
            "chunks"
        );
        Err("tool response was lost after the file commit".to_owned())
    });
    assert_eq!(response, Err("llm.workbench.private_tool.outcome_unknown"));
    let call = original.unwrap();
    let wire = serde_json::to_value(&call).unwrap();
    assert!(
        cap.authorize_private_call(
            &broker,
            &authority,
            &wire,
            ComponentUserDataLoanOperation::AtomicReplace,
            "job:original",
            target
        )
        .is_err(),
        "Unknown cannot start another write"
    );
    let read = cap
        .authorize_private_call(
            &broker,
            &authority,
            &wire,
            ComponentUserDataLoanOperation::Read,
            "job:original",
            target,
        )
        .unwrap();
    fixture.control(
        ComponentInstanceControlAction::Suspend,
        fixture.instance.revision,
    );
    assert!(
        fixture
            .components
            .authorize_standard_tool_scope(
                &fixture.instance.component_id,
                &fixture.instance.instance_id,
                &fixture.scope.native.owner_person_id,
                COMPONENT_USER_DATA_PACKAGE_ID,
                &["user_data.read"]
            )
            .is_err()
    );
    assert_eq!(
        cap.read(&fixture.identity, &fixture.components, &read)
            .unwrap()
            .bytes
            .unwrap(),
        b"real generated bytes"
    );
    let fixtures: serde_json::Value =
        serde_json::from_str(include_str!("private_tool_host/host_result_fixtures.json")).unwrap();
    broker
        .submit_result(
            &authority,
            PrivateToolResultSubmission {
                loan_id: call.loan_id,
                request_id: call.request_id,
                authority_token: call.authority_token,
                execution_id: call.request.execution_id,
                generation: call.request.generation,
                attempt_ref: call.request.attempt_ref,
                controller_request_sha256: call.request.controller_request_sha256,
                request_sha256: call.request.request_sha256,
                result: fixtures["resolved"].clone(),
            },
        )
        .unwrap();
    broker.retire_root(&loan, &root).unwrap();
    cap.retire_execution().unwrap();
    assert!(
        owner.loan.state.lifecycle.lock().unwrap().phase == LoanPhase::Executing,
        "execution retirement does not retire the original owner's final writer"
    );
    assert!(
        cap.read(&fixture.identity, &fixture.components, &read)
            .is_err(),
        "retired execution seal cannot be reused"
    );
    let delivery = cap
        .authorize_delivery_read(&fixture.scope, loan.loan_id(), "job:original", target)
        .unwrap();
    assert_eq!(
        cap.read(&fixture.identity, &fixture.components, &delivery)
            .unwrap()
            .bytes
            .unwrap(),
        b"real generated bytes"
    );
    assert!(
        cap.list(&fixture.identity, &fixture.components, &delivery)
            .is_err()
    );
    assert!(
        cap.atomic_replace(
            &fixture.identity,
            &fixture.components,
            &delivery,
            b"not allowed"
        )
        .is_err()
    );
    assert!(
        cap.authorize_delivery_read(
            &fixture.scope,
            loan.loan_id(),
            "job:original",
            "jobs/original/never-written.bin"
        )
        .is_err()
    );
    for field in ["epoch", "person", "workspace", "principal", "device"] {
        let mut changed = fixture.scope.clone();
        match field {
            "epoch" => changed.epoch.push('x'),
            "person" => changed.native.owner_person_id = "f".repeat(64),
            "workspace" => changed.native.personal_workspace_id.push('x'),
            "principal" => changed.native.native_principal_id.push('x'),
            "device" => changed.native.device_id.push('x'),
            _ => unreachable!(),
        }
        assert!(
            cap.authorize_delivery_read(&changed, loan.loan_id(), "job:original", target)
                .is_err(),
            "{field}"
        );
    }
    cap.release().unwrap();
    owner.release().unwrap();
    assert!(
        cap.read(&fixture.identity, &fixture.components, &delivery)
            .is_err()
    );
    assert_eq!(
        fixture
            .user_data
            .read(
                &fixture.scope.native.owner_person_id,
                &fixture.instance.component_id,
                target
            )
            .unwrap()
            .bytes
            .unwrap(),
        b"real generated bytes",
        "release never deletes caller-owned files"
    );
}

#[test]
fn real_destroy_and_logout_fence_retained_delivery_authority_without_erasing_data() {
    let fixture = NativeFixture::new();
    let target = "jobs/original/head-0.json";
    fixture
        .user_data
        .atomic_replace(
            &fixture.scope.native.owner_person_id,
            &fixture.instance.component_id,
            target,
            b"durable original data",
        )
        .unwrap();
    let cap = fixture.capture("native-destroy-loan");
    cap.retire_execution().unwrap();
    let access = cap
        .authorize_delivery_read(
            &fixture.scope,
            "native-destroy-loan",
            "job:original",
            target,
        )
        .unwrap();
    fixture.control(
        ComponentInstanceControlAction::Destroy,
        fixture.instance.revision,
    );
    assert!(
        cap.read(&fixture.identity, &fixture.components, &access)
            .is_err()
    );
    assert_eq!(
        fixture
            .user_data
            .read(
                &fixture.scope.native.owner_person_id,
                &fixture.instance.component_id,
                target
            )
            .unwrap()
            .bytes
            .unwrap(),
        b"durable original data"
    );

    let created = fixture
        .components
        .handle_create(
            command(
                COMPONENT_INSTANCE_CREATE_COMMAND,
                ComponentInstanceCreateRequest {
                    catalog: fixture.components.catalog_snapshot().unwrap().catalog,
                    component_id: fixture.instance.component_id.clone(),
                },
            ),
            Some((
                fixture.scope.native.owner_person_id.clone(),
                fixture.scope.native.personal_workspace_id.clone(),
            )),
        )
        .unwrap();
    let CommandOutcome::Succeeded { data } = created.outcome else {
        panic!("new original instance");
    };
    let next = data.instance.unwrap();
    let cap = ComponentUserDataLoan::capture(
        &fixture.user_data,
        &fixture.components,
        &fixture.scope,
        &next.component_id,
        &next.instance_id,
        "native-logout-loan",
        vec![resource()],
    )
    .unwrap();
    cap.retire_execution().unwrap();
    let access = cap
        .authorize_delivery_read(&fixture.scope, "native-logout-loan", "job:original", target)
        .unwrap();
    assert!(
        cap.read(&fixture.identity, &fixture.components, &access)
            .is_ok()
    );
    fixture
        .identity
        .revoke_for_logout(command(IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {}))
        .unwrap();
    assert!(
        cap.read(&fixture.identity, &fixture.components, &access)
            .is_err()
    );
    assert_eq!(
        fixture
            .user_data
            .read(
                &fixture.scope.native.owner_person_id,
                &fixture.instance.component_id,
                target
            )
            .unwrap()
            .bytes
            .unwrap(),
        b"durable original data"
    );
}
