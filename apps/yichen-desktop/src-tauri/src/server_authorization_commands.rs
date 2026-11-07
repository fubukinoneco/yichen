//! Narrow authorization management entry; never exposes native server-control operations.
use yichen_contracts::{
    ServerAuthorizationManagementRequest as Request,
    ServerAuthorizationManagementResponse as Response,
};
use yichen_server::{
    PostgresServerAuthorizationStore as ServerAuthorizationStore, ServerAuthorizationActor,
    ServerAuthorizationCatalog, SharedMemberContext, TrustedLocalOwnerContext,
};

use crate::{auth::DesktopIdentityState, postgres::DesktopPostgresState};

pub(crate) fn manage_local(
    app: &tauri::AppHandle,
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    components: &crate::component_host::DesktopComponentState,
    request: Request,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    source_root: &std::path::Path,
) -> Result<Response, &'static str> {
    check_local_scope(identity, scope)?;
    if postgres.primary_server_root() != source_root { return Err("remote.request_context_changed"); }
    let now = crate::ipc::unix_time_ms()?.max(1);
    let (store, owner) = crate::remote_component_ports::with_captured_ports(app, scope, |ports| {
        build_store_for_scope(identity, postgres, components, now, Some(scope), Some(ports))
    })?;
    check_local_scope(identity, scope)?;
    let mutation = !matches!(&request, Request::Snapshot | Request::OperationReceipt { .. } | Request::MigrationDryRun { .. });
    let response = dispatch(
        &store,
        &ServerAuthorizationActor::LocalOwner(owner),
        request,
        now,
    )?;
    revalidate_local_effect_scope(identity, scope, mutation)?;
    Ok(response)
}

pub(crate) fn build_store(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    components: &crate::component_host::DesktopComponentState,
    now: u64,
) -> Result<(ServerAuthorizationStore, TrustedLocalOwnerContext), &'static str> {
    build_store_for_scope(identity, postgres, components, now, None, None)
}

fn build_store_for_scope(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    components: &crate::component_host::DesktopComponentState,
    now: u64,
    expected_scope: Option<&crate::auth::AuthenticatedInterconnectScope>,
    standard_tools: Option<&crate::remote_component_instances::RemoteComponentStandardToolContext<'_>>,
) -> Result<(ServerAuthorizationStore, TrustedLocalOwnerContext), &'static str> {
    let (workspace, person, device, mut client) = if let Some(scope) = expected_scope {
        check_local_scope(identity, scope)?;
        let license = postgres.primary_server_public_license()?;
        let client = postgres.connect_primary_server_database_for_authorization_scope(scope, &license)?;
        check_local_scope(identity, scope)?;
        (
            license.claims.workspace_id,
            scope.native.owner_person_id.clone(),
            scope.native.device_id.clone(),
            client,
        )
    } else {
        let (workspace, person, device) =
            crate::interconnect_commands::server_owner(identity, postgres, now)?;
        (workspace, person, device, postgres.connect_primary_server_database(identity)?)
    };
    let published = client.query("SELECT content_id FROM yichen_server.workspace_content_exports WHERE workspace_id=$1 AND enabled", &[&workspace]).map_err(|_| "server.authorization_unavailable")?.into_iter().map(|row| row.get::<_, String>(0)).collect();
    let service = components.remote_instance_service();
    let definitions = match standard_tools {
        Some(ports) => service.authorization_definitions_with_standard_tools(&published, ports)?,
        None => service.authorization_definitions(&published)?,
    };
    let owner = TrustedLocalOwnerContext::from_trusted_host(workspace, person, device)
        .map_err(map_error)?;
    let store = ServerAuthorizationStore::new(
        client,
        ServerAuthorizationCatalog::new(definitions.clone(), vec![]).map_err(map_error)?,
    );
    if let Some(scope) = expected_scope { check_local_scope(identity, scope)?; }
    match store.reconcile_registered_components(&owner, definitions, now) {
        Ok(()) | Err(yichen_server::ServerAuthorizationError::NotInitialized) => {}
        Err(error) => return Err(map_error(error)),
    }
    Ok((store, owner))
}

pub(crate) fn check_local_scope(identity: &DesktopIdentityState, scope: &crate::auth::AuthenticatedInterconnectScope) -> Result<(), &'static str> {
    identity.with_current_interconnect_scope(scope, |profile| {
        if profile != &scope.profile { return Err("remote.request_context_changed"); }
        Ok(())
    })
}

pub(crate) fn revalidate_local_effect_scope(
    identity: &DesktopIdentityState,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    mutation_completed: bool,
) -> Result<(), &'static str> {
    check_local_scope(identity, scope).map_err(|code| {
        if mutation_completed { "server.authorization_effect_uncertain" } else { code }
    })
}

pub(crate) fn store_for_app(
    app: &tauri::AppHandle,
    now: u64,
) -> Result<ServerAuthorizationStore, &'static str> {
    use tauri::Manager;
    let identity = app.state::<DesktopIdentityState>();
    let postgres = app.state::<DesktopPostgresState>();
    let components = app.state::<crate::component_host::DesktopComponentState>();
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    store_for_app_scope(app, &scope, now)
}

pub(crate) fn store_for_app_scope(
    app: &tauri::AppHandle,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    now: u64,
) -> Result<ServerAuthorizationStore, &'static str> {
    use tauri::Manager;
    let identity = app.state::<DesktopIdentityState>();
    let postgres = app.state::<DesktopPostgresState>();
    let components = app.state::<crate::component_host::DesktopComponentState>();
    let (store, _) = crate::remote_component_ports::with_captured_ports(app, scope, |ports| {
        build_store_for_scope(&identity, &postgres, &components, now, Some(scope), Some(ports))
    })?;
    check_local_scope(&identity, scope)?;
    Ok(store)
}

pub(crate) fn map_effect_error(
    error: yichen_server::ServerAuthorizedEffectError<&'static str>,
) -> &'static str {
    match error {
        yichen_server::ServerAuthorizedEffectError::Authorization(error) => map_error(error),
        yichen_server::ServerAuthorizedEffectError::Effect(error) => error,
        yichen_server::ServerAuthorizedEffectError::EffectUncertain => {
            "server.authorization_effect_uncertain"
        }
    }
}

pub(crate) fn manage_shared(
    store: &ServerAuthorizationStore,
    workspace: &str,
    session: &str,
    request: Request,
    now: u64,
) -> Result<Response, &'static str> {
    if matches!(
        &request,
        Request::Initialize { .. }
            | Request::MigrationDryRun { .. }
            | Request::ActivateMigration { .. }
    ) {
        return Err("server.owner_required");
    }
    let actor = ServerAuthorizationActor::SharedMember(
        SharedMemberContext::from_authenticated_session(workspace.into(), session.into())
            .map_err(map_error)?,
    );
    dispatch(store, &actor, request, now)
}

fn dispatch(
    store: &ServerAuthorizationStore,
    actor: &ServerAuthorizationActor,
    request: Request,
    now: u64,
) -> Result<Response, &'static str> {
    Ok(match request {
        Request::Snapshot => Response::Snapshot {
            snapshot: store.management_snapshot(actor, now).map_err(map_error)?,
        },
        Request::OperationReceipt { operation_id } => Response::OperationReceipt {
            receipt: store.lookup_operation_receipt(actor, &operation_id, now).map_err(map_error)?,
            operation_id,
        },
        Request::Write { request } => Response::Receipt {
            receipt: store.write(actor, &request, now).map_err(map_mutation_error)?,
        },
        Request::PreviewOverwrite {
            group_id,
            preview_id,
        } => Response::OverwritePreview {
            preview: store
                .preview_overwrite(actor, &group_id, &preview_id, now)
                .map_err(map_error)?,
        },
        Request::SetMemberStatus {
            member_id,
            expected_revision,
            expected_status,
            status,
            operation_id,
            trace_id,
        } => Response::Receipt {
            receipt: store
                .set_member_status(
                    actor,
                    &member_id,
                    expected_revision,
                    expected_status,
                    status,
                    &operation_id,
                    &trace_id,
                    now,
                )
                .map_err(map_mutation_error)?,
        },
        Request::RevokeMemberDevice {
            member_id,
            device_id,
            expected_revision,
            operation_id,
            trace_id,
        } => Response::Receipt {
            receipt: store
                .revoke_member_device(
                    actor,
                    &member_id,
                    &device_id,
                    expected_revision,
                    &operation_id,
                    &trace_id,
                    now,
                )
                .map_err(map_mutation_error)?,
        },
        Request::Initialize {
            operation_id,
            trace_id,
        } => {
            let ServerAuthorizationActor::LocalOwner(owner) = actor else {
                return Err("server.owner_required");
            };
            Response::Receipt {
                receipt: store
                    .initialize(owner, &operation_id, &trace_id, now)
                    .map_err(map_mutation_error)?,
            }
        }
        Request::MigrationDryRun { mappings } => {
            let ServerAuthorizationActor::LocalOwner(owner) = actor else {
                return Err("server.owner_required");
            };
            Response::MigrationPlan {
                plan: store
                    .migration_dry_run(owner, mappings, now)
                    .map_err(map_error)?,
            }
        }
        Request::ActivateMigration {
            plan,
            operation_id,
            trace_id,
        } => {
            let ServerAuthorizationActor::LocalOwner(owner) = actor else {
                return Err("server.owner_required");
            };
            Response::Receipt {
                receipt: store
                    .activate_migration(owner, &plan, &operation_id, &trace_id, now)
                    .map_err(map_mutation_error)?,
            }
        }
    })
}

fn map_mutation_error(error: yichen_server::ServerAuthorizationError) -> &'static str {
    if error == yichen_server::ServerAuthorizationError::DatabaseFailure {
        "server.authorization_effect_uncertain"
    } else {
        map_error(error)
    }
}

pub(crate) fn map_error(error: yichen_server::ServerAuthorizationError) -> &'static str {
    use yichen_server::ServerAuthorizationError as Error;
    match error {
        Error::Conflict | Error::IdempotencyConflict => "server.authorization_conflict",
        Error::Denied => "server.authorization_denied",
        Error::NotInitialized => "server.authorization_not_active",
        Error::InvalidInput => "server.authorization_invalid",
        Error::NotFound => "server.authorization_not_found",
        Error::GroupNotEmpty => "server.authorization_group_not_empty",
        Error::LimitExceeded => "server.authorization_limit",
        Error::Unavailable | Error::DatabaseFailure | Error::CorruptRecord => {
            "server.authorization_unavailable"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authorization_effect_uncertain_is_not_a_denial_or_blind_retry() {
        assert_eq!(map_mutation_error(yichen_server::ServerAuthorizationError::DatabaseFailure), "server.authorization_effect_uncertain");
        assert_eq!(map_mutation_error(yichen_server::ServerAuthorizationError::Denied), "server.authorization_denied");
        assert_eq!(map_error(yichen_server::ServerAuthorizationError::DatabaseFailure), "server.authorization_unavailable");
        assert_eq!(
            map_effect_error(yichen_server::ServerAuthorizedEffectError::EffectUncertain),
            "server.authorization_effect_uncertain"
        );
        assert_eq!(
            map_effect_error(yichen_server::ServerAuthorizedEffectError::Authorization(
                yichen_server::ServerAuthorizationError::Denied
            )),
            "server.authorization_denied"
        );
        assert_eq!(
            map_effect_error(yichen_server::ServerAuthorizedEffectError::Effect(
                "domain.receipt_exists"
            )),
            "domain.receipt_exists"
        );
    }
}
