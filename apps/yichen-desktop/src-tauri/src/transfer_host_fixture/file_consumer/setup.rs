use super::*;
#[path = "../../../../../../crates/yichen-local-files/tests/support/owned_drive_source.rs"]
pub(super) mod owned_drive_source;
use yichen_contracts::{LocalFileDirectoryCatalogState, LocalFileEffectState, LocalFileDirectoryBindingRequest,
    LocalFileEntryView,
    LocalFileDirectoryTarget, ServerAuthorizationMutation, ServerAuthorizationWriteRequest, ServerFileAction, ServerFileAuthorizationRule};

pub(super) fn binding_request(entry: &LocalFileEntryView) -> LocalFileDirectoryBindingRequest {
    LocalFileDirectoryBindingRequest { operation_id: ipc::random_hex(16).unwrap(), directory_ref: entry.entry_ref.clone(),
        expected_revision: entry.revision.clone(), display_name: "Fixture shared files".into() }
}

pub(super) fn member_rule(target: &LocalFileDirectoryTarget) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: "consumer-files".into(), root_id: target.root_id.clone(),
        root_security_generation: target.root_security_generation, definition_version: target.definition_version,
        directory_anchor: target.directory_anchor.clone(), include_descendants: true,
        allow: vec![ServerFileAction::List, ServerFileAction::Download, ServerFileAction::CreateFile], deny: vec![] }
}

pub(super) fn shared_root(host: &NativeApp, member: &NativeApp, initialized: &ServerInitializationResult,
    authorization: &PostgresServerAuthorizationStore, owner: &TrustedLocalOwnerContext,
    files: &Path, member_id: &str) -> LocalFileDirectoryTarget {
    let domain = captured_owner_domain(host.app.handle(), &host.scope).unwrap();
    domain.ensure_owned_shared_source(&initialized.workspace.workspace_id).unwrap();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let (private, entry) = owned_drive_source::enter_files(&domain.manager, &domain.actor, &workspace, files,
        Some(&ipc::random_hex(16).unwrap()), ipc::unix_time_ms().unwrap());
    let private = private.unwrap();
    assert!(private.private_control.is_some(), "upload uses the original owned staging/FIFO");
    let receipt = tauri::async_runtime::block_on(crate::local_file_commands::local_files_register_directory_binding(host.app.handle().clone(),
        binding_request(&entry))).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let target = receipt.target.unwrap();
    let actor = ServerAuthorizationActor::LocalOwner(owner.clone());
    let current = authorization.load_member_authorization(&actor, member_id, ipc::unix_time_ms().unwrap()).unwrap();
    let mut snapshot = current.snapshot;
    snapshot.file_rules.push(member_rule(&target));
    snapshot.validate().unwrap();
    authorization.write(&actor, &ServerAuthorizationWriteRequest { operation_id: ipc::random_hex(16).unwrap(),
        trace_id: TraceContext::root(ipc::random_hex(16).unwrap(), ipc::random_hex(8).unwrap()).unwrap().trace_id,
        mutation: ServerAuthorizationMutation::EditMember { member_id: member_id.into(), expected_revision: current.revision, snapshot } },
        ipc::unix_time_ms().unwrap()).unwrap();
    assert_ne!(member.scope.native.device_id, host.scope.native.device_id);
    assert_eq!(domain.manager.shared_source_binding().unwrap().workspace_id.as_deref(),
        Some(initialized.workspace.workspace_id.as_str()));
    target
}

pub(super) fn owner_shared_directory(host: &NativeApp, files: &Path) -> LocalFileEntryView {
    let domain = captured_owner_domain(host.app.handle(), &host.scope).unwrap();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    owned_drive_source::enter_files(&domain.manager, &domain.actor, &workspace, files, None, ipc::unix_time_ms().unwrap()).1
}
