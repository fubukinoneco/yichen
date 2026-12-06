//! Fixed, authenticated remote authorization client. No native owner fallback.
use super::*;
use yichen_contracts::{
    SERVER_AUTHORIZATION_MANAGE_OPERATION,
    ServerAuthorizationManagementRequest as AuthorizationRequest,
    ServerAuthorizationManagementResponse as AuthorizationResponse,
};
use yichen_interconnect::client::{self, ClientError,
    authorization_effect_and_key as request_effect_and_key};

pub(crate) struct KnownServerAuthorizationInvocation {
    pub response: Result<AuthorizationResponse, &'static str>,
    pub projection_update: Option<KnownServerProjection>,
}

pub(crate) fn manage_server_authorization_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
    action: &AuthorizationRequest,
) -> Result<KnownServerAuthorizationInvocation, &'static str> {
    let (effect, _) = request_effect_and_key(action)?;
    identity.check_interconnect_scope(scope)?;
    let gate = runtime.remote_authentication_gate(
        &known.workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
    )?;
    let authentication = gate
        .lock()
        .map_err(|_| "remote.session_cache_unavailable")?;
    if WorkspaceConnectionStore::load(&scope.profile)?
        .iter()
        .find(|connection| connection.workspace_id == known.workspace_id)
        != Some(known)
    {
        return Err("remote.request_context_changed");
    }
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    if known.kind != WorkspaceEntryKind::Server
        || known.workspace_id != server_license.claims.workspace_id
        || known.server_id.as_deref() != Some(server_license.claims.server_id.as_str())
    {
        return Err("workspace.invitation_target_mismatch");
    }
    let pinned = yichen_interconnect::verify_known_server_license(&server_license)
        .map_err(|_| "server.invitation_invalid")?;
    let cached = runtime
        .cached_remote_session(
            &known.workspace_id,
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &server_license.claims.tls_certificate_sha256,
            ipc::unix_time_ms()?,
        )?
        .filter(|session| authorization_session_matches(known, session));
    let mut projection_update = None;
    let mut effective_known = known.clone();
    let session = match cached {
        Some(session) => session,
        None => {
            let update = authenticate_known_workspace_scoped_with_locator(
                identity, runtime, known, scope, None,
            )?;
            commit_authenticated_connection(identity, runtime, scope, Some(known),
                update.updated_connection.clone(), update.selected_locator.as_ref())?;
            let session = runtime
                .cached_remote_session(
                    &known.workspace_id,
                    &scope.native.owner_person_id,
                    &scope.native.device_id,
                    &server_license.claims.tls_certificate_sha256,
                    ipc::unix_time_ms()?,
                )?
                .filter(|session| authorization_session_matches(&update.updated_connection, session))
                .ok_or("server.account_login_required")?;
            effective_known = update.updated_connection.clone();
            projection_update = Some(update);
            session
        }
    };
    identity.check_interconnect_scope(scope)?;
    let request = wire_request(&effective_known, &session, action)?;
    drop(authentication);
    let mut connection = control_pool_adapter::checkout(
        identity,
        runtime,
        scope,
        &pinned,
        &server_license,
        &session,
        yichen_interconnect::ControlLane::Control,
    )?;
    let result = exchange_raw(
        &mut connection,
        RemoteWireRequest::Session {
            request: Box::new(request.clone()),
        },
    );
    let sent = result.as_ref().map_or_else(|code| matches!(*code,
        "remote.request_send_failed" | "remote.response_receive_failed"
        | "remote.response_invalid" | "remote.response_binding_invalid"), |_| true);
    let response = result.map_err(ClientError::Local)
        .and_then(|response| client::authorization_result(&request, response));
    let response = if effect == RemoteRequestEffect::Mutation && sent {
        client::authorization_mutation_result(response)
    } else { response }.map_err(map_client_failure);
    if response.is_ok() {
        let current = identity.check_interconnect_scope(scope).and_then(|_| {
            runtime.cached_remote_session(&known.workspace_id, &scope.native.owner_person_id,
                &scope.native.device_id, &server_license.claims.tls_certificate_sha256,
                ipc::unix_time_ms()?)?
                .filter(|current| current.session_id == session.session_id
                    && current.member_id == session.member_id)
                .ok_or("remote.request_context_changed").map(|_| ())
        });
        current.map_err(|code| {
            if effect == RemoteRequestEffect::Mutation {
                "remote.mutation_effect_uncertain"
            } else {
                code
            }
        })?;
        connection.finish_success();
        if let Ok(now) = ipc::unix_time_ms() {
            let _ = runtime.mark_remote_session_success(&session, now);
        }
    } else if response
        .as_ref()
        .is_err_and(|code| remote_session_requires_authentication(code))
    {
        let _ = runtime.invalidate_remote_session_if_current(&session);
    }
    Ok(KnownServerAuthorizationInvocation {
        response,
        projection_update,
    })
}

fn authorization_session_matches(
    known: &KnownWorkspaceConnection,
    session: &RemoteAuthenticatedSession,
) -> bool {
    known.kind == WorkspaceEntryKind::Server
        && session.server_id.as_deref() == known.server_id.as_deref()
        && cached_server_session_matches(known, session)
}

fn wire_request(
    known: &KnownWorkspaceConnection,
    session: &RemoteAuthenticatedSession,
    action: &AuthorizationRequest,
) -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    if !authorization_session_matches(known, session) {
        return Err("remote.request_context_changed");
    }
    client::authorization_request(&known.workspace_id, session, action, ipc::unix_time_ms()?)
}

fn map_client_failure(error: ClientError) -> &'static str {
    match error {
        ClientError::Local(code) => code,
        ClientError::Remote(error) => map_authorization_failure(&error.code),
    }
}

fn map_authorization_failure(code: &str) -> &'static str {
    const CODES: &[&str] = &[
        "server.owner_required",
        "server.authorization_conflict",
        "server.authorization_denied",
        "server.authorization_not_active",
        "server.authorization_invalid",
        "server.authorization_not_found",
        "server.authorization_group_not_empty",
        "server.authorization_limit",
        "server.authorization_unavailable",
        "server.authorization_effect_uncertain",
    ];
    CODES
        .iter()
        .copied()
        .find(|candidate| *candidate == code)
        .unwrap_or_else(|| map_remote_failure(code))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_surface_is_fixed_and_never_dispatches_native_owner_requests() {
        assert_eq!(
            request_effect_and_key(&AuthorizationRequest::Snapshot),
            Ok((RemoteRequestEffect::ReadOnly, None))
        );
        assert_eq!(
            request_effect_and_key(&AuthorizationRequest::OperationReceipt {
                operation_id: "original".into()
            }),
            Ok((RemoteRequestEffect::ReadOnly, None))
        );
        for request in [
            AuthorizationRequest::Initialize {
                operation_id: "op".into(),
                trace_id: "trace".into(),
            },
            AuthorizationRequest::MigrationDryRun { mappings: vec![] },
            AuthorizationRequest::ActivateMigration {
                operation_id: "op".into(),
                trace_id: "trace".into(),
                plan: yichen_contracts::ServerAuthorizationMigrationPlan {
                    groups: vec![],
                    members: vec![],
                    legacy_member_ids: vec![],
                    forum_exposure: vec![],
                },
            },
        ] {
            assert_eq!(
                request_effect_and_key(&request),
                Err("server.owner_required")
            );
        }
    }

    fn target(
        workspace: &str,
        server: &str,
    ) -> (KnownWorkspaceConnection, RemoteAuthenticatedSession) {
        let known = KnownWorkspaceConnection {
            workspace_id: workspace.into(),
            display_name: "Synthetic server".into(),
            public_description: None,
            kind: WorkspaceEntryKind::Server,
            invitation_code: "synthetic-not-used-for-network".into(),
            server_id: Some(server.into()),
            device_id: None,
            application_id: None,
            member_card: Some(yichen_contracts::ServerMemberCard {
                claims: yichen_contracts::ServerMemberCardClaims {
                    account_authorization: None,
                    schema_version: yichen_contracts::SERVER_MEMBER_CARD_SCHEMA_VERSION,
                    workspace_id: workspace.into(),
                    server_id: server.into(),
                    member_id: "3".repeat(32),
                    person_id: "4".repeat(64),
                    role: yichen_contracts::ServerMemberRole::Member,
                    primary_role_id: "member".into(),
                    status: yichen_contracts::ServerMemberStatus::Active,
                    group_ids: vec!["workspace".into()],
                    allowed_devices: vec![],
                    policy_generation: 1,
                    issued_at_unix_ms: 1,
                    expires_at_unix_ms: 10_000,
                },
                signature: "5".repeat(128),
            }),
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        };
        let session = RemoteAuthenticatedSession {
            schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "6".repeat(32),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some(server.into()),
            workspace_id: workspace.into(),
            person_id: "4".repeat(64),
            device_id: "7".repeat(32),
            member_id: Some("3".repeat(32)),
            granted_capabilities: vec!["workspace.read".into()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 10_000,
            expires_at_unix_ms: 10_000,
        };
        session.validate().unwrap();
        (known, session)
    }

    #[test]
    fn authorization_wire_is_fixed_and_sessions_cannot_cross_targets_or_members() {
        let (first, session) = target(&"1".repeat(32), &"2".repeat(32));
        let (second, _) = target(&"8".repeat(32), &"9".repeat(32));
        assert!(authorization_session_matches(&first, &session));
        assert!(!authorization_session_matches(&second, &session));
        assert!(matches!(
            wire_request(
                &second,
                &session,
                &AuthorizationRequest::Snapshot,
            ),
            Err("remote.request_context_changed")
        ));
        for field in ["member", "person", "policy", "server", "workspace"] {
            let mut changed = session.clone();
            match field {
                "member" => changed.member_id = Some("a".repeat(32)),
                "person" => changed.person_id = "b".repeat(64),
                "policy" => changed.policy_generation += 1,
                "server" => changed.server_id = Some("c".repeat(32)),
                "workspace" => changed.workspace_id = "d".repeat(32),
                _ => unreachable!(),
            }
            assert!(
                !authorization_session_matches(&first, &changed),
                "{field} binding"
            );
        }
        let action = AuthorizationRequest::RevokeMemberDevice {
            member_id: "3".repeat(32),
            device_id: "7".repeat(32),
            expected_revision: 5,
            operation_id: "e".repeat(32),
            trace_id: "f".repeat(32),
        };
        let request = wire_request(&first, &session, &action).unwrap();
        assert_eq!(request.operation, SERVER_AUTHORIZATION_MANAGE_OPERATION);
        assert_eq!(request.workspace_id, first.workspace_id);
        assert_eq!(
            request.scope,
            RemoteRequestScope::Session {
                session_id: session.session_id
            }
        );
        assert_eq!(request.idempotency.unwrap().key, "e".repeat(32));
    }

    #[test]
    fn authorization_response_is_bound_to_original_request_and_receipt() {
        let (known, session) = target(&"1".repeat(32), &"2".repeat(32));
        let action = AuthorizationRequest::OperationReceipt {
            operation_id: "a".repeat(32),
        };
        let request = wire_request(
            &known,
            &session,
            &action,
        )
        .unwrap();
        let missing = AuthorizationResponse::OperationReceipt {
            operation_id: "a".repeat(32),
            receipt: None,
        };
        let response = RemoteWireResponse::Session {
            response: Box::new(successful_remote_response(
                &request,
                serde_json::to_value(&missing).unwrap(),
                1,
            )),
        };
        assert_eq!(
            client::authorization_result(&request, response).unwrap(),
            missing
        );
        let wrong = AuthorizationResponse::OperationReceipt {
            operation_id: "b".repeat(32),
            receipt: None,
        };
        let response = RemoteWireResponse::Session {
            response: Box::new(successful_remote_response(
                &request,
                serde_json::to_value(&wrong).unwrap(),
                1,
            )),
        };
        assert_eq!(
            client::authorization_result(&request, response).map_err(map_client_failure),
            Err("remote.response_binding_invalid")
        );
        let response = RemoteWireResponse::Session {
            response: Box::new(successful_remote_response(
                &request,
                serde_json::to_value(&missing).unwrap(),
                1,
            )),
        };
        let mut wrong_request = request.clone();
        wrong_request.request_id = "f".repeat(32);
        assert_eq!(
            client::authorization_result(&wrong_request, response).map_err(map_client_failure),
            Err("remote.response_binding_invalid")
        );
        assert_eq!(
            map_authorization_failure("server.authorization_conflict"),
            "server.authorization_conflict"
        );
        assert_eq!(
            map_authorization_failure("server.authorization_denied"),
            "server.authorization_denied"
        );
        assert_eq!(
            client::authorization_mutation_result::<AuthorizationResponse>(
                Err(ClientError::Local("remote.response_receive_failed"))
            ).map_err(map_client_failure),
            Err("remote.mutation_effect_uncertain")
        );
        let mutation = wire_request(&known, &session, &AuthorizationRequest::RevokeMemberDevice {
            member_id: "3".repeat(32), device_id: "7".repeat(32), expected_revision: 1,
            operation_id: "e".repeat(32), trace_id: "f".repeat(32),
        }).unwrap();
        let mut denied = server_request_failure_response(&RemoteWireRequest::Session {
            request: Box::new(mutation.clone()),
        }, "server.authorization_denied");
        let RemoteWireResponse::Failure { error } = &denied else { unreachable!() };
        assert_eq!(error.trace_id, mutation.trace.trace_id);
        let RemoteWireResponse::Failure { error: original } = failure_response("server.authorization_denied")
            else { unreachable!() };
        assert_eq!((&error.code, error.category, error.retryability, error.severity),
            (&original.code, original.category, original.retryability, original.severity));
        assert_eq!(client::authorization_mutation_result(client::authorization_result(&mutation, denied.clone()))
            .map_err(map_client_failure), Err("server.authorization_denied"));
        let RemoteWireResponse::Failure { error } = &mut denied else { unreachable!() };
        error.trace_id = "a".repeat(32);
        assert_eq!(client::authorization_mutation_result(client::authorization_result(&mutation, denied))
            .map_err(map_client_failure), Err("remote.mutation_effect_uncertain"));
    }
}
