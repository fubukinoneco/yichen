use super::*;
use yichen_contracts::{ServerAuthorizationManagementRequest as Action, ServerAuthorizationManagementResponse as ResultBody,
    ServerAuthorizationManagementSnapshot as Management, ServerAuthorizationMutation as Mutation,
    ServerAuthorizationSnapshot, ServerAuthorizationWriteRequest};

mod native_owner { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/authorization/native_owner.rs")); }

fn write(mutation: Mutation) -> Action {
    Action::Write { request: ServerAuthorizationWriteRequest { operation_id: ipc::random_hex(16).unwrap(),
        trace_id: ipc::random_hex(16).unwrap(), mutation } }
}

fn remote(client: &client::OwnedClient, target: &str, action: Action) -> ResultBody {
    client_success(client.client.manage_server_authorization(&client.selected(target), action), "authorization_manage")
}

fn snapshot(client: &client::OwnedClient, target: &str) -> Management {
    let ResultBody::Snapshot { snapshot } = remote(client, target, Action::Snapshot) else { panic!("real fixed snapshot"); };
    assert_eq!(snapshot.workspace_id, target);
    assert!(snapshot.initialized && snapshot.active && !snapshot.local_owner);
    snapshot
}

fn denied(client: &client::OwnedClient, target: &str, action: Action, expected: &str) {
    let error = client.client.manage_server_authorization(&client.selected(target), action).err().expect("original A1 rejection");
    assert_eq!(error.code(), expected);
}

#[test]
fn static_authorization_fixture_uses_original_remote_whitelist_before_native_bootstrap() {
    RegistrationInputs::with_account("synthetic_authorization_manager").password_authentication().validate().unwrap();
    RegistrationInputs::with_account("synthetic_authorization_member").password_authentication().validate().unwrap();
    let action = write(Mutation::CreateGroup { group_id: "synthetic_group".into(), display_name: "Synthetic group".into(),
        template: ServerAuthorizationSnapshot::default() });
    yichen_contracts::WorkspaceServerAuthorizationManageRequest { workspace_id: "1".repeat(32), request: action }
        .validate().unwrap();
    assert!(yichen_contracts::WorkspaceServerAuthorizationManageRequest { workspace_id: "1".repeat(32),
        request: Action::Initialize { operation_id: "2".repeat(32), trace_id: "3".repeat(32) } }.validate().is_err());
}

#[test]
#[ignore = "owned synthetic Wry Host and PostgreSQL; actual thin A1 broker, no client window/provider/system credentials"]
fn real_thin_authorization_keeps_original_manager_cas_receipts_and_native_owner_boundary() {
    static_authorization_fixture_uses_original_remote_whitelist_before_native_bootstrap();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let approved = workspace.join(".validation/remote-client-authorization-20261008");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("host-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
    let mut stages = Stages::new(&root);
    stages.mark("authorization_bootstrap_started");
    let mut host = NativeApp::new(&root.join("host-data"), &runtime, "authorization-host", "a");
    let mut manager_issuer = NativeApp::new(&root.join("manager-issuer"), &runtime, "authorization-manager", "b");
    let mut member_issuer = NativeApp::new(&root.join("member-issuer"), &runtime, "authorization-member", "c");
    let (initialized, context) = start_host(&host, &root);
    let target = initialized.workspace.workspace_id.clone();
    let publication = forum::publish(&host, &initialized);
    native_owner::activate_after_forum_publication(&host, &target);
    let manager_inputs = RegistrationInputs::with_account("synthetic_authorization_manager");
    let member_inputs = RegistrationInputs::with_account("synthetic_authorization_member");
    let (manager_known, _, _) = super::super::bootstrap::join_with_page(&host, &manager_issuer, &initialized, &context, &manager_inputs);
    let (member_known, _, _) = super::super::bootstrap::join_with_page(&host, &member_issuer, &initialized, &context, &member_inputs);
    let manager_id = manager_known.member_card.as_ref().unwrap().claims.member_id.clone();
    let member_id = member_known.member_card.as_ref().unwrap().claims.member_id.clone();
    assert_ne!(manager_id, member_id);
    native_owner::set_manager(&host, &manager_id, true);
    stages.mark("original_native_a1_active_and_explicit_manager_ready");

    let import = |issuer: &NativeApp, directory: &Path, account: &str| {
        let identity = issuer.app.state::<DesktopIdentityState>().with_current_interconnect_material(&issuer.scope,
            |identity, _, _| Ok(identity.identity().clone())).unwrap();
        client::OwnedClient::import(directory, &issuer.scope.profile.paths().identity_directory().join("formal.yid"),
            account, &format!("{account} isolated formal identity passphrase"), &identity)
    };
    let mut manager = import(&manager_issuer, &root.join("manager-client"), "authorization-manager");
    let mut member = import(&member_issuer, &root.join("member-client"), "authorization-member");
    let invitation = yichen_interconnect::encode_invitation_code(&WorkspaceInvitation::Server {
        server_license: initialized.license.clone() }).unwrap();
    assert_eq!(manager.login(&invitation, manager_inputs.password_authentication()), target);
    assert_eq!(member.login(&invitation, member_inputs.password_authentication()), target);
    denied(&member, &target, Action::Snapshot, "server.authorization_denied");
    assert!(member.client.snapshot().unwrap().sources[0].status == yichen_remote_client::ConnectionStatus::Connected);
    forum::assert_reads(&member, &target, &publication);
    let initial = snapshot(&manager, &target);
    stages.mark("actual_manager_snapshot_and_unrelated_member_forum_survive_denial");

    let original = write(Mutation::CreateGroup { group_id: "synthetic_group".into(), display_name: "Synthetic group".into(),
        template: ServerAuthorizationSnapshot::default() });
    let Action::Write { request: original_write } = &original else { unreachable!() };
    let receipt = remote(&manager, &target, original.clone());
    assert_eq!(remote(&manager, &target, original.clone()), receipt);
    let ResultBody::OperationReceipt { operation_id, receipt: Some(found) } = remote(&manager, &target,
        Action::OperationReceipt { operation_id: original_write.operation_id.clone() }) else { panic!("original actor operation receipt"); };
    assert_eq!(operation_id, original_write.operation_id);
    assert_eq!(ResultBody::Receipt { receipt: found }, receipt);
    let mut altered = original.clone();
    let Action::Write { request } = &mut altered else { unreachable!() };
    request.mutation = Mutation::CreateGroup { group_id: "synthetic_group".into(), display_name: "Wrong replay payload".into(),
        template: ServerAuthorizationSnapshot::default() };
    denied(&manager, &target, altered, "server.authorization_conflict");
    let current = snapshot(&manager, &target);
    let group = current.groups.iter().find(|group| group.group_id == "synthetic_group").unwrap();
    assert_eq!(group.display_name, "Synthetic group");
    assert_eq!(group.revision, 1);
    remote(&manager, &target, write(Mutation::RenameGroup { group_id: group.group_id.clone(), expected_revision: group.revision,
        display_name: "Synthetic renamed".into() }));
    denied(&manager, &target, write(Mutation::RenameGroup { group_id: group.group_id.clone(), expected_revision: group.revision,
        display_name: "Stale CAS".into() }), "server.authorization_conflict");
    stages.mark("original_operation_replay_receipt_fingerprint_and_group_cas");

    let current = snapshot(&manager, &target);
    let group = current.groups.iter().find(|group| group.group_id == "synthetic_group").unwrap();
    let before = current.members.iter().find(|value| value.member_id == member_id).unwrap().authorization.as_ref().unwrap();
    remote(&manager, &target, write(Mutation::SaveTemplate { group_id: group.group_id.clone(), expected_revision: group.revision,
        expected_template_revision: group.template_revision, template: ServerAuthorizationSnapshot::default() }));
    let saved = snapshot(&manager, &target);
    let group = saved.groups.iter().find(|group| group.group_id == "synthetic_group").unwrap();
    assert_eq!(saved.members.iter().find(|value| value.member_id == member_id).unwrap().authorization.as_ref().unwrap(), before,
        "template edits do not retroactively rewrite member snapshots");
    assert_eq!(group.template_revision, 2);
    remote(&manager, &target, write(Mutation::TransferMember { member_id: member_id.clone(), expected_revision: before.revision,
        group_id: group.group_id.clone(), expected_template_revision: group.template_revision }));
    let after = snapshot(&manager, &target);
    let copied = after.members.iter().find(|value| value.member_id == member_id).unwrap().authorization.as_ref().unwrap();
    assert_eq!(copied.group_id, group.group_id);
    assert_eq!(copied.revision, before.revision + 1);
    assert_eq!(copied.snapshot, group.template);
    remote(&manager, &target, write(Mutation::EditMember { member_id: member_id.clone(), expected_revision: copied.revision,
        snapshot: copied.snapshot.clone() }));
    let edited = snapshot(&manager, &target);
    let edited = edited.members.iter().find(|value| value.member_id == member_id).unwrap().authorization.as_ref().unwrap();
    assert_eq!(edited.revision, copied.revision + 1);
    assert_eq!(edited.copy_origin.kind, yichen_contracts::ServerAuthorizationCopyKind::PersonalEdit);
    let preview_id = ipc::random_hex(16).unwrap();
    let ResultBody::OverwritePreview { preview } = remote(&manager, &target,
        Action::PreviewOverwrite { group_id: group.group_id.clone(), preview_id: preview_id.clone() }) else { panic!("original mutation preview"); };
    assert_eq!(preview.preview_id, preview_id);
    remote(&manager, &target, write(Mutation::CommitOverwrite { preview_id }));
    stages.mark("original_member_template_copy_and_explicit_overwrite_preview");

    let current = snapshot(&manager, &target);
    let core = initial.groups.iter().find(|group| group.group_id == yichen_contracts::SERVER_AUTHORIZATION_CORE_GROUP).unwrap();
    denied(&manager, &target, write(Mutation::RenameGroup { group_id: core.group_id.clone(), expected_revision: core.revision,
        display_name: "Forbidden core rename".into() }), "server.authorization_denied");
    let protected = current.members.iter().find(|value| value.member_id == manager_id).unwrap().authorization.as_ref().unwrap();
    denied(&manager, &target, Action::RevokeMemberDevice { member_id: manager_id.clone(), device_id: manager.device.clone(),
        expected_revision: protected.revision, operation_id: ipc::random_hex(16).unwrap(), trace_id: ipc::random_hex(16).unwrap() },
        "server.authorization_denied");
    denied(&manager, &target, Action::Initialize { operation_id: ipc::random_hex(16).unwrap(), trace_id: ipc::random_hex(16).unwrap() },
        "server.owner_required");
    let mut forbidden = ServerAuthorizationSnapshot::default();
    forbidden.grants = protected.snapshot.grants.clone();
    denied(&manager, &target, write(Mutation::EditMember { member_id: member_id.clone(),
        expected_revision: current.members.iter().find(|value| value.member_id == member_id).unwrap().authorization.as_ref().unwrap().revision,
        snapshot: forbidden }), "server.authorization_denied");
    let mut unchanged = snapshot(&manager, &target);
    let mut expected = current.clone();
    // Successful reads update native interaction time, not the authorization outcome.
    for snapshot in [&mut unchanged, &mut expected] {
        for member in &mut snapshot.members {
            for device in &mut member.devices { device.last_interaction_at_unix_ms = None; }
        }
    }
    assert_eq!(unchanged, expected);
    stages.mark("core_protected_lifecycle_and_native_only_paths_remain_denied");

    let subject = current.members.iter().find(|value| value.member_id == member_id).unwrap();
    let subject_revision = subject.authorization.as_ref().unwrap().revision;
    assert_ne!(member_issuer.scope.native.device_id, member.device);
    let revoke = Action::RevokeMemberDevice { member_id: member_id.clone(),
        device_id: member_issuer.scope.native.device_id.clone(), expected_revision: subject_revision,
        operation_id: ipc::random_hex(16).unwrap(), trace_id: ipc::random_hex(16).unwrap() };
    let revoked = remote(&manager, &target, revoke.clone());
    assert_eq!(remote(&manager, &target, revoke), revoked);
    let devices = snapshot(&manager, &target);
    let devices = &devices.members.iter().find(|value| value.member_id == member_id).unwrap().devices;
    assert_eq!(devices.iter().find(|device| device.device_id == member_issuer.scope.native.device_id).unwrap().status, "revoked");
    assert_eq!(devices.iter().find(|device| device.device_id == member.device).unwrap().status, "allowed");
    forum::assert_reads(&member, &target, &publication);
    for (before, after) in [(yichen_contracts::ServerMemberStatus::Active, yichen_contracts::ServerMemberStatus::Suspended),
        (yichen_contracts::ServerMemberStatus::Suspended, yichen_contracts::ServerMemberStatus::Active)] {
        remote(&manager, &target, Action::SetMemberStatus { member_id: member_id.clone(),
            expected_revision: subject_revision, expected_status: before, status: after,
            operation_id: ipc::random_hex(16).unwrap(), trace_id: ipc::random_hex(16).unwrap() });
        assert!(snapshot(&manager, &target).members.iter().find(|value| value.member_id == member_id).unwrap().status == after);
    }
    forum::assert_reads(&member, &target, &publication);
    stages.mark("ordinary_member_device_and_status_actions_use_original_receipts");

    let stale = yichen_remote_client::SourceSelection { source_revision: "f".repeat(32), ..manager.selected(&target) };
    assert_eq!(manager.client.manage_server_authorization(&stale, Action::Snapshot).err().unwrap().code(), "remote.request_context_changed");
    native_owner::set_manager(&host, &manager_id, false);
    denied(&manager, &target, Action::OperationReceipt { operation_id: original_write.operation_id.clone() }, "server.authorization_denied");
    denied(&manager, &target, write(Mutation::CreateGroup { group_id: "after_revocation".into(), display_name: "Forbidden new group".into(),
        template: ServerAuthorizationSnapshot::default() }), "server.authorization_denied");
    assert!(!native_owner::snapshot(&host).groups.iter().any(|group| group.group_id == "after_revocation"));
    forum::assert_reads(&member, &target, &publication);
    stages.mark("current_manager_revocation_precedes_receipt_replay_and_unrelated_forum_stays_available");

    manager.finish(); member.finish(); manager_issuer.finish(); member_issuer.finish();
    drop(context); host.finish();
    stages.mark("all_authorization_owned_resources_returned");
    fs::write(root.join("result.json"), serde_json::to_vec_pretty(&json!({"passed":true,"provider_calls":0,
        "client_windows":0,"host_wry":true,"secret_backend":"injected_store","os_storage_gate":false,
        "mac_linux_gate":false,"fixed_original_a1":true,"original_receipt_replay":true,
        "protected_account_lifecycle":true,"native_owner_boundary":true})).unwrap()).unwrap();
    println!("thin authorization Host evidence retained: {}", root.display());
}
