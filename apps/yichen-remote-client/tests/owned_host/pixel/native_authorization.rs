use super::*;
use yichen_contracts::{ServerAuthorizationManagementRequest as Request,
    ServerAuthorizationManagementResponse as Response, ServerAuthorizationManagementSnapshot};

fn manage(host: &NativeApp, request: Request) -> Response {
    let identity = host.app.state::<DesktopIdentityState>();
    let postgres = host.app.state::<DesktopPostgresState>();
    crate::server_authorization_commands::manage_local(host.app.handle(), &identity, &postgres,
        &host.app.state::<crate::component_host::DesktopComponentState>(), request,
        &host.scope, &postgres.primary_server_root())
        .expect("only the current native owner uses the original scoped management entry")
}

fn snapshot(host: &NativeApp) -> ServerAuthorizationManagementSnapshot {
    let Response::Snapshot { snapshot } = manage(host, Request::Snapshot) else { panic!("original management snapshot"); };
    assert!(snapshot.local_owner);
    snapshot
}

pub(super) fn activate_after_legacy_publication(host: &NativeApp, target: &str) {
    assert!(!snapshot(host).initialized);
    assert!(matches!(manage(host, Request::Initialize {
        operation_id: ipc::random_hex(16).unwrap(), trace_id: ipc::random_hex(16).unwrap(),
    }), Response::Receipt { .. }));
    // The original forum publication makes this an explicit legacy migration, not a fresh shortcut.
    let Response::MigrationPlan { plan } = manage(host, Request::MigrationDryRun { mappings: vec![] })
        else { panic!("the original owner must review the bounded migration plan"); };
    assert!(matches!(manage(host, Request::ActivateMigration { plan,
        operation_id: ipc::random_hex(16).unwrap(), trace_id: ipc::random_hex(16).unwrap(),
    }), Response::Receipt { .. }));
    let current = snapshot(host);
    assert_eq!(current.workspace_id, target);
    assert!(current.initialized && current.active);
}

pub(super) fn revoke_member(host: &NativeApp, target: &str, member_id: &str) {
    let current = snapshot(host);
    assert_eq!(current.workspace_id, target);
    assert!(current.initialized && current.active);
    let member = current.members.iter().find(|member| member.member_id == member_id).unwrap();
    let authorization = member.authorization.as_ref().expect("actual A1 join copied its ordinary member snapshot");
    assert_eq!(member.status, ServerMemberStatus::Active);
    assert!(matches!(manage(host, Request::SetMemberStatus {
        member_id: member_id.into(), expected_revision: authorization.revision,
        expected_status: ServerMemberStatus::Active, status: ServerMemberStatus::Removed,
        operation_id: ipc::random_hex(16).unwrap(), trace_id: ipc::random_hex(16).unwrap(),
    }), Response::Receipt { .. }));
    assert_eq!(snapshot(host).members.iter().find(|member| member.member_id == member_id).unwrap().status,
        ServerMemberStatus::Removed);
}
