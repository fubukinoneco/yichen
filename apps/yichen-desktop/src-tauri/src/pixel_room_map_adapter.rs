//! Fixed member-map effects on the original native SQLite owner.
use super::*;
use crate::personal_pixel_room::{SharedMapAbort, SharedMapPart, SharedRoomCall, SharedRoomProvider};

pub(super) struct SharedRoomHost {
    app: tauri::AppHandle,
    scope: crate::auth::AuthenticatedInterconnectScope,
    server_root: std::path::PathBuf,
    license: yichen_contracts::ServerLicense,
    provider: SharedRoomProvider,
}

impl SharedRoomHost {
    pub(super) fn check_current_source(&self) -> Result<(), &'static str> {
        use tauri::Manager;
        let identity = self.app.state::<crate::auth::DesktopIdentityState>();
        crate::server_authorization_commands::check_local_scope(&identity, &self.scope)?;
        let postgres = self.app.state::<crate::postgres::DesktopPostgresState>();
        if postgres.primary_server_root() != self.server_root
            || postgres.primary_server_public_license()? != self.license {
            return Err("remote.request_context_changed");
        }
        crate::server_authorization_commands::check_local_scope(&identity, &self.scope)
    }
}

impl RemoteCapabilityAdapterRegistry {
    pub(super) fn map_write_binding(&self, binding: &yichen_server::ServerPixelRoomPublicationBinding)
        -> Result<Option<yichen_contracts::ServerPixelRoomMapWriteBinding>, &'static str> {
        let Some(host) = self.shared_room.as_ref() else { return Ok(None); };
        host.check_current_source()?;
        Ok(Some(crate::personal_pixel_room::map_write_binding(&host.scope, binding)))
    }

    pub(crate) fn with_pixel_room_shared(mut self, app: tauri::AppHandle,
        scope: crate::auth::AuthenticatedInterconnectScope, license: &yichen_contracts::ServerLicense,
        provider: SharedRoomProvider) -> Result<Self, &'static str> {
        use tauri::Manager;
        let host = SharedRoomHost {
            server_root: app.state::<crate::postgres::DesktopPostgresState>().primary_server_root(),
            app, scope, license: license.clone(), provider,
        };
        host.check_current_source()?;
        self.shared_room = Some(host);
        Ok(self)
    }

    pub(super) fn initialize_shared_room(&self, session: &RemoteCapabilitySession<'_>) -> Result<(), &'static str> {
        self.apply_shared_room(session, SharedRoomCall::Initialize).map(|_| ())
    }

    pub(crate) fn reconcile_pixel_room_after_auth(&self, established: &ServerSessionEstablished, page: &mut WorkspacePageDeclaration) {
        reconcile_authenticated_projection(page, || {
            let session = RemoteCapabilitySession::from_established(established,
                &established.workspace_id, &established.session_id)?;
            // Reload the committed original publication; the sent initializer is not a snapshot.
            self.published_room(&session, crate::ipc::unix_time_ms()?).map(|_| ())
        });
    }

    pub(super) fn invoke_map_mutation(&self, request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>, session: &RemoteCapabilitySession<'_>)
        -> Result<(serde_json::Value, Option<IdempotencyResultOrigin>), &'static str> {
        let call = parse_map_mutation(request, idempotency)?;
        self.apply_shared_room(session, call)
    }

    fn apply_shared_room(&self, session: &RemoteCapabilitySession<'_>, call: SharedRoomCall)
        -> Result<(serde_json::Value, Option<IdempotencyResultOrigin>), &'static str> {
        call.validate()?;
        let host = self.shared_room.as_ref().ok_or("pixel_room.published_source_unavailable")?;
        host.check_current_source()?;
        if session.workspace_id() != host.license.claims.workspace_id
            || session.established.server_id != host.license.claims.server_id {
            return Err("remote.authenticated_session_binding_invalid");
        }
        let store = crate::server_authorization_commands::store_for_app_scope(
            &host.app, &host.scope, crate::ipc::unix_time_ms()?)?;
        host.check_current_source()?;
        let member = yichen_server::SharedMemberContext::from_authenticated_session(
            session.workspace_id().into(), session.session_id().into())
            .map_err(crate::server_authorization_commands::map_error)?;
        store.with_shared_effect_if_active(&member, None, crate::ipc::unix_time_ms()?, || {
            host.check_current_source()?;
            // This method releases its PG client before the native owner callback.
            let binding = self.pixel_room.published_world_binding(&pixel_room_session(session), crate::ipc::unix_time_ms()?)
                .map_err(map_pixel_room_error)?;
            if let SharedRoomCall::MapPart(part) = &call {
                if let Some(expected) = &part.expected_binding {
                    if self.map_write_binding(&binding)?.as_ref() != Some(expected) {
                        return Err("remote.request_context_changed");
                    }
                }
            }
            let result = (host.provider)(&binding, call)?;
            // Post-effect failure is unknown, not a claim that SQLite rolled back.
            host.check_current_source().map_err(|_| "server.authorization_effect_uncertain")?;
            let current = self.pixel_room.published_world_binding(&pixel_room_session(session), crate::ipc::unix_time_ms()?)
                .map_err(|_| "server.authorization_effect_uncertain")?;
            if current.owner_person_id() != binding.owner_person_id()
                || current.workspace_id() != binding.workspace_id()
                || current.member_id() != binding.member_id() {
                return Err("server.authorization_effect_uncertain");
            }
            Ok(result)
        }).map_err(crate::server_authorization_commands::map_effect_error)
    }
}

fn parse_map_mutation(request: &WorkspaceRemoteCapabilityInvokeRequest, idempotency: Option<&IdempotencyContext>)
    -> Result<SharedRoomCall, &'static str> {
    require_effect(request.effect, RemoteRequestEffect::Mutation)?;
    let idempotency = idempotency.ok_or("remote.idempotency_required")?;
    if request.idempotency_key.as_deref() != Some(idempotency.key.as_str()) {
        return Err("remote.idempotency_binding_invalid");
    }
    let call = match request.action.as_str() {
        PIXEL_ROOM_MAP_WRITE_PART_ACTION => {
            let part: SharedMapPart = serde_json::from_value(request.arguments.clone())
                .map_err(|_| "remote.capability_arguments_invalid")?;
            require_mutation_binding(&part.mutation_id, idempotency)?;
            SharedRoomCall::MapPart(part)
        }
        PIXEL_ROOM_MAP_UPLOAD_ABORT_ACTION => {
            let abort: SharedMapAbort = serde_json::from_value(request.arguments.clone())
                .map_err(|_| "remote.capability_arguments_invalid")?;
            require_mutation_binding(&abort.mutation_id, idempotency)?;
            SharedRoomCall::Abort(abort)
        }
        _ => return Err("remote.capability_operation_unsupported"),
    };
    call.validate()?;
    Ok(call)
}

fn reconcile_authenticated_projection(page: &mut WorkspacePageDeclaration, initialize: impl FnOnce() -> Result<(), &'static str>) {
    if page_exposes_content(page, SERVER_PIXEL_ROOM_CONTENT_ID) && initialize().is_err() {
        for module in &mut page.fixed_modules {
            if module.module_id == SERVER_PIXEL_ROOM_CONTENT_ID && module.kind == WorkspaceFixedModuleKind::PixelRoom {
                module.availability = WorkspacePageAvailability::Blocked;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_map_mutations_keep_current_source_qualification_and_original_keys() {
        let key = "a".repeat(32);
        let idempotency = IdempotencyContext::new(key.clone(), "b".repeat(64), "workspace.remote_capability").unwrap();
        let mut request = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32), content_id: SERVER_PIXEL_ROOM_CONTENT_ID.into(),
            action: PIXEL_ROOM_MAP_UPLOAD_ABORT_ACTION.into(), effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(key.clone()), arguments: json!({"mutation_id":key,"upload_id":"c".repeat(32)}),
        };
        request.validate().unwrap();
        assert_eq!(remote_required_capability(&request), Ok("pixel_room.read"));
        assert!(matches!(parse_map_mutation(&request, Some(&idempotency)), Ok(SharedRoomCall::Abort(_))));
        assert_eq!(reject_retired_pixel_room_write(&request), Ok(()));
        request.effect = RemoteRequestEffect::ReadOnly;
        assert!(parse_map_mutation(&request, Some(&idempotency)).is_err());
        request.effect = RemoteRequestEffect::Mutation;
        request.arguments["mutation_id"] = json!("d".repeat(32));
        assert!(parse_map_mutation(&request, Some(&idempotency)).is_err());
        request.arguments["mutation_id"] = json!(key);
        request.arguments["actor"] = json!("owner");
        assert!(parse_map_mutation(&request, Some(&idempotency)).is_err());
        request.arguments.as_object_mut().unwrap().remove("actor");
        request.action = PIXEL_ROOM_WORLD_UPLOAD_ABORT_ACTION.into();
        assert!(parse_map_mutation(&request, Some(&idempotency)).is_err());
        assert_eq!(reject_retired_pixel_room_write(&request), Err("remote.pixel_room_world_read_only"));
        request.action = PIXEL_ROOM_MAP_WRITE_PART_ACTION.into();
        request.arguments = json!({"mutation_id":key,"upload_id":"c".repeat(32),"map_id":"member-room",
            "expected_revision":7,"part_index":0,"part_count":1,"total_byte_length":2,"fragment":"{}"});
        request.validate().unwrap();
        assert_eq!(remote_required_capability(&request), Ok("pixel_room.read"));
        assert!(matches!(parse_map_mutation(&request, Some(&idempotency)), Ok(SharedRoomCall::MapPart(_))));
        request.arguments["native_core"] = json!(true);
        assert!(parse_map_mutation(&request, Some(&idempotency)).is_err());
    }

    #[test]
    fn failed_pixel_initialization_blocks_only_that_projection_after_authentication() {
        let mut page = super::super::tests::page(WorkspacePageAvailability::Available);
        reconcile_authenticated_projection(&mut page, || panic!("unpublished pixel room must not initialize"));
        page.fixed_modules.push(yichen_contracts::WorkspaceFixedModuleDeclaration {
            module_id: SERVER_PIXEL_ROOM_CONTENT_ID.into(), display_name: "Pixel room".into(), kind: WorkspaceFixedModuleKind::PixelRoom,
            availability: WorkspacePageAvailability::Available, service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        });
        page.fixed_modules.sort_by(|left, right| left.module_id.cmp(&right.module_id));
        page.validate().unwrap();
        reconcile_authenticated_projection(&mut page, || Err("pixel_room.world_limit"));
        page.validate().unwrap();
        assert!(page_exposes_content(&page, SERVER_FORUM_CONTENT_ID));
        assert!(!page_exposes_content(&page, SERVER_PIXEL_ROOM_CONTENT_ID));
        assert_eq!(page.fixed_modules.iter().find(|module| module.module_id == SERVER_PIXEL_ROOM_CONTENT_ID).unwrap().availability,
            WorkspacePageAvailability::Blocked);
    }
}
