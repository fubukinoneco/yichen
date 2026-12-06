use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::{RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, RemoteRequestEffect,
    ServerPixelRoomMapUploadAbort, ServerPixelRoomMapWritePart, ServerPixelRoomSessionRequest,
    ServerPixelRoomWorldActorKind, ServerPixelRoomWorldChannel, ServerPixelRoomWorldPresenceDraft,
    ServerPixelRoomWorldPresenceUpdateRequest, ServerPixelRoomWorldReadRequest, WorkspaceRemoteCapabilityInvokeRequest};

pub(super) const INVALID: &str = "client.pixel_room_arguments_invalid";
pub(super) const WORLD_READ_WIRE_SAFE_BYTES: u32 = 24 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PixelRoomRead {
    World { byte_offset: u32, max_bytes: u32, expected_revision: Option<u64>, expected_source_revision: Option<u64> },
    Presences {},
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PixelRoomMutation {
    MapPart { part: ServerPixelRoomMapWritePart },
    Abort { abort: ServerPixelRoomMapUploadAbort },
    Presence { mutation_id: String, view_id: String, presence: Option<ServerPixelRoomWorldPresenceDraft> },
}

fn pixel_session(session: &RemoteAuthenticatedSession) -> Result<ServerPixelRoomSessionRequest, &'static str> {
    if session.kind != RemoteAuthenticatedSessionKind::ServerMember { return Err(INVALID); }
    let session = ServerPixelRoomSessionRequest { workspace_id: session.workspace_id.clone(), session_id: session.session_id.clone(),
        member_id: session.member_id.clone().ok_or(INVALID)?, session_policy_generation: session.policy_generation };
    session.validate().map_err(|_| INVALID)?;
    Ok(session)
}

fn invocation(session: &RemoteAuthenticatedSession, action: &str, effect: RemoteRequestEffect,
    idempotency: Option<&str>, arguments: Value) -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
    let request = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: session.workspace_id.clone(),
        content_id: "server.pixel_room".into(), action: action.into(), effect,
        idempotency_key: idempotency.map(str::to_owned), arguments };
    request.validate().map_err(|_| INVALID)?;
    Ok(request)
}

impl PixelRoomRead {
    pub(super) fn wire_bounded(&self) -> Self {
        match self {
            Self::World { byte_offset, max_bytes, expected_revision, expected_source_revision } => Self::World {
                byte_offset: *byte_offset, max_bytes: (*max_bytes).min(WORLD_READ_WIRE_SAFE_BYTES),
                expected_revision: *expected_revision, expected_source_revision: *expected_source_revision,
            },
            Self::Presences {} => Self::Presences {},
        }
    }

    pub(super) fn validate_arguments(&self, authenticated: &RemoteAuthenticatedSession, now: u64)
        -> Result<(), &'static str> {
        let session = pixel_session(authenticated)?;
        match self {
            Self::World { byte_offset, max_bytes, expected_revision, expected_source_revision } =>
                ServerPixelRoomWorldReadRequest { session, channel: ServerPixelRoomWorldChannel::Published,
                    byte_offset: *byte_offset, max_bytes: *max_bytes, expected_revision: *expected_revision,
                    expected_source_revision: *expected_source_revision, now_unix_ms: now }.validate().map_err(|_| INVALID),
            Self::Presences {} => Ok(()),
        }
    }

    pub(crate) fn invocation(&self, authenticated: &RemoteAuthenticatedSession, now: u64)
        -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
        self.validate_arguments(authenticated, now)?;
        let (action, arguments) = match self {
            Self::World { byte_offset, max_bytes, expected_revision, expected_source_revision } => {
                ("pixel_room.world_read", json!({"channel":"published", "byte_offset":byte_offset, "max_bytes":max_bytes,
                    "expected_revision":expected_revision, "expected_source_revision":expected_source_revision}))
            }
            Self::Presences {} => ("pixel_room.world_presence_list", json!({})),
        };
        invocation(authenticated, action, RemoteRequestEffect::ReadOnly, None, arguments)
    }
}

impl PixelRoomMutation {
    pub(crate) fn invocation(&self, authenticated: &RemoteAuthenticatedSession, now: u64)
        -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
        let session = pixel_session(authenticated)?;
        let (action, mutation, arguments) = match self {
            Self::MapPart { part } => {
                part.validate().map_err(|_| INVALID)?;
                ("pixel_room.map_write_part", part.mutation_id.as_str(), serde_json::to_value(part).map_err(|_| INVALID)?)
            }
            Self::Abort { abort } => {
                abort.validate().map_err(|_| INVALID)?;
                ("pixel_room.map_upload_abort", abort.mutation_id.as_str(), serde_json::to_value(abort).map_err(|_| INVALID)?)
            }
            Self::Presence { mutation_id, view_id, presence } => {
                ServerPixelRoomWorldPresenceUpdateRequest { session, mutation_id: mutation_id.clone(), actor_kind: ServerPixelRoomWorldActorKind::Member,
                    beichen_placement_intent: None, view_id: view_id.clone(), presence: presence.clone(), updated_at_unix_ms: now }
                    .validate().map_err(|_| INVALID)?;
                ("pixel_room.world_presence_update", mutation_id.as_str(), json!({"mutation_id":mutation_id, "actor_kind":"member",
                    "view_id":view_id, "presence":presence}))
            }
        };
        invocation(authenticated, action, RemoteRequestEffect::Mutation, Some(mutation), arguments)
    }
}
