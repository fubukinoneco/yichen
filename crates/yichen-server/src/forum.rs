use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::Client;
use serde::{Deserialize, Serialize};
use yichen_contracts::{
    IdempotencyContext, IdempotencyResultOrigin, SERVER_FORUM_MAX_BOARDS,
    SERVER_FORUM_MAX_EXCERPT_CHARS, SERVER_FORUM_MAX_LATEST_POSTS, SERVER_FORUM_MAX_TAGS,
    ServerForumBoard, ServerForumBoardCreateRequest, ServerForumBoardMergeRequest,
    ServerForumBoardRolesSetRequest, ServerForumContentState, ServerForumControlBoard,
    ServerForumLatestPost, ServerForumPost, ServerForumReplyCreateRequest,
    ServerForumResourceQuote, ServerForumSessionRequest, ServerForumSettingsChangeRequest,
    ServerForumTag, ServerForumTagCreateRequest, ServerForumThreadCreateRequest,
    ServerForumThreadSummary, ServerForumTrashReviewRequest, ServerRoleDefinition, ServerRoleKind,
    WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION, WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES,
};
use yichen_identity::IdentityCrypto;

use crate::access_policy::{advance_policy_generation, current_policy_generation, role_is_allowed};

const MAX_REMOTE_CAPABILITY_REPLAYS_PER_MEMBER: i64 = 4_096;
const REMOTE_CAPABILITY_REPLAY_PRUNE_BATCH: i64 = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForumMemberContext {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
    pub role: String,
    pub primary_role_id: String,
    pub display_name: String,
    pub role_label: String,
    pub current_policy_generation: u64,
    pub authorization_active: bool,
}

pub struct PostgresForumStore {
    client: Mutex<Client>,
    crypto: IdentityCrypto,
}

impl PostgresForumStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerForumError> {
        self.client
            .into_inner()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::Unavailable))
    }

    /// Atomically updates the forum runtime switch and its workspace content export.
    /// When `allowed_role_ids` is absent, the existing content roles are preserved.
    pub fn set_enabled_and_content_access(
        &self,
        request: &ServerForumSettingsChangeRequest,
        expected_policy_generation: Option<u64>,
        allowed_role_ids: Option<&[String]>,
    ) -> Result<(), ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        if expected_policy_generation == Some(0)
            || allowed_role_ids.is_some_and(|roles| {
                roles.is_empty() || roles.windows(2).any(|pair| pair[0] >= pair[1])
            })
        {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421101)", &[])
            .map_err(|_| ServerForumError::database())?;
        ensure_owner_can_manage_in_transaction(
            &mut transaction,
            &request.actor.workspace_id,
            &request.actor.actor_person_id,
            &request.actor.actor_device_id,
        )?;
        let current = current_policy_generation(&mut transaction, &request.actor.workspace_id)
            .map_err(|_| ServerForumError::database())?
            .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::NotFound))?;
        if expected_policy_generation.is_some_and(|expected| expected != current) {
            return Err(ServerForumError::new(ServerForumErrorKind::StalePolicy));
        }
        let mut roles = if let Some(roles) = allowed_role_ids {
            roles.to_vec()
        } else if let Some(row) = transaction
            .query_opt(
                "SELECT allowed_role_ids_json FROM yichen_server.visibility_rules
                 WHERE workspace_id = $1 AND target_kind = 'fixed_module'
                   AND target_id = 'server.forum'",
                &[&request.actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?
        {
            serde_json::from_str::<Vec<String>>(row.get(0))
                .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?
        } else {
            transaction
                .query(
                    "SELECT role_id FROM yichen_server.server_roles
                     WHERE workspace_id = $1 ORDER BY role_id ASC",
                    &[&request.actor.workspace_id],
                )
                .map_err(|_| ServerForumError::database())?
                .into_iter()
                .map(|row| row.get(0))
                .collect()
        };
        roles.sort();
        roles.dedup();
        if roles.is_empty() {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        for role_id in &roles {
            if transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.server_roles
                     WHERE workspace_id = $1 AND role_id = $2",
                    &[&request.actor.workspace_id, role_id],
                )
                .map_err(|_| ServerForumError::database())?
                .is_none()
            {
                return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
            }
        }
        let next = current
            .checked_add(1)
            .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::StalePolicy))?;
        let updated_at = to_i64(request.actor.updated_at_unix_ms)?;
        let roles_json = serde_json::to_string(&roles)
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.forum_settings (
                    workspace_id, enabled, updated_at_unix_ms
                 ) VALUES ($1, $2, $3)
                 ON CONFLICT (workspace_id) DO UPDATE
                 SET enabled = EXCLUDED.enabled,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[&request.actor.workspace_id, &request.enabled, &updated_at],
            )
            .map_err(|_| ServerForumError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.workspace_content_exports (
                    workspace_id, content_id, enabled, updated_at_unix_ms,
                    allowed_role_ids_json
                 ) VALUES ($1, 'server.forum', $2, $3, $4)
                 ON CONFLICT (workspace_id, content_id) DO UPDATE
                 SET enabled = EXCLUDED.enabled,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
                     allowed_role_ids_json = EXCLUDED.allowed_role_ids_json",
                &[
                    &request.actor.workspace_id,
                    &request.enabled,
                    &updated_at,
                    &roles_json,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.visibility_rules (
                    workspace_id, target_kind, target_id, allowed_role_ids_json,
                    policy_generation, updated_at_unix_ms
                 ) VALUES ($1, 'fixed_module', 'server.forum', $2, $3, $4)
                 ON CONFLICT (workspace_id, target_kind, target_id) DO UPDATE
                 SET allowed_role_ids_json = EXCLUDED.allowed_role_ids_json,
                     policy_generation = EXCLUDED.policy_generation,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &request.actor.workspace_id,
                    &roles_json,
                    &to_i64(next)?,
                    &updated_at,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        if advance_policy_generation(
            &mut transaction,
            &request.actor.workspace_id,
            current,
            request.actor.updated_at_unix_ms,
        )
        .map_err(|_| ServerForumError::database())?
            != Some(next)
        {
            return Err(ServerForumError::new(ServerForumErrorKind::StalePolicy));
        }
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())
    }

    pub fn create_board(
        &self,
        request: &ServerForumBoardCreateRequest,
    ) -> Result<ServerForumBoard, ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let board_id = random_hex::<16>(&self.crypto)?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        ensure_owner_can_manage_in_transaction(
            &mut transaction,
            &request.actor.workspace_id,
            &request.actor.actor_person_id,
            &request.actor.actor_device_id,
        )?;
        ensure_forum_enabled_in_transaction(&mut transaction, &request.actor.workspace_id)?;
        let visible_board_count: i64 = transaction
            .query_one(
                "SELECT count(*) FROM yichen_server.forum_boards
                 WHERE workspace_id = $1 AND state = 'visible'",
                &[&request.actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?
            .get(0);
        if visible_board_count >= i64::try_from(SERVER_FORUM_MAX_BOARDS).unwrap_or(i64::MAX) {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.forum_boards (
                    board_id, workspace_id, display_name, description, state, sort_order,
                    merged_into_board_id, created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, 'visible', $5, NULL, $6, $7)",
                &[
                    &board_id,
                    &request.actor.workspace_id,
                    &request.display_name,
                    &request.description,
                    &request.sort_order,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        let allowed_roles = transaction
            .query(
                "SELECT role_id FROM yichen_server.server_roles
                 WHERE workspace_id = $1 ORDER BY role_id ASC",
                &[&request.actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?
            .into_iter()
            .map(|row| row.get::<_, String>(0))
            .collect::<Vec<_>>();
        if allowed_roles.is_empty() {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        let allowed_roles_json = serde_json::to_string(&allowed_roles)
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let policy_generation = current_policy_generation_in_transaction(
            &mut transaction,
            &request.actor.workspace_id,
        )?;
        transaction
            .execute(
                "INSERT INTO yichen_server.visibility_rules (
                    workspace_id, target_kind, target_id, allowed_role_ids_json,
                    policy_generation, updated_at_unix_ms
                 ) VALUES ($1, 'forum_board', $2, $3, $4, $5)
                 ON CONFLICT (workspace_id, target_kind, target_id) DO NOTHING",
                &[
                    &request.actor.workspace_id,
                    &board_id,
                    &allowed_roles_json,
                    &to_i64(policy_generation)?,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())?;
        Ok(ServerForumBoard {
            board_id,
            display_name: request.display_name.clone(),
            description: request.description.clone(),
            state: ServerForumContentState::Visible,
            sort_order: request.sort_order,
        })
    }

    pub fn owner_snapshot(
        &self,
        actor: &yichen_contracts::ServerForumAdminActor,
    ) -> Result<
        (
            bool,
            bool,
            Vec<ServerRoleDefinition>,
            Vec<ServerForumControlBoard>,
        ),
        ServerForumError,
    > {
        actor
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421101)", &[])
            .map_err(|_| ServerForumError::database())?;
        ensure_owner_can_manage_in_transaction(
            &mut transaction,
            &actor.workspace_id,
            &actor.actor_person_id,
            &actor.actor_device_id,
        )?;
        let service_enabled = transaction
            .query_opt(
                "SELECT enabled FROM yichen_server.forum_settings WHERE workspace_id = $1",
                &[&actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?
            .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?
            .try_get(0)
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
        let content_enabled = transaction
            .query_opt(
                "SELECT enabled FROM yichen_server.workspace_content_exports
                 WHERE workspace_id = $1 AND content_id = 'server.forum'",
                &[&actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?
            .is_none_or(|row| row.get(0));
        let roles = transaction
            .query(
                "SELECT role_id, display_name, role_kind, role_rank, system_role
                 FROM yichen_server.server_roles
                 WHERE workspace_id = $1 ORDER BY role_id ASC",
                &[&actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?
            .into_iter()
            .map(|row| {
                let rank = row.get::<_, i32>(3);
                let role = ServerRoleDefinition {
                    role_id: row.get(0),
                    display_name: row.get(1),
                    kind: parse_forum_control_role_kind(row.get(2))?,
                    rank: u16::try_from(rank)
                        .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?,
                    system_role: row.get(4),
                };
                role.validate()
                    .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
                Ok(role)
            })
            .collect::<Result<Vec<_>, ServerForumError>>()?;
        if roles.is_empty() {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        let workspace_role_ids = roles
            .iter()
            .map(|role| role.role_id.as_str())
            .collect::<Vec<_>>();
        let rows = transaction
            .query(
                "SELECT b.board_id, b.display_name, b.description, b.state, b.sort_order,
                        v.allowed_role_ids_json
                 FROM yichen_server.forum_boards b
                 LEFT JOIN yichen_server.visibility_rules v
                   ON v.workspace_id = b.workspace_id
                  AND v.target_kind = 'forum_board' AND v.target_id = b.board_id
                 WHERE b.workspace_id = $1 AND b.state = 'visible'
                 ORDER BY b.sort_order ASC, b.board_id ASC",
                &[&actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?;
        let boards = rows
            .into_iter()
            .map(|row| {
                let allowed_role_ids = row
                    .get::<_, Option<String>>(5)
                    .map(|roles_json| {
                        serde_json::from_str::<Vec<String>>(&roles_json)
                            .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))
                    })
                    .transpose()?
                    .unwrap_or_default();
                if allowed_role_ids.iter().any(|role_id| {
                    workspace_role_ids
                        .binary_search_by(|candidate| candidate.cmp(&role_id.as_str()))
                        .is_err()
                }) {
                    return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
                }
                let board = ServerForumControlBoard {
                    board_id: row.get(0),
                    display_name: row.get(1),
                    description: row.get(2),
                    state: parse_content_state(row.get(3))?,
                    sort_order: row.get(4),
                    allowed_role_ids,
                };
                board
                    .validate()
                    .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
                Ok(board)
            })
            .collect::<Result<Vec<_>, ServerForumError>>()?;
        if boards.len() > SERVER_FORUM_MAX_BOARDS {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())?;
        Ok((service_enabled, content_enabled, roles, boards))
    }

    pub fn owner_tags(
        &self,
        actor: &yichen_contracts::ServerForumAdminActor,
    ) -> Result<Vec<ServerForumTag>, ServerForumError> {
        actor
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        ensure_owner_can_manage(
            &mut client,
            &actor.workspace_id,
            &actor.actor_person_id,
            &actor.actor_device_id,
        )?;
        load_tags(&mut *client, &actor.workspace_id)
    }

    pub fn set_board_allowed_roles(
        &self,
        request: &ServerForumBoardRolesSetRequest,
    ) -> Result<(), ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421101)", &[])
            .map_err(|_| ServerForumError::database())?;
        ensure_owner_can_manage_in_transaction(
            &mut transaction,
            &request.actor.workspace_id,
            &request.actor.actor_person_id,
            &request.actor.actor_device_id,
        )?;
        if transaction
            .query_opt(
                "SELECT 1 FROM yichen_server.forum_boards
                 WHERE workspace_id = $1 AND board_id = $2 AND state = 'visible'
                 FOR UPDATE",
                &[&request.actor.workspace_id, &request.board_id],
            )
            .map_err(|_| ServerForumError::database())?
            .is_none()
        {
            return Err(ServerForumError::new(ServerForumErrorKind::NotFound));
        }
        let workspace_roles = transaction
            .query(
                "SELECT role_id FROM yichen_server.server_roles
                 WHERE workspace_id = $1 ORDER BY role_id ASC",
                &[&request.actor.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?
            .into_iter()
            .map(|row| row.get::<_, String>(0))
            .collect::<Vec<_>>();
        if request.allowed_role_ids.iter().any(|role_id| {
            workspace_roles
                .binary_search_by(|candidate| candidate.as_str().cmp(role_id.as_str()))
                .is_err()
        }) {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }
        let current = current_policy_generation(&mut transaction, &request.actor.workspace_id)
            .map_err(|_| ServerForumError::database())?
            .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::NotFound))?;
        let next = current
            .checked_add(1)
            .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::StalePolicy))?;
        let allowed_roles_json = serde_json::to_string(&request.allowed_role_ids)
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.visibility_rules (
                    workspace_id, target_kind, target_id, allowed_role_ids_json,
                    policy_generation, updated_at_unix_ms
                 ) VALUES ($1, 'forum_board', $2, $3, $4, $5)
                 ON CONFLICT (workspace_id, target_kind, target_id) DO UPDATE
                 SET allowed_role_ids_json = EXCLUDED.allowed_role_ids_json,
                     policy_generation = EXCLUDED.policy_generation,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &request.actor.workspace_id,
                    &request.board_id,
                    &allowed_roles_json,
                    &to_i64(next)?,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        if advance_policy_generation(
            &mut transaction,
            &request.actor.workspace_id,
            current,
            request.actor.updated_at_unix_ms,
        )
        .map_err(|_| ServerForumError::database())?
            != Some(next)
        {
            return Err(ServerForumError::new(ServerForumErrorKind::StalePolicy));
        }
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())
    }

    pub fn merge_board(
        &self,
        request: &ServerForumBoardMergeRequest,
    ) -> Result<(), ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        ensure_owner_can_manage_in_transaction(
            &mut transaction,
            &request.actor.workspace_id,
            &request.actor.actor_person_id,
            &request.actor.actor_device_id,
        )?;
        let board_count: i64 = transaction
            .query_one(
                "SELECT count(*) FROM yichen_server.forum_boards
                 WHERE workspace_id = $1 AND state = 'visible'
                   AND board_id IN ($2, $3)",
                &[
                    &request.actor.workspace_id,
                    &request.source_board_id,
                    &request.target_board_id,
                ],
            )
            .map_err(|_| ServerForumError::database())?
            .get(0);
        if board_count != 2 {
            return Err(ServerForumError::new(ServerForumErrorKind::NotFound));
        }
        transaction
            .execute(
                "UPDATE yichen_server.forum_threads
                 SET board_id = $3, updated_at_unix_ms = $4
                 WHERE workspace_id = $1 AND board_id = $2",
                &[
                    &request.actor.workspace_id,
                    &request.source_board_id,
                    &request.target_board_id,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        transaction
            .execute(
                "UPDATE yichen_server.forum_boards
                 SET state = 'removed', merged_into_board_id = $3,
                     updated_at_unix_ms = $4
                 WHERE workspace_id = $1 AND board_id = $2",
                &[
                    &request.actor.workspace_id,
                    &request.source_board_id,
                    &request.target_board_id,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        transaction
            .execute(
                "DELETE FROM yichen_server.visibility_rules
                 WHERE workspace_id = $1 AND target_kind = 'forum_board' AND target_id = $2",
                &[&request.actor.workspace_id, &request.source_board_id],
            )
            .map_err(|_| ServerForumError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())
    }

    pub fn create_tag(
        &self,
        request: &ServerForumTagCreateRequest,
    ) -> Result<ServerForumTag, ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let tag_id = random_hex::<16>(&self.crypto)?;
        let mut client = self.lock_client()?;
        ensure_owner_can_manage(
            &mut client,
            &request.actor.workspace_id,
            &request.actor.actor_person_id,
            &request.actor.actor_device_id,
        )?;
        client
            .execute(
                "INSERT INTO yichen_server.forum_tags (
                    tag_id, workspace_id, label, created_at_unix_ms
                 ) VALUES ($1, $2, $3, $4)",
                &[
                    &tag_id,
                    &request.actor.workspace_id,
                    &request.label,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        Ok(ServerForumTag {
            tag_id,
            label: request.label.clone(),
        })
    }

    pub fn review_trash(
        &self,
        request: &ServerForumTrashReviewRequest,
    ) -> Result<(), ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        ensure_owner_can_manage(
            &mut client,
            &request.actor.workspace_id,
            &request.actor.actor_person_id,
            &request.actor.actor_device_id,
        )?;
        let review_state = if request.confirm_remove {
            "confirmed"
        } else {
            "restored"
        };
        client
            .execute(
                "UPDATE yichen_server.forum_trash
                 SET review_state = $3, reviewed_at_unix_ms = $4
                 WHERE workspace_id = $1 AND trash_id = $2 AND review_state = 'pending'",
                &[
                    &request.actor.workspace_id,
                    &request.trash_id,
                    &review_state,
                    &to_i64(request.actor.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        Ok(())
    }

    pub fn list_boards(
        &self,
        session: &ServerForumSessionRequest,
    ) -> Result<Vec<ServerForumBoard>, ServerForumError> {
        session
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let context = load_member_context(&mut client, session)?;
        if !forum_enabled(&mut client, &session.workspace_id)? {
            return Err(ServerForumError::new(ServerForumErrorKind::ForumDisabled));
        }
        let rows = client
            .query(
                "SELECT board_id, display_name, description, state, sort_order
                 FROM yichen_server.forum_boards
                 WHERE workspace_id = $1 AND state = 'visible'
                 ORDER BY sort_order ASC, board_id ASC",
                &[&session.workspace_id],
            )
            .map_err(|_| ServerForumError::database())?;
        let mut boards = Vec::new();
        for row in rows {
            let board = ServerForumBoard {
                board_id: row.get(0),
                display_name: row.get(1),
                description: row.get(2),
                state: parse_content_state(row.get(3))?,
                sort_order: row.get(4),
            };
            board
                .validate()
                .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
            if board_visible_to_member(&mut client, &context, &board.board_id)? {
                boards.push(board);
            }
        }
        if boards.len() > SERVER_FORUM_MAX_BOARDS {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        Ok(boards)
    }

    pub fn list_tags(
        &self,
        session: &ServerForumSessionRequest,
    ) -> Result<Vec<ServerForumTag>, ServerForumError> {
        session
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        load_member_context(&mut client, session)?;
        if !forum_enabled(&mut client, &session.workspace_id)? {
            return Err(ServerForumError::new(ServerForumErrorKind::ForumDisabled));
        }
        load_tags(&mut *client, &session.workspace_id)
    }

    pub fn latest_posts(
        &self,
        session: &ServerForumSessionRequest,
        limit: u32,
    ) -> Result<Vec<ServerForumLatestPost>, ServerForumError> {
        session
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        if limit == 0 || limit > SERVER_FORUM_MAX_LATEST_POSTS {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        let context = load_member_context(&mut client, session)?;
        if !forum_enabled(&mut client, &session.workspace_id)? {
            return Err(ServerForumError::new(ServerForumErrorKind::ForumDisabled));
        }
        let owner = context.role == "owner" || context.authorization_active;
        let rows = client
            .query(
                "SELECT p.post_id, p.thread_id, t.board_id, t.title,
                        p.author_member_id, p.body_text, p.created_at_unix_ms,
                        m.display_name, m.primary_role_id, r.display_name
                 FROM yichen_server.forum_posts p
                 JOIN yichen_server.forum_threads t
                   ON t.workspace_id = p.workspace_id AND t.thread_id = p.thread_id
                 JOIN yichen_server.forum_boards b
                   ON b.workspace_id = t.workspace_id AND b.board_id = t.board_id
                 JOIN yichen_server.members m
                   ON m.workspace_id = p.workspace_id AND m.member_id = p.author_member_id
                 JOIN yichen_server.server_roles r
                   ON r.workspace_id = m.workspace_id AND r.role_id = m.primary_role_id
                 LEFT JOIN yichen_server.visibility_rules v
                   ON v.workspace_id = t.workspace_id
                  AND v.target_kind = 'forum_board' AND v.target_id = t.board_id
                 WHERE p.workspace_id = $1
                   AND p.state = 'visible' AND t.state = 'visible' AND b.state = 'visible'
                   AND ($2 OR (v.allowed_role_ids_json IS NOT NULL
                               AND v.allowed_role_ids_json::jsonb ? $3))
                 ORDER BY p.created_at_unix_ms DESC, p.post_id DESC
                 LIMIT $4",
                &[
                    &session.workspace_id,
                    &owner,
                    &context.primary_role_id,
                    &i64::from(limit),
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        rows.into_iter()
            .map(|row| {
                let body_text: String = row.get(5);
                let post = ServerForumLatestPost {
                    post_id: row.get(0),
                    thread_id: row.get(1),
                    board_id: row.get(2),
                    thread_title: row.get(3),
                    author_member_id: row.get(4),
                    author_display_name: row.get(7),
                    author_role_id: row.get(8),
                    author_role_label: row.get(9),
                    body_excerpt: body_excerpt(&body_text),
                    created_at_unix_ms: from_i64(row.get(6))?,
                };
                post.validate()
                    .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
                Ok(post)
            })
            .collect()
    }

    pub fn list_threads(
        &self,
        session: &ServerForumSessionRequest,
        board_id: &str,
        before_updated_at_unix_ms: Option<u64>,
        before_thread_id: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<ServerForumThreadSummary>, bool), ServerForumError> {
        session
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        if !is_lower_hex(board_id, 32)
            || limit == 0
            || limit > 50
            || before_updated_at_unix_ms.is_some() != before_thread_id.is_some()
            || before_thread_id.is_some_and(|value| !is_lower_hex(value, 32))
        {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }
        let before = before_updated_at_unix_ms.map(to_i64).transpose()?;
        let mut client = self.lock_client()?;
        let context = load_member_context(&mut client, session)?;
        if !forum_enabled(&mut client, &session.workspace_id)? {
            return Err(ServerForumError::new(ServerForumErrorKind::ForumDisabled));
        }
        ensure_board_visible(&mut client, &context, board_id)?;
        let rows = client
            .query(
                "SELECT t.thread_id, t.board_id, t.title, t.author_member_id, t.state,
                        t.created_at_unix_ms, t.updated_at_unix_ms, t.reply_count,
                        m.display_name, m.primary_role_id, r.display_name
                 FROM yichen_server.forum_threads t
                 JOIN yichen_server.members m
                   ON m.workspace_id = t.workspace_id AND m.member_id = t.author_member_id
                 JOIN yichen_server.server_roles r
                   ON r.workspace_id = m.workspace_id AND r.role_id = m.primary_role_id
                 WHERE t.workspace_id = $1 AND t.board_id = $2 AND t.state = 'visible'
                   AND ($3::bigint IS NULL
                        OR t.updated_at_unix_ms < $3
                        OR (t.updated_at_unix_ms = $3 AND t.thread_id < $4))
                 ORDER BY t.updated_at_unix_ms DESC, t.thread_id DESC
                 LIMIT $5",
                &[
                    &session.workspace_id,
                    &board_id,
                    &before,
                    &before_thread_id,
                    &(i64::from(limit) + 1),
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        let has_more_threads = rows.len() > limit as usize;
        let mut threads = Vec::with_capacity(rows.len().min(limit as usize));
        for row in rows.into_iter().take(limit as usize) {
            let thread_id: String = row.get(0);
            let (tag_ids, tag_labels) =
                thread_tags(&mut *client, &session.workspace_id, &thread_id)?;
            let summary = ServerForumThreadSummary {
                tag_ids,
                tag_labels,
                thread_id,
                board_id: row.get(1),
                title: row.get(2),
                author_member_id: row.get(3),
                author_display_name: row.get(8),
                author_role_id: row.get(9),
                author_role_label: row.get(10),
                state: parse_content_state(row.get(4))?,
                created_at_unix_ms: from_i64(row.get(5))?,
                updated_at_unix_ms: from_i64(row.get(6))?,
                reply_count: from_i64(row.get(7))?,
            };
            summary
                .validate()
                .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
            threads.push(summary);
        }
        Ok((threads, has_more_threads))
    }

    pub fn get_thread(
        &self,
        session: &ServerForumSessionRequest,
        thread_id: &str,
        after_created_at_unix_ms: Option<u64>,
        after_post_id: Option<&str>,
        post_limit: u32,
    ) -> Result<(ServerForumThreadSummary, Vec<ServerForumPost>, bool), ServerForumError> {
        session
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        if !is_lower_hex(thread_id, 32)
            || post_limit == 0
            || post_limit > 10
            || after_created_at_unix_ms.is_some() != after_post_id.is_some()
            || after_post_id.is_some_and(|value| !is_lower_hex(value, 32))
        {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        let after_created_at = after_created_at_unix_ms.map(to_i64).transpose()?;
        let context = load_member_context(&mut client, session)?;
        if !forum_enabled(&mut client, &session.workspace_id)? {
            return Err(ServerForumError::new(ServerForumErrorKind::ForumDisabled));
        }
        let row = client
            .query_opt(
                "SELECT t.thread_id, t.board_id, t.title, t.author_member_id, t.state,
                        t.created_at_unix_ms, t.updated_at_unix_ms, t.reply_count,
                        m.display_name, m.primary_role_id, r.display_name
                 FROM yichen_server.forum_threads t
                 JOIN yichen_server.members m
                   ON m.workspace_id = t.workspace_id AND m.member_id = t.author_member_id
                 JOIN yichen_server.server_roles r
                   ON r.workspace_id = m.workspace_id AND r.role_id = m.primary_role_id
                 WHERE t.workspace_id = $1 AND t.thread_id = $2 AND t.state = 'visible'",
                &[&session.workspace_id, &thread_id],
            )
            .map_err(|_| ServerForumError::database())?
            .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::NotFound))?;
        let board_id: String = row.get(1);
        ensure_board_visible(&mut client, &context, &board_id)?;
        let (tag_ids, tag_labels) = thread_tags(&mut *client, &session.workspace_id, thread_id)?;
        let thread = ServerForumThreadSummary {
            thread_id: row.get(0),
            board_id,
            title: row.get(2),
            author_member_id: row.get(3),
            author_display_name: row.get(8),
            author_role_id: row.get(9),
            author_role_label: row.get(10),
            state: parse_content_state(row.get(4))?,
            created_at_unix_ms: from_i64(row.get(5))?,
            updated_at_unix_ms: from_i64(row.get(6))?,
            reply_count: from_i64(row.get(7))?,
            tag_ids,
            tag_labels,
        };
        thread
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
        let rows = client
            .query(
                "SELECT p.post_id, p.thread_id, p.parent_post_id, p.quote_post_id,
                        p.author_member_id, p.body_text, p.resource_quotes_json, p.state,
                        p.revision, p.created_at_unix_ms, p.edited_at_unix_ms,
                        m.display_name, m.primary_role_id, r.display_name
                 FROM yichen_server.forum_posts p
                 JOIN yichen_server.members m
                   ON m.workspace_id = p.workspace_id AND m.member_id = p.author_member_id
                 JOIN yichen_server.server_roles r
                   ON r.workspace_id = m.workspace_id AND r.role_id = m.primary_role_id
                 WHERE p.workspace_id = $1 AND p.thread_id = $2 AND p.state = 'visible'
                   AND ($3::bigint IS NULL
                        OR p.created_at_unix_ms > $3
                        OR (p.created_at_unix_ms = $3 AND p.post_id > $4))
                 ORDER BY p.created_at_unix_ms ASC, p.post_id ASC
                 LIMIT $5",
                &[
                    &session.workspace_id,
                    &thread_id,
                    &after_created_at,
                    &after_post_id,
                    &(i64::from(post_limit) + 1),
                ],
            )
            .map_err(|_| ServerForumError::database())?;
        let has_more_posts = rows.len() > post_limit as usize;
        let mut posts = Vec::with_capacity(rows.len().min(post_limit as usize));
        for row in rows.into_iter().take(post_limit as usize) {
            let quotes_json: String = row.get(6);
            let post = ServerForumPost {
                post_id: row.get(0),
                thread_id: row.get(1),
                parent_post_id: row.get(2),
                quote_post_id: row.get(3),
                author_member_id: row.get(4),
                author_display_name: row.get(11),
                author_role_id: row.get(12),
                author_role_label: row.get(13),
                body_text: row.get(5),
                resource_quotes: serde_json::from_str(&quotes_json)
                    .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?,
                state: parse_content_state(row.get(7))?,
                revision: from_i64(row.get(8))?,
                created_at_unix_ms: from_i64(row.get(9))?,
                edited_at_unix_ms: row.get::<_, Option<i64>>(10).map(from_i64).transpose()?,
            };
            post.validate()
                .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
            posts.push(post);
        }
        Ok((thread, posts, has_more_posts))
    }

    pub fn create_thread(
        &self,
        request: &ServerForumThreadCreateRequest,
    ) -> Result<(ServerForumThreadSummary, ServerForumPost), ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        let created = create_thread_in_transaction(&self.crypto, &mut transaction, request)?;
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())?;
        Ok(created)
    }

    /// Creates a thread and its durable replay record in one PostgreSQL transaction.
    /// A committed forum mutation can therefore be replayed safely after a process restart.
    pub fn create_thread_idempotent(
        &self,
        request: &ServerForumThreadCreateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (
            (ServerForumThreadSummary, ServerForumPost),
            IdempotencyResultOrigin,
        ),
        ServerForumError,
    > {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        idempotency
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        if idempotency.scope != WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION
            || replay_expires_at_unix_ms <= request.created_at_unix_ms
        {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }

        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        let lock_identity = format!(
            "{}:{}:{}",
            request.session.workspace_id, request.session.member_id, idempotency.key
        );
        crate::authorization::authorization_active(&mut transaction, &request.session.workspace_id).map_err(|_| ServerForumError::database())?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&lock_identity],
            )
            .map_err(|_| ServerForumError::database())?;
        let member_context =
            load_member_context_in_transaction(&mut transaction, &request.session)?;
        ensure_forum_enabled_in_transaction(&mut transaction, &request.session.workspace_id)?;
        ensure_board_visible_in_transaction(&mut transaction, &member_context, &request.board_id)?;
        prune_replays_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
            request.created_at_unix_ms,
        )?;
        if let Some(row) = load_replay_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )? {
            let replay_json: String = row.get(0);
            let replay: ForumThreadCreateReplay = serde_json::from_str(&replay_json)
                .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
            let (_, tag_labels) = thread_tags(
                &mut transaction,
                &request.session.workspace_id,
                &replay.thread_id,
            )?;
            let replayed = replay.result_for(request, &member_context, tag_labels)?;
            transaction
                .commit()
                .map_err(|_| ServerForumError::database())?;
            return Ok((replayed, IdempotencyResultOrigin::Reused));
        }

        ensure_replay_capacity_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            request.created_at_unix_ms,
        )?;
        let (thread, first_post) =
            create_thread_in_transaction(&self.crypto, &mut transaction, request)?;
        let replay = ForumThreadCreateReplay {
            thread_id: thread.thread_id.clone(),
            first_post_id: first_post.post_id.clone(),
            created_at_unix_ms: thread.created_at_unix_ms,
        };
        let result_json = serde_json::to_string(&replay)
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
        insert_replay_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
            &result_json,
            request.created_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())?;
        Ok(((thread, first_post), IdempotencyResultOrigin::Executed))
    }

    pub fn reply(
        &self,
        request: &ServerForumReplyCreateRequest,
    ) -> Result<ServerForumPost, ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        let post = create_reply_in_transaction(&self.crypto, &mut transaction, request)?;
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())?;
        Ok(post)
    }

    /// Creates a reply and its durable replay record in one PostgreSQL transaction.
    pub fn reply_idempotent(
        &self,
        request: &ServerForumReplyCreateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerForumPost, IdempotencyResultOrigin), ServerForumError> {
        request
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        idempotency
            .validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))?;
        if idempotency.scope != WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION
            || replay_expires_at_unix_ms <= request.created_at_unix_ms
        {
            return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
        }

        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerForumError::database())?;
        let lock_identity = format!(
            "{}:{}:{}",
            request.session.workspace_id, request.session.member_id, idempotency.key
        );
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&lock_identity],
            )
            .map_err(|_| ServerForumError::database())?;
        let context = load_member_context_in_transaction(&mut transaction, &request.session)?;
        ensure_forum_enabled_in_transaction(&mut transaction, &request.session.workspace_id)?;
        let board_id = thread_board_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.thread_id,
        )?;
        ensure_board_visible_in_transaction(&mut transaction, &context, &board_id)?;
        prune_replays_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
            request.created_at_unix_ms,
        )?;

        if let Some(row) = load_replay_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )? {
            let replay_json: String = row.get(0);
            let replay: ForumReplyCreateReplay = serde_json::from_str(&replay_json)
                .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
            let post = replay.result_for(request, &context)?;
            transaction
                .commit()
                .map_err(|_| ServerForumError::database())?;
            return Ok((post, IdempotencyResultOrigin::Reused));
        }
        ensure_replay_capacity_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            request.created_at_unix_ms,
        )?;
        let post = create_reply_in_transaction(&self.crypto, &mut transaction, request)?;
        let replay = ForumReplyCreateReplay {
            post_id: post.post_id.clone(),
            created_at_unix_ms: post.created_at_unix_ms,
        };
        let result_json = serde_json::to_string(&replay)
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
        insert_replay_in_transaction(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
            &result_json,
            request.created_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerForumError::database())?;
        Ok((post, IdempotencyResultOrigin::Executed))
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerForumError> {
        self.client
            .lock()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::Unavailable))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumThreadCreateReplay {
    thread_id: String,
    first_post_id: String,
    created_at_unix_ms: u64,
}

impl ForumThreadCreateReplay {
    fn result_for(
        &self,
        request: &ServerForumThreadCreateRequest,
        context: &ForumMemberContext,
        tag_labels: Vec<String>,
    ) -> Result<(ServerForumThreadSummary, ServerForumPost), ServerForumError> {
        if self.thread_id.len() != 32
            || self.first_post_id.len() != 32
            || !self.thread_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !self
                .first_post_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || self.created_at_unix_ms == 0
        {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        let result = (
            ServerForumThreadSummary {
                thread_id: self.thread_id.clone(),
                board_id: request.board_id.clone(),
                title: request.title.clone(),
                author_member_id: request.session.member_id.clone(),
                author_display_name: context.display_name.clone(),
                author_role_id: context.primary_role_id.clone(),
                author_role_label: context.role_label.clone(),
                state: ServerForumContentState::Visible,
                created_at_unix_ms: self.created_at_unix_ms,
                updated_at_unix_ms: self.created_at_unix_ms,
                reply_count: 0,
                tag_ids: request.tag_ids.clone(),
                tag_labels,
            },
            ServerForumPost {
                post_id: self.first_post_id.clone(),
                thread_id: self.thread_id.clone(),
                parent_post_id: None,
                quote_post_id: None,
                author_member_id: request.session.member_id.clone(),
                author_display_name: context.display_name.clone(),
                author_role_id: context.primary_role_id.clone(),
                author_role_label: context.role_label.clone(),
                body_text: request.body_text.clone(),
                resource_quotes: request.resource_quotes.clone(),
                state: ServerForumContentState::Visible,
                revision: 1,
                created_at_unix_ms: self.created_at_unix_ms,
                edited_at_unix_ms: None,
            },
        );
        result
            .0
            .validate()
            .and_then(|_| result.1.validate())
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
        Ok(result)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumReplyCreateReplay {
    post_id: String,
    created_at_unix_ms: u64,
}

impl ForumReplyCreateReplay {
    fn result_for(
        &self,
        request: &ServerForumReplyCreateRequest,
        context: &ForumMemberContext,
    ) -> Result<ServerForumPost, ServerForumError> {
        if !is_lower_hex(&self.post_id, 32) || self.created_at_unix_ms == 0 {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        let post = ServerForumPost {
            post_id: self.post_id.clone(),
            thread_id: request.thread_id.clone(),
            parent_post_id: request.parent_post_id.clone(),
            quote_post_id: request.quote_post_id.clone(),
            author_member_id: request.session.member_id.clone(),
            author_display_name: context.display_name.clone(),
            author_role_id: context.primary_role_id.clone(),
            author_role_label: context.role_label.clone(),
            body_text: request.body_text.clone(),
            resource_quotes: request.resource_quotes.clone(),
            state: ServerForumContentState::Visible,
            revision: 1,
            created_at_unix_ms: self.created_at_unix_ms,
            edited_at_unix_ms: None,
        };
        post.validate()
            .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
        Ok(post)
    }
}

fn create_reply_in_transaction(
    crypto: &IdentityCrypto,
    transaction: &mut postgres::Transaction<'_>,
    request: &ServerForumReplyCreateRequest,
) -> Result<ServerForumPost, ServerForumError> {
    let context = load_member_context_in_transaction(transaction, &request.session)?;
    ensure_forum_enabled_in_transaction(transaction, &request.session.workspace_id)?;
    let board_id = thread_board_in_transaction(
        transaction,
        &request.session.workspace_id,
        &request.thread_id,
    )?;
    ensure_board_visible_in_transaction(transaction, &context, &board_id)?;
    ensure_reply_reference_in_thread(
        transaction,
        &request.session.workspace_id,
        &request.thread_id,
        request.parent_post_id.as_deref(),
    )?;
    ensure_reply_reference_in_thread(
        transaction,
        &request.session.workspace_id,
        &request.thread_id,
        request.quote_post_id.as_deref(),
    )?;
    let post_id = random_hex::<16>(crypto)?;
    let quotes_json = resource_quotes_json(&request.resource_quotes)?;
    transaction
        .execute(
            "INSERT INTO yichen_server.forum_posts (
                post_id, workspace_id, thread_id, parent_post_id, quote_post_id,
                author_member_id, body_text, resource_quotes_json, state, revision,
                created_at_unix_ms, edited_at_unix_ms, deleted_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'visible', 1, $9, NULL, NULL)",
            &[
                &post_id,
                &request.session.workspace_id,
                &request.thread_id,
                &request.parent_post_id,
                &request.quote_post_id,
                &request.session.member_id,
                &request.body_text,
                &quotes_json,
                &to_i64(request.created_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerForumError::database())?;
    let updated = transaction
        .execute(
            "UPDATE yichen_server.forum_threads
             SET updated_at_unix_ms = $3, last_reply_at_unix_ms = $3,
                 reply_count = reply_count + 1
             WHERE workspace_id = $1 AND thread_id = $2 AND state = 'visible'",
            &[
                &request.session.workspace_id,
                &request.thread_id,
                &to_i64(request.created_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerForumError::database())?;
    if updated != 1 {
        return Err(ServerForumError::new(ServerForumErrorKind::NotFound));
    }
    Ok(ServerForumPost {
        post_id,
        thread_id: request.thread_id.clone(),
        parent_post_id: request.parent_post_id.clone(),
        quote_post_id: request.quote_post_id.clone(),
        author_member_id: request.session.member_id.clone(),
        author_display_name: context.display_name.clone(),
        author_role_id: context.primary_role_id.clone(),
        author_role_label: context.role_label.clone(),
        body_text: request.body_text.clone(),
        resource_quotes: request.resource_quotes.clone(),
        state: ServerForumContentState::Visible,
        revision: 1,
        created_at_unix_ms: request.created_at_unix_ms,
        edited_at_unix_ms: None,
    })
}

fn ensure_reply_reference_in_thread(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    thread_id: &str,
    post_id: Option<&str>,
) -> Result<(), ServerForumError> {
    let Some(post_id) = post_id else {
        return Ok(());
    };
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM yichen_server.forum_posts
             WHERE workspace_id = $1 AND thread_id = $2 AND post_id = $3
               AND state = 'visible'",
            &[&workspace_id, &thread_id, &post_id],
        )
        .map_err(|_| ServerForumError::database())?;
    if exists.is_some() {
        Ok(())
    } else {
        Err(ServerForumError::new(ServerForumErrorKind::NotFound))
    }
}

fn prune_replays_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
    now_unix_ms: u64,
) -> Result<(), ServerForumError> {
    let capacity_lock =
        crate::replay::capacity_lock_identity(workspace_id, member_id, &idempotency.scope);
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&capacity_lock],
        )
        .map_err(|_| ServerForumError::database())?;
    transaction
        .execute(
            "DELETE FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND idempotency_key = $3
               AND expires_at_unix_ms <= $4",
            &[
                &workspace_id,
                &member_id,
                &idempotency.key,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| ServerForumError::database())?;
    transaction
        .execute(
            "DELETE FROM yichen_server.remote_capability_replays
             WHERE ctid IN (
                SELECT ctid FROM yichen_server.remote_capability_replays
                WHERE expires_at_unix_ms <= $1
                ORDER BY expires_at_unix_ms ASC
                LIMIT $2
             )",
            &[&to_i64(now_unix_ms)?, &REMOTE_CAPABILITY_REPLAY_PRUNE_BATCH],
        )
        .map_err(|_| ServerForumError::database())?;
    Ok(())
}

fn load_replay_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
) -> Result<Option<postgres::Row>, ServerForumError> {
    let row = transaction
        .query_opt(
            "SELECT result_json, request_fingerprint, operation
             FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND idempotency_key = $3",
            &[&workspace_id, &member_id, &idempotency.key],
        )
        .map_err(|_| ServerForumError::database())?;
    if let Some(row) = &row {
        let fingerprint: String = row.get(1);
        let operation: String = row.get(2);
        if fingerprint != idempotency.request_fingerprint || operation != idempotency.scope {
            return Err(ServerForumError::new(
                ServerForumErrorKind::IdempotencyConflict,
            ));
        }
    }
    Ok(row)
}

fn ensure_replay_capacity_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    now_unix_ms: u64,
) -> Result<(), ServerForumError> {
    let replay_count: i64 = transaction
        .query_one(
            "SELECT count(*) FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND expires_at_unix_ms > $3
               AND operation = $4",
            &[
                &workspace_id,
                &member_id,
                &to_i64(now_unix_ms)?,
                &WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            ],
        )
        .map_err(|_| ServerForumError::database())?
        .get(0);
    if replay_count >= MAX_REMOTE_CAPABILITY_REPLAYS_PER_MEMBER {
        Err(ServerForumError::new(
            ServerForumErrorKind::IdempotencyCapacityReached,
        ))
    } else {
        Ok(())
    }
}

fn insert_replay_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
    result_json: &str,
    created_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<(), ServerForumError> {
    if result_json.len() > WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES {
        return Err(ServerForumError::new(ServerForumErrorKind::InvalidInput));
    }
    transaction
        .execute(
            "INSERT INTO yichen_server.remote_capability_replays (
                workspace_id, member_id, idempotency_key, request_fingerprint,
                operation, result_json, created_at_unix_ms, expires_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &workspace_id,
                &member_id,
                &idempotency.key,
                &idempotency.request_fingerprint,
                &idempotency.scope,
                &result_json,
                &to_i64(created_at_unix_ms)?,
                &to_i64(expires_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerForumError::database())?;
    Ok(())
}

fn create_thread_in_transaction(
    crypto: &IdentityCrypto,
    transaction: &mut postgres::Transaction<'_>,
    request: &ServerForumThreadCreateRequest,
) -> Result<(ServerForumThreadSummary, ServerForumPost), ServerForumError> {
    let context = load_member_context_in_transaction(transaction, &request.session)?;
    ensure_forum_enabled_in_transaction(transaction, &request.session.workspace_id)?;
    ensure_board_visible_in_transaction(transaction, &context, &request.board_id)?;
    let thread_id = random_hex::<16>(crypto)?;
    let post_id = random_hex::<16>(crypto)?;
    let quotes_json = resource_quotes_json(&request.resource_quotes)?;
    transaction
        .execute(
            "INSERT INTO yichen_server.forum_threads (
                thread_id, workspace_id, board_id, author_member_id, title, state,
                created_at_unix_ms, updated_at_unix_ms, last_reply_at_unix_ms, reply_count
             ) VALUES ($1, $2, $3, $4, $5, 'visible', $6, $7, $8, 0)",
            &[
                &thread_id,
                &request.session.workspace_id,
                &request.board_id,
                &request.session.member_id,
                &request.title,
                &to_i64(request.created_at_unix_ms)?,
                &to_i64(request.created_at_unix_ms)?,
                &to_i64(request.created_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerForumError::database())?;
    insert_thread_tags(
        transaction,
        &request.session.workspace_id,
        &thread_id,
        &request.tag_ids,
    )?;
    let (_, tag_labels) = thread_tags(transaction, &request.session.workspace_id, &thread_id)?;
    transaction
        .execute(
            "INSERT INTO yichen_server.forum_posts (
                post_id, workspace_id, thread_id, parent_post_id, quote_post_id,
                author_member_id, body_text, resource_quotes_json, state, revision,
                created_at_unix_ms, edited_at_unix_ms, deleted_at_unix_ms
             ) VALUES ($1, $2, $3, NULL, NULL, $4, $5, $6, 'visible', 1, $7, NULL, NULL)",
            &[
                &post_id,
                &request.session.workspace_id,
                &thread_id,
                &request.session.member_id,
                &request.body_text,
                &quotes_json,
                &to_i64(request.created_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerForumError::database())?;
    Ok((
        ServerForumThreadSummary {
            thread_id: thread_id.clone(),
            board_id: request.board_id.clone(),
            title: request.title.clone(),
            author_member_id: request.session.member_id.clone(),
            author_display_name: context.display_name.clone(),
            author_role_id: context.primary_role_id.clone(),
            author_role_label: context.role_label.clone(),
            state: ServerForumContentState::Visible,
            created_at_unix_ms: request.created_at_unix_ms,
            updated_at_unix_ms: request.created_at_unix_ms,
            reply_count: 0,
            tag_ids: request.tag_ids.clone(),
            tag_labels,
        },
        ServerForumPost {
            post_id,
            thread_id,
            parent_post_id: None,
            quote_post_id: None,
            author_member_id: request.session.member_id.clone(),
            author_display_name: context.display_name.clone(),
            author_role_id: context.primary_role_id.clone(),
            author_role_label: context.role_label.clone(),
            body_text: request.body_text.clone(),
            resource_quotes: request.resource_quotes.clone(),
            state: ServerForumContentState::Visible,
            revision: 1,
            created_at_unix_ms: request.created_at_unix_ms,
            edited_at_unix_ms: None,
        },
    ))
}

fn load_member_context(
    client: &mut Client,
    session: &ServerForumSessionRequest,
) -> Result<ForumMemberContext, ServerForumError> {
    let mut transaction = client
        .transaction()
        .map_err(|_| ServerForumError::database())?;
    let context = load_member_context_in_transaction(&mut transaction, session)?;
    transaction
        .commit()
        .map_err(|_| ServerForumError::database())?;
    Ok(context)
}

fn load_legacy_member_context<C: postgres::GenericClient>(
    client: &mut C,
    session: &ServerForumSessionRequest,
) -> Result<ForumMemberContext, ServerForumError> {
    let row = client
        .query_opt(
            "SELECT s.policy_generation, s.state, m.role, m.status, m.primary_role_id,
                    p.policy_generation, m.display_name, r.display_name
             FROM yichen_server.short_sessions s
             JOIN yichen_server.members m
               ON m.workspace_id = s.workspace_id AND m.member_id = s.member_id
             JOIN yichen_server.server_roles r
               ON r.workspace_id = m.workspace_id AND r.role_id = m.primary_role_id
             JOIN yichen_server.policy_state p
               ON p.workspace_id = s.workspace_id
             WHERE s.workspace_id = $1 AND s.session_id = $2 AND s.member_id = $3",
            &[
                &session.workspace_id,
                &session.session_id,
                &session.member_id,
            ],
        )
        .map_err(|_| ServerForumError::database())?
        .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::NotFound))?;
    context_from_row(session, &row)
}

fn ensure_owner_can_manage(
    client: &mut Client,
    workspace_id: &str,
    actor_person_id: &str,
    actor_device_id: &str,
) -> Result<(), ServerForumError> {
    let exists = client
        .query_opt(
            "SELECT 1 FROM yichen_server.owners
             WHERE workspace_id = $1 AND person_id = $2 AND device_id = $3",
            &[&workspace_id, &actor_person_id, &actor_device_id],
        )
        .map_err(|_| ServerForumError::database())?;
    if exists.is_some() {
        Ok(())
    } else {
        Err(ServerForumError::new(ServerForumErrorKind::AccessDenied))
    }
}

fn ensure_owner_can_manage_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    actor_person_id: &str,
    actor_device_id: &str,
) -> Result<(), ServerForumError> {
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM yichen_server.owners
             WHERE workspace_id = $1 AND person_id = $2 AND device_id = $3",
            &[&workspace_id, &actor_person_id, &actor_device_id],
        )
        .map_err(|_| ServerForumError::database())?;
    if exists.is_some() {
        Ok(())
    } else {
        Err(ServerForumError::new(ServerForumErrorKind::AccessDenied))
    }
}

fn load_member_context_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    session: &ServerForumSessionRequest,
) -> Result<ForumMemberContext, ServerForumError> {
    let active = crate::authorization::authorization_active(transaction, &session.workspace_id)
        .map_err(|_| ServerForumError::database())?;
    let mut context = load_legacy_member_context(transaction, session)?;
    if active && context.role != "owner" {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| ServerForumError::database())?
            .as_millis();
        let member = crate::authorization::shared_authorization_if_active(
            transaction,
            &session.workspace_id,
            &session.session_id,
            crate::authorization::SharedAuthorizationRequirement::Baseline(
                crate::authorization::ServerSharedBaseline::ForumUse,
            ),
            u64::try_from(now).map_err(|_| ServerForumError::database())?,
        )
        .map_err(|_| ServerForumError::new(ServerForumErrorKind::AccessDenied))?
        .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::AccessDenied))?;
        if member.member_id != session.member_id {
            return Err(ServerForumError::new(ServerForumErrorKind::AccessDenied));
        }
    }
    context.authorization_active = active;
    Ok(context)
}

fn current_policy_generation_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
) -> Result<u64, ServerForumError> {
    let row = transaction
        .query_opt(
            "SELECT policy_generation
             FROM yichen_server.policy_state
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerForumError::database())?
        .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::NotFound))?;
    from_i64(row.get(0))
}

fn context_from_row(
    session: &ServerForumSessionRequest,
    row: &postgres::Row,
) -> Result<ForumMemberContext, ServerForumError> {
    let session_generation = from_i64(row.get(0))?;
    let session_state: String = row.get(1);
    let role: String = row.get(2);
    let member_status: String = row.get(3);
    let primary_role_id: String = row.get(4);
    let current_policy_generation = from_i64(row.get(5))?;
    let display_name = row.get(6);
    let role_label = row.get(7);
    if session_state != "active" || member_status != "active" {
        return Err(ServerForumError::new(ServerForumErrorKind::AccessDenied));
    }
    if session_generation != session.session_policy_generation
        || current_policy_generation != session.session_policy_generation
    {
        return Err(ServerForumError::new(ServerForumErrorKind::StalePolicy));
    }
    Ok(ForumMemberContext {
        workspace_id: session.workspace_id.clone(),
        session_id: session.session_id.clone(),
        member_id: session.member_id.clone(),
        role,
        primary_role_id,
        display_name,
        role_label,
        current_policy_generation,
        authorization_active: false,
    })
}

fn forum_enabled(client: &mut Client, workspace_id: &str) -> Result<bool, ServerForumError> {
    let row = client
        .query_opt(
            "SELECT enabled FROM yichen_server.forum_settings WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerForumError::database())?;
    row.ok_or_else(|| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?
        .try_get(0)
        .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))
}

fn ensure_forum_enabled_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
) -> Result<(), ServerForumError> {
    let row = transaction
        .query_opt(
            "SELECT enabled FROM yichen_server.forum_settings WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerForumError::database())?;
    let enabled = row
        .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?
        .try_get(0)
        .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
    if enabled {
        Ok(())
    } else {
        Err(ServerForumError::new(ServerForumErrorKind::ForumDisabled))
    }
}

fn load_tags<C: postgres::GenericClient>(
    client: &mut C,
    workspace_id: &str,
) -> Result<Vec<ServerForumTag>, ServerForumError> {
    let rows = client
        .query(
            "SELECT tag_id, label
             FROM yichen_server.forum_tags
             WHERE workspace_id = $1
             ORDER BY tag_id ASC
             LIMIT $2",
            &[
                &workspace_id,
                &(i64::try_from(SERVER_FORUM_MAX_TAGS).unwrap_or(i64::MAX) + 1),
            ],
        )
        .map_err(|_| ServerForumError::database())?;
    if rows.len() > SERVER_FORUM_MAX_TAGS {
        return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
    }
    rows.into_iter()
        .map(|row| {
            let tag = ServerForumTag {
                tag_id: row.get(0),
                label: row.get(1),
            };
            tag.validate()
                .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
            Ok(tag)
        })
        .collect()
}

fn board_visible_to_member(
    client: &mut Client,
    context: &ForumMemberContext,
    board_id: &str,
) -> Result<bool, ServerForumError> {
    if context.role == "owner" || context.authorization_active {
        return Ok(true);
    }
    let row = client
        .query_opt(
            "SELECT allowed_role_ids_json
             FROM yichen_server.visibility_rules
             WHERE workspace_id = $1 AND target_kind = 'forum_board' AND target_id = $2",
            &[&context.workspace_id, &board_id],
        )
        .map_err(|_| ServerForumError::database())?;
    let Some(row) = row else {
        return Ok(false);
    };
    let allowed_role_ids: Vec<String> = serde_json::from_str(row.get(0))
        .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
    Ok(role_is_allowed(&context.primary_role_id, &allowed_role_ids))
}

fn ensure_board_visible(
    client: &mut Client,
    context: &ForumMemberContext,
    board_id: &str,
) -> Result<(), ServerForumError> {
    let exists = client
        .query_opt(
            "SELECT 1 FROM yichen_server.forum_boards
             WHERE workspace_id = $1 AND board_id = $2 AND state = 'visible'",
            &[&context.workspace_id, &board_id],
        )
        .map_err(|_| ServerForumError::database())?;
    if exists.is_none() {
        return Err(ServerForumError::new(ServerForumErrorKind::NotFound));
    }
    if board_visible_to_member(client, context, board_id)? {
        Ok(())
    } else {
        Err(ServerForumError::new(ServerForumErrorKind::AccessDenied))
    }
}

fn thread_tags<C: postgres::GenericClient>(
    client: &mut C,
    workspace_id: &str,
    thread_id: &str,
) -> Result<(Vec<String>, Vec<String>), ServerForumError> {
    let rows = client
        .query(
            "SELECT tt.tag_id, t.label
             FROM yichen_server.forum_thread_tags tt
             JOIN yichen_server.forum_tags t
               ON t.workspace_id = tt.workspace_id AND t.tag_id = tt.tag_id
             WHERE tt.workspace_id = $1 AND tt.thread_id = $2
             ORDER BY tt.tag_id ASC",
            &[&workspace_id, &thread_id],
        )
        .map_err(|_| ServerForumError::database())?;
    let mut ids = Vec::with_capacity(rows.len());
    let mut labels = Vec::with_capacity(rows.len());
    for row in rows {
        let tag_id: String = row.get(0);
        let label: String = row.get(1);
        if !is_lower_hex(&tag_id, 32)
            || label.is_empty()
            || label.chars().count() > 32
            || label.chars().any(char::is_control)
        {
            return Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord));
        }
        ids.push(tag_id);
        labels.push(label);
    }
    Ok((ids, labels))
}

fn ensure_board_visible_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    context: &ForumMemberContext,
    board_id: &str,
) -> Result<(), ServerForumError> {
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM yichen_server.forum_boards
             WHERE workspace_id = $1 AND board_id = $2 AND state = 'visible'",
            &[&context.workspace_id, &board_id],
        )
        .map_err(|_| ServerForumError::database())?;
    if exists.is_none() {
        return Err(ServerForumError::new(ServerForumErrorKind::NotFound));
    }
    if context.role == "owner" || context.authorization_active {
        return Ok(());
    }
    let row = transaction
        .query_opt(
            "SELECT allowed_role_ids_json
             FROM yichen_server.visibility_rules
             WHERE workspace_id = $1 AND target_kind = 'forum_board' AND target_id = $2",
            &[&context.workspace_id, &board_id],
        )
        .map_err(|_| ServerForumError::database())?
        .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::AccessDenied))?;
    let allowed_role_ids: Vec<String> = serde_json::from_str(row.get(0))
        .map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))?;
    if role_is_allowed(&context.primary_role_id, &allowed_role_ids) {
        Ok(())
    } else {
        Err(ServerForumError::new(ServerForumErrorKind::AccessDenied))
    }
}

fn thread_board_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    thread_id: &str,
) -> Result<String, ServerForumError> {
    transaction
        .query_opt(
            "SELECT board_id
             FROM yichen_server.forum_threads
             WHERE workspace_id = $1 AND thread_id = $2 AND state = 'visible'",
            &[&workspace_id, &thread_id],
        )
        .map_err(|_| ServerForumError::database())?
        .map(|row| row.get(0))
        .ok_or_else(|| ServerForumError::new(ServerForumErrorKind::NotFound))
}

fn insert_thread_tags(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    thread_id: &str,
    tag_ids: &[String],
) -> Result<(), ServerForumError> {
    for tag_id in tag_ids {
        let inserted = transaction
            .execute(
                "INSERT INTO yichen_server.forum_thread_tags (workspace_id, thread_id, tag_id)
                 SELECT $1, $2, tag_id
                 FROM yichen_server.forum_tags
                 WHERE workspace_id = $1 AND tag_id = $3
                 ON CONFLICT (thread_id, tag_id) DO NOTHING",
                &[&workspace_id, &thread_id, tag_id],
            )
            .map_err(|_| ServerForumError::database())?;
        if inserted != 1 {
            return Err(ServerForumError::new(ServerForumErrorKind::NotFound));
        }
    }
    Ok(())
}

fn resource_quotes_json(quotes: &[ServerForumResourceQuote]) -> Result<String, ServerForumError> {
    serde_json::to_string(quotes)
        .map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))
}

fn body_excerpt(body_text: &str) -> String {
    if body_text.chars().count() <= SERVER_FORUM_MAX_EXCERPT_CHARS {
        return body_text.to_owned();
    }
    let content_chars = SERVER_FORUM_MAX_EXCERPT_CHARS.saturating_sub(3);
    let mut excerpt = body_text.chars().take(content_chars).collect::<String>();
    excerpt.push_str("...");
    excerpt
}

fn parse_content_state(value: &str) -> Result<ServerForumContentState, ServerForumError> {
    match value {
        "visible" => Ok(ServerForumContentState::Visible),
        "deleted_pending_review" => Ok(ServerForumContentState::DeletedPendingReview),
        "removed" => Ok(ServerForumContentState::Removed),
        _ => Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord)),
    }
}

fn parse_forum_control_role_kind(value: &str) -> Result<ServerRoleKind, ServerForumError> {
    match value {
        "core_administrator" => Ok(ServerRoleKind::CoreAdministrator),
        "administrator" => Ok(ServerRoleKind::Administrator),
        "member" => Ok(ServerRoleKind::Member),
        "custom" => Ok(ServerRoleKind::Custom),
        _ => Err(ServerForumError::new(ServerForumErrorKind::CorruptRecord)),
    }
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, ServerForumError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerForumError::new(ServerForumErrorKind::CryptoFailed))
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

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && !value.bytes().all(|byte| byte == b'0')
}

fn to_i64(value: u64) -> Result<i64, ServerForumError> {
    i64::try_from(value).map_err(|_| ServerForumError::new(ServerForumErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ServerForumError> {
    u64::try_from(value).map_err(|_| ServerForumError::new(ServerForumErrorKind::CorruptRecord))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerForumErrorKind {
    InvalidInput,
    IdempotencyConflict,
    IdempotencyCapacityReached,
    Unavailable,
    DatabaseFailure,
    NotFound,
    AccessDenied,
    StalePolicy,
    ForumDisabled,
    CorruptRecord,
    CryptoFailed,
}

#[derive(Debug)]
pub struct ServerForumError {
    kind: ServerForumErrorKind,
}

impl ServerForumError {
    const fn new(kind: ServerForumErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerForumErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerForumErrorKind {
        self.kind
    }
}

impl fmt::Display for ServerForumError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen server forum error: {:?}", self.kind)
    }
}

impl Error for ServerForumError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_state_storage_names_match_contract() {
        assert_eq!(
            parse_content_state("deleted_pending_review").expect("state"),
            ServerForumContentState::DeletedPendingReview
        );
    }
}
