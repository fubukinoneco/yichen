use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::Client;
use yichen_contracts::{
    SERVER_POLICY_DEFAULT_GROUP_ID, SERVER_POLICY_SCHEMA_VERSION, ServerMemberRole,
    ServerPolicySnapshot, ServerPolicyUpdateRequest, ServerRoleDefinition, ServerRoleKind,
    ServerVisibilityDecision, ServerVisibilityDecisionKind, ServerVisibilityDecisionRequest,
    ServerVisibilityRule, ServerVisibilityTarget, ServerVisibilityTargetKind, default_server_roles,
};

use crate::access_policy::{advance_policy_generation, role_is_allowed};

pub struct PostgresPolicyStore {
    client: Mutex<Client>,
}

impl PostgresPolicyStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn snapshot(&self, workspace_id: &str) -> Result<ServerPolicySnapshot, ServerPolicyError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self.lock_client()?;
        let generation = current_policy_generation(&mut client, workspace_id)?;
        let roles = load_roles(&mut client, workspace_id)?;
        let visibility_rules = load_visibility_rules(&mut client, workspace_id)?;
        let snapshot = ServerPolicySnapshot {
            schema_version: SERVER_POLICY_SCHEMA_VERSION,
            workspace_id: workspace_id.to_owned(),
            policy_generation: generation,
            roles,
            visibility_rules,
        };
        snapshot
            .validate()
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
        Ok(snapshot)
    }

    pub fn configure(
        &self,
        request: &ServerPolicyUpdateRequest,
    ) -> Result<ServerPolicySnapshot, ServerPolicyError> {
        request
            .validate()
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPolicyError::database())?;
        if crate::authorization::membership_authorization_scope(
            &mut transaction,
            &request.workspace_id,
        )
        .map_err(|_| ServerPolicyError::database())?
        {
            return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
        }
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421101)", &[])
            .map_err(|_| ServerPolicyError::database())?;
        ensure_owner_can_configure(
            &mut transaction,
            &request.workspace_id,
            &request.actor_person_id,
            &request.actor_device_id,
        )?;
        ensure_policy_defaults(
            &mut transaction,
            &request.workspace_id,
            request.updated_at_unix_ms,
        )?;
        let current = transaction
            .query_one(
                "SELECT policy_generation
                 FROM yichen_server.policy_state
                 WHERE workspace_id = $1
                 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(|_| ServerPolicyError::database())?
            .get::<_, i64>(0);
        let current = from_i64(current)?;
        if current != request.expected_policy_generation {
            return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
        }
        let next_generation = current.saturating_add(1);
        let mut new_role_ids = Vec::new();
        for role in &request.role_upserts {
            let exists = transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.server_roles
                     WHERE workspace_id = $1 AND role_id = $2",
                    &[&request.workspace_id, &role.role_id],
                )
                .map_err(|_| ServerPolicyError::database())?;
            if exists.is_none() {
                new_role_ids.push(role.role_id.clone());
            }
        }
        new_role_ids.sort();
        new_role_ids.dedup();
        for role_id in &request.role_deletes {
            let assigned = transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.members
                     WHERE workspace_id = $1 AND primary_role_id = $2
                       AND status <> 'removed' LIMIT 1",
                    &[&request.workspace_id, role_id],
                )
                .map_err(|_| ServerPolicyError::database())?;
            if assigned.is_some() {
                return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
            }
            remove_role_from_access_rules(
                &mut transaction,
                &request.workspace_id,
                role_id,
                &request.visibility_upserts,
                &request.visibility_deletes,
                next_generation,
                request.updated_at_unix_ms,
            )?;
            let deleted = transaction
                .execute(
                    "DELETE FROM yichen_server.server_roles
                     WHERE workspace_id = $1 AND role_id = $2 AND system_role = false",
                    &[&request.workspace_id, role_id],
                )
                .map_err(|_| ServerPolicyError::database())?;
            if deleted != 1 {
                return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
            }
            transaction
                .execute(
                    "DELETE FROM yichen_server.user_groups
                     WHERE workspace_id = $1 AND group_id = $2 AND system_group = false",
                    &[&request.workspace_id, role_id],
                )
                .map_err(|_| ServerPolicyError::database())?;
        }
        for role in &request.role_upserts {
            transaction
                .execute(
                    "INSERT INTO yichen_server.server_roles (
                        workspace_id, role_id, display_name, role_kind, role_rank,
                        system_role, created_at_unix_ms, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                     ON CONFLICT (workspace_id, role_id) DO UPDATE
                     SET display_name = EXCLUDED.display_name,
                         role_rank = EXCLUDED.role_rank,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                    &[
                        &request.workspace_id,
                        &role.role_id,
                        &role.display_name,
                        &role_kind_as_str(role.kind),
                        &i32::from(role.rank),
                        &role.system_role,
                        &to_i64(request.updated_at_unix_ms)?,
                        &to_i64(request.updated_at_unix_ms)?,
                    ],
                )
                .map_err(|_| ServerPolicyError::database())?;
            transaction
                .execute(
                    "INSERT INTO yichen_server.user_groups (
                        workspace_id, group_id, display_name, system_group,
                        created_at_unix_ms, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6)
                     ON CONFLICT (workspace_id, group_id) DO UPDATE
                     SET display_name = EXCLUDED.display_name,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                    &[
                        &request.workspace_id,
                        &role.role_id,
                        &role.display_name,
                        &role.system_role,
                        &to_i64(request.updated_at_unix_ms)?,
                        &to_i64(request.updated_at_unix_ms)?,
                    ],
                )
                .map_err(|_| ServerPolicyError::database())?;
        }
        append_new_roles_to_forum_boards(
            &mut transaction,
            &request.workspace_id,
            &new_role_ids,
            next_generation,
            request.updated_at_unix_ms,
        )?;
        for target in &request.visibility_deletes {
            transaction
                .execute(
                    "DELETE FROM yichen_server.visibility_rules
                     WHERE workspace_id = $1 AND target_kind = $2 AND target_id = $3",
                    &[
                        &request.workspace_id,
                        &target_kind_as_str(target.kind),
                        &target.target_id,
                    ],
                )
                .map_err(|_| ServerPolicyError::database())?;
        }
        for rule in &request.visibility_upserts {
            verify_rule_roles(
                &mut transaction,
                &request.workspace_id,
                &rule.allowed_role_ids,
            )?;
            let allowed_role_ids_json = serde_json::to_string(&rule.allowed_role_ids)
                .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::InvalidInput))?;
            transaction
                .execute(
                    "INSERT INTO yichen_server.visibility_rules (
                        workspace_id, target_kind, target_id, allowed_role_ids_json,
                        policy_generation, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6)
                     ON CONFLICT (workspace_id, target_kind, target_id) DO UPDATE
                     SET allowed_role_ids_json = EXCLUDED.allowed_role_ids_json,
                         policy_generation = EXCLUDED.policy_generation,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                    &[
                        &request.workspace_id,
                        &target_kind_as_str(rule.target.kind),
                        &rule.target.target_id,
                        &allowed_role_ids_json,
                        &to_i64(next_generation)?,
                        &to_i64(request.updated_at_unix_ms)?,
                    ],
                )
                .map_err(|_| ServerPolicyError::database())?;
        }
        let advanced = advance_policy_generation(
            &mut transaction,
            &request.workspace_id,
            current,
            request.updated_at_unix_ms,
        )
        .map_err(|_| ServerPolicyError::database())?;
        if advanced != Some(next_generation) {
            return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
        }
        transaction
            .commit()
            .map_err(|_| ServerPolicyError::database())?;
        drop(client);
        self.snapshot(&request.workspace_id)
    }

    pub fn decide(
        &self,
        request: &ServerVisibilityDecisionRequest,
    ) -> Result<ServerVisibilityDecision, ServerPolicyError> {
        request
            .validate()
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerPolicyError::database())?;
        let active =
            crate::authorization::authorization_active(&mut transaction, &request.workspace_id)
                .map_err(|_| ServerPolicyError::database())?;
        let row = transaction
            .query_opt(
                "SELECT s.state, s.policy_generation, m.status, m.role, m.primary_role_id,
                        p.policy_generation
                 FROM yichen_server.short_sessions s
                 JOIN yichen_server.members m
                   ON m.workspace_id = s.workspace_id AND m.member_id = s.member_id
                 JOIN yichen_server.policy_state p
                   ON p.workspace_id = s.workspace_id
                 WHERE s.workspace_id = $1 AND s.session_id = $2 AND s.member_id = $3",
                &[
                    &request.workspace_id,
                    &request.session_id,
                    &request.member_id,
                ],
            )
            .map_err(|_| ServerPolicyError::database())?
            .ok_or_else(|| ServerPolicyError::new(ServerPolicyErrorKind::NotFound))?;
        let session_state: String = row.get(0);
        let session_generation = from_i64(row.get(1))?;
        let member_status: String = row.get(2);
        let role = parse_role(row.get(3))?;
        let primary_role_id: String = row.get(4);
        let current_generation = from_i64(row.get(5))?;
        if session_state != "active" || member_status != "active" {
            return decision(
                false,
                ServerVisibilityDecisionKind::MemberInactive,
                current_generation,
            );
        }
        if session_generation != request.session_policy_generation
            || current_generation != request.session_policy_generation
        {
            return decision(
                false,
                ServerVisibilityDecisionKind::StaleSessionPolicy,
                current_generation,
            );
        }
        if role == ServerMemberRole::Owner {
            return decision(
                true,
                ServerVisibilityDecisionKind::Allowed,
                current_generation,
            );
        }
        if active {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| ServerPolicyError::database())?
                .as_millis();
            let member = crate::authorization::shared_authorization_if_active(
                &mut transaction,
                &request.workspace_id,
                &request.session_id,
                crate::authorization::SharedAuthorizationRequirement::Baseline(
                    crate::authorization::ServerSharedBaseline::MemberConversation,
                ),
                u64::try_from(now).map_err(|_| ServerPolicyError::database())?,
            )
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::StateConflict))?
            .ok_or_else(|| ServerPolicyError::new(ServerPolicyErrorKind::StateConflict))?;
            if member.member_id != request.member_id {
                return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
            }
            let catalog =
                crate::authorization::current_catalog(&mut transaction, &request.workspace_id)
                    .map_err(|_| ServerPolicyError::database())?;
            let published = transaction.query_opt("SELECT enabled FROM yichen_server.workspace_content_exports WHERE workspace_id=$1 AND content_id=$2", &[&request.workspace_id, &request.target.target_id]).map_err(|_| ServerPolicyError::database())?.is_some_and(|row| row.get(0));
            let allowed = match request.target.kind {
                ServerVisibilityTargetKind::Component => published && catalog.permits(&member.snapshot, &format!("component:{}:use", request.target.target_id)),
                ServerVisibilityTargetKind::ForumBoard => transaction.query_opt("SELECT 1 FROM yichen_server.forum_boards b JOIN yichen_server.forum_settings f USING(workspace_id) WHERE b.workspace_id=$1 AND b.board_id=$2 AND b.state='visible' AND f.enabled", &[&request.workspace_id, &request.target.target_id]).map_err(|_| ServerPolicyError::database())?.is_some(),
                ServerVisibilityTargetKind::FixedModule => match request.target.target_id.as_str() {
                    "server.conversation" => true,
                    "server.forum" | "server.pixel_room" => published,
                    _ => published && catalog.permits(&member.snapshot, &format!("module:{}:manage", request.target.target_id)),
                },
                _ => false,
            };
            return decision(
                allowed,
                if allowed {
                    ServerVisibilityDecisionKind::Allowed
                } else {
                    ServerVisibilityDecisionKind::TargetNotVisible
                },
                current_generation,
            );
        }
        let rule = transaction
            .query_opt(
                "SELECT allowed_role_ids_json
                 FROM yichen_server.visibility_rules
                 WHERE workspace_id = $1 AND target_kind = $2 AND target_id = $3",
                &[
                    &request.workspace_id,
                    &target_kind_as_str(request.target.kind),
                    &request.target.target_id,
                ],
            )
            .map_err(|_| ServerPolicyError::database())?;
        let Some(rule) = rule else {
            return decision(
                true,
                ServerVisibilityDecisionKind::Allowed,
                current_generation,
            );
        };
        let allowed_role_ids: Vec<String> = serde_json::from_str(rule.get(0))
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
        let allowed = role_is_allowed(&primary_role_id, &allowed_role_ids);
        if allowed {
            decision(
                true,
                ServerVisibilityDecisionKind::Allowed,
                current_generation,
            )
        } else {
            decision(
                false,
                ServerVisibilityDecisionKind::TargetNotVisible,
                current_generation,
            )
        }
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerPolicyError> {
        self.client
            .lock()
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::Unavailable))
    }
}

fn ensure_owner_can_configure(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    actor_person_id: &str,
    actor_device_id: &str,
) -> Result<(), ServerPolicyError> {
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM yichen_server.owners
             WHERE workspace_id = $1 AND person_id = $2 AND device_id = $3",
            &[&workspace_id, &actor_person_id, &actor_device_id],
        )
        .map_err(|_| ServerPolicyError::database())?;
    if exists.is_some() {
        Ok(())
    } else {
        Err(ServerPolicyError::new(ServerPolicyErrorKind::OwnerRequired))
    }
}

fn ensure_policy_defaults(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<(), ServerPolicyError> {
    transaction
        .execute(
            "INSERT INTO yichen_server.policy_state (
                workspace_id, policy_generation, updated_at_unix_ms
             ) VALUES ($1, 1, $2)
             ON CONFLICT (workspace_id) DO NOTHING",
            &[&workspace_id, &to_i64(now_unix_ms)?],
        )
        .map_err(|_| ServerPolicyError::database())?;
    transaction
        .execute(
            "INSERT INTO yichen_server.user_groups (
                workspace_id, group_id, display_name, system_group,
                created_at_unix_ms, updated_at_unix_ms
             ) VALUES ($1, $2, '全部成员', true, $3, $4)
             ON CONFLICT (workspace_id, group_id) DO NOTHING",
            &[
                &workspace_id,
                &SERVER_POLICY_DEFAULT_GROUP_ID,
                &to_i64(now_unix_ms)?,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| ServerPolicyError::database())?;
    for role in default_server_roles() {
        transaction
            .execute(
                "INSERT INTO yichen_server.server_roles (
                    workspace_id, role_id, display_name, role_kind, role_rank,
                    system_role, created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (workspace_id, role_id) DO NOTHING",
                &[
                    &workspace_id,
                    &role.role_id,
                    &role.display_name,
                    &role_kind_as_str(role.kind),
                    &i32::from(role.rank),
                    &role.system_role,
                    &to_i64(now_unix_ms)?,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPolicyError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.user_groups (
                    workspace_id, group_id, display_name, system_group,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, true, $4, $5)
                 ON CONFLICT (workspace_id, group_id) DO NOTHING",
                &[
                    &workspace_id,
                    &role.role_id,
                    &role.display_name,
                    &to_i64(now_unix_ms)?,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPolicyError::database())?;
    }
    Ok(())
}

fn current_policy_generation(
    client: &mut Client,
    workspace_id: &str,
) -> Result<u64, ServerPolicyError> {
    let row = client
        .query_opt(
            "SELECT policy_generation
             FROM yichen_server.policy_state
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerPolicyError::database())?
        .ok_or_else(|| ServerPolicyError::new(ServerPolicyErrorKind::NotFound))?;
    from_i64(row.get(0))
}

fn load_roles(
    client: &mut Client,
    workspace_id: &str,
) -> Result<Vec<ServerRoleDefinition>, ServerPolicyError> {
    let rows = client
        .query(
            "SELECT role_id, display_name, role_kind, role_rank, system_role
             FROM yichen_server.server_roles
             WHERE workspace_id = $1 ORDER BY role_id ASC",
            &[&workspace_id],
        )
        .map_err(|_| ServerPolicyError::database())?;
    rows.into_iter()
        .map(|row| {
            let rank = row.get::<_, i32>(3);
            Ok(ServerRoleDefinition {
                role_id: row.get(0),
                display_name: row.get(1),
                kind: parse_role_kind(row.get(2))?,
                rank: u16::try_from(rank)
                    .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?,
                system_role: row.get(4),
            })
        })
        .collect()
}

fn remove_role_from_access_rules(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    role_id: &str,
    visibility_upserts: &[ServerVisibilityRule],
    visibility_deletes: &[ServerVisibilityTarget],
    next_policy_generation: u64,
    updated_at_unix_ms: u64,
) -> Result<(), ServerPolicyError> {
    let rows = transaction
        .query(
            "SELECT target_kind, target_id, allowed_role_ids_json
             FROM yichen_server.visibility_rules
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerPolicyError::database())?;
    for row in rows {
        let target_kind_text: String = row.get(0);
        let target_id: String = row.get(1);
        let mut allowed: Vec<String> = serde_json::from_str(row.get(2))
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
        let original_len = allowed.len();
        allowed.retain(|candidate| candidate != role_id);
        if allowed.len() == original_len {
            continue;
        }
        let target_kind = parse_target_kind(&target_kind_text)?;
        let target = ServerVisibilityTarget {
            kind: target_kind,
            target_id: target_id.clone(),
        };
        if allowed.is_empty() {
            let has_replacement = visibility_upserts.iter().any(|rule| rule.target == target)
                || visibility_deletes
                    .iter()
                    .any(|candidate| candidate == &target);
            if target_kind == ServerVisibilityTargetKind::ForumBoard || has_replacement {
                transaction
                    .execute(
                        "DELETE FROM yichen_server.visibility_rules
                         WHERE workspace_id = $1 AND target_kind = $2 AND target_id = $3",
                        &[&workspace_id, &target_kind_text, &target_id],
                    )
                    .map_err(|_| ServerPolicyError::database())?;
                continue;
            }
            return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
        }
        allowed.sort();
        allowed.dedup();
        let allowed_json = serde_json::to_string(&allowed)
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
        transaction
            .execute(
                "UPDATE yichen_server.visibility_rules
                 SET allowed_role_ids_json = $4, policy_generation = $5,
                     updated_at_unix_ms = $6
                 WHERE workspace_id = $1 AND target_kind = $2 AND target_id = $3",
                &[
                    &workspace_id,
                    &target_kind_text,
                    &target_id,
                    &allowed_json,
                    &to_i64(next_policy_generation)?,
                    &to_i64(updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPolicyError::database())?;
    }

    let export_rows = transaction
        .query(
            "SELECT content_id, allowed_role_ids_json
             FROM yichen_server.workspace_content_exports
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerPolicyError::database())?;
    for row in export_rows {
        let content_id: String = row.get(0);
        let mut allowed: Vec<String> = serde_json::from_str(row.get(1))
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
        let original_len = allowed.len();
        allowed.retain(|candidate| candidate != role_id);
        if allowed.len() == original_len {
            continue;
        }
        if allowed.is_empty() {
            return Err(ServerPolicyError::new(ServerPolicyErrorKind::StateConflict));
        }
        allowed.sort();
        allowed.dedup();
        transaction
            .execute(
                "UPDATE yichen_server.workspace_content_exports
                 SET allowed_role_ids_json = $3, updated_at_unix_ms = $4
                 WHERE workspace_id = $1 AND content_id = $2",
                &[
                    &workspace_id,
                    &content_id,
                    &serde_json::to_string(&allowed).map_err(|_| {
                        ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord)
                    })?,
                    &to_i64(updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPolicyError::database())?;
    }
    Ok(())
}

fn append_new_roles_to_forum_boards(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    new_role_ids: &[String],
    next_policy_generation: u64,
    updated_at_unix_ms: u64,
) -> Result<(), ServerPolicyError> {
    if new_role_ids.is_empty() {
        return Ok(());
    }
    let existing_role_ids = transaction
        .query(
            "SELECT role_id FROM yichen_server.server_roles
             WHERE workspace_id = $1 ORDER BY role_id ASC",
            &[&workspace_id],
        )
        .map_err(|_| ServerPolicyError::database())?
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .filter(|role_id| new_role_ids.binary_search(role_id).is_err())
        .collect::<Vec<_>>();
    let rows = transaction
        .query(
            "SELECT target_id, allowed_role_ids_json
             FROM yichen_server.visibility_rules
             WHERE workspace_id = $1 AND target_kind = 'forum_board'",
            &[&workspace_id],
        )
        .map_err(|_| ServerPolicyError::database())?;
    for row in rows {
        let target_id: String = row.get(0);
        let mut allowed: Vec<String> = serde_json::from_str(row.get(1))
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
        allowed.sort();
        allowed.dedup();
        // Only expand boards that represented all roles before this update.
        // Explicitly restricted boards keep their exact allow-list.
        if !existing_role_ids
            .iter()
            .all(|role_id| allowed.binary_search(role_id).is_ok())
        {
            continue;
        }
        allowed.extend(new_role_ids.iter().cloned());
        allowed.sort();
        allowed.dedup();
        let allowed_json = serde_json::to_string(&allowed)
            .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
        transaction
            .execute(
                "UPDATE yichen_server.visibility_rules
                 SET allowed_role_ids_json = $3, policy_generation = $4,
                     updated_at_unix_ms = $5
                 WHERE workspace_id = $1 AND target_kind = 'forum_board' AND target_id = $2",
                &[
                    &workspace_id,
                    &target_id,
                    &allowed_json,
                    &to_i64(next_policy_generation)?,
                    &to_i64(updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerPolicyError::database())?;
    }
    Ok(())
}

fn load_visibility_rules(
    client: &mut Client,
    workspace_id: &str,
) -> Result<Vec<ServerVisibilityRule>, ServerPolicyError> {
    let rows = client
        .query(
            "SELECT target_kind, target_id, allowed_role_ids_json
             FROM yichen_server.visibility_rules
             WHERE workspace_id = $1
             ORDER BY target_kind ASC, target_id ASC",
            &[&workspace_id],
        )
        .map_err(|_| ServerPolicyError::database())?;
    rows.into_iter()
        .map(|row| {
            let role_ids: Vec<String> = serde_json::from_str(row.get(2))
                .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))?;
            Ok(ServerVisibilityRule {
                target: ServerVisibilityTarget {
                    kind: parse_target_kind(row.get(0))?,
                    target_id: row.get(1),
                },
                allowed_role_ids: role_ids,
            })
        })
        .collect()
}

fn verify_rule_roles(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    role_ids: &[String],
) -> Result<(), ServerPolicyError> {
    for role_id in role_ids {
        let exists = transaction
            .query_opt(
                "SELECT 1 FROM yichen_server.server_roles
                 WHERE workspace_id = $1 AND role_id = $2",
                &[&workspace_id, role_id],
            )
            .map_err(|_| ServerPolicyError::database())?;
        if exists.is_none() {
            return Err(ServerPolicyError::new(ServerPolicyErrorKind::InvalidInput));
        }
    }
    Ok(())
}

fn decision(
    allowed: bool,
    kind: ServerVisibilityDecisionKind,
    current_policy_generation: u64,
) -> Result<ServerVisibilityDecision, ServerPolicyError> {
    let result = ServerVisibilityDecision {
        allowed,
        kind,
        current_policy_generation,
    };
    result
        .validate()
        .map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::InvalidInput))?;
    Ok(result)
}

fn target_kind_as_str(value: ServerVisibilityTargetKind) -> &'static str {
    match value {
        ServerVisibilityTargetKind::FixedModule => "fixed_module",
        ServerVisibilityTargetKind::Component => "component",
        ServerVisibilityTargetKind::ResourceFolder => "resource_folder",
        ServerVisibilityTargetKind::ForumBoard => "forum_board",
        ServerVisibilityTargetKind::Repository => "repository",
        ServerVisibilityTargetKind::ServiceShortcut => "service_shortcut",
    }
}

fn parse_target_kind(value: &str) -> Result<ServerVisibilityTargetKind, ServerPolicyError> {
    match value {
        "fixed_module" => Ok(ServerVisibilityTargetKind::FixedModule),
        "component" => Ok(ServerVisibilityTargetKind::Component),
        "resource_folder" => Ok(ServerVisibilityTargetKind::ResourceFolder),
        "forum_board" => Ok(ServerVisibilityTargetKind::ForumBoard),
        "repository" => Ok(ServerVisibilityTargetKind::Repository),
        "service_shortcut" => Ok(ServerVisibilityTargetKind::ServiceShortcut),
        _ => Err(ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord)),
    }
}

fn parse_role(value: &str) -> Result<ServerMemberRole, ServerPolicyError> {
    match value {
        "owner" => Ok(ServerMemberRole::Owner),
        "core_administrator" => Ok(ServerMemberRole::CoreAdministrator),
        "administrator" => Ok(ServerMemberRole::Administrator),
        "member" => Ok(ServerMemberRole::Member),
        "custom" => Ok(ServerMemberRole::Custom),
        _ => Err(ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord)),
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

fn parse_role_kind(value: &str) -> Result<ServerRoleKind, ServerPolicyError> {
    match value {
        "core_administrator" => Ok(ServerRoleKind::CoreAdministrator),
        "administrator" => Ok(ServerRoleKind::Administrator),
        "member" => Ok(ServerRoleKind::Member),
        "custom" => Ok(ServerRoleKind::Custom),
        _ => Err(ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord)),
    }
}

fn validate_hex(value: &str, length: usize) -> Result<(), ServerPolicyError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ServerPolicyError::new(ServerPolicyErrorKind::InvalidInput));
    }
    Ok(())
}

fn to_i64(value: u64) -> Result<i64, ServerPolicyError> {
    i64::try_from(value).map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ServerPolicyError> {
    u64::try_from(value).map_err(|_| ServerPolicyError::new(ServerPolicyErrorKind::CorruptRecord))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPolicyErrorKind {
    InvalidInput,
    Unavailable,
    DatabaseFailure,
    NotFound,
    StateConflict,
    OwnerRequired,
    CorruptRecord,
}

#[derive(Debug)]
pub struct ServerPolicyError {
    kind: ServerPolicyErrorKind,
}

impl ServerPolicyError {
    const fn new(kind: ServerPolicyErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerPolicyErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerPolicyErrorKind {
        self.kind
    }
}

impl fmt::Display for ServerPolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen server policy error: {:?}", self.kind)
    }
}

impl Error for ServerPolicyError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_kind_storage_names_are_stable() {
        assert_eq!(
            target_kind_as_str(ServerVisibilityTargetKind::ServiceShortcut),
            "service_shortcut"
        );
        assert_eq!(
            parse_target_kind("resource_folder").expect("kind"),
            ServerVisibilityTargetKind::ResourceFolder
        );
    }
}
