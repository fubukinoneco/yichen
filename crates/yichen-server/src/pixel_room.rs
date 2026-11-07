use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use base64ct::{Base64UrlUnpadded, Encoding};
use postgres::{Client, GenericClient, Row, Transaction};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    IdempotencyContext, IdempotencyResultOrigin, ServerPixelRoomAssetDeleteRequest,
    ServerPixelRoomAssetDescribeRequest, ServerPixelRoomAssetKind, ServerPixelRoomAssetMetadata,
    ServerPixelRoomAssetPurpose, ServerPixelRoomAssetReadRange,
    ServerPixelRoomAssetReadRangeRequest, ServerPixelRoomAssetState,
    ServerPixelRoomAssetUploadAbortRequest, ServerPixelRoomAssetUploadBeginRequest,
    ServerPixelRoomAssetUploadChunkRequest, ServerPixelRoomAssetUploadCommitRequest,
    ServerPixelRoomAssetUploadProgress, ServerPixelRoomAssetUploadSession,
    ServerPixelRoomContentDeleteRequest, ServerPixelRoomContentModerateRequest,
    ServerPixelRoomContentMutationResult, ServerPixelRoomContentPayload,
    ServerPixelRoomContentState, ServerPixelRoomContentUpsertRequest,
    ServerPixelRoomContentsListRequest, ServerPixelRoomContentsPage,
    ServerPixelRoomDocumentGetRequest, ServerPixelRoomDocumentRecord,
    ServerPixelRoomDocumentUpdateRequest, ServerPixelRoomDocumentUpdateResult,
    ServerPixelRoomDocumentView, ServerPixelRoomFurnitureContent, ServerPixelRoomGridPoint,
    ServerPixelRoomPermissions, ServerPixelRoomPresence, ServerPixelRoomPresenceActivity,
    ServerPixelRoomPresenceListRequest, ServerPixelRoomPresencePage,
    ServerPixelRoomPresenceUpdateRequest, ServerPixelRoomPresenceUpdateResult,
    ServerPixelRoomReadUpdateRequest, ServerPixelRoomReadUpdateResult,
    ServerPixelRoomSessionRequest, ServerPixelRoomSnapshot, ServerPixelRoomSnapshotRequest,
    ServerRoleKind, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES, WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
};
use yichen_identity::IdentityCrypto;

const MAX_REMOTE_CAPABILITY_REPLAYS_PER_MEMBER: i64 = 4_096;
const MAX_REMOTE_RESOURCE_REPLAYS_PER_MEMBER: i64 = 32_768;
const REMOTE_CAPABILITY_REPLAY_PRUNE_BATCH: i64 = 256;
const SNAPSHOT_CONTENT_LIMIT: u32 = 16;
const ASSET_UPLOAD_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
const MAX_OPEN_UPLOADS_PER_MEMBER: i64 = 8;
const MAX_ASSET_BYTES_PER_MEMBER: i64 = 1024 * 1024 * 1024;

#[path = "pixel_room_world.rs"]
mod world;
pub use world::{PixelRoomPublishedWorld, ServerPixelRoomPublicationBinding};
pub use world::{initial_pixel_room_beichen_position, resolve_pixel_room_beichen_position,
    validate_pixel_room_beichen_position, PixelRoomBeichenReservationError};
pub use world::{compute_pixel_ai_appearance_version, compute_personal_pixel_ai_appearance_version,
    validate_pixel_ai_appearance, validate_personal_pixel_ai_appearance,
    PIXEL_AI_APPEARANCE_MAX_BYTES, PIXEL_AI_APPEARANCE_MAX_ASSETS};

#[derive(Clone, Debug)]
struct PixelRoomMemberContext {
    workspace_id: String,
    member_id: String,
    display_name: String,
    role_id: String,
    role_kind: ServerRoleKind,
    is_local_owner: bool,
}

pub struct PostgresPixelRoomStore {
    client: Mutex<Client>,
    crypto: IdentityCrypto,
    snapshot_workspace_liveness: bool,
    owner_beichen_position_provider: Option<std::sync::Arc<dyn Fn(&str) -> Result<PixelRoomPublishedWorld, &'static str> + Send + Sync>>,
}

pub fn validate_pixel_room_world_document(value: &serde_json::Value, for_publish: bool) -> Result<(), ServerPixelRoomError> {
    world::validate_world(value, for_publish)
}
pub fn collect_pixel_room_world_asset_refs(value: &serde_json::Value) -> Result<std::collections::BTreeSet<String>, ServerPixelRoomError> {
    world::collect_world_asset_refs(value)
}
pub fn merge_pixel_room_published_shared_fields(current: &serde_json::Value, candidate: &mut serde_json::Value, editing_owner: &str) -> Result<(), ServerPixelRoomError> {
    world::merge_published_shared_fields(current, candidate, editing_owner)
}
pub fn validate_pixel_room_shared_world_structure(current: &serde_json::Value, candidate: &serde_json::Value) -> Result<(), ServerPixelRoomError> {
    world::validate_shared_world_structure(current, candidate)
}

/// Trusted owner-host integration input. This is intentionally not part of the
/// remote capability or resource contracts: only the desktop process hosting
/// the server may project its local Beichen process state into the room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerPixelRoomBeichenPresenceUpdate {
    pub workspace_id: String,
    pub activity: ServerPixelRoomPresenceActivity,
    pub status_text: String,
    pub updated_at_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerPixelRoomSystemPresenceUpdateResult {
    pub sequence: u64,
    pub changed: bool,
}

/// Stored host-local facts, not a remote presence or visibility projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ServerPixelRoomStoredBeichenPosition {
    pub map_id: String,
    pub position: ServerPixelRoomGridPoint,
    pub furniture_instance_id: Option<String>,
    pub use_point_id: Option<String>,
    pub beichen_position_initialized: bool,
    pub updated_at_unix_ms: u64,
    pub beichen_position_updated_at_unix_ms: u64,
}

impl PostgresPixelRoomStore {
    /// The native owner authenticates the workspace before handing this store a client.
    /// Never initializes placement or filters persistent storage by view/connection expiry.
    pub fn stored_beichen_position_for_local_host(
        &self,
        workspace_id: &str,
        member_id: &str,
    ) -> Result<Option<ServerPixelRoomStoredBeichenPosition>, ServerPixelRoomError> {
        if ![workspace_id, member_id].iter().all(|id| id.len() == 32
            && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
            return Err(ServerPixelRoomError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.build_transaction().read_only(true).start()
            .map_err(|_| ServerPixelRoomError::database())?;
        let row = tx.query_opt(
            "SELECT p.map_id,p.column_index,p.row_index,p.furniture_instance_id,p.use_point_id,
                    p.beichen_position_initialized,p.updated_at_unix_ms,p.beichen_position_updated_at_unix_ms
             FROM yichen_server.members m
             LEFT JOIN yichen_server.pixel_room_world_presence p
               ON p.workspace_id=m.workspace_id AND p.member_id=m.member_id AND p.actor_kind='beichen'
             WHERE m.workspace_id=$1 AND m.member_id=$2",
            &[&workspace_id, &member_id],
        ).map_err(|_| ServerPixelRoomError::database())?
            .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
        let map_id: Option<String> = row.try_get(0).map_err(|_| ServerPixelRoomError::corrupt())?;
        let result = if let Some(map_id) = map_id {
            let column: i16 = row.try_get(1).map_err(|_| ServerPixelRoomError::corrupt())?;
            let row_index: i16 = row.try_get(2).map_err(|_| ServerPixelRoomError::corrupt())?;
            let updated: i64 = row.try_get(6).map_err(|_| ServerPixelRoomError::corrupt())?;
            let position_updated: i64 = row.try_get(7).map_err(|_| ServerPixelRoomError::corrupt())?;
            let value = ServerPixelRoomStoredBeichenPosition {
                map_id,
                position: ServerPixelRoomGridPoint {
                    column: u16::try_from(column).map_err(|_| ServerPixelRoomError::corrupt())?,
                    row: u16::try_from(row_index).map_err(|_| ServerPixelRoomError::corrupt())?,
                },
                furniture_instance_id: row.try_get(3).map_err(|_| ServerPixelRoomError::corrupt())?,
                use_point_id: row.try_get(4).map_err(|_| ServerPixelRoomError::corrupt())?,
                beichen_position_initialized: row.try_get(5).map_err(|_| ServerPixelRoomError::corrupt())?,
                updated_at_unix_ms: u64::try_from(updated).map_err(|_| ServerPixelRoomError::corrupt())?,
                beichen_position_updated_at_unix_ms: u64::try_from(position_updated).map_err(|_| ServerPixelRoomError::corrupt())?,
            };
            if value.map_id.is_empty() || value.map_id.len() > 128 || value.updated_at_unix_ms == 0
                || value.position.column > 63 || value.position.row > 63
                || value.furniture_instance_id.is_some() != value.use_point_id.is_some() {
                return Err(ServerPixelRoomError::corrupt());
            }
            Some(value)
        } else { None };
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok(result)
    }

    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
            crypto: IdentityCrypto::new(),
            snapshot_workspace_liveness: false,
            owner_beichen_position_provider: None,
        }
    }

    /// Native adapters opt in once; no request or wire field can select this clock.
    #[must_use]
    pub fn with_snapshot_workspace_liveness(mut self) -> Self {
        self.snapshot_workspace_liveness = true;
        self
    }
    #[must_use]
    pub fn with_owner_beichen_position_provider(mut self, provider: std::sync::Arc<dyn Fn(&str) -> Result<PixelRoomPublishedWorld, &'static str> + Send + Sync>) -> Self {
        self.owner_beichen_position_provider = Some(provider);
        self
    }
    fn current_owner_beichen_position(&self, source: &PixelRoomPublishedWorld) -> Result<yichen_contracts::ServerPixelRoomWorldPresenceDraft, ServerPixelRoomError> {
        self.current_native_published_world(source)?.owner_beichen_position()
    }
    fn current_native_published_world(&self,source:&PixelRoomPublishedWorld)->Result<PixelRoomPublishedWorld,ServerPixelRoomError>{
        let current=if let Some(current)=source.refresh_native_positions()?{Some(current)}
            else{self.owner_beichen_position_provider.as_ref().map(|provider|provider(source.owner_person_id())
                .map_err(|_|ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied))).transpose()?};
        if let Some(current)=current{
            if current.owner_person_id() != source.owner_person_id() || current.personal_workspace_id() != source.personal_workspace_id() {
                return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied));
            }
            if current.revision() != source.revision() { return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::RevisionConflict)); }
            Ok(current.preserve_personal_exclusion(source))
        } else { Ok(source.clone()) }
    }

    fn connected_workspace_members<C: GenericClient>(
        &self,
        client: &mut C,
        workspace_id: &str,
        request_now_unix_ms: u64,
    ) -> Result<std::collections::BTreeSet<String>, ServerPixelRoomError> {
        let connected = if self.snapshot_workspace_liveness {
            crate::workspace_liveness::workspace_connected_member_ids_snapshot(client, workspace_id)
        } else {
            crate::workspace_connected_member_ids(client, workspace_id, request_now_unix_ms)
        };
        connected.map_err(|_| ServerPixelRoomError::database())
    }

    pub fn into_client(self) -> Result<Client, ServerPixelRoomError> {
        self.client
            .into_inner()
            .map_err(|_| ServerPixelRoomError::unavailable())
    }

    pub fn snapshot(
        &self,
        request: &ServerPixelRoomSnapshotRequest,
    ) -> Result<ServerPixelRoomSnapshot, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context =
            load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        let sequence = current_sequence(&mut *client, &context.workspace_id)?;
        let document = load_document(&mut *client, &context.workspace_id, false)?;
        let contents = load_contents_page(&mut *client, &context, None, SNAPSHOT_CONTENT_LIMIT)?;
        let presences = load_presences(&mut *client, &context.workspace_id, request.now_unix_ms)?;
        let snapshot = ServerPixelRoomSnapshot {
            sequence,
            document,
            contents: contents.contents,
            next_after_content_id: contents.next_after_content_id,
            presences,
            permissions: permissions_for_context(&context),
            current_member_id: context.member_id,
        };
        snapshot
            .validate()
            .map_err(|_| ServerPixelRoomError::corrupt())?;
        Ok(snapshot)
    }

    pub fn document(
        &self,
        request: &ServerPixelRoomDocumentGetRequest,
    ) -> Result<ServerPixelRoomDocumentView, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context =
            load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        let document_record = load_document(&mut *client, &context.workspace_id, false)?;
        let view = ServerPixelRoomDocumentView {
            document_record,
            permissions: permissions_for_context(&context),
            current_member_id: context.member_id,
        };
        view.validate()
            .map_err(|_| ServerPixelRoomError::corrupt())?;
        Ok(view)
    }

    pub fn contents(
        &self,
        request: &ServerPixelRoomContentsListRequest,
    ) -> Result<ServerPixelRoomContentsPage, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context =
            load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        load_contents_page(
            &mut *client,
            &context,
            request.after_content_id.as_deref(),
            request.limit,
        )
    }

    pub fn presences(
        &self,
        request: &ServerPixelRoomPresenceListRequest,
    ) -> Result<ServerPixelRoomPresencePage, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context =
            load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        let presences = load_presences(&mut *client, &context.workspace_id, request.now_unix_ms)?;
        let page = ServerPixelRoomPresencePage {
            presences,
            current_member_id: context.member_id,
        };
        page.validate()
            .map_err(|_| ServerPixelRoomError::corrupt())?;
        Ok(page)
    }

    pub fn update_beichen_system_presence(
        &self,
        request: &ServerPixelRoomBeichenPresenceUpdate,
    ) -> Result<ServerPixelRoomSystemPresenceUpdateResult, ServerPixelRoomError> {
        validate_beichen_system_presence_update(request)?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        let current = transaction
            .query_opt(
                "SELECT activity, status_text, updated_at_unix_ms
                 FROM yichen_server.pixel_room_system_presence
                 WHERE workspace_id = $1 AND actor_id = 'beichen'
                 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let activity = presence_activity_as_str(request.activity);
        if let Some(row) = current.as_ref()
            && row.get::<_, String>(0) == activity
            && row.get::<_, String>(1) == request.status_text
        {
            let sequence = current_sequence(&mut transaction, &request.workspace_id)?;
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok(ServerPixelRoomSystemPresenceUpdateResult {
                sequence,
                changed: false,
            });
        }
        let updated_at_unix_ms = current
            .as_ref()
            .map(|row| from_i64(row.get(2)))
            .transpose()?
            .map_or(Ok(request.updated_at_unix_ms), |previous| {
                previous
                    .checked_add(1)
                    .map(|minimum| request.updated_at_unix_ms.max(minimum))
                    .ok_or_else(ServerPixelRoomError::corrupt)
            })?;
        transaction
            .execute(
                "INSERT INTO yichen_server.pixel_room_system_presence (
                    workspace_id, actor_id, display_name, column_index, row_index,
                    activity, furniture_instance_id, status_text, updated_at_unix_ms
                 ) VALUES ($1, 'beichen', 'Beichen', 10, 5, $2, NULL, $3, $4)
                 ON CONFLICT (workspace_id, actor_id) DO UPDATE
                 SET display_name = 'Beichen', activity = EXCLUDED.activity,
                     furniture_instance_id = NULL, status_text = EXCLUDED.status_text,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &request.workspace_id,
                    &activity,
                    &request.status_text,
                    &to_i64(updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let sequence = next_sequence(&mut transaction, &request.workspace_id)?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok(ServerPixelRoomSystemPresenceUpdateResult {
            sequence,
            changed: true,
        })
    }

    pub fn update_document_idempotent(
        &self,
        request: &ServerPixelRoomDocumentUpdateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomDocumentUpdateResult, IdempotencyResultOrigin), ServerPixelRoomError>
    {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if !context.is_local_owner {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::StructureForbidden,
            ));
        }
        if let Some(result) = begin_replay::<ServerPixelRoomDocumentUpdateResult>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        world::ensure_legacy_write_allowed(&mut transaction, &context.workspace_id, true)?;
        let current = load_document(&mut transaction, &context.workspace_id, true)?;
        if current.revision != request.expected_revision {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::RevisionConflict,
            ));
        }
        let next_revision = current
            .revision
            .checked_add(1)
            .ok_or_else(ServerPixelRoomError::corrupt)?;

        let new_instance_ids = request
            .document
            .furniture
            .iter()
            .map(|placement| placement.instance_id.clone())
            .collect::<Vec<_>>();
        if new_instance_ids.is_empty() {
            transaction
                .execute(
                    "UPDATE yichen_server.pixel_room_member_presence
                     SET activity = 'idle', furniture_instance_id = NULL, status_text = '',
                         updated_at_unix_ms = GREATEST(updated_at_unix_ms, $2),
                         expires_at_unix_ms = GREATEST(updated_at_unix_ms, $2)
                     WHERE workspace_id = $1 AND furniture_instance_id IS NOT NULL",
                    &[&context.workspace_id, &to_i64(request.updated_at_unix_ms)?],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
            transaction
                .execute(
                    "UPDATE yichen_server.pixel_room_system_presence
                     SET activity = 'idle', furniture_instance_id = NULL,
                         updated_at_unix_ms = $2
                     WHERE workspace_id = $1 AND furniture_instance_id IS NOT NULL",
                    &[&context.workspace_id, &to_i64(request.updated_at_unix_ms)?],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
            transaction
                .execute(
                    "DELETE FROM yichen_server.pixel_room_furniture_instances
                     WHERE workspace_id = $1",
                    &[&context.workspace_id],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
        } else {
            transaction
                .execute(
                    "UPDATE yichen_server.pixel_room_member_presence
                     SET activity = 'idle', furniture_instance_id = NULL, status_text = '',
                         updated_at_unix_ms = GREATEST(updated_at_unix_ms, $3),
                         expires_at_unix_ms = GREATEST(updated_at_unix_ms, $3)
                     WHERE workspace_id = $1 AND furniture_instance_id IS NOT NULL
                       AND NOT (furniture_instance_id = ANY($2))",
                    &[
                        &context.workspace_id,
                        &new_instance_ids,
                        &to_i64(request.updated_at_unix_ms)?,
                    ],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
            transaction
                .execute(
                    "UPDATE yichen_server.pixel_room_system_presence
                     SET activity = 'idle', furniture_instance_id = NULL,
                         updated_at_unix_ms = $3
                     WHERE workspace_id = $1 AND furniture_instance_id IS NOT NULL
                       AND NOT (furniture_instance_id = ANY($2))",
                    &[
                        &context.workspace_id,
                        &new_instance_ids,
                        &to_i64(request.updated_at_unix_ms)?,
                    ],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
            transaction
                .execute(
                    "DELETE FROM yichen_server.pixel_room_furniture_instances
                     WHERE workspace_id = $1 AND NOT (instance_id = ANY($2))",
                    &[&context.workspace_id, &new_instance_ids],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
        }
        for placement in &request.document.furniture {
            let prior_template = transaction
                .query_opt(
                    "SELECT template_id
                     FROM yichen_server.pixel_room_furniture_instances
                     WHERE workspace_id = $1 AND instance_id = $2",
                    &[&context.workspace_id, &placement.instance_id],
                )
                .map_err(|_| ServerPixelRoomError::database())?
                .map(|row| row.get::<_, String>(0));
            if prior_template
                .as_deref()
                .is_some_and(|template| template != placement.template_id)
            {
                transaction
                    .execute(
                        "DELETE FROM yichen_server.pixel_room_furniture_contents
                         WHERE workspace_id = $1 AND furniture_instance_id = $2",
                        &[&context.workspace_id, &placement.instance_id],
                    )
                    .map_err(|_| ServerPixelRoomError::database())?;
            }
            transaction
                .execute(
                    "INSERT INTO yichen_server.pixel_room_furniture_instances (
                        workspace_id, instance_id, template_id, document_revision,
                        column_index, row_index, rotation
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (workspace_id, instance_id) DO UPDATE
                     SET template_id = EXCLUDED.template_id,
                         document_revision = EXCLUDED.document_revision,
                         column_index = EXCLUDED.column_index,
                         row_index = EXCLUDED.row_index,
                         rotation = EXCLUDED.rotation",
                    &[
                        &context.workspace_id,
                        &placement.instance_id,
                        &placement.template_id,
                        &to_i64(next_revision)?,
                        &to_i16(placement.position.column)?,
                        &to_i16(placement.position.row)?,
                        &to_i16(placement.rotation)?,
                    ],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
        }
        let document_json = serde_json::to_string(&request.document)
            .map_err(|_| ServerPixelRoomError::invalid())?;
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_documents
                 SET schema_version = $2, revision = $3, document_json = $4,
                     updated_by_member_id = $5, updated_at_unix_ms = $6
                 WHERE workspace_id = $1",
                &[
                    &context.workspace_id,
                    &to_i16(request.document.schema_version)?,
                    &to_i64(next_revision)?,
                    &document_json,
                    &context.member_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let sequence = next_sequence(&mut transaction, &context.workspace_id)?;
        let result = ServerPixelRoomDocumentUpdateResult {
            document: ServerPixelRoomDocumentRecord {
                document: request.document.clone(),
                revision: next_revision,
                updated_by_member_id: context.member_id.clone(),
                updated_at_unix_ms: request.updated_at_unix_ms,
            },
            sequence,
        };
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn upsert_content_idempotent(
        &self,
        request: &ServerPixelRoomContentUpsertRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (
            ServerPixelRoomContentMutationResult,
            IdempotencyResultOrigin,
        ),
        ServerPixelRoomError,
    > {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if let Some(result) = begin_replay::<ServerPixelRoomContentMutationResult>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        lock_member_scope(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            &format!("content-slot:{}:primary", request.furniture_instance_id),
        )?;
        world::ensure_legacy_write_allowed(&mut transaction, &context.workspace_id, false)?;
        let template_id: String = transaction
            .query_opt(
                "SELECT template_id FROM yichen_server.pixel_room_furniture_instances
                 WHERE workspace_id = $1 AND instance_id = $2 FOR SHARE",
                &[&context.workspace_id, &request.furniture_instance_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?
            .get(0);
        ensure_content_allowed(&template_id, &request.payload)?;
        ensure_asset_allowed(&mut transaction, &context, &request.payload)?;
        let existing = transaction
            .query_opt(
                "SELECT content_id, revision, created_at_unix_ms
                 FROM yichen_server.pixel_room_furniture_contents
                 WHERE workspace_id = $1 AND furniture_instance_id = $2
                   AND owner_member_id = $3 AND slot_key = 'primary'
                 FOR UPDATE",
                &[
                    &context.workspace_id,
                    &request.furniture_instance_id,
                    &context.member_id,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let (content_id, revision, created_at_unix_ms) = match existing {
            Some(row) => {
                let current_revision = from_i64(row.get(1))?;
                if request.expected_revision != Some(current_revision) {
                    return Err(ServerPixelRoomError::new(
                        ServerPixelRoomErrorKind::RevisionConflict,
                    ));
                }
                (
                    row.get(0),
                    current_revision
                        .checked_add(1)
                        .ok_or_else(ServerPixelRoomError::corrupt)?,
                    from_i64(row.get(2))?,
                )
            }
            None => {
                if request.expected_revision.is_some() {
                    return Err(ServerPixelRoomError::new(
                        ServerPixelRoomErrorKind::RevisionConflict,
                    ));
                }
                (
                    random_hex::<16>(&self.crypto)?,
                    1,
                    request.updated_at_unix_ms,
                )
            }
        };
        let payload_json =
            serde_json::to_string(&request.payload).map_err(|_| ServerPixelRoomError::invalid())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.pixel_room_furniture_contents (
                    content_id, workspace_id, furniture_instance_id, owner_member_id,
                    slot_key, content_kind, payload_json, state, revision,
                    owner_display_name, owner_role_id, owner_role_kind,
                    moderation_reason, moderated_by_member_id,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, 'primary', $5, $6, 'visible', $7,
                           $8, $9, $10, NULL, NULL, $11, $12)
                 ON CONFLICT (workspace_id, furniture_instance_id, owner_member_id, slot_key)
                 DO UPDATE SET content_kind = EXCLUDED.content_kind,
                               payload_json = EXCLUDED.payload_json,
                               state = 'visible', revision = EXCLUDED.revision,
                               owner_display_name = EXCLUDED.owner_display_name,
                               owner_role_id = EXCLUDED.owner_role_id,
                               owner_role_kind = EXCLUDED.owner_role_kind,
                               moderation_reason = NULL, moderated_by_member_id = NULL,
                               updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &content_id,
                    &context.workspace_id,
                    &request.furniture_instance_id,
                    &context.member_id,
                    &request.payload.kind_name(),
                    &payload_json,
                    &to_i64(revision)?,
                    &context.display_name,
                    &context.role_id,
                    &role_kind_as_str(context.role_kind),
                    &to_i64(created_at_unix_ms)?,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        upsert_read_receipt(
            &mut transaction,
            &context.workspace_id,
            &content_id,
            &context.member_id,
            revision,
            request.updated_at_unix_ms,
        )?;
        let sequence = next_sequence(&mut transaction, &context.workspace_id)?;
        let content = load_content_by_id(&mut transaction, &context, &content_id, true)?;
        let result = ServerPixelRoomContentMutationResult { content, sequence };
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn delete_content_idempotent(
        &self,
        request: &ServerPixelRoomContentDeleteRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (
            ServerPixelRoomContentMutationResult,
            IdempotencyResultOrigin,
        ),
        ServerPixelRoomError,
    > {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        self.change_content_state(
            &request.session,
            &request.mutation_id,
            &request.content_id,
            request.expected_revision,
            ServerPixelRoomContentState::Removed,
            None,
            request.updated_at_unix_ms,
            false,
            idempotency,
            replay_expires_at_unix_ms,
        )
    }

    pub fn moderate_content_idempotent(
        &self,
        request: &ServerPixelRoomContentModerateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (
            ServerPixelRoomContentMutationResult,
            IdempotencyResultOrigin,
        ),
        ServerPixelRoomError,
    > {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        self.change_content_state(
            &request.session,
            &request.mutation_id,
            &request.content_id,
            request.expected_revision,
            request.state,
            request.reason.as_deref(),
            request.updated_at_unix_ms,
            true,
            idempotency,
            replay_expires_at_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn change_content_state(
        &self,
        session: &ServerPixelRoomSessionRequest,
        mutation_id: &str,
        content_id: &str,
        expected_revision: u64,
        state: ServerPixelRoomContentState,
        reason: Option<&str>,
        updated_at_unix_ms: u64,
        moderation_only: bool,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (
            ServerPixelRoomContentMutationResult,
            IdempotencyResultOrigin,
        ),
        ServerPixelRoomError,
    > {
        validate_idempotency(
            idempotency,
            mutation_id,
            updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &session.workspace_id,
            &session.member_id,
            idempotency,
        )?;
        let context = load_member_context(&mut transaction, session, updated_at_unix_ms, true)?;
        if moderation_only && !context.is_local_owner {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::ContentForbidden,
            ));
        }
        if let Some(result) = begin_replay::<ServerPixelRoomContentMutationResult>(
            &mut transaction,
            &context,
            idempotency,
            updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        world::ensure_legacy_write_allowed(&mut transaction, &context.workspace_id, false)?;
        let row = transaction
            .query_opt(
                "SELECT owner_member_id, revision
                 FROM yichen_server.pixel_room_furniture_contents
                 WHERE workspace_id = $1 AND content_id = $2 FOR UPDATE",
                &[&context.workspace_id, &content_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
        let owner_member_id: String = row.get(0);
        let current_revision = from_i64(row.get(1))?;
        if current_revision != expected_revision {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::RevisionConflict,
            ));
        }
        if !moderation_only
            && owner_member_id != context.member_id
            && !context.is_local_owner
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::ContentForbidden,
            ));
        }
        let revision = current_revision
            .checked_add(1)
            .ok_or_else(ServerPixelRoomError::corrupt)?;
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_furniture_contents
                 SET state = $3, revision = $4, moderation_reason = $5,
                     moderated_by_member_id = $6, updated_at_unix_ms = $7
                 WHERE workspace_id = $1 AND content_id = $2",
                &[
                    &context.workspace_id,
                    &content_id,
                    &content_state_as_str(state),
                    &to_i64(revision)?,
                    &reason,
                    &moderation_only.then_some(context.member_id.as_str()),
                    &to_i64(updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let sequence = next_sequence(&mut transaction, &context.workspace_id)?;
        let content = load_content_by_id(&mut transaction, &context, content_id, true)?;
        let result = ServerPixelRoomContentMutationResult { content, sequence };
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn update_read_idempotent(
        &self,
        request: &ServerPixelRoomReadUpdateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomReadUpdateResult, IdempotencyResultOrigin), ServerPixelRoomError>
    {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if let Some(result) = begin_replay::<ServerPixelRoomReadUpdateResult>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        let revision = transaction
            .query_opt(
                "SELECT revision FROM yichen_server.pixel_room_furniture_contents
                 WHERE workspace_id = $1 AND content_id = $2 AND state = 'visible'",
                &[&context.workspace_id, &request.content_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .map(|row| row.get::<_, i64>(0))
            .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
        if from_i64(revision)? != request.content_revision {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::RevisionConflict,
            ));
        }
        upsert_read_receipt(
            &mut transaction,
            &context.workspace_id,
            &request.content_id,
            &context.member_id,
            request.content_revision,
            request.updated_at_unix_ms,
        )?;
        let result = ServerPixelRoomReadUpdateResult {
            content_id: request.content_id.clone(),
            read_revision: request.content_revision,
        };
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn update_presence_idempotent(
        &self,
        request: &ServerPixelRoomPresenceUpdateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomPresenceUpdateResult, IdempotencyResultOrigin), ServerPixelRoomError>
    {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if let Some(result) = begin_replay::<ServerPixelRoomPresenceUpdateResult>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        lock_member_scope(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            "presence",
        )?;
        let current_updated_at_unix_ms = transaction
            .query_opt(
                "SELECT updated_at_unix_ms
                 FROM yichen_server.pixel_room_member_presence
                 WHERE workspace_id = $1 AND member_id = $2 FOR UPDATE",
                &[&context.workspace_id, &context.member_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .map(|row| from_i64(row.get(0)))
            .transpose()?;
        if current_updated_at_unix_ms.is_some_and(|current| current >= request.updated_at_unix_ms) {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::RevisionConflict,
            ));
        }
        let presence = if let Some(draft) = &request.presence {
            if let Some(instance_id) = &draft.furniture_instance_id {
                if transaction
                    .query_opt(
                        "SELECT 1 FROM yichen_server.pixel_room_furniture_instances
                         WHERE workspace_id = $1 AND instance_id = $2",
                        &[&context.workspace_id, instance_id],
                    )
                    .map_err(|_| ServerPixelRoomError::database())?
                    .is_none()
                {
                    return Err(ServerPixelRoomError::new(
                        ServerPixelRoomErrorKind::NotFound,
                    ));
                }
            }
            let expires_at_unix_ms = request
                .updated_at_unix_ms
                .checked_add(draft.ttl_ms)
                .ok_or_else(ServerPixelRoomError::invalid)?;
            transaction
                .execute(
                    "INSERT INTO yichen_server.pixel_room_member_presence (
                        workspace_id, member_id, column_index, row_index, activity,
                        furniture_instance_id, status_text, updated_at_unix_ms,
                        expires_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                     ON CONFLICT (workspace_id, member_id) DO UPDATE
                     SET column_index = EXCLUDED.column_index,
                         row_index = EXCLUDED.row_index,
                         activity = EXCLUDED.activity,
                         furniture_instance_id = EXCLUDED.furniture_instance_id,
                         status_text = EXCLUDED.status_text,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
                         expires_at_unix_ms = EXCLUDED.expires_at_unix_ms",
                    &[
                        &context.workspace_id,
                        &context.member_id,
                        &to_i16(draft.position.column)?,
                        &to_i16(draft.position.row)?,
                        &presence_activity_as_str(draft.activity),
                        &draft.furniture_instance_id,
                        &draft.status_text,
                        &to_i64(request.updated_at_unix_ms)?,
                        &to_i64(expires_at_unix_ms)?,
                    ],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
            Some(ServerPixelRoomPresence {
                actor_id: format!("member:{}", context.member_id),
                member_id: Some(context.member_id.clone()),
                display_name: context.display_name.clone(),
                role_id: Some(context.role_id.clone()),
                role_kind: Some(context.role_kind),
                position: draft.position.clone(),
                activity: draft.activity,
                furniture_instance_id: draft.furniture_instance_id.clone(),
                status_text: draft.status_text.clone(),
                updated_at_unix_ms: request.updated_at_unix_ms,
                expires_at_unix_ms: Some(expires_at_unix_ms),
            })
        } else {
            transaction
                .execute(
                    "INSERT INTO yichen_server.pixel_room_member_presence (
                        workspace_id, member_id, column_index, row_index, activity,
                        furniture_instance_id, status_text, updated_at_unix_ms,
                        expires_at_unix_ms
                     ) VALUES ($1, $2, 0, 0, 'idle', NULL, '', $3, $3)
                     ON CONFLICT (workspace_id, member_id) DO UPDATE
                     SET activity = 'idle', furniture_instance_id = NULL,
                         status_text = '', updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
                         expires_at_unix_ms = EXCLUDED.expires_at_unix_ms",
                    &[
                        &context.workspace_id,
                        &context.member_id,
                        &to_i64(request.updated_at_unix_ms)?,
                    ],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
            None
        };
        let result = ServerPixelRoomPresenceUpdateResult { presence };
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn begin_asset_upload_idempotent(
        &self,
        request: &ServerPixelRoomAssetUploadBeginRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomAssetUploadSession, IdempotencyResultOrigin), ServerPixelRoomError>
    {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_resource_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        // Material remains member-owned; public-map use is authorized at world commit.
        if let Some(result) = begin_replay::<ServerPixelRoomAssetUploadSession>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        lock_member_scope(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            "asset-quota",
        )?;
        prune_expired_uploads(
            &mut transaction,
            &context.workspace_id,
            request.updated_at_unix_ms,
        )?;
        let open_uploads: i64 = transaction
            .query_one(
                "SELECT count(*) FROM yichen_server.pixel_room_asset_uploads
                 WHERE workspace_id = $1 AND owner_member_id = $2
                   AND state = 'open' AND expires_at_unix_ms > $3",
                &[
                    &context.workspace_id,
                    &context.member_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .get(0);
        let reserved_bytes: i64 = transaction
            .query_one(
                "SELECT COALESCE(sum(byte_length), 0)::bigint
                 FROM yichen_server.pixel_room_assets
                 WHERE workspace_id = $1 AND owner_member_id = $2
                   AND state IN ('pending', 'ready')",
                &[&context.workspace_id, &context.member_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .get(0);
        if open_uploads >= MAX_OPEN_UPLOADS_PER_MEMBER
            || reserved_bytes
                .checked_add(to_i64(request.byte_length)?)
                .is_none_or(|total| total > MAX_ASSET_BYTES_PER_MEMBER)
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetQuotaExceeded,
            ));
        }
        let asset_id = random_hex::<16>(&self.crypto)?;
        let upload_id = random_hex::<16>(&self.crypto)?;
        let expires_at_unix_ms = request
            .updated_at_unix_ms
            .checked_add(ASSET_UPLOAD_TTL_MS)
            .ok_or_else(ServerPixelRoomError::invalid)?;
        transaction
            .execute(
                "INSERT INTO yichen_server.pixel_room_assets (
                    asset_id, workspace_id, owner_member_id, purpose, asset_kind,
                    mime_type, display_name, byte_length, sha256, storage_key,
                    state, created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                           'pending', $11, $11)",
                &[
                    &asset_id,
                    &context.workspace_id,
                    &context.member_id,
                    &asset_purpose_as_str(request.purpose),
                    &asset_kind_as_str(request.asset_kind),
                    &request.mime_type,
                    &request.display_name,
                    &to_i64(request.byte_length)?,
                    &request.sha256,
                    &format!("postgres:pixel-room:{asset_id}"),
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.pixel_room_asset_uploads (
                    upload_id, workspace_id, owner_member_id, asset_id,
                    expected_byte_length, received_byte_length, expected_sha256,
                    state, created_at_unix_ms, updated_at_unix_ms, expires_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, 0, $6, 'open', $7, $7, $8)",
                &[
                    &upload_id,
                    &context.workspace_id,
                    &context.member_id,
                    &asset_id,
                    &to_i64(request.byte_length)?,
                    &request.sha256,
                    &to_i64(request.updated_at_unix_ms)?,
                    &to_i64(expires_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let result = ServerPixelRoomAssetUploadSession {
            upload_id,
            asset: ServerPixelRoomAssetMetadata {
                asset_id,
                owner_member_id: context.member_id.clone(),
                purpose: request.purpose,
                asset_kind: request.asset_kind,
                mime_type: request.mime_type.clone(),
                display_name: request.display_name.clone(),
                byte_length: request.byte_length,
                sha256: request.sha256.clone(),
                state: ServerPixelRoomAssetState::Pending,
                created_at_unix_ms: request.updated_at_unix_ms,
                updated_at_unix_ms: request.updated_at_unix_ms,
            },
            received_byte_length: 0,
            expires_at_unix_ms,
        };
        result
            .validate()
            .map_err(|_| ServerPixelRoomError::corrupt())?;
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn append_asset_chunk_idempotent(
        &self,
        request: &ServerPixelRoomAssetUploadChunkRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomAssetUploadProgress, IdempotencyResultOrigin), ServerPixelRoomError>
    {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let chunk = Base64UrlUnpadded::decode_vec(&request.chunk_base64)
            .map_err(|_| ServerPixelRoomError::invalid())?;
        if chunk.is_empty()
            || chunk.len() > yichen_contracts::SERVER_PIXEL_ROOM_ASSET_UPLOAD_CHUNK_MAX_BYTES
            || hex(&Sha256::digest(&chunk)) != request.chunk_sha256
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetIntegrityMismatch,
            ));
        }
        validate_resource_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if let Some(result) = begin_replay::<ServerPixelRoomAssetUploadProgress>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        let asset_id = load_upload_asset_id(&mut transaction, &context, &request.upload_id)?;
        lock_asset_scope(&mut transaction, &context.workspace_id, &asset_id)?;
        let row = load_open_upload(
            &mut transaction,
            &context,
            &request.upload_id,
            request.updated_at_unix_ms,
        )?;
        let expected_byte_length = from_i64(row.get(0))?;
        let received_byte_length = from_i64(row.get(1))?;
        let expected_chunk_index: i64 = transaction
            .query_one(
                "SELECT count(*) FROM yichen_server.pixel_room_asset_upload_chunks
                 WHERE workspace_id = $1 AND upload_id = $2",
                &[&context.workspace_id, &request.upload_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .get(0);
        let next_received = received_byte_length
            .checked_add(u64::try_from(chunk.len()).map_err(|_| ServerPixelRoomError::invalid())?)
            .ok_or_else(ServerPixelRoomError::invalid)?;
        if request.byte_offset != received_byte_length
            || u64::from(request.chunk_index)
                != u64::try_from(expected_chunk_index).unwrap_or(u64::MAX)
            || next_received > expected_byte_length
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::UploadOffsetConflict,
            ));
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.pixel_room_asset_upload_chunks (
                    workspace_id, upload_id, chunk_index, byte_offset,
                    chunk_bytes, chunk_sha256, created_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
                &[
                    &context.workspace_id,
                    &request.upload_id,
                    &i32::try_from(request.chunk_index)
                        .map_err(|_| ServerPixelRoomError::invalid())?,
                    &to_i64(request.byte_offset)?,
                    &chunk,
                    &request.chunk_sha256,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_asset_uploads
                 SET received_byte_length = $3, updated_at_unix_ms = $4
                 WHERE workspace_id = $1 AND upload_id = $2",
                &[
                    &context.workspace_id,
                    &request.upload_id,
                    &to_i64(next_received)?,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let result = ServerPixelRoomAssetUploadProgress {
            upload_id: request.upload_id.clone(),
            received_byte_length: next_received,
            expected_byte_length,
        };
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn commit_asset_upload_idempotent(
        &self,
        request: &ServerPixelRoomAssetUploadCommitRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomAssetMetadata, IdempotencyResultOrigin), ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_resource_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if let Some(result) = begin_replay::<ServerPixelRoomAssetMetadata>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        let asset_id = load_upload_asset_id(&mut transaction, &context, &request.upload_id)?;
        lock_asset_scope(&mut transaction, &context.workspace_id, &asset_id)?;
        let row = load_open_upload(
            &mut transaction,
            &context,
            &request.upload_id,
            request.updated_at_unix_ms,
        )?;
        let expected_byte_length = from_i64(row.get(0))?;
        let received_byte_length = from_i64(row.get(1))?;
        let expected_sha256: String = row.get(2);
        let locked_asset_id: String = row.get(3);
        if locked_asset_id != asset_id {
            return Err(ServerPixelRoomError::corrupt());
        }
        if received_byte_length != expected_byte_length {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::UploadOffsetConflict,
            ));
        }
        let rows = transaction
            .query(
                "SELECT byte_offset, chunk_bytes, chunk_sha256
                 FROM yichen_server.pixel_room_asset_upload_chunks
                 WHERE workspace_id = $1 AND upload_id = $2
                 ORDER BY chunk_index ASC",
                &[&context.workspace_id, &request.upload_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let mut hasher = Sha256::new();
        let mut offset = 0_u64;
        for chunk_row in rows {
            let stored_offset = from_i64(chunk_row.get(0))?;
            let bytes: Vec<u8> = chunk_row.get(1);
            let stored_sha: String = chunk_row.get(2);
            if stored_offset != offset || hex(&Sha256::digest(&bytes)) != stored_sha {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::AssetIntegrityMismatch,
                ));
            }
            hasher.update(&bytes);
            offset = offset
                .checked_add(
                    u64::try_from(bytes.len()).map_err(|_| ServerPixelRoomError::corrupt())?,
                )
                .ok_or_else(ServerPixelRoomError::corrupt)?;
        }
        if offset != expected_byte_length || hex(&hasher.finalize()) != expected_sha256 {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetIntegrityMismatch,
            ));
        }
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_asset_uploads
                 SET state = 'committed', updated_at_unix_ms = $3
                 WHERE workspace_id = $1 AND upload_id = $2",
                &[
                    &context.workspace_id,
                    &request.upload_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_assets
                 SET state = 'ready', updated_at_unix_ms = $3
                 WHERE workspace_id = $1 AND asset_id = $2",
                &[
                    &context.workspace_id,
                    &asset_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let result = load_asset_metadata(&mut transaction, &context.workspace_id, &asset_id)?;
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn abort_asset_upload_idempotent(
        &self,
        request: &ServerPixelRoomAssetUploadAbortRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomAssetUploadProgress, IdempotencyResultOrigin), ServerPixelRoomError>
    {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_resource_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if let Some(result) = begin_replay::<ServerPixelRoomAssetUploadProgress>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        let asset_id = load_upload_asset_id(&mut transaction, &context, &request.upload_id)?;
        lock_asset_scope(&mut transaction, &context.workspace_id, &asset_id)?;
        let row = transaction
            .query_opt(
                "SELECT expected_byte_length, received_byte_length, asset_id, state
                 FROM yichen_server.pixel_room_asset_uploads
                 WHERE workspace_id = $1 AND upload_id = $2 AND owner_member_id = $3
                 FOR UPDATE",
                &[
                    &context.workspace_id,
                    &request.upload_id,
                    &context.member_id,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::AssetNotFound))?;
        let state: String = row.get(3);
        if state != "open" {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::UploadExpired,
            ));
        }
        let result = ServerPixelRoomAssetUploadProgress {
            upload_id: request.upload_id.clone(),
            expected_byte_length: from_i64(row.get(0))?,
            received_byte_length: from_i64(row.get(1))?,
        };
        let locked_asset_id: String = row.get(2);
        if locked_asset_id != asset_id {
            return Err(ServerPixelRoomError::corrupt());
        }
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_asset_uploads
                 SET state = 'aborted', updated_at_unix_ms = $3
                 WHERE workspace_id = $1 AND upload_id = $2",
                &[
                    &context.workspace_id,
                    &request.upload_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_assets
                 SET state = 'removed', updated_at_unix_ms = $3
                 WHERE workspace_id = $1 AND asset_id = $2",
                &[
                    &context.workspace_id,
                    &asset_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        transaction
            .execute(
                "DELETE FROM yichen_server.pixel_room_asset_upload_chunks
                 WHERE workspace_id = $1 AND upload_id = $2",
                &[&context.workspace_id, &request.upload_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn describe_asset(
        &self,
        request: &ServerPixelRoomAssetDescribeRequest,
    ) -> Result<ServerPixelRoomAssetMetadata, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context =
            load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        ensure_asset_readable(&mut *client, &context, &request.asset_id)?;
        load_asset_metadata(&mut *client, &context.workspace_id, &request.asset_id)
    }

    pub fn read_asset_range(
        &self,
        request: &ServerPixelRoomAssetReadRangeRequest,
    ) -> Result<ServerPixelRoomAssetReadRange, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context =
            load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        ensure_asset_readable(&mut *client, &context, &request.asset_id)?;
        let metadata = load_asset_metadata(&mut *client, &context.workspace_id, &request.asset_id)?;
        if request.byte_offset > metadata.byte_length {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::UploadOffsetConflict,
            ));
        }
        let end = request
            .byte_offset
            .saturating_add(u64::from(request.max_bytes))
            .min(metadata.byte_length);
        let rows = client
            .query(
                "SELECT chunk.byte_offset, chunk.chunk_bytes
                 FROM yichen_server.pixel_room_asset_upload_chunks chunk
                 JOIN yichen_server.pixel_room_asset_uploads upload
                   ON upload.workspace_id = chunk.workspace_id
                  AND upload.upload_id = chunk.upload_id
                 WHERE upload.workspace_id = $1 AND upload.asset_id = $2
                   AND upload.state = 'committed'
                   AND chunk.byte_offset < $4
                   AND chunk.byte_offset + octet_length(chunk.chunk_bytes) > $3
                 ORDER BY chunk.chunk_index ASC",
                &[
                    &context.workspace_id,
                    &request.asset_id,
                    &to_i64(request.byte_offset)?,
                    &to_i64(end)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let capacity = usize::try_from(end.saturating_sub(request.byte_offset))
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut bytes = Vec::with_capacity(capacity);
        for row in rows {
            let chunk_offset = from_i64(row.get(0))?;
            let chunk: Vec<u8> = row.get(1);
            let chunk_end = chunk_offset
                .checked_add(
                    u64::try_from(chunk.len()).map_err(|_| ServerPixelRoomError::corrupt())?,
                )
                .ok_or_else(ServerPixelRoomError::corrupt)?;
            let copy_start = request.byte_offset.max(chunk_offset);
            let copy_end = end.min(chunk_end);
            if copy_start < copy_end {
                let local_start = usize::try_from(copy_start - chunk_offset)
                    .map_err(|_| ServerPixelRoomError::corrupt())?;
                let local_end = usize::try_from(copy_end - chunk_offset)
                    .map_err(|_| ServerPixelRoomError::corrupt())?;
                bytes.extend_from_slice(&chunk[local_start..local_end]);
            }
        }
        if bytes.len() != capacity {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetIntegrityMismatch,
            ));
        }
        let result = ServerPixelRoomAssetReadRange {
            asset_id: request.asset_id.clone(),
            byte_offset: request.byte_offset,
            bytes_base64: Base64UrlUnpadded::encode_string(&bytes),
            next_byte_offset: end,
            eof: end == metadata.byte_length,
        };
        result
            .validate()
            .map_err(|_| ServerPixelRoomError::corrupt())?;
        Ok(result)
    }

    pub fn delete_asset_idempotent(
        &self,
        request: &ServerPixelRoomAssetDeleteRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomAssetMetadata, IdempotencyResultOrigin), ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_resource_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        if let Some(result) = begin_replay::<ServerPixelRoomAssetMetadata>(
            &mut transaction,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            transaction
                .commit()
                .map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        lock_asset_scope(&mut transaction, &context.workspace_id, &request.asset_id)?;
        let metadata =
            load_asset_metadata(&mut transaction, &context.workspace_id, &request.asset_id)?;
        if metadata.owner_member_id != context.member_id
            && !context.is_local_owner
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetForbidden,
            ));
        }
        let referenced = transaction
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM yichen_server.pixel_room_furniture_contents
                    WHERE workspace_id = $1 AND state = 'visible'
                      AND payload_json::jsonb ->> 'asset_id' = $2
                 )",
                &[&context.workspace_id, &request.asset_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .get::<_, bool>(0);
        let world_referenced = transaction
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM yichen_server.pixel_room_world_asset_refs
                 WHERE workspace_id = $1 AND asset_id = $2)",
                &[&context.workspace_id, &request.asset_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .get::<_, bool>(0);
        if referenced || world_referenced {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetInUse,
            ));
        }
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_assets
                 SET state = 'removed', updated_at_unix_ms = $3
                 WHERE workspace_id = $1 AND asset_id = $2",
                &[
                    &context.workspace_id,
                    &request.asset_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        transaction
            .execute(
                "UPDATE yichen_server.pixel_room_asset_uploads
                 SET state = CASE WHEN state = 'open' THEN 'aborted' ELSE state END,
                     updated_at_unix_ms = $3
                 WHERE workspace_id = $1 AND asset_id = $2",
                &[
                    &context.workspace_id,
                    &request.asset_id,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        transaction
            .execute(
                "DELETE FROM yichen_server.pixel_room_asset_upload_chunks chunk
                 USING yichen_server.pixel_room_asset_uploads upload
                 WHERE upload.workspace_id = $1 AND upload.asset_id = $2
                   AND chunk.workspace_id = upload.workspace_id
                   AND chunk.upload_id = upload.upload_id",
                &[&context.workspace_id, &request.asset_id],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        let result = ServerPixelRoomAssetMetadata {
            state: ServerPixelRoomAssetState::Removed,
            updated_at_unix_ms: request.updated_at_unix_ms,
            ..metadata
        };
        finish_replay(
            &mut transaction,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerPixelRoomError> {
        self.client
            .lock()
            .map_err(|_| ServerPixelRoomError::unavailable())
    }
}

fn load_member_context(
    client: &mut impl GenericClient,
    session: &ServerPixelRoomSessionRequest,
    now_unix_ms: u64,
    lock_authorization: bool,
) -> Result<PixelRoomMemberContext, ServerPixelRoomError> {
    let lock = if lock_authorization {
        " FOR SHARE OF s, m, policy"
    } else {
        ""
    };
    let row = client
        .query_opt(
            &format!(
                "SELECT s.policy_generation, s.state, s.idle_expires_at_unix_ms,
                        s.expires_at_unix_ms, m.status, m.display_name,
                        m.primary_role_id, role.role_kind, policy.policy_generation,
                        (m.role='owner' AND EXISTS (SELECT 1 FROM yichen_server.owners o WHERE o.workspace_id=s.workspace_id AND o.person_id=s.person_id AND o.device_id=s.device_id))
                 FROM yichen_server.short_sessions s
                 JOIN yichen_server.members m
                   ON m.workspace_id = s.workspace_id AND m.member_id = s.member_id
                 JOIN yichen_server.server_roles role
                   ON role.workspace_id = m.workspace_id AND role.role_id = m.primary_role_id
                 JOIN yichen_server.policy_state policy ON policy.workspace_id = s.workspace_id
                 WHERE s.workspace_id = $1 AND s.session_id = $2 AND s.member_id = $3{lock}"
            ),
            &[
                &session.workspace_id,
                &session.session_id,
                &session.member_id,
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
    let session_generation = from_i64(row.get(0))?;
    let session_state: String = row.get(1);
    let idle_expires_at = from_i64(row.get(2))?;
    let expires_at = from_i64(row.get(3))?;
    let member_status: String = row.get(4);
    let current_policy_generation = from_i64(row.get(8))?;
    if session_state != "active"
        || member_status != "active"
        || idle_expires_at <= now_unix_ms
        || expires_at <= now_unix_ms
    {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::AccessDenied,
        ));
    }
    if session_generation != session.session_policy_generation
        || current_policy_generation != session.session_policy_generation
    {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::StalePolicy,
        ));
    }
    Ok(PixelRoomMemberContext {
        workspace_id: session.workspace_id.clone(),
        member_id: session.member_id.clone(),
        display_name: row.get(5),
        role_id: row.get(6),
        role_kind: parse_role_kind(row.get::<_, String>(7).as_str())?,
        is_local_owner: row.get(9),
    })
}

fn permissions_for_context(context: &PixelRoomMemberContext) -> ServerPixelRoomPermissions {
    let is_core = context.is_local_owner;
    ServerPixelRoomPermissions {
        can_read: true,
        can_use_furniture: true,
        can_update_presence: true,
        can_upload_assets: true,
        can_edit_structure: is_core,
        can_moderate: is_core,
    }
}

fn load_document(
    client: &mut impl GenericClient,
    workspace_id: &str,
    for_update: bool,
) -> Result<ServerPixelRoomDocumentRecord, ServerPixelRoomError> {
    let suffix = if for_update { " FOR UPDATE" } else { "" };
    let row = client
        .query_opt(
            &format!(
                "SELECT document_json, revision, updated_by_member_id, updated_at_unix_ms
                 FROM yichen_server.pixel_room_documents
                 WHERE workspace_id = $1{suffix}"
            ),
            &[&workspace_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
    let document = serde_json::from_str(row.get::<_, String>(0).as_str())
        .map_err(|_| ServerPixelRoomError::corrupt())?;
    let record = ServerPixelRoomDocumentRecord {
        document,
        revision: from_i64(row.get(1))?,
        updated_by_member_id: row.get(2),
        updated_at_unix_ms: from_i64(row.get(3))?,
    };
    record
        .validate()
        .map_err(|_| ServerPixelRoomError::corrupt())?;
    Ok(record)
}

fn load_contents_page(
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    after_content_id: Option<&str>,
    limit: u32,
) -> Result<ServerPixelRoomContentsPage, ServerPixelRoomError> {
    let rows = client
        .query(
            "SELECT c.content_id, c.furniture_instance_id, c.owner_member_id,
                    c.owner_display_name, c.owner_role_id, c.owner_role_kind,
                    c.payload_json, c.state, c.revision, c.created_at_unix_ms,
                    c.updated_at_unix_ms,
                    COALESCE(receipt.read_revision >= c.revision, false)
             FROM yichen_server.pixel_room_furniture_contents c
             LEFT JOIN yichen_server.pixel_room_content_read_receipts receipt
               ON receipt.workspace_id = c.workspace_id
              AND receipt.content_id = c.content_id
              AND receipt.viewer_member_id = $2
             WHERE c.workspace_id = $1 AND c.state = 'visible'
               AND ($3::character(32) IS NULL OR c.content_id > $3)
             ORDER BY c.content_id ASC LIMIT $4",
            &[
                &context.workspace_id,
                &context.member_id,
                &after_content_id,
                &(i64::from(limit) + 1),
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    let has_more = rows.len() > limit as usize;
    let contents = rows
        .into_iter()
        .take(limit as usize)
        .map(content_from_row)
        .collect::<Result<Vec<_>, _>>()?;
    let page = ServerPixelRoomContentsPage {
        next_after_content_id: has_more
            .then(|| contents.last().map(|content| content.content_id.clone()))
            .flatten(),
        contents,
    };
    page.validate()
        .map_err(|_| ServerPixelRoomError::corrupt())?;
    Ok(page)
}

fn load_content_by_id(
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    content_id: &str,
    include_removed: bool,
) -> Result<ServerPixelRoomFurnitureContent, ServerPixelRoomError> {
    let row = client
        .query_opt(
            "SELECT c.content_id, c.furniture_instance_id, c.owner_member_id,
                    c.owner_display_name, c.owner_role_id, c.owner_role_kind,
                    c.payload_json, c.state, c.revision, c.created_at_unix_ms,
                    c.updated_at_unix_ms,
                    COALESCE(receipt.read_revision >= c.revision, false)
             FROM yichen_server.pixel_room_furniture_contents c
             LEFT JOIN yichen_server.pixel_room_content_read_receipts receipt
               ON receipt.workspace_id = c.workspace_id
              AND receipt.content_id = c.content_id
              AND receipt.viewer_member_id = $3
             WHERE c.workspace_id = $1 AND c.content_id = $2
               AND ($4 OR c.state = 'visible')",
            &[
                &context.workspace_id,
                &content_id,
                &context.member_id,
                &include_removed,
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
    content_from_row(row)
}

fn content_from_row(row: Row) -> Result<ServerPixelRoomFurnitureContent, ServerPixelRoomError> {
    let payload_json: String = row.get(6);
    let payload: ServerPixelRoomContentPayload =
        serde_json::from_str(&payload_json).map_err(|_| ServerPixelRoomError::corrupt())?;
    let state = parse_content_state(row.get::<_, String>(7).as_str())?;
    let content = ServerPixelRoomFurnitureContent {
        content_id: row.get(0),
        furniture_instance_id: row.get(1),
        slot_key: "primary".to_owned(),
        owner_member_id: row.get(2),
        owner_display_name: row.get(3),
        owner_role_id: row.get(4),
        owner_role_kind: parse_role_kind(row.get::<_, String>(5).as_str())?,
        payload,
        state,
        revision: from_i64(row.get(8))?,
        read_by_self: row.get(11),
        created_at_unix_ms: from_i64(row.get(9))?,
        updated_at_unix_ms: from_i64(row.get(10))?,
    };
    content
        .validate()
        .map_err(|_| ServerPixelRoomError::corrupt())?;
    Ok(content)
}

fn load_presences(
    client: &mut impl GenericClient,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<Vec<ServerPixelRoomPresence>, ServerPixelRoomError> {
    let rows = client
        .query(
            "SELECT p.member_id, m.display_name, m.primary_role_id, role.role_kind,
                    p.column_index, p.row_index, p.activity,
                    p.furniture_instance_id, p.status_text,
                    p.updated_at_unix_ms, p.expires_at_unix_ms
             FROM yichen_server.pixel_room_member_presence p
             JOIN yichen_server.members m
               ON m.workspace_id = p.workspace_id AND m.member_id = p.member_id
              AND m.status = 'active'
             JOIN yichen_server.server_roles role
               ON role.workspace_id = m.workspace_id AND role.role_id = m.primary_role_id
             WHERE p.workspace_id = $1 AND p.expires_at_unix_ms > $2
               AND p.expires_at_unix_ms > p.updated_at_unix_ms
             ORDER BY p.member_id ASC",
            &[&workspace_id, &to_i64(now_unix_ms)?],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    let mut presences = rows
        .into_iter()
        .map(|row| {
            let member_id: String = row.get(0);
            Ok(ServerPixelRoomPresence {
                actor_id: format!("member:{member_id}"),
                member_id: Some(member_id),
                display_name: row.get(1),
                role_id: Some(row.get(2)),
                role_kind: Some(parse_role_kind(row.get::<_, String>(3).as_str())?),
                position: ServerPixelRoomGridPoint {
                    column: from_i16(row.get(4))?,
                    row: from_i16(row.get(5))?,
                },
                activity: parse_presence_activity(row.get::<_, String>(6).as_str())?,
                furniture_instance_id: row.get(7),
                status_text: row.get(8),
                updated_at_unix_ms: from_i64(row.get(9))?,
                expires_at_unix_ms: Some(from_i64(row.get(10))?),
            })
        })
        .collect::<Result<Vec<_>, ServerPixelRoomError>>()?;
    let system_rows = client
        .query(
            "SELECT actor_id, display_name, column_index, row_index, activity,
                    furniture_instance_id, status_text, updated_at_unix_ms
             FROM yichen_server.pixel_room_system_presence
             WHERE workspace_id = $1 ORDER BY actor_id ASC",
            &[&workspace_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    for row in system_rows {
        presences.push(ServerPixelRoomPresence {
            actor_id: row.get(0),
            member_id: None,
            display_name: row.get(1),
            role_id: None,
            role_kind: None,
            position: ServerPixelRoomGridPoint {
                column: from_i16(row.get(2))?,
                row: from_i16(row.get(3))?,
            },
            activity: parse_presence_activity(row.get::<_, String>(4).as_str())?,
            furniture_instance_id: row.get(5),
            status_text: row.get(6),
            updated_at_unix_ms: from_i64(row.get(7))?,
            expires_at_unix_ms: None,
        });
    }
    if presences.len() > yichen_contracts::SERVER_PIXEL_ROOM_MAX_PRESENCE_PAGE_SIZE as usize {
        return Err(ServerPixelRoomError::corrupt());
    }
    for presence in &presences {
        presence
            .validate()
            .map_err(|_| ServerPixelRoomError::corrupt())?;
    }
    Ok(presences)
}

fn ensure_content_allowed(
    template_id: &str,
    payload: &ServerPixelRoomContentPayload,
) -> Result<(), ServerPixelRoomError> {
    let kind = payload.kind_name();
    let allowed = match template_id {
        "common.bookshelf" => &["text"][..],
        "common.writing_desk" => &["text", "image"],
        "common.sofa" => &["text", "audio"],
        "common.tea_table" => &["text"],
        "common.bed" => &["audio"],
        "common.easel" => &["image"],
        "modern.tv_console" => &["web", "video"],
        "modern.computer_desk" => &["text", "image", "audio", "web", "video"],
        "modern.sectional_sofa" => &["audio", "video"],
        "modern.floor_lamp" | "japanese.shoji_lamp" => &[],
        "modern.potted_plant" => &["text"],
        "modern.storage_cabinet" => &["text", "image"],
        "european.fireplace" => &["audio"],
        "european.chaise" => &["text", "audio"],
        "european.grandfather_clock" => &["audio"],
        "european.standing_mirror" => &["image"],
        "european.candelabra_table" => &["text"],
        "european.ornate_bookcase" => &["text", "image"],
        "chinese.folding_screen" => &["image", "text"],
        "chinese.guqin_table" => &["audio"],
        "chinese.drum_stool" => &["text"],
        "chinese.porcelain_display" => &["image", "text"],
        "chinese.tea_cabinet" | "chinese.daybed" => &["text", "audio"],
        "japanese.chabudai" | "japanese.zabuton" => &["text"],
        "japanese.futon" => &["audio"],
        "japanese.tansu" => &["text", "image"],
        "japanese.bonsai" => &["image", "text"],
        _ => return Err(ServerPixelRoomError::corrupt()),
    };
    if allowed.contains(&kind) {
        Ok(())
    } else {
        Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::ContentKindNotAllowed,
        ))
    }
}

fn ensure_asset_allowed(
    transaction: &mut Transaction<'_>,
    context: &PixelRoomMemberContext,
    payload: &ServerPixelRoomContentPayload,
) -> Result<(), ServerPixelRoomError> {
    let (asset_id, expected_kind) = match payload {
        ServerPixelRoomContentPayload::Image { asset_id, .. } => (asset_id, "image"),
        ServerPixelRoomContentPayload::Audio { asset_id, .. } => (asset_id, "audio"),
        ServerPixelRoomContentPayload::Video { asset_id, .. } => (asset_id, "video"),
        ServerPixelRoomContentPayload::Text { .. } | ServerPixelRoomContentPayload::Web { .. } => {
            return Ok(());
        }
    };
    lock_asset_scope(transaction, &context.workspace_id, asset_id)?;
    let allowed = transaction
        .query_opt(
            "SELECT 1 FROM yichen_server.pixel_room_assets
             WHERE workspace_id = $1 AND asset_id = $2 AND owner_member_id = $3
               AND purpose = 'content' AND asset_kind = $4 AND state = 'ready'",
            &[
                &context.workspace_id,
                &asset_id,
                &context.member_id,
                &expected_kind,
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .is_some();
    if allowed {
        Ok(())
    } else {
        Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::AssetNotFound,
        ))
    }
}

fn load_open_upload(
    transaction: &mut Transaction<'_>,
    context: &PixelRoomMemberContext,
    upload_id: &str,
    now_unix_ms: u64,
) -> Result<Row, ServerPixelRoomError> {
    let row = transaction
        .query_opt(
            "SELECT expected_byte_length, received_byte_length, expected_sha256,
                    asset_id, expires_at_unix_ms, state
             FROM yichen_server.pixel_room_asset_uploads
             WHERE workspace_id = $1 AND upload_id = $2 AND owner_member_id = $3
             FOR UPDATE",
            &[&context.workspace_id, &upload_id, &context.member_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::AssetNotFound))?;
    let expires_at_unix_ms = from_i64(row.get(4))?;
    let state: String = row.get(5);
    if state != "open" || expires_at_unix_ms <= now_unix_ms {
        if state == "open" {
            transaction
                .execute(
                    "UPDATE yichen_server.pixel_room_asset_uploads
                     SET state = 'expired', updated_at_unix_ms = GREATEST(updated_at_unix_ms, $3)
                     WHERE workspace_id = $1 AND upload_id = $2",
                    &[&context.workspace_id, &upload_id, &to_i64(now_unix_ms)?],
                )
                .map_err(|_| ServerPixelRoomError::database())?;
        }
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::UploadExpired,
        ));
    }
    Ok(row)
}

fn load_upload_asset_id(
    transaction: &mut Transaction<'_>,
    context: &PixelRoomMemberContext,
    upload_id: &str,
) -> Result<String, ServerPixelRoomError> {
    transaction
        .query_opt(
            "SELECT asset_id FROM yichen_server.pixel_room_asset_uploads
             WHERE workspace_id = $1 AND upload_id = $2 AND owner_member_id = $3",
            &[&context.workspace_id, &upload_id, &context.member_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .map(|row| row.get(0))
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::AssetNotFound))
}

fn prune_expired_uploads(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<(), ServerPixelRoomError> {
    transaction
        .execute(
            "UPDATE yichen_server.pixel_room_asset_uploads
             SET state = 'expired', updated_at_unix_ms = GREATEST(updated_at_unix_ms, $2)
             WHERE workspace_id = $1 AND state = 'open' AND expires_at_unix_ms <= $2",
            &[&workspace_id, &to_i64(now_unix_ms)?],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    transaction
        .execute(
            "UPDATE yichen_server.pixel_room_assets asset
             SET state = 'removed', updated_at_unix_ms = GREATEST(asset.updated_at_unix_ms, $2)
             WHERE asset.workspace_id = $1 AND asset.state = 'pending'
               AND EXISTS (
                   SELECT 1 FROM yichen_server.pixel_room_asset_uploads upload
                   WHERE upload.workspace_id = asset.workspace_id
                     AND upload.asset_id = asset.asset_id AND upload.state = 'expired'
               )",
            &[&workspace_id, &to_i64(now_unix_ms)?],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    transaction
        .execute(
            "DELETE FROM yichen_server.pixel_room_asset_upload_chunks chunk
             USING yichen_server.pixel_room_asset_uploads upload
             WHERE upload.workspace_id = $1 AND upload.state = 'expired'
               AND chunk.workspace_id = upload.workspace_id
               AND chunk.upload_id = upload.upload_id",
            &[&workspace_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}

fn load_asset_metadata(
    client: &mut impl GenericClient,
    workspace_id: &str,
    asset_id: &str,
) -> Result<ServerPixelRoomAssetMetadata, ServerPixelRoomError> {
    let row = client
        .query_opt(
            "SELECT owner_member_id, purpose, asset_kind, mime_type, display_name,
                    byte_length, sha256, state, created_at_unix_ms, updated_at_unix_ms
             FROM yichen_server.pixel_room_assets
             WHERE workspace_id = $1 AND asset_id = $2",
            &[&workspace_id, &asset_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::AssetNotFound))?;
    let metadata = ServerPixelRoomAssetMetadata {
        asset_id: asset_id.to_owned(),
        owner_member_id: row.get(0),
        purpose: parse_asset_purpose(row.get::<_, String>(1).as_str())?,
        asset_kind: parse_asset_kind(row.get::<_, String>(2).as_str())?,
        mime_type: row.get(3),
        display_name: row.get(4),
        byte_length: from_i64(row.get(5))?,
        sha256: row.get(6),
        state: parse_asset_state(row.get::<_, String>(7).as_str())?,
        created_at_unix_ms: from_i64(row.get(8))?,
        updated_at_unix_ms: from_i64(row.get(9))?,
    };
    metadata
        .validate()
        .map_err(|_| ServerPixelRoomError::corrupt())?;
    Ok(metadata)
}

fn ensure_asset_readable(
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    asset_id: &str,
) -> Result<(), ServerPixelRoomError> {
    let row = client
        .query_opt(
            "SELECT owner_member_id, purpose, state
             FROM yichen_server.pixel_room_assets
             WHERE workspace_id = $1 AND asset_id = $2",
            &[&context.workspace_id, &asset_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::AssetNotFound))?;
    let owner_member_id: String = row.get(0);
    let purpose: String = row.get(1);
    let state: String = row.get(2);
    if state != "ready" {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::AssetNotFound,
        ));
    }
    if owner_member_id == context.member_id
        || context.is_local_owner
        || purpose == "material"
    {
        return Ok(());
    }
    let referenced = client
        .query_one(
            "SELECT EXISTS (
                SELECT 1 FROM yichen_server.pixel_room_furniture_contents
                WHERE workspace_id = $1 AND state = 'visible'
                  AND payload_json::jsonb ->> 'asset_id' = $2
             )",
            &[&context.workspace_id, &asset_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .get::<_, bool>(0);
    if referenced {
        Ok(())
    } else {
        Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::AssetForbidden,
        ))
    }
}

fn upsert_read_receipt(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    content_id: &str,
    member_id: &str,
    revision: u64,
    updated_at_unix_ms: u64,
) -> Result<(), ServerPixelRoomError> {
    transaction
        .execute(
            "INSERT INTO yichen_server.pixel_room_content_read_receipts (
                workspace_id, content_id, viewer_member_id, read_revision,
                updated_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (content_id, viewer_member_id) DO UPDATE
             SET read_revision = GREATEST(
                    yichen_server.pixel_room_content_read_receipts.read_revision,
                    EXCLUDED.read_revision
                 ),
                 updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
            &[
                &workspace_id,
                &content_id,
                &member_id,
                &to_i64(revision)?,
                &to_i64(updated_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}

fn current_sequence(
    client: &mut impl GenericClient,
    workspace_id: &str,
) -> Result<u64, ServerPixelRoomError> {
    client
        .query_opt(
            "SELECT last_sequence FROM yichen_server.pixel_room_workspace_sequences
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .map(|row| from_i64(row.get(0)))
        .transpose()?
        .ok_or_else(ServerPixelRoomError::corrupt)
}

fn validate_beichen_system_presence_update(
    request: &ServerPixelRoomBeichenPresenceUpdate,
) -> Result<(), ServerPixelRoomError> {
    let workspace_id_valid = request.workspace_id.len() == 32
        && request
            .workspace_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let activity_valid = matches!(
        request.activity,
        ServerPixelRoomPresenceActivity::Idle | ServerPixelRoomPresenceActivity::Status
    );
    let status_valid = request.status_text.chars().count() <= 80
        && !request.status_text.chars().any(char::is_control);
    if !workspace_id_valid || !activity_valid || !status_valid || request.updated_at_unix_ms == 0 {
        return Err(ServerPixelRoomError::invalid());
    }
    Ok(())
}

fn next_sequence(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<u64, ServerPixelRoomError> {
    let sequence: i64 = transaction
        .query_one(
            "UPDATE yichen_server.pixel_room_workspace_sequences
             SET last_sequence = last_sequence + 1
             WHERE workspace_id = $1 RETURNING last_sequence",
            &[&workspace_id],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .get(0);
    from_i64(sequence)
}

fn validate_idempotency(
    idempotency: &IdempotencyContext,
    mutation_id: &str,
    now_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<(), ServerPixelRoomError> {
    validate_idempotency_scope(
        idempotency,
        mutation_id,
        now_unix_ms,
        expires_at_unix_ms,
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
}

fn validate_resource_idempotency(
    idempotency: &IdempotencyContext,
    mutation_id: &str,
    now_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<(), ServerPixelRoomError> {
    validate_idempotency_scope(
        idempotency,
        mutation_id,
        now_unix_ms,
        expires_at_unix_ms,
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
}

fn validate_idempotency_scope(
    idempotency: &IdempotencyContext,
    mutation_id: &str,
    now_unix_ms: u64,
    expires_at_unix_ms: u64,
    expected_scope: &str,
) -> Result<(), ServerPixelRoomError> {
    idempotency
        .validate()
        .map_err(|_| ServerPixelRoomError::invalid())?;
    if idempotency.scope != expected_scope
        || idempotency.key != mutation_id
        || expires_at_unix_ms <= now_unix_ms
    {
        return Err(ServerPixelRoomError::invalid());
    }
    Ok(())
}

fn lock_mutation(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
) -> Result<(), ServerPixelRoomError> {
    let identity = format!("pixel-room:{workspace_id}:{member_id}:{}", idempotency.key);
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&identity],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}

fn lock_member_scope(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    scope: &str,
) -> Result<(), ServerPixelRoomError> {
    let identity = format!("pixel-room-scope:{workspace_id}:{member_id}:{scope}");
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&identity],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}

fn lock_asset_scope(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    asset_id: &str,
) -> Result<(), ServerPixelRoomError> {
    let identity = format!("pixel-room-asset:{workspace_id}:{asset_id}");
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&identity],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}

fn lock_replay_capacity_scope(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    operation: &str,
) -> Result<(), ServerPixelRoomError> {
    let identity = crate::replay::capacity_lock_identity(workspace_id, member_id, operation);
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&identity],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}

fn begin_replay<T: DeserializeOwned>(
    transaction: &mut Transaction<'_>,
    context: &PixelRoomMemberContext,
    idempotency: &IdempotencyContext,
    now_unix_ms: u64,
) -> Result<Option<T>, ServerPixelRoomError> {
    lock_replay_capacity_scope(
        transaction,
        &context.workspace_id,
        &context.member_id,
        &idempotency.scope,
    )?;
    transaction
        .execute(
            "DELETE FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND idempotency_key = $3
               AND expires_at_unix_ms <= $4",
            &[
                &context.workspace_id,
                &context.member_id,
                &idempotency.key,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    transaction
        .execute(
            "DELETE FROM yichen_server.remote_capability_replays WHERE ctid IN (
                SELECT ctid FROM yichen_server.remote_capability_replays
                WHERE expires_at_unix_ms <= $1 ORDER BY expires_at_unix_ms ASC LIMIT $2
             )",
            &[&to_i64(now_unix_ms)?, &REMOTE_CAPABILITY_REPLAY_PRUNE_BATCH],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    if let Some(row) = transaction
        .query_opt(
            "SELECT result_json, request_fingerprint, operation
             FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND idempotency_key = $3",
            &[&context.workspace_id, &context.member_id, &idempotency.key],
        )
        .map_err(|_| ServerPixelRoomError::database())?
    {
        let fingerprint: String = row.get(1);
        let operation: String = row.get(2);
        if fingerprint != idempotency.request_fingerprint || operation != idempotency.scope {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::IdempotencyConflict,
            ));
        }
        return serde_json::from_str::<T>(row.get::<_, String>(0).as_str())
            .map(Some)
            .map_err(|_| ServerPixelRoomError::corrupt());
    }
    let replay_capacity = if idempotency.scope == WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION {
        MAX_REMOTE_RESOURCE_REPLAYS_PER_MEMBER
    } else {
        MAX_REMOTE_CAPABILITY_REPLAYS_PER_MEMBER
    };
    let count: i64 = transaction
        .query_one(
            "SELECT count(*) FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND expires_at_unix_ms > $3
               AND operation = $4",
            &[
                &context.workspace_id,
                &context.member_id,
                &to_i64(now_unix_ms)?,
                &idempotency.scope,
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?
        .get(0);
    if count >= replay_capacity {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::IdempotencyCapacityReached,
        ));
    }
    Ok(None)
}

fn finish_replay<T: Serialize>(
    transaction: &mut Transaction<'_>,
    context: &PixelRoomMemberContext,
    idempotency: &IdempotencyContext,
    result: &T,
    created_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<(), ServerPixelRoomError> {
    let result_json = serde_json::to_string(result).map_err(|_| ServerPixelRoomError::corrupt())?;
    if result_json.len() > WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES {
        return Err(ServerPixelRoomError::invalid());
    }
    transaction
        .execute(
            "INSERT INTO yichen_server.remote_capability_replays (
                workspace_id, member_id, idempotency_key, request_fingerprint,
                operation, result_json, created_at_unix_ms, expires_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &context.workspace_id,
                &context.member_id,
                &idempotency.key,
                &idempotency.request_fingerprint,
                &idempotency.scope,
                &result_json,
                &to_i64(created_at_unix_ms)?,
                &to_i64(expires_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}

const fn content_state_as_str(value: ServerPixelRoomContentState) -> &'static str {
    match value {
        ServerPixelRoomContentState::Visible => "visible",
        ServerPixelRoomContentState::Removed => "removed",
    }
}

fn parse_content_state(value: &str) -> Result<ServerPixelRoomContentState, ServerPixelRoomError> {
    match value {
        "visible" => Ok(ServerPixelRoomContentState::Visible),
        "removed" => Ok(ServerPixelRoomContentState::Removed),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}

const fn asset_purpose_as_str(value: ServerPixelRoomAssetPurpose) -> &'static str {
    match value {
        ServerPixelRoomAssetPurpose::Content => "content",
        ServerPixelRoomAssetPurpose::Material => "material",
    }
}

fn parse_asset_purpose(value: &str) -> Result<ServerPixelRoomAssetPurpose, ServerPixelRoomError> {
    match value {
        "content" => Ok(ServerPixelRoomAssetPurpose::Content),
        "material" => Ok(ServerPixelRoomAssetPurpose::Material),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}

const fn asset_kind_as_str(value: ServerPixelRoomAssetKind) -> &'static str {
    match value {
        ServerPixelRoomAssetKind::Image => "image",
        ServerPixelRoomAssetKind::Audio => "audio",
        ServerPixelRoomAssetKind::Video => "video",
    }
}

fn parse_asset_kind(value: &str) -> Result<ServerPixelRoomAssetKind, ServerPixelRoomError> {
    match value {
        "image" => Ok(ServerPixelRoomAssetKind::Image),
        "audio" => Ok(ServerPixelRoomAssetKind::Audio),
        "video" => Ok(ServerPixelRoomAssetKind::Video),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}

fn parse_asset_state(value: &str) -> Result<ServerPixelRoomAssetState, ServerPixelRoomError> {
    match value {
        "pending" => Ok(ServerPixelRoomAssetState::Pending),
        "ready" => Ok(ServerPixelRoomAssetState::Ready),
        "removed" => Ok(ServerPixelRoomAssetState::Removed),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}

const fn presence_activity_as_str(value: ServerPixelRoomPresenceActivity) -> &'static str {
    match value {
        ServerPixelRoomPresenceActivity::Idle => "idle",
        ServerPixelRoomPresenceActivity::Moving => "moving",
        ServerPixelRoomPresenceActivity::Status => "status",
        ServerPixelRoomPresenceActivity::Furniture => "furniture",
    }
}

fn parse_presence_activity(
    value: &str,
) -> Result<ServerPixelRoomPresenceActivity, ServerPixelRoomError> {
    match value {
        "idle" => Ok(ServerPixelRoomPresenceActivity::Idle),
        "moving" => Ok(ServerPixelRoomPresenceActivity::Moving),
        "status" => Ok(ServerPixelRoomPresenceActivity::Status),
        "furniture" => Ok(ServerPixelRoomPresenceActivity::Furniture),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}

const fn role_kind_as_str(value: ServerRoleKind) -> &'static str {
    match value {
        ServerRoleKind::CoreAdministrator => "core_administrator",
        ServerRoleKind::Administrator => "administrator",
        ServerRoleKind::Member => "member",
        ServerRoleKind::Custom => "custom",
    }
}

fn parse_role_kind(value: &str) -> Result<ServerRoleKind, ServerPixelRoomError> {
    match value {
        "core_administrator" => Ok(ServerRoleKind::CoreAdministrator),
        "administrator" => Ok(ServerRoleKind::Administrator),
        "member" => Ok(ServerRoleKind::Member),
        "custom" => Ok(ServerRoleKind::Custom),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, ServerPixelRoomError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerPixelRoomError::new(ServerPixelRoomErrorKind::CryptoFailed))
}

fn hex(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(ALPHABET[(byte >> 4) as usize] as char);
        output.push(ALPHABET[(byte & 0x0f) as usize] as char);
    }
    output
}

fn to_i64(value: u64) -> Result<i64, ServerPixelRoomError> {
    i64::try_from(value).map_err(|_| ServerPixelRoomError::invalid())
}

fn from_i64(value: i64) -> Result<u64, ServerPixelRoomError> {
    u64::try_from(value).map_err(|_| ServerPixelRoomError::corrupt())
}

fn to_i16(value: u16) -> Result<i16, ServerPixelRoomError> {
    i16::try_from(value).map_err(|_| ServerPixelRoomError::invalid())
}

fn from_i16(value: i16) -> Result<u16, ServerPixelRoomError> {
    u16::try_from(value).map_err(|_| ServerPixelRoomError::corrupt())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPixelRoomErrorKind {
    InvalidInput,
    IdempotencyConflict,
    IdempotencyCapacityReached,
    Unavailable,
    DatabaseFailure,
    NotFound,
    AccessDenied,
    StalePolicy,
    RevisionConflict,
    StructureForbidden,
    ContentForbidden,
    ContentKindNotAllowed,
    FurnitureOccupied,
    AssetNotFound,
    AssetForbidden,
    AssetIntegrityMismatch,
    AssetQuotaExceeded,
    AssetInUse,
    UploadExpired,
    UploadOffsetConflict,
    FutureVersion,
    CorruptRecord,
    CryptoFailed,
}

#[derive(Debug)]
pub struct ServerPixelRoomError {
    kind: ServerPixelRoomErrorKind,
}

impl ServerPixelRoomError {
    const fn new(kind: ServerPixelRoomErrorKind) -> Self {
        Self { kind }
    }

    const fn invalid() -> Self {
        Self::new(ServerPixelRoomErrorKind::InvalidInput)
    }

    const fn unavailable() -> Self {
        Self::new(ServerPixelRoomErrorKind::Unavailable)
    }

    const fn database() -> Self {
        Self::new(ServerPixelRoomErrorKind::DatabaseFailure)
    }

    const fn corrupt() -> Self {
        Self::new(ServerPixelRoomErrorKind::CorruptRecord)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerPixelRoomErrorKind {
        self.kind
    }
}

impl fmt::Display for ServerPixelRoomError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen server pixel room error: {:?}", self.kind)
    }
}

impl Error for ServerPixelRoomError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_pixel_role_labels_cannot_grant_native_owner_powers() {
        for role_kind in [ServerRoleKind::CoreAdministrator, ServerRoleKind::Administrator, ServerRoleKind::Member] {
            let mut context = PixelRoomMemberContext { workspace_id: "a".repeat(32), member_id: "b".repeat(32), display_name: "Member".into(), role_id: "label-only".into(), role_kind, is_local_owner: false };
            assert!(!permissions_for_context(&context).can_moderate);
            assert!(!permissions_for_context(&context).can_edit_structure);
            context.is_local_owner = true;
            assert!(permissions_for_context(&context).can_moderate);
        }
    }

    #[test]
    fn television_accepts_links_but_not_text() {
        assert!(
            ensure_content_allowed(
                "modern.tv_console",
                &ServerPixelRoomContentPayload::Web {
                    url: "https://example.com/video".to_owned(),
                    title: "Video".to_owned(),
                },
            )
            .is_ok()
        );
        assert_eq!(
            ensure_content_allowed(
                "modern.tv_console",
                &ServerPixelRoomContentPayload::Text {
                    text: "not allowed".to_owned(),
                },
            )
            .expect_err("text is rejected")
            .kind(),
            ServerPixelRoomErrorKind::ContentKindNotAllowed
        );
    }

    #[test]
    fn resource_replay_capacity_covers_the_full_member_asset_quota() {
        let chunk_bytes =
            i64::try_from(yichen_contracts::SERVER_PIXEL_ROOM_ASSET_UPLOAD_CHUNK_MAX_BYTES)
                .expect("chunk limit");
        let image_bytes = i64::try_from(yichen_contracts::SERVER_PIXEL_ROOM_IMAGE_ASSET_MAX_BYTES)
            .expect("image limit");
        let chunk_replays = (MAX_ASSET_BYTES_PER_MEMBER + chunk_bytes - 1) / chunk_bytes;
        let image_assets = (MAX_ASSET_BYTES_PER_MEMBER + image_bytes - 1) / image_bytes;
        let control_replays = image_assets * 3;

        assert_eq!(chunk_replays, 23_302);
        assert!(
            MAX_REMOTE_RESOURCE_REPLAYS_PER_MEMBER >= chunk_replays + control_replays,
            "resource replay retention must not undercut the legal 1 GiB member quota"
        );
        assert_eq!(MAX_REMOTE_CAPABILITY_REPLAYS_PER_MEMBER, 4_096);
    }

    #[test]
    fn trusted_beichen_presence_accepts_only_bounded_status_projection() {
        let valid = ServerPixelRoomBeichenPresenceUpdate {
            workspace_id: "ab".repeat(16),
            activity: ServerPixelRoomPresenceActivity::Status,
            status_text: "Working".to_owned(),
            updated_at_unix_ms: 1,
        };
        assert!(validate_beichen_system_presence_update(&valid).is_ok());

        for invalid in [
            ServerPixelRoomBeichenPresenceUpdate {
                workspace_id: "not-a-workspace".to_owned(),
                ..valid.clone()
            },
            ServerPixelRoomBeichenPresenceUpdate {
                activity: ServerPixelRoomPresenceActivity::Moving,
                ..valid.clone()
            },
            ServerPixelRoomBeichenPresenceUpdate {
                status_text: "x".repeat(81),
                ..valid.clone()
            },
            ServerPixelRoomBeichenPresenceUpdate {
                status_text: "line\nbreak".to_owned(),
                ..valid.clone()
            },
            ServerPixelRoomBeichenPresenceUpdate {
                updated_at_unix_ms: 0,
                ..valid.clone()
            },
        ] {
            assert_eq!(
                validate_beichen_system_presence_update(&invalid)
                    .expect_err("invalid system projection")
                    .kind(),
                ServerPixelRoomErrorKind::InvalidInput
            );
        }
    }
}
