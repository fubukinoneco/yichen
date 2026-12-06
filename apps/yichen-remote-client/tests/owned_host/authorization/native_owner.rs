use super::*;

pub(super) fn manage(host: &NativeApp, action: Action) -> ResultBody {
    let identity = host.app.state::<DesktopIdentityState>();
    let postgres = host.app.state::<DesktopPostgresState>();
    crate::server_authorization_commands::manage_local(host.app.handle(), &identity, &postgres,
        &host.app.state::<crate::component_host::DesktopComponentState>(), action,
        &host.scope, &postgres.primary_server_root()).expect("original current scoped native A1 owner")
}

pub(super) fn snapshot(host: &NativeApp) -> Management {
    let ResultBody::Snapshot { snapshot } = manage(host, Action::Snapshot) else { panic!("original management snapshot"); };
    assert!(snapshot.local_owner);
    snapshot
}

pub(super) fn activate_after_forum_publication(host: &NativeApp, target: &str) {
    assert!(matches!(manage(host, Action::Initialize { operation_id: ipc::random_hex(16).unwrap(),
        trace_id: ipc::random_hex(16).unwrap() }), ResultBody::Receipt { .. }));
    let ResultBody::MigrationPlan { plan } = manage(host, Action::MigrationDryRun { mappings: vec![] })
        else { panic!("actual native migration plan, not a supplied activation bit"); };
    assert!(matches!(manage(host, Action::ActivateMigration { plan, operation_id: ipc::random_hex(16).unwrap(),
        trace_id: ipc::random_hex(16).unwrap() }), ResultBody::Receipt { .. }));
    let current = snapshot(host);
    assert!(current.initialized && current.active);
    assert_eq!(current.workspace_id, target);
}

pub(super) fn set_manager(host: &NativeApp, member_id: &str, enabled: bool) {
    let current = snapshot(host);
    let member = current.members.iter().find(|member| member.member_id == member_id).unwrap();
    let before = member.authorization.as_ref().unwrap();
    let mut snapshot = before.snapshot.clone();
    snapshot.grants.retain(|grant| grant.permission_id != yichen_contracts::SERVER_AUTHORIZATION_MODIFY);
    if enabled {
        let permission = current.permissions.iter().find(|entry| entry.permission_id == yichen_contracts::SERVER_AUTHORIZATION_MODIFY).unwrap();
        assert!(permission.available);
        snapshot.grants.push(yichen_contracts::ServerPermissionGrant { permission_id: permission.permission_id.clone(),
            definition_version: permission.definition_version, security_epoch: permission.security_epoch });
    }
    assert!(matches!(manage(host, write(Mutation::EditMember { member_id: member_id.into(),
        expected_revision: before.revision, snapshot })), ResultBody::Receipt { .. }));
}
