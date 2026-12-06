use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::Client;
use yichen_contracts::{
    SERVER_MEMBER_CARD_MAX_DEVICES, SERVER_MEMBER_CARD_MAX_GROUPS,
    SERVER_MEMBER_CARD_SCHEMA_VERSION, SERVER_POLICY_DEFAULT_GROUP_ID,
    SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS, ServerMemberCard, ServerMemberCardClaims,
    ServerMemberDeviceClaim, ServerMemberProfileSetRequest, ServerMemberReviewRequest,
    ServerMemberRole, ServerMemberStatus, ServerRegistrationAnswer,
    ServerRegistrationApplicationStatus, ServerRegistrationDeviceType, ServerRoleKind,
};
use yichen_identity::{
    IdentityCrypto, PublicSigningKey, SignatureBytes, SignatureDomain, SigningKeyHandle,
};

use crate::access_policy::{advance_policy_generation, current_policy_generation};
use crate::registration::{
    RegistrationAnswerRecord, RegistrationApplicationRecord, load_application_answers,
};
use crate::store::ServerOwnerRecord;

const MEMBER_CARD_SIGNATURE_DOMAIN: &str = "server.membercard";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerMemberRecord {
    pub member_id: String,
    pub workspace_id: String,
    pub server_id: String,
    pub person_id: String,
    pub display_name: String,
    pub role: ServerMemberRole,
    pub primary_role_id: String,
    pub status: ServerMemberStatus,
    pub group_ids: Vec<String>,
    pub policy_generation: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerMemberProfileRecord {
    pub admin_note: String,
    pub answers: Vec<ServerRegistrationAnswer>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerMemberDeviceRecord {
    pub workspace_id: String,
    pub member_id: String,
    pub device_id: String,
    pub device_public_key: String,
    pub device_name: String,
    pub device_type: ServerRegistrationDeviceType,
    pub status: ServerMemberDeviceStatus,
    pub added_at_unix_ms: u64,
    pub revoked_at_unix_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerMemberDeviceStatus {
    Allowed,
    Revoked,
}

impl ServerMemberDeviceStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Revoked => "revoked",
        }
    }
}

pub struct ServerMembershipService<'a> {
    store: &'a PostgresMembershipStore,
    server_signing_key: &'a SigningKeyHandle,
    crypto: IdentityCrypto,
}

impl<'a> ServerMembershipService<'a> {
    #[must_use]
    pub const fn new(
        store: &'a PostgresMembershipStore,
        server_signing_key: &'a SigningKeyHandle,
    ) -> Self {
        Self {
            store,
            server_signing_key,
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn approve(
        &self,
        request: &ServerMemberReviewRequest,
    ) -> Result<ServerMemberCard, ServerMembershipError> {
        request
            .validate()
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
        if !request.approve {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let application = self.store.pending_application(&request.application_id)?;
        ensure_owner_can_review(self.store.owner(&application.workspace_id)?, request)?;
        if application.expires_at_unix_ms <= request.decided_at_unix_ms {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::Expired,
            ));
        }
        let member_id = random_hex::<16>(&self.crypto)?;
        let role = member_role_from_kind(
            self.store
                .role_kind(&application.workspace_id, &request.primary_role_id)?,
        );
        let group_ids = normalized_groups(&request.group_ids, &request.primary_role_id);
        let member = ServerMemberRecord {
            member_id: member_id.clone(),
            workspace_id: application.workspace_id.clone(),
            server_id: application.server_id.clone(),
            person_id: application.person_id.clone(),
            display_name: application.display_name.clone(),
            role,
            primary_role_id: request.primary_role_id.clone(),
            status: ServerMemberStatus::Active,
            group_ids,
            policy_generation: 1,
            created_at_unix_ms: request.decided_at_unix_ms,
            updated_at_unix_ms: request.decided_at_unix_ms,
        };
        let device = ServerMemberDeviceRecord {
            workspace_id: application.workspace_id.clone(),
            member_id: member_id.clone(),
            device_id: application.device_id.clone(),
            device_public_key: application.device_public_key.clone(),
            device_name: application.device_name.clone(),
            device_type: application.device_type,
            status: ServerMemberDeviceStatus::Allowed,
            added_at_unix_ms: request.decided_at_unix_ms,
            revoked_at_unix_ms: None,
        };
        self.store.approve_application(
            &application,
            &member,
            &device,
            self.server_signing_key,
            request.decided_at_unix_ms,
            request.member_card_expires_at_unix_ms,
        )
    }

    pub fn reject(&self, request: &ServerMemberReviewRequest) -> Result<(), ServerMembershipError> {
        request
            .validate()
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
        if request.approve {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let application = self.store.pending_application(&request.application_id)?;
        ensure_owner_can_review(self.store.owner(&application.workspace_id)?, request)?;
        self.store
            .reject_application(&request.application_id, request.decided_at_unix_ms)
    }

    pub fn load_or_reissue_member_card(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<ServerMemberCard, ServerMembershipError> {
        self.store.load_or_reissue_member_card(
            workspace_id,
            person_id,
            device_id,
            self.server_signing_key,
            now_unix_ms,
            expires_at_unix_ms,
        )
    }

    pub fn set_member_status(
        &self,
        workspace_id: &str,
        member_id: &str,
        status: ServerMemberStatus,
        updated_at_unix_ms: u64,
    ) -> Result<ServerMemberRecord, ServerMembershipError> {
        self.store
            .set_member_status(workspace_id, member_id, status, updated_at_unix_ms)
    }

    pub fn revoke_member_device(
        &self,
        workspace_id: &str,
        member_id: &str,
        device_id: &str,
        revoked_at_unix_ms: u64,
    ) -> Result<ServerMemberDeviceRecord, ServerMembershipError> {
        self.store
            .revoke_member_device(workspace_id, member_id, device_id, revoked_at_unix_ms)
    }

    pub fn set_member_role(
        &self,
        workspace_id: &str,
        member_id: &str,
        primary_role_id: &str,
        updated_at_unix_ms: u64,
    ) -> Result<ServerMemberRecord, ServerMembershipError> {
        self.store
            .set_member_role(workspace_id, member_id, primary_role_id, updated_at_unix_ms)
    }
}

pub struct PostgresMembershipStore {
    client: Mutex<Client>,
}

impl PostgresMembershipStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerMembershipError> {
        self.client
            .into_inner()
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::Unavailable))
    }

    pub fn owner(&self, workspace_id: &str) -> Result<ServerOwnerRecord, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT workspace_id, person_id, identity_public_key, device_id,
                        device_public_key, bound_at_unix_ms
                 FROM yichen_server.owners WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let owner = ServerOwnerRecord {
            workspace_id: row.get(0),
            person_id: row.get(1),
            identity_public_key: row.get(2),
            device_id: row.get(3),
            device_public_key: row.get(4),
            bound_at_unix_ms: from_i64(row.get(5))?,
        };
        validate_owner(&owner)?;
        Ok(owner)
    }

    pub fn member_profiles(
        &self,
        workspace_id: &str,
    ) -> Result<BTreeMap<String, ServerMemberProfileRecord>, ServerMembershipError> {
        let mut client = self.lock_client()?;
        let mut profiles = client
            .query(
                "SELECT m.member_id, m.admin_note
                 FROM yichen_server.members m WHERE m.workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .into_iter()
            .map(|row| {
                (
                    row.get::<_, String>(0),
                    ServerMemberProfileRecord {
                        admin_note: row.get(1),
                        answers: Vec::new(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for row in client
            .query(
                "SELECT a.member_id, a.field_id, a.answer_text
             FROM yichen_server.member_profile_answers a
             JOIN yichen_server.members m ON m.member_id = a.member_id
             WHERE m.workspace_id = $1 ORDER BY a.member_id, a.field_id",
                &[&workspace_id],
            )
            .map_err(|_| ServerMembershipError::database())?
        {
            if let Some(profile) = profiles.get_mut(&row.get::<_, String>(0)) {
                profile.answers.push(ServerRegistrationAnswer {
                    field_id: row.get(1),
                    value: row.get(2),
                });
            }
        }
        Ok(profiles)
    }

    pub fn set_member_profile(
        &self,
        workspace_id: &str,
        request: &ServerMemberProfileSetRequest,
        updated_at_unix_ms: u64,
    ) -> Result<(), ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        request
            .validate()
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        let fields = transaction.query(
            "SELECT field_id, input_kind FROM yichen_server.registration_fields WHERE workspace_id = $1",
            &[&workspace_id],
        ).map_err(|_| ServerMembershipError::database())?.into_iter().map(|row| {
            (row.get::<_, String>(0), row.get::<_, String>(1))
        }).collect::<BTreeMap<_, _>>();
        for answer in &request.answers {
            let kind = fields.get(&answer.field_id).ok_or_else(|| {
                ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput)
            })?;
            if kind == "short_text"
                && answer.value.chars().count()
                    > yichen_contracts::SERVER_REGISTRATION_MAX_SHORT_ANSWER_CHARS
            {
                return Err(ServerMembershipError::new(
                    ServerMembershipErrorKind::InvalidInput,
                ));
            }
        }
        let changed = transaction.execute(
            "UPDATE yichen_server.members
             SET display_name = $3, admin_note = $4, updated_at_unix_ms = GREATEST(updated_at_unix_ms, $5)
             WHERE workspace_id = $1 AND member_id = $2",
            &[&workspace_id, &request.member_id, &request.display_name.trim(), &request.admin_note, &to_i64(updated_at_unix_ms)?],
        ).map_err(|_| ServerMembershipError::database())?;
        if changed != 1 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::NotFound,
            ));
        }
        // Profile changes do not alter authentication policy or signed registration evidence.
        for answer in &request.answers {
            if answer.field_id == yichen_contracts::SERVER_REGISTRATION_NICKNAME_FIELD_ID {
                continue;
            }
            transaction.execute(
                "INSERT INTO yichen_server.member_profile_answers (member_id, field_id, answer_text)
                 VALUES ($1, $2, $3) ON CONFLICT (member_id, field_id) DO UPDATE SET answer_text = EXCLUDED.answer_text",
                &[&request.member_id, &answer.field_id, &answer.value],
            ).map_err(|_| ServerMembershipError::database())?;
        }
        transaction.execute(
            "INSERT INTO yichen_server.member_profile_answers (member_id, field_id, answer_text)
             VALUES ($1, 'user_nickname', $2) ON CONFLICT (member_id, field_id) DO UPDATE SET answer_text = EXCLUDED.answer_text",
            &[&request.member_id, &request.display_name.trim()],
        ).map_err(|_| ServerMembershipError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())
    }

    /// Read the already materialized canonical owner without repairing members,
    /// advancing policy generation, or changing any device's authorization.
    pub fn read_owner_principal(
        &self,
        owner: &ServerOwnerRecord,
    ) -> Result<Option<ServerMemberRecord>, ServerMembershipError> {
        validate_hex(&owner.workspace_id, 32)?;
        let mut client = self.lock_client()?;
        let row = client.query_opt(
            "SELECT m.member_id, m.workspace_id, m.server_id, m.person_id, m.display_name, m.role,
                    m.status, m.group_ids_json, m.policy_generation, m.created_at_unix_ms,
                    m.updated_at_unix_ms, m.primary_role_id
             FROM yichen_server.members m
             JOIN yichen_server.owners o ON o.workspace_id=m.workspace_id AND o.person_id=m.person_id
             JOIN yichen_server.workspaces w ON w.workspace_id=m.workspace_id AND w.server_id=m.server_id
             WHERE o.workspace_id=$1 AND o.person_id=$2 AND o.identity_public_key=$3
               AND o.device_id=$4 AND o.device_public_key=$5 AND w.state='active'
               AND NOT m.account_managed AND m.status='active' AND m.role='owner'
               AND m.primary_role_id='core_administrator'
               AND EXISTS (SELECT 1 FROM yichen_server.member_devices d
                   WHERE d.workspace_id=m.workspace_id AND d.member_id=m.member_id
                     AND d.device_id=o.device_id AND d.device_public_key=o.device_public_key
                     AND d.status='allowed' AND d.revoked_at_unix_ms IS NULL)
               AND NOT EXISTS (SELECT 1 FROM yichen_server.member_devices d
                   WHERE d.workspace_id=m.workspace_id AND d.member_id=m.member_id
                     AND d.device_id<>o.device_id AND d.status='allowed')",
            &[&owner.workspace_id, &owner.person_id, &owner.identity_public_key,
              &owner.device_id, &owner.device_public_key],
        ).map_err(|_| ServerMembershipError::database())?;
        row.map(|row| row_to_member(&row)).transpose()
    }

    pub fn ensure_owner_principal(
        &self,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<ServerMemberRecord, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        if now_unix_ms == 0 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        let owner_lock = format!("owner-principal:{workspace_id}");
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&owner_lock],
            )
            .map_err(|_| ServerMembershipError::database())?;
        let owner = transaction
            .query_opt(
                "SELECT o.person_id, o.device_id, o.device_public_key, o.bound_at_unix_ms,
                        w.server_id, w.state
                 FROM yichen_server.owners o
                 JOIN yichen_server.workspaces w ON w.workspace_id = o.workspace_id
                 WHERE o.workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let person_id: String = owner.get(0);
        let device_id: String = owner.get(1);
        let device_public_key: String = owner.get(2);
        let bound_at: i64 = owner.get(3);
        let server_id: String = owner.get(4);
        let workspace_state: String = owner.get(5);
        if workspace_state != "active" || to_i64(now_unix_ms)? < bound_at {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        let current_generation = current_policy_generation(&mut transaction, workspace_id)
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord))?;
        let existing_member = transaction
            .query_opt(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members
                 WHERE workspace_id = $1 AND person_id = $2
                   AND NOT account_managed
                 ORDER BY (status = 'active') DESC, (role = 'owner') DESC,
                          created_at_unix_ms ASC, member_id ASC
                 LIMIT 1
                 FOR UPDATE",
                &[&workspace_id, &person_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .map(|row| row_to_member(&row))
            .transpose()?;
        let member_id = existing_member
            .as_ref()
            .map(|member| member.member_id.clone())
            .unwrap_or_else(|| workspace_id.to_owned());
        let promotes_legacy_member = existing_member.as_ref().is_some_and(|member| {
            member.role != ServerMemberRole::Owner
                || member.status != ServerMemberStatus::Active
                || member.primary_role_id != "core_administrator"
                || member.policy_generation != current_generation
        });
        let owner_device_is_exact = if existing_member.is_some() {
            transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.member_devices
                     WHERE workspace_id = $1 AND member_id = $2 AND device_id = $3
                       AND device_public_key = $4 AND status = 'allowed'",
                    &[&workspace_id, &member_id, &device_id, &device_public_key],
                )
                .map_err(|_| ServerMembershipError::database())?
                .is_some()
        } else {
            false
        };
        let has_unbound_allowed_device = if existing_member.is_some() {
            transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.member_devices
                     WHERE workspace_id = $1 AND member_id = $2 AND device_id <> $3
                       AND status = 'allowed'
                     LIMIT 1",
                    &[&workspace_id, &member_id, &device_id],
                )
                .map_err(|_| ServerMembershipError::database())?
                .is_some()
        } else {
            false
        };
        let repairs_owner_credentials =
            existing_member.is_some() && (!owner_device_is_exact || has_unbound_allowed_device);
        let advances_generation = promotes_legacy_member || repairs_owner_credentials;
        let policy_generation = if advances_generation {
            advance_policy_generation(
                &mut transaction,
                workspace_id,
                current_generation,
                now_unix_ms,
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?
        } else {
            current_generation
        };
        if advances_generation {
            // Signed legacy member cards must not inherit the newly materialized owner role.
            // This also repairs an interrupted older migration that had already changed the
            // role but left additional devices live. Only the device explicitly bound in the
            // owner record remains eligible for local owner access.
            transaction
                .execute(
                    "UPDATE yichen_server.member_devices
                     SET status = 'revoked', revoked_at_unix_ms = $3
                     WHERE workspace_id = $1 AND member_id = $2 AND device_id <> $4
                       AND status = 'allowed'",
                    &[&workspace_id, &member_id, &to_i64(now_unix_ms)?, &device_id],
                )
                .map_err(|_| ServerMembershipError::database())?;
        }
        if promotes_legacy_member {
            transaction
                .execute(
                    "DELETE FROM yichen_server.member_group_memberships
                     WHERE workspace_id = $1 AND member_id = $2
                       AND group_id NOT IN ('all_members', 'core_administrator')",
                    &[&workspace_id, &member_id],
                )
                .map_err(|_| ServerMembershipError::database())?;
        }
        let groups_json = "[\"all_members\",\"core_administrator\"]";
        transaction
            .execute(
                "INSERT INTO yichen_server.members (
                    member_id, workspace_id, server_id, person_id, display_name, role, status,
                    group_ids_json, policy_generation, created_at_unix_ms, updated_at_unix_ms,
                    primary_role_id
                 ) VALUES ($1, $2, $3, $4, '服务器所有者', 'owner', 'active',
                           $5, $6, $7, $8, 'core_administrator')
                 ON CONFLICT (member_id) DO UPDATE SET
                    role = 'owner', status = 'active', group_ids_json = EXCLUDED.group_ids_json,
                    policy_generation = EXCLUDED.policy_generation,
                    updated_at_unix_ms = GREATEST(
                        yichen_server.members.updated_at_unix_ms,
                        EXCLUDED.updated_at_unix_ms
                    ),
                    primary_role_id = 'core_administrator'
                 WHERE yichen_server.members.workspace_id = EXCLUDED.workspace_id
                   AND yichen_server.members.server_id = EXCLUDED.server_id
                   AND yichen_server.members.person_id = EXCLUDED.person_id
                   AND (yichen_server.members.role <> 'owner'
                    OR yichen_server.members.status <> 'active'
                    OR yichen_server.members.group_ids_json <> EXCLUDED.group_ids_json
                    OR yichen_server.members.policy_generation <> EXCLUDED.policy_generation
                    OR yichen_server.members.primary_role_id <> 'core_administrator')",
                &[
                    &member_id,
                    &workspace_id,
                    &server_id,
                    &person_id,
                    &groups_json,
                    &to_i64(policy_generation)?,
                    &bound_at,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.member_devices (
                    workspace_id, member_id, device_id, device_public_key, device_name,
                    device_type, status, added_at_unix_ms, revoked_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, '服务器主人设备', 'desktop', 'allowed', $5, NULL)
                 ON CONFLICT (member_id, device_id) DO UPDATE SET
                    device_public_key = EXCLUDED.device_public_key,
                    status = 'allowed', revoked_at_unix_ms = NULL
                 WHERE yichen_server.member_devices.workspace_id = EXCLUDED.workspace_id
                   AND (yichen_server.member_devices.device_public_key <> EXCLUDED.device_public_key
                    OR yichen_server.member_devices.status <> 'allowed'
                    OR yichen_server.member_devices.revoked_at_unix_ms IS NOT NULL)",
                &[
                    &workspace_id,
                    &member_id,
                    &device_id,
                    &device_public_key,
                    &bound_at,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        for group_id in [SERVER_POLICY_DEFAULT_GROUP_ID, "core_administrator"] {
            transaction
                .execute(
                    "INSERT INTO yichen_server.member_group_memberships (
                        workspace_id, member_id, group_id
                     ) VALUES ($1, $2, $3)
                     ON CONFLICT (workspace_id, member_id, group_id) DO NOTHING",
                    &[&workspace_id, &member_id, &group_id],
                )
                .map_err(|_| ServerMembershipError::database())?;
        }
        let row = transaction
            .query_one(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members WHERE member_id = $1",
                &[&member_id],
            )
            .map_err(|_| ServerMembershipError::database())?;
        let member = row_to_member(&row)?;
        if member.workspace_id != workspace_id
            || member.server_id != server_id
            || member.person_id != person_id
            || member.role != ServerMemberRole::Owner
            || member.status != ServerMemberStatus::Active
            || member.policy_generation != policy_generation
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::CorruptRecord,
            ));
        }
        let owner_device_is_current = transaction
            .query_opt(
                "SELECT 1 FROM yichen_server.member_devices
                 WHERE workspace_id = $1 AND member_id = $2 AND device_id = $3
                   AND device_public_key = $4 AND status = 'allowed'",
                &[&workspace_id, &member_id, &device_id, &device_public_key],
            )
            .map_err(|_| ServerMembershipError::database())?
            .is_some();
        if !owner_device_is_current {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::CorruptRecord,
            ));
        }
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())?;
        Ok(member)
    }

    pub fn role_kind(
        &self,
        workspace_id: &str,
        role_id: &str,
    ) -> Result<ServerRoleKind, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        validate_role_id(role_id)?;
        let mut client = self.lock_client()?;
        client
            .query_opt(
                "SELECT role_kind FROM yichen_server.server_roles
                 WHERE workspace_id = $1 AND role_id = $2",
                &[&workspace_id, &role_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .map(|row| parse_role_kind(row.get(0)))
            .transpose()?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))
    }

    pub fn role_display_name(
        &self,
        workspace_id: &str,
        role_id: &str,
    ) -> Result<String, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        validate_role_id(role_id)?;
        let mut client = self.lock_client()?;
        client
            .query_opt(
                "SELECT display_name FROM yichen_server.server_roles
                 WHERE workspace_id = $1 AND role_id = $2",
                &[&workspace_id, &role_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .map(|row| row.get(0))
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))
    }

    pub fn pending_application(
        &self,
        application_id: &str,
    ) -> Result<RegistrationApplicationRecord, ServerMembershipError> {
        validate_hex(application_id, 32)?;
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT application_id, workspace_id, server_id, person_id,
                        identity_public_key, display_name, device_id, device_public_key,
                        device_name, device_type, device_license_base64, client_note, status,
                        request_fingerprint, submitted_at_unix_ms, updated_at_unix_ms,
                        expires_at_unix_ms, registration_policy_revision
                 FROM yichen_server.registration_applications
                 WHERE application_id = $1 AND status = 'pending_review'",
                &[&application_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let mut application = row_to_application(&row)?;
        application.answers = load_application_answers(&mut *client, &application.application_id)
            .map_err(|error| match error.kind() {
            crate::registration::ServerRegistrationErrorKind::DatabaseFailure => {
                ServerMembershipError::database()
            }
            _ => ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord),
        })?;
        Ok(application)
    }

    pub fn approve_application(
        &self,
        application: &RegistrationApplicationRecord,
        proposed_member: &ServerMemberRecord,
        device: &ServerMemberDeviceRecord,
        server_signing_key: &SigningKeyHandle,
        issued_at_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<ServerMemberCard, ServerMembershipError> {
        validate_registration_record(application)?;
        validate_member_record(proposed_member)?;
        validate_device_record(device)?;
        if proposed_member.status != ServerMemberStatus::Active
            || device.member_id != proposed_member.member_id
            || device.workspace_id != proposed_member.workspace_id
            || proposed_member.workspace_id != application.workspace_id
            || proposed_member.server_id != application.server_id
            || proposed_member.person_id != application.person_id
            || device.device_id != application.device_id
            || device.device_public_key != application.device_public_key
            || issued_at_unix_ms == 0
            || expires_at_unix_ms <= issued_at_unix_ms
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }

        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        let authorization_active = crate::authorization::membership_authorization_scope(&mut transaction, &application.workspace_id)
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421096)", &[])
            .map_err(|_| ServerMembershipError::database())?;
        let pending = transaction
            .query_opt(
                "SELECT 1
                 FROM yichen_server.registration_applications a
                 JOIN yichen_server.workspaces w
                   ON w.workspace_id = a.workspace_id AND w.server_id = a.server_id
                 WHERE a.application_id = $1 AND a.workspace_id = $2 AND a.person_id = $3
                   AND a.device_id = $4 AND a.server_id = $5
                   AND a.status = 'pending_review' AND w.state = 'active'
                 FOR UPDATE",
                &[
                    &application.application_id,
                    &application.workspace_id,
                    &application.person_id,
                    &application.device_id,
                    &application.server_id,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        if pending.is_none() {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }

        let account_id = transaction.query_opt(
            "SELECT account_id FROM yichen_server.accounts WHERE application_id=$1 AND member_id IS NULL FOR UPDATE",
            &[&application.application_id],
        ).map_err(|_| ServerMembershipError::database())?.map(|row| row.get::<_, String>(0));

        let existing_member = if account_id.is_some() { None } else { transaction
            .query_opt(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members
                 WHERE workspace_id = $1 AND person_id = $2
                   AND NOT account_managed
                   AND status IN ('active', 'suspended')
                 FOR UPDATE",
                &[&application.workspace_id, &application.person_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .map(|row| row_to_member(&row))
            .transpose()? };
        let current_generation =
            current_policy_generation(&mut transaction, &application.workspace_id)
                .map_err(|_| ServerMembershipError::database())?
                .ok_or_else(|| {
                    ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord)
                })?;
        let is_new_member = existing_member.is_none();
        let mut member = existing_member.unwrap_or_else(|| proposed_member.clone());
        if let Some(account_id) = &account_id {
            if !is_new_member { return Err(ServerMembershipError::new(ServerMembershipErrorKind::StateConflict)); }
            member.member_id.clone_from(account_id);
        }
        if is_new_member {
            member.policy_generation = current_generation;
        }
        if member.workspace_id != application.workspace_id
            || member.server_id != application.server_id
            || member.person_id != application.person_id
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::CorruptRecord,
            ));
        }
        if member.status != ServerMemberStatus::Active {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        if is_new_member {
            insert_member(&mut transaction, &member, account_id.is_some())?;
            insert_member_groups(&mut transaction, &member)?;
            if authorization_active {
                crate::authorization::join_approved_member(&mut transaction, &member.workspace_id, &member.member_id, &member.primary_role_id,
                    &format!("join.{}", application.application_id), issued_at_unix_ms)
                    .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
            }
        }

        transaction.execute(
            "INSERT INTO yichen_server.member_profile_answers (member_id, field_id, answer_text)
             SELECT $1, field_id, answer_text
             FROM yichen_server.registration_application_answers WHERE application_id = $2
             ON CONFLICT (member_id, field_id) DO NOTHING",
            &[&member.member_id, &application.application_id],
        ).map_err(|_| ServerMembershipError::database())?;

        let mut actual_device = device.clone();
        actual_device.workspace_id.clone_from(&member.workspace_id);
        actual_device.member_id.clone_from(&member.member_id);
        validate_device_record(&actual_device)?;
        let existing_device = transaction
            .query_opt(
                "SELECT device_public_key, status
                 FROM yichen_server.member_devices
                 WHERE member_id = $1 AND device_id = $2
                 FOR UPDATE",
                &[&member.member_id, &actual_device.device_id],
            )
            .map_err(|_| ServerMembershipError::database())?;
        let mut existing_member_device_added = false;
        match existing_device {
            Some(row)
                if row.get::<_, String>(0) == actual_device.device_public_key
                    && row.get::<_, String>(1) == "allowed" => {}
            Some(_) => {
                return Err(ServerMembershipError::new(
                    ServerMembershipErrorKind::StateConflict,
                ));
            }
            None => {
                let allowed_count: i64 = transaction
                    .query_one(
                        "SELECT count(*) FROM yichen_server.member_devices
                         WHERE member_id = $1 AND status = 'allowed'",
                        &[&member.member_id],
                    )
                    .map_err(|_| ServerMembershipError::database())?
                    .get(0);
                if usize::try_from(allowed_count).unwrap_or(usize::MAX)
                    >= SERVER_MEMBER_CARD_MAX_DEVICES
                {
                    return Err(ServerMembershipError::new(
                        ServerMembershipErrorKind::DeviceLimitReached,
                    ));
                }
                insert_member_device(&mut transaction, &actual_device)?;
                existing_member_device_added = !is_new_member;
            }
        }
        if existing_member_device_added {
            member.policy_generation = advance_policy_generation(
                &mut transaction,
                &member.workspace_id,
                current_generation,
                issued_at_unix_ms,
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
        }

        let devices = transaction
            .query(
                "SELECT workspace_id, member_id, device_id, device_public_key,
                        device_name, device_type, status, added_at_unix_ms,
                        revoked_at_unix_ms
                 FROM yichen_server.member_devices
                 WHERE member_id = $1 AND status = 'allowed'
                 ORDER BY device_id ASC",
                &[&member.member_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .iter()
            .map(row_to_device)
            .collect::<Result<Vec<_>, _>>()?;
        let card = if let Some(account_id) = &account_id {
            let grant = transaction.query_opt("SELECT g.grant_id,a.credential_generation FROM yichen_server.accounts a JOIN yichen_server.account_grants g ON g.account_id=a.account_id WHERE a.account_id=$1 AND g.person_id=$2 AND g.device_id=$3 AND NOT g.revoked AND g.expires_at_unix_ms>$4 ORDER BY g.created_at_unix_ms DESC LIMIT 1", &[&account_id,&application.person_id,&application.device_id,&to_i64(issued_at_unix_ms)?]).map_err(|_| ServerMembershipError::database())?.ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
            transaction.execute("UPDATE yichen_server.accounts SET member_id=$2,updated_at_unix_ms=$3 WHERE account_id=$1 AND member_id IS NULL", &[&account_id,&member.member_id,&to_i64(issued_at_unix_ms)?]).map_err(|_| ServerMembershipError::database())?;
            create_account_member_card(server_signing_key, &member, &actual_device,
                yichen_contracts::ServerAccountAuthorization { grant_id: grant.get(0), credential_generation: from_i64(grant.get(1))? }, issued_at_unix_ms, expires_at_unix_ms)?
        } else {
            create_member_card_for_devices(server_signing_key, &member, &devices, issued_at_unix_ms, expires_at_unix_ms)?
        };
        let card_json = serde_json::to_string(&card)
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
        let card_id = random_hex::<16>(&IdentityCrypto::new())?;

        let updated = transaction
            .execute(
                "UPDATE yichen_server.registration_applications
                 SET status = 'approved', updated_at_unix_ms = $2
                 WHERE application_id = $1 AND status = 'pending_review'",
                &[&application.application_id, &to_i64(issued_at_unix_ms)?],
            )
            .map_err(|_| ServerMembershipError::database())?;
        if updated != 1 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.member_cards (
                    card_id, workspace_id, member_id, person_id, device_id, card_json,
                    issued_at_unix_ms, expires_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                &[
                    &card_id,
                    &member.workspace_id,
                    &member.member_id,
                    &member.person_id,
                    &actual_device.device_id,
                    &card_json,
                    &to_i64(card.claims.issued_at_unix_ms)?,
                    &to_i64(card.claims.expires_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())?;
        Ok(card)
    }

    pub fn load_or_reissue_member_card(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
        server_signing_key: &SigningKeyHandle,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<ServerMemberCard, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        validate_hex(person_id, 64)?;
        validate_hex(device_id, 32)?;
        if now_unix_ms == 0 || expires_at_unix_ms <= now_unix_ms {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421096)", &[])
            .map_err(|_| ServerMembershipError::database())?;
        let member_row = transaction
            .query_opt(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members
                 WHERE workspace_id = $1 AND person_id = $2 AND status = 'active'
                   AND NOT account_managed
                   AND NOT EXISTS (SELECT 1 FROM yichen_server.accounts a WHERE a.member_id = yichen_server.members.member_id)
                 FOR UPDATE",
                &[&workspace_id, &person_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let member = row_to_member(&member_row)?;
        if member.role == ServerMemberRole::Owner {
            // Server ownership is bound to the local owner identity/device record.
            // It is deliberately not exported as a reusable remote member card.
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        let devices = transaction
            .query(
                "SELECT workspace_id, member_id, device_id, device_public_key,
                        device_name, device_type, status, added_at_unix_ms,
                        revoked_at_unix_ms
                 FROM yichen_server.member_devices
                 WHERE member_id = $1 AND status = 'allowed'
                 ORDER BY device_id ASC
                 FOR SHARE",
                &[&member.member_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .iter()
            .map(row_to_device)
            .collect::<Result<Vec<_>, _>>()?;
        if !devices.iter().any(|device| device.device_id == device_id) {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::NotFound,
            ));
        }

        let latest = transaction
            .query_opt(
                "SELECT card_json
                 FROM yichen_server.member_cards
                 WHERE workspace_id = $1 AND member_id = $2 AND person_id = $3
                   AND device_id = $4 AND expires_at_unix_ms > $5
                 ORDER BY issued_at_unix_ms DESC, card_id DESC
                 LIMIT 1",
                &[
                    &workspace_id,
                    &member.member_id,
                    &person_id,
                    &device_id,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?
            .and_then(|row| {
                serde_json::from_str::<ServerMemberCard>(&row.get::<_, String>(0)).ok()
            });
        if let Some(card) = latest {
            let public_key_hex = hex(server_signing_key.public_key().as_bytes());
            if verify_member_card(&card, &public_key_hex).is_ok()
                && member_card_matches_current(&card, &member, &devices)
                && member_card_has_session_window(&card, now_unix_ms)
            {
                transaction
                    .commit()
                    .map_err(|_| ServerMembershipError::database())?;
                return Ok(card);
            }
        }

        let card = create_member_card_for_devices(
            server_signing_key,
            &member,
            &devices,
            now_unix_ms,
            expires_at_unix_ms,
        )?;
        let card_json = serde_json::to_string(&card)
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
        let card_id = random_hex::<16>(&IdentityCrypto::new())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.member_cards (
                    card_id, workspace_id, member_id, person_id, device_id, card_json,
                    issued_at_unix_ms, expires_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                &[
                    &card_id,
                    &workspace_id,
                    &member.member_id,
                    &person_id,
                    &device_id,
                    &card_json,
                    &to_i64(card.claims.issued_at_unix_ms)?,
                    &to_i64(card.claims.expires_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())?;
        Ok(card)
    }

    pub fn set_member_status(
        &self,
        workspace_id: &str,
        member_id: &str,
        status: ServerMemberStatus,
        updated_at_unix_ms: u64,
    ) -> Result<ServerMemberRecord, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        validate_hex(member_id, 32)?;
        if !matches!(
            status,
            ServerMemberStatus::Active | ServerMemberStatus::Suspended
        ) || updated_at_unix_ms == 0
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        if crate::authorization::membership_authorization_scope(&mut transaction, workspace_id).map_err(|_| ServerMembershipError::database())? {
            return Err(ServerMembershipError::new(ServerMembershipErrorKind::AuthorizationManagementRequired));
        }
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421096)", &[])
            .map_err(|_| ServerMembershipError::database())?;
        let row = transaction
            .query_opt(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members
                 WHERE workspace_id = $1 AND member_id = $2
                 FOR UPDATE",
                &[&workspace_id, &member_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let mut member = row_to_member(&row)?;
        if member.role == ServerMemberRole::Owner
            || member.status == ServerMemberStatus::Removed
            || updated_at_unix_ms < member.updated_at_unix_ms
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        if member.status == status {
            transaction
                .commit()
                .map_err(|_| ServerMembershipError::database())?;
            return Ok(member);
        }
        if status == ServerMemberStatus::Active {
            let active_duplicate = transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.members
                     WHERE workspace_id = $1 AND person_id = $2 AND status = 'active'
                       AND member_id <> $3
                       AND NOT account_managed
                       AND NOT (SELECT account_managed FROM yichen_server.members WHERE member_id=$3)
                     LIMIT 1",
                    &[&workspace_id, &member.person_id, &member_id],
                )
                .map_err(|_| ServerMembershipError::database())?;
            if active_duplicate.is_some() {
                return Err(ServerMembershipError::new(
                    ServerMembershipErrorKind::StateConflict,
                ));
            }
        }
        let updated = transaction
            .execute(
                "UPDATE yichen_server.members
                 SET status = $3, updated_at_unix_ms = $4
                 WHERE workspace_id = $1 AND member_id = $2
                   AND role <> 'owner' AND status <> 'removed'",
                &[
                    &workspace_id,
                    &member_id,
                    &member_status_as_str(status),
                    &to_i64(updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        if updated != 1 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        let current_generation = current_policy_generation(&mut transaction, workspace_id)
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord))?;
        let policy_generation = advance_policy_generation(
            &mut transaction,
            workspace_id,
            current_generation,
            updated_at_unix_ms,
        )
        .map_err(|_| ServerMembershipError::database())?
        .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
        member.status = status;
        member.policy_generation = policy_generation;
        member.updated_at_unix_ms = updated_at_unix_ms;
        validate_member_record(&member)?;
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())?;
        Ok(member)
    }

    pub fn leave_member(
        &self,
        workspace_id: &str,
        member_id: &str,
        person_id: &str,
        updated_at_unix_ms: u64,
    ) -> Result<ServerMemberRecord, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        validate_hex(member_id, 32)?;
        validate_hex(person_id, 64)?;
        if updated_at_unix_ms == 0 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        crate::authorization::protect_member_identity(&mut transaction, workspace_id, member_id)
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421096)", &[])
            .map_err(|_| ServerMembershipError::database())?;
        let row = transaction
            .query_opt(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id, account_managed
                 FROM yichen_server.members
                 WHERE workspace_id = $1 AND member_id = $2
                 FOR UPDATE",
                &[&workspace_id, &member_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let mut member = row_to_member(&row)?;
        if row.get::<_, bool>("account_managed") {
            return Err(ServerMembershipError::new(ServerMembershipErrorKind::StateConflict));
        }
        validate_leave_candidate(&member, person_id, updated_at_unix_ms)?;
        let updated = transaction
            .execute(
                "UPDATE yichen_server.members
                 SET status = 'removed', updated_at_unix_ms = $3
                 WHERE workspace_id = $1 AND member_id = $2
                   AND person_id = $4 AND role <> 'owner' AND status = 'active'
                   AND NOT account_managed",
                &[
                    &workspace_id,
                    &member_id,
                    &to_i64(updated_at_unix_ms)?,
                    &person_id,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        if updated != 1 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        transaction
            .execute(
                "UPDATE yichen_server.member_devices
                 SET status = 'revoked', revoked_at_unix_ms = COALESCE(revoked_at_unix_ms, $3)
                 WHERE workspace_id = $1 AND member_id = $2 AND status = 'allowed'",
                &[&workspace_id, &member_id, &to_i64(updated_at_unix_ms)?],
            )
            .map_err(|_| ServerMembershipError::database())?;
        let current_generation = current_policy_generation(&mut transaction, workspace_id)
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord))?;
        member.policy_generation = advance_policy_generation(
            &mut transaction,
            workspace_id,
            current_generation,
            updated_at_unix_ms,
        )
        .map_err(|_| ServerMembershipError::database())?
        .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
        member.status = ServerMemberStatus::Removed;
        member.updated_at_unix_ms = updated_at_unix_ms;
        validate_member_record(&member)?;
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())?;
        Ok(member)
    }

    pub fn revoke_member_device(
        &self,
        workspace_id: &str,
        member_id: &str,
        device_id: &str,
        revoked_at_unix_ms: u64,
    ) -> Result<ServerMemberDeviceRecord, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        validate_hex(member_id, 32)?;
        validate_hex(device_id, 32)?;
        if revoked_at_unix_ms == 0 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        if crate::authorization::membership_authorization_scope(&mut transaction, workspace_id).map_err(|_| ServerMembershipError::database())? {
            return Err(ServerMembershipError::new(ServerMembershipErrorKind::AuthorizationManagementRequired));
        }
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421096)", &[])
            .map_err(|_| ServerMembershipError::database())?;
        let member_row = transaction
            .query_opt(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members
                 WHERE workspace_id = $1 AND member_id = $2
                 FOR UPDATE",
                &[&workspace_id, &member_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let member = row_to_member(&member_row)?;
        if member.role == ServerMemberRole::Owner
            || member.status == ServerMemberStatus::Removed
            || revoked_at_unix_ms < member.updated_at_unix_ms
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        let device_row = transaction
            .query_opt(
                "SELECT workspace_id, member_id, device_id, device_public_key,
                        device_name, device_type, status, added_at_unix_ms,
                        revoked_at_unix_ms
                 FROM yichen_server.member_devices
                 WHERE workspace_id = $1 AND member_id = $2 AND device_id = $3
                 FOR UPDATE",
                &[&workspace_id, &member_id, &device_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let mut device = row_to_device(&device_row)?;
        if device.status == ServerMemberDeviceStatus::Revoked {
            transaction
                .commit()
                .map_err(|_| ServerMembershipError::database())?;
            return Ok(device);
        }
        let updated = transaction
            .execute(
                "UPDATE yichen_server.member_devices
                 SET status = 'revoked', revoked_at_unix_ms = $4
                 WHERE workspace_id = $1 AND member_id = $2 AND device_id = $3
                   AND status = 'allowed'",
                &[
                    &workspace_id,
                    &member_id,
                    &device_id,
                    &to_i64(revoked_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        if updated != 1 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        let current_generation = current_policy_generation(&mut transaction, workspace_id)
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord))?;
        advance_policy_generation(
            &mut transaction,
            workspace_id,
            current_generation,
            revoked_at_unix_ms,
        )
        .map_err(|_| ServerMembershipError::database())?
        .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
        device.status = ServerMemberDeviceStatus::Revoked;
        device.revoked_at_unix_ms = Some(revoked_at_unix_ms);
        validate_device_record(&device)?;
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())?;
        Ok(device)
    }

    pub fn set_member_role(
        &self,
        workspace_id: &str,
        member_id: &str,
        primary_role_id: &str,
        updated_at_unix_ms: u64,
    ) -> Result<ServerMemberRecord, ServerMembershipError> {
        validate_hex(workspace_id, 32)?;
        validate_hex(member_id, 32)?;
        validate_role_id(primary_role_id)?;
        if updated_at_unix_ms == 0 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerMembershipError::database())?;
        if crate::authorization::membership_authorization_scope(&mut transaction, workspace_id).map_err(|_| ServerMembershipError::database())? {
            return Err(ServerMembershipError::new(ServerMembershipErrorKind::AuthorizationManagementRequired));
        }
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421096)", &[])
            .map_err(|_| ServerMembershipError::database())?;
        let row = transaction
            .query_opt(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members
                 WHERE workspace_id = $1 AND member_id = $2 FOR UPDATE",
                &[&workspace_id, &member_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let mut member = row_to_member(&row)?;
        if member.role == ServerMemberRole::Owner
            || member.status == ServerMemberStatus::Removed
            || updated_at_unix_ms < member.updated_at_unix_ms
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ));
        }
        let role_row = transaction
            .query_opt(
                "SELECT role_kind FROM yichen_server.server_roles
                 WHERE workspace_id = $1 AND role_id = $2",
                &[&workspace_id, &primary_role_id],
            )
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::NotFound))?;
        let role = member_role_from_kind(parse_role_kind(role_row.get(0))?);
        if member.primary_role_id == primary_role_id && member.role == role {
            transaction
                .commit()
                .map_err(|_| ServerMembershipError::database())?;
            return Ok(member);
        }
        let previous_role_id = member.primary_role_id.clone();
        member.primary_role_id = primary_role_id.to_owned();
        member.role = role;
        member.group_ids.retain(|group| group != &previous_role_id);
        member.group_ids = normalized_groups(&member.group_ids, primary_role_id);
        let groups_json = serde_json::to_string(&member.group_ids)
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
        transaction
            .execute(
                "UPDATE yichen_server.members
                 SET role = $3, primary_role_id = $4, group_ids_json = $5,
                     updated_at_unix_ms = $6
                 WHERE workspace_id = $1 AND member_id = $2 AND role <> 'owner'",
                &[
                    &workspace_id,
                    &member_id,
                    &role_as_str(role),
                    &primary_role_id,
                    &groups_json,
                    &to_i64(updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .execute(
                "DELETE FROM yichen_server.member_group_memberships
                 WHERE workspace_id = $1 AND member_id = $2 AND group_id = $3",
                &[&workspace_id, &member_id, &previous_role_id],
            )
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.member_group_memberships (
                    workspace_id, member_id, group_id
                 ) VALUES ($1, $2, $3)
                 ON CONFLICT (workspace_id, member_id, group_id) DO NOTHING",
                &[&workspace_id, &member_id, &primary_role_id],
            )
            .map_err(|_| ServerMembershipError::database())?;
        let current_generation = current_policy_generation(&mut transaction, workspace_id)
            .map_err(|_| ServerMembershipError::database())?
            .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord))?;
        member.policy_generation = advance_policy_generation(
            &mut transaction,
            workspace_id,
            current_generation,
            updated_at_unix_ms,
        )
        .map_err(|_| ServerMembershipError::database())?
        .ok_or_else(|| ServerMembershipError::new(ServerMembershipErrorKind::StateConflict))?;
        member.updated_at_unix_ms = updated_at_unix_ms;
        validate_member_record(&member)?;
        transaction
            .commit()
            .map_err(|_| ServerMembershipError::database())?;
        Ok(member)
    }

    pub fn reject_application(
        &self,
        application_id: &str,
        decided_at_unix_ms: u64,
    ) -> Result<(), ServerMembershipError> {
        validate_hex(application_id, 32)?;
        if decided_at_unix_ms == 0 {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client.transaction().map_err(|_| ServerMembershipError::database())?;
        let updated = transaction
            .execute(
                "UPDATE yichen_server.registration_applications
                 SET status = 'rejected', updated_at_unix_ms = $2
                 WHERE application_id = $1 AND status = 'pending_review'",
                &[&application_id, &to_i64(decided_at_unix_ms)?],
            )
            .map_err(|_| ServerMembershipError::database())?;
        if updated == 1 {
            transaction.execute("DELETE FROM yichen_server.accounts WHERE application_id=$1 AND member_id IS NULL", &[&application_id]).map_err(|_| ServerMembershipError::database())?;
            transaction.commit().map_err(|_| ServerMembershipError::database())?;
            Ok(())
        } else {
            Err(ServerMembershipError::new(
                ServerMembershipErrorKind::StateConflict,
            ))
        }
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerMembershipError> {
        self.client
            .lock()
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::Unavailable))
    }
}

fn insert_member(
    transaction: &mut postgres::Transaction<'_>,
    member: &ServerMemberRecord,
    account_managed: bool,
) -> Result<(), ServerMembershipError> {
    transaction
        .execute(
            "INSERT INTO yichen_server.members (
                member_id, workspace_id, server_id, person_id, display_name, role, status,
                group_ids_json, policy_generation, created_at_unix_ms, updated_at_unix_ms,
                primary_role_id, account_managed
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            &[
                &member.member_id,
                &member.workspace_id,
                &member.server_id,
                &member.person_id,
                &member.display_name,
                &role_as_str(member.role),
                &member_status_as_str(member.status),
                &serde_json::to_string(&member.group_ids).map_err(|_| {
                    ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput)
                })?,
                &to_i64(member.policy_generation)?,
                &to_i64(member.created_at_unix_ms)?,
                &to_i64(member.updated_at_unix_ms)?,
                &member.primary_role_id,
                &account_managed,
            ],
        )
        .map_err(|_| ServerMembershipError::database())?;
    transaction
        .execute(
            "INSERT INTO yichen_server.policy_state (
                workspace_id, policy_generation, updated_at_unix_ms
             ) VALUES ($1, $2, $3)
             ON CONFLICT (workspace_id) DO NOTHING",
            &[
                &member.workspace_id,
                &to_i64(member.policy_generation)?,
                &to_i64(member.updated_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerMembershipError::database())?;
    Ok(())
}

fn insert_member_groups(
    transaction: &mut postgres::Transaction<'_>,
    member: &ServerMemberRecord,
) -> Result<(), ServerMembershipError> {
    for group_id in &member.group_ids {
        let system_group = group_id == SERVER_POLICY_DEFAULT_GROUP_ID;
        let display_name = if system_group {
            "全部成员"
        } else {
            group_id.as_str()
        };
        transaction
            .execute(
                "INSERT INTO yichen_server.user_groups (
                    workspace_id, group_id, display_name, system_group,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (workspace_id, group_id) DO NOTHING",
                &[
                    &member.workspace_id,
                    group_id,
                    &display_name,
                    &system_group,
                    &to_i64(member.created_at_unix_ms)?,
                    &to_i64(member.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerMembershipError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.member_group_memberships (
                    workspace_id, member_id, group_id
                 ) VALUES ($1, $2, $3)
                 ON CONFLICT (workspace_id, member_id, group_id) DO NOTHING",
                &[&member.workspace_id, &member.member_id, group_id],
            )
            .map_err(|_| ServerMembershipError::database())?;
    }
    Ok(())
}

fn insert_member_device(
    transaction: &mut postgres::Transaction<'_>,
    device: &ServerMemberDeviceRecord,
) -> Result<(), ServerMembershipError> {
    transaction
        .execute(
            "INSERT INTO yichen_server.member_devices (
                workspace_id, member_id, device_id, device_public_key,
                device_name, device_type, status, added_at_unix_ms, revoked_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL)",
            &[
                &device.workspace_id,
                &device.member_id,
                &device.device_id,
                &device.device_public_key,
                &device.device_name,
                &device_type_as_str(device.device_type),
                &device.status.as_str(),
                &to_i64(device.added_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerMembershipError::database())?;
    Ok(())
}

pub fn create_member_card(
    server_signing_key: &SigningKeyHandle,
    member: &ServerMemberRecord,
    device: &ServerMemberDeviceRecord,
    expires_at_unix_ms: u64,
) -> Result<ServerMemberCard, ServerMembershipError> {
    create_member_card_for_devices(
        server_signing_key,
        member,
        std::slice::from_ref(device),
        member.created_at_unix_ms,
        expires_at_unix_ms,
    )
}

pub fn create_member_card_for_devices(
    server_signing_key: &SigningKeyHandle,
    member: &ServerMemberRecord,
    devices: &[ServerMemberDeviceRecord],
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<ServerMemberCard, ServerMembershipError> {
    validate_member_record(member)?;
    if member.status != ServerMemberStatus::Active
        || devices.is_empty()
        || devices.len() > SERVER_MEMBER_CARD_MAX_DEVICES
        || issued_at_unix_ms == 0
        || issued_at_unix_ms < member.created_at_unix_ms
        || expires_at_unix_ms <= issued_at_unix_ms
    {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    let mut devices = devices.to_vec();
    devices.sort_unstable_by(|left, right| left.device_id.cmp(&right.device_id));
    for (index, device) in devices.iter().enumerate() {
        validate_device_record(device)?;
        if device.member_id != member.member_id
            || device.workspace_id != member.workspace_id
            || index > 0 && devices[index - 1].device_id == device.device_id
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
    }
    let claims = ServerMemberCardClaims {
        schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
        server_id: member.server_id.clone(),
        workspace_id: member.workspace_id.clone(),
        member_id: member.member_id.clone(),
        person_id: member.person_id.clone(),
        account_authorization: None,
        role: member.role,
        primary_role_id: member.primary_role_id.clone(),
        status: member.status,
        group_ids: member.group_ids.clone(),
        allowed_devices: devices
            .iter()
            .map(|device| ServerMemberDeviceClaim {
                device_id: device.device_id.clone(),
                device_public_key: device.device_public_key.clone(),
            })
            .collect(),
        policy_generation: member.policy_generation,
        issued_at_unix_ms,
        expires_at_unix_ms,
    };
    claims
        .validate()
        .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
    let signature = server_signing_key.sign(
        &SignatureDomain::new(MEMBER_CARD_SIGNATURE_DOMAIN)
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::CryptoFailed))?,
        &serde_json::to_vec(&claims)
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?,
    );
    let card = ServerMemberCard {
        claims,
        signature: hex(signature.as_bytes()),
    };
    card.validate()
        .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
    Ok(card)
}

pub(crate) fn create_account_member_card(
    server_signing_key: &SigningKeyHandle,
    member: &ServerMemberRecord,
    device: &ServerMemberDeviceRecord,
    authorization: yichen_contracts::ServerAccountAuthorization,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<ServerMemberCard, ServerMembershipError> {
    if member.role == ServerMemberRole::Owner { return Err(ServerMembershipError::new(ServerMembershipErrorKind::StateConflict)); }
    let mut card = create_member_card_for_devices(server_signing_key, member, std::slice::from_ref(device), issued_at_unix_ms, expires_at_unix_ms)?;
    card.claims.account_authorization = Some(authorization);
    card.claims.validate().map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?;
    card.signature = hex(server_signing_key.sign(&SignatureDomain::new(MEMBER_CARD_SIGNATURE_DOMAIN).map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::CryptoFailed))?, &serde_json::to_vec(&card.claims).map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))?).as_bytes());
    Ok(card)
}

fn member_card_matches_current(
    card: &ServerMemberCard,
    member: &ServerMemberRecord,
    devices: &[ServerMemberDeviceRecord],
) -> bool {
    card.claims.server_id == member.server_id
        && card.claims.workspace_id == member.workspace_id
        && card.claims.member_id == member.member_id
        && card.claims.person_id == member.person_id
        && card.claims.role == member.role
        && card.claims.primary_role_id == member.primary_role_id
        && card.claims.status == member.status
        && card.claims.group_ids == member.group_ids
        && card.claims.policy_generation == member.policy_generation
        && card.claims.allowed_devices.len() == devices.len()
        && card
            .claims
            .allowed_devices
            .iter()
            .zip(devices)
            .all(|(claim, device)| {
                claim.device_id == device.device_id
                    && claim.device_public_key == device.device_public_key
            })
}

fn member_card_has_session_window(card: &ServerMemberCard, now_unix_ms: u64) -> bool {
    card.claims.expires_at_unix_ms
        >= now_unix_ms.saturating_add(SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS)
}

pub fn verify_member_card(
    card: &ServerMemberCard,
    server_public_key_hex: &str,
) -> Result<(), ServerMembershipError> {
    yichen_interconnect::client::verify_member_card(card, server_public_key_hex)
        .map_err(|error| ServerMembershipError::new(match error {
            yichen_interconnect::client::MemberCardError::InvalidInput => ServerMembershipErrorKind::InvalidInput,
            yichen_interconnect::client::MemberCardError::CryptoFailed => ServerMembershipErrorKind::CryptoFailed,
            yichen_interconnect::client::MemberCardError::SignatureInvalid => ServerMembershipErrorKind::SignatureInvalid,
        }))
}

fn ensure_owner_can_review(
    owner: ServerOwnerRecord,
    request: &ServerMemberReviewRequest,
) -> Result<(), ServerMembershipError> {
    if owner.person_id != request.reviewer_person_id
        || owner.device_id != request.reviewer_device_id
    {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::ReviewerNotOwner,
        ));
    }
    Ok(())
}

fn normalized_groups(input: &[String], primary_role_id: &str) -> Vec<String> {
    let mut groups = BTreeSet::new();
    groups.insert(SERVER_POLICY_DEFAULT_GROUP_ID.to_owned());
    groups.insert(primary_role_id.to_owned());
    groups.extend(input.iter().cloned());
    groups.into_iter().collect()
}

fn row_to_application(
    row: &postgres::Row,
) -> Result<RegistrationApplicationRecord, ServerMembershipError> {
    let record = RegistrationApplicationRecord {
        application_id: row.get(0),
        workspace_id: row.get(1),
        server_id: row.get(2),
        person_id: row.get(3),
        identity_public_key: row.get(4),
        display_name: row.get(5),
        device_id: row.get(6),
        device_public_key: row.get(7),
        device_name: row.get(8),
        device_type: parse_device_type(row.get(9))?,
        device_license_base64: row.get(10),
        client_note: row.get(11),
        registration_policy_revision: row.get::<_, Option<i64>>(17).map(from_i64).transpose()?,
        answers: Vec::<RegistrationAnswerRecord>::new(),
        status: parse_registration_status(row.get(12))?,
        request_fingerprint: row.get(13),
        submitted_at_unix_ms: from_i64(row.get(14))?,
        updated_at_unix_ms: from_i64(row.get(15))?,
        expires_at_unix_ms: from_i64(row.get(16))?,
    };
    validate_registration_record(&record)?;
    Ok(record)
}

fn row_to_member(row: &postgres::Row) -> Result<ServerMemberRecord, ServerMembershipError> {
    let group_ids_json: String = row.get(7);
    let record = ServerMemberRecord {
        member_id: row.get(0),
        workspace_id: row.get(1),
        server_id: row.get(2),
        person_id: row.get(3),
        display_name: row.get(4),
        role: parse_member_role(row.get(5))?,
        primary_role_id: row.get(11),
        status: parse_member_status(row.get(6))?,
        group_ids: serde_json::from_str(&group_ids_json)
            .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord))?,
        policy_generation: from_i64(row.get(8))?,
        created_at_unix_ms: from_i64(row.get(9))?,
        updated_at_unix_ms: from_i64(row.get(10))?,
    };
    validate_member_record(&record)?;
    Ok(record)
}

fn row_to_device(row: &postgres::Row) -> Result<ServerMemberDeviceRecord, ServerMembershipError> {
    let record = ServerMemberDeviceRecord {
        workspace_id: row.get(0),
        member_id: row.get(1),
        device_id: row.get(2),
        device_public_key: row.get(3),
        device_name: row.get(4),
        device_type: parse_device_type(row.get(5))?,
        status: parse_member_device_status(row.get(6))?,
        added_at_unix_ms: from_i64(row.get(7))?,
        revoked_at_unix_ms: row.get::<_, Option<i64>>(8).map(from_i64).transpose()?,
    };
    validate_device_record(&record)?;
    Ok(record)
}

fn validate_owner(owner: &ServerOwnerRecord) -> Result<(), ServerMembershipError> {
    validate_hex(&owner.workspace_id, 32)?;
    validate_hex(&owner.person_id, 64)?;
    validate_hex(&owner.identity_public_key, 64)?;
    validate_hex(&owner.device_id, 32)?;
    validate_hex(&owner.device_public_key, 64)?;
    if owner.bound_at_unix_ms == 0 {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_registration_record(
    record: &RegistrationApplicationRecord,
) -> Result<(), ServerMembershipError> {
    validate_hex(&record.application_id, 32)?;
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.server_id, 32)?;
    validate_hex(&record.person_id, 64)?;
    validate_hex(&record.identity_public_key, 64)?;
    validate_visible(&record.display_name, 128)?;
    validate_hex(&record.device_id, 32)?;
    validate_hex(&record.device_public_key, 64)?;
    validate_visible(&record.device_name, 128)?;
    validate_hex(&record.request_fingerprint, 64)?;
    if record.status != ServerRegistrationApplicationStatus::PendingReview
        || record.submitted_at_unix_ms == 0
        || record.updated_at_unix_ms == 0
        || record.expires_at_unix_ms <= record.submitted_at_unix_ms
    {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_member_record(record: &ServerMemberRecord) -> Result<(), ServerMembershipError> {
    validate_hex(&record.member_id, 32)?;
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.server_id, 32)?;
    validate_hex(&record.person_id, 64)?;
    validate_visible(&record.display_name, 128)?;
    validate_role_id(&record.primary_role_id)?;
    if record.policy_generation == 0
        || record.created_at_unix_ms == 0
        || record.updated_at_unix_ms < record.created_at_unix_ms
        || record.group_ids.is_empty()
        || record.group_ids.len() > SERVER_MEMBER_CARD_MAX_GROUPS
        || record.group_ids.windows(2).any(|pair| pair[0] >= pair[1])
        || record
            .group_ids
            .iter()
            .any(|group_id| validate_role_id(group_id).is_err())
        || !record
            .group_ids
            .iter()
            .any(|group| group == &record.primary_role_id)
    {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    if record.role == ServerMemberRole::Owner {
        if record.primary_role_id != "core_administrator"
            || record.status != ServerMemberStatus::Active
        {
            return Err(ServerMembershipError::new(
                ServerMembershipErrorKind::InvalidInput,
            ));
        }
        return Ok(());
    }
    let claims = ServerMemberCardClaims {
        schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
        server_id: record.server_id.clone(),
        workspace_id: record.workspace_id.clone(),
        member_id: record.member_id.clone(),
        person_id: record.person_id.clone(),
        account_authorization: None,
        role: record.role,
        primary_role_id: record.primary_role_id.clone(),
        status: record.status,
        group_ids: record.group_ids.clone(),
        allowed_devices: vec![ServerMemberDeviceClaim {
            device_id: "11111111111111111111111111111111".to_owned(),
            device_public_key: "1".repeat(64),
        }],
        policy_generation: record.policy_generation,
        issued_at_unix_ms: record.created_at_unix_ms,
        expires_at_unix_ms: record.created_at_unix_ms.saturating_add(1),
    };
    claims
        .validate()
        .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))
}

fn validate_device_record(record: &ServerMemberDeviceRecord) -> Result<(), ServerMembershipError> {
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.member_id, 32)?;
    validate_hex(&record.device_id, 32)?;
    validate_hex(&record.device_public_key, 64)?;
    validate_visible(&record.device_name, 128)?;
    let status_timestamps_are_consistent = match (record.status, record.revoked_at_unix_ms) {
        (ServerMemberDeviceStatus::Allowed, None) => true,
        (ServerMemberDeviceStatus::Revoked, Some(revoked_at_unix_ms)) => {
            revoked_at_unix_ms >= record.added_at_unix_ms
        }
        _ => false,
    };
    if record.added_at_unix_ms == 0 || !status_timestamps_are_consistent {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn parse_device_type(value: &str) -> Result<ServerRegistrationDeviceType, ServerMembershipError> {
    match value {
        "desktop" => Ok(ServerRegistrationDeviceType::Desktop),
        "laptop" => Ok(ServerRegistrationDeviceType::Laptop),
        "phone" => Ok(ServerRegistrationDeviceType::Phone),
        "tablet" => Ok(ServerRegistrationDeviceType::Tablet),
        "server" => Ok(ServerRegistrationDeviceType::Server),
        _ => Err(ServerMembershipError::new(
            ServerMembershipErrorKind::CorruptRecord,
        )),
    }
}

fn device_type_as_str(value: ServerRegistrationDeviceType) -> &'static str {
    match value {
        ServerRegistrationDeviceType::Desktop => "desktop",
        ServerRegistrationDeviceType::Laptop => "laptop",
        ServerRegistrationDeviceType::Phone => "phone",
        ServerRegistrationDeviceType::Tablet => "tablet",
        ServerRegistrationDeviceType::Server => "server",
    }
}

fn parse_registration_status(
    value: &str,
) -> Result<ServerRegistrationApplicationStatus, ServerMembershipError> {
    match value {
        "pending_review" => Ok(ServerRegistrationApplicationStatus::PendingReview),
        _ => Err(ServerMembershipError::new(
            ServerMembershipErrorKind::CorruptRecord,
        )),
    }
}

fn parse_member_role(value: &str) -> Result<ServerMemberRole, ServerMembershipError> {
    match value {
        "owner" => Ok(ServerMemberRole::Owner),
        "core_administrator" => Ok(ServerMemberRole::CoreAdministrator),
        "administrator" => Ok(ServerMemberRole::Administrator),
        "member" => Ok(ServerMemberRole::Member),
        "custom" => Ok(ServerMemberRole::Custom),
        _ => Err(ServerMembershipError::new(
            ServerMembershipErrorKind::CorruptRecord,
        )),
    }
}

fn parse_member_status(value: &str) -> Result<ServerMemberStatus, ServerMembershipError> {
    match value {
        "active" => Ok(ServerMemberStatus::Active),
        "suspended" => Ok(ServerMemberStatus::Suspended),
        "removed" => Ok(ServerMemberStatus::Removed),
        _ => Err(ServerMembershipError::new(
            ServerMembershipErrorKind::CorruptRecord,
        )),
    }
}

fn parse_member_device_status(
    value: &str,
) -> Result<ServerMemberDeviceStatus, ServerMembershipError> {
    match value {
        "allowed" => Ok(ServerMemberDeviceStatus::Allowed),
        "revoked" => Ok(ServerMemberDeviceStatus::Revoked),
        _ => Err(ServerMembershipError::new(
            ServerMembershipErrorKind::CorruptRecord,
        )),
    }
}

fn role_as_str(value: ServerMemberRole) -> &'static str {
    match value {
        ServerMemberRole::Owner => "owner",
        ServerMemberRole::CoreAdministrator => "core_administrator",
        ServerMemberRole::Administrator => "administrator",
        ServerMemberRole::Member => "member",
        ServerMemberRole::Custom => "custom",
    }
}

const fn member_role_from_kind(kind: ServerRoleKind) -> ServerMemberRole {
    match kind {
        ServerRoleKind::CoreAdministrator => ServerMemberRole::CoreAdministrator,
        ServerRoleKind::Administrator => ServerMemberRole::Administrator,
        ServerRoleKind::Member => ServerMemberRole::Member,
        ServerRoleKind::Custom => ServerMemberRole::Custom,
    }
}

fn parse_role_kind(value: &str) -> Result<ServerRoleKind, ServerMembershipError> {
    match value {
        "core_administrator" => Ok(ServerRoleKind::CoreAdministrator),
        "administrator" => Ok(ServerRoleKind::Administrator),
        "member" => Ok(ServerRoleKind::Member),
        "custom" => Ok(ServerRoleKind::Custom),
        _ => Err(ServerMembershipError::new(
            ServerMembershipErrorKind::CorruptRecord,
        )),
    }
}

fn validate_role_id(value: &str) -> Result<(), ServerMembershipError> {
    if value.is_empty()
        || value.len() > 64
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn member_status_as_str(value: ServerMemberStatus) -> &'static str {
    match value {
        ServerMemberStatus::Active => "active",
        ServerMemberStatus::Suspended => "suspended",
        ServerMemberStatus::Removed => "removed",
    }
}

fn validate_leave_candidate(
    member: &ServerMemberRecord,
    person_id: &str,
    updated_at_unix_ms: u64,
) -> Result<(), ServerMembershipError> {
    if member.person_id != person_id
        || member.role == ServerMemberRole::Owner
        || member.status != ServerMemberStatus::Active
        || updated_at_unix_ms < member.updated_at_unix_ms
    {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::StateConflict,
        ));
    }
    Ok(())
}

fn validate_visible(value: &str, max_chars: usize) -> Result<(), ServerMembershipError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_hex(value: &str, length: usize) -> Result<(), ServerMembershipError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ServerMembershipError::new(
            ServerMembershipErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, ServerMembershipError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::CryptoFailed))
}

fn to_i64(value: u64) -> Result<i64, ServerMembershipError> {
    i64::try_from(value)
        .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ServerMembershipError> {
    u64::try_from(value)
        .map_err(|_| ServerMembershipError::new(ServerMembershipErrorKind::CorruptRecord))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        value.push(char::from(DIGITS[usize::from(byte >> 4)]));
        value.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    value
}

fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2 {
        return None;
    }
    let mut output = [0_u8; N];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        output[index] = decode_nibble(pair[0])? << 4 | decode_nibble(pair[1])?;
    }
    Some(output)
}

fn decode_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerMembershipErrorKind {
    InvalidInput,
    ReviewerNotOwner,
    Expired,
    SignatureInvalid,
    StateConflict,
    AuthorizationManagementRequired,
    DeviceLimitReached,
    NotFound,
    CorruptRecord,
    CryptoFailed,
    DatabaseFailure,
    Unavailable,
}

pub struct ServerMembershipError {
    kind: ServerMembershipErrorKind,
}

impl ServerMembershipError {
    const fn new(kind: ServerMembershipErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerMembershipErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerMembershipErrorKind {
        self.kind
    }
}

impl fmt::Debug for ServerMembershipError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerMembershipError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ServerMembershipError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "server membership failed ({:?})", self.kind)
    }
}

impl Error for ServerMembershipError {}

#[cfg(test)]
mod tests {
    use yichen_contracts::{SERVER_MEMBER_CARD_DEFAULT_GROUP, SERVER_ROLE_MEMBER_ID};
    use yichen_identity::IdentityCrypto;

    use super::*;

    fn member() -> ServerMemberRecord {
        ServerMemberRecord {
            member_id: "11111111111111111111111111111111".into(),
            workspace_id: "22222222222222222222222222222222".into(),
            server_id: "33333333333333333333333333333333".into(),
            person_id: "4444444444444444444444444444444444444444444444444444444444444444".into(),
            display_name: "Alice".into(),
            role: ServerMemberRole::Member,
            primary_role_id: SERVER_ROLE_MEMBER_ID.into(),
            status: ServerMemberStatus::Active,
            group_ids: vec![
                SERVER_MEMBER_CARD_DEFAULT_GROUP.into(),
                SERVER_ROLE_MEMBER_ID.into(),
            ],
            policy_generation: 1,
            created_at_unix_ms: 1_000,
            updated_at_unix_ms: 1_000,
        }
    }

    fn device() -> ServerMemberDeviceRecord {
        ServerMemberDeviceRecord {
            workspace_id: "22222222222222222222222222222222".into(),
            member_id: "11111111111111111111111111111111".into(),
            device_id: "55555555555555555555555555555555".into(),
            device_public_key: "6666666666666666666666666666666666666666666666666666666666666666"
                .into(),
            device_name: "Alice laptop".into(),
            device_type: ServerRegistrationDeviceType::Laptop,
            status: ServerMemberDeviceStatus::Allowed,
            added_at_unix_ms: 1_000,
            revoked_at_unix_ms: None,
        }
    }

    #[test]
    fn member_card_is_signed_by_server_key_and_binds_device_policy() {
        let signing = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let card = create_member_card(&signing, &member(), &device(), 2_000).expect("card");
        verify_member_card(&card, &hex(signing.public_key().as_bytes())).expect("valid card");
        assert_eq!(card.claims.allowed_devices[0].device_id, device().device_id);
        assert_eq!(card.claims.group_ids, member().group_ids);
    }

    #[test]
    fn reissued_member_card_contains_every_active_device_in_canonical_order() {
        let signing = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let first = device();
        let mut second = device();
        second.device_id = "11111111111111111111111111111111".into();
        second.device_public_key =
            "2222222222222222222222222222222222222222222222222222222222222222".into();
        second.device_name = "Alice desktop".into();
        let card = create_member_card_for_devices(
            &signing,
            &member(),
            &[first.clone(), second.clone()],
            1_500,
            3_000,
        )
        .expect("multi-device card");

        verify_member_card(&card, &hex(signing.public_key().as_bytes())).expect("valid card");
        assert_eq!(card.claims.issued_at_unix_ms, 1_500);
        assert_eq!(card.claims.allowed_devices.len(), 2);
        assert_eq!(card.claims.allowed_devices[0].device_id, second.device_id);
        assert_eq!(card.claims.allowed_devices[1].device_id, first.device_id);
    }

    #[test]
    fn near_expiry_member_card_is_not_reused_for_a_new_session() {
        let signing = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let now = 2_000;
        let card = create_member_card_for_devices(
            &signing,
            &member(),
            &[device()],
            1_500,
            now + SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS * 2,
        )
        .expect("member card");
        assert!(member_card_has_session_window(&card, now));
        assert!(!member_card_has_session_window(
            &card,
            card.claims.expires_at_unix_ms - SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS + 1,
        ));
    }

    #[test]
    fn suspended_member_record_is_valid_but_cannot_receive_a_live_card() {
        let signing = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let mut suspended = member();
        suspended.status = ServerMemberStatus::Suspended;
        suspended.updated_at_unix_ms = 1_500;

        validate_member_record(&suspended).expect("stored suspended member");
        assert_eq!(
            create_member_card_for_devices(&signing, &suspended, &[device()], 1_500, 3_000)
                .expect_err("suspended member card")
                .kind(),
            ServerMembershipErrorKind::InvalidInput
        );
    }

    #[test]
    fn owner_principal_is_local_storage_and_not_a_remote_member_card() {
        let signing = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let mut owner = member();
        owner.role = ServerMemberRole::Owner;
        owner.primary_role_id = "core_administrator".to_owned();
        owner.group_ids = vec![
            SERVER_MEMBER_CARD_DEFAULT_GROUP.to_owned(),
            "core_administrator".to_owned(),
        ];

        validate_member_record(&owner).expect("local owner principal");
        assert_eq!(
            create_member_card_for_devices(&signing, &owner, &[device()], 1_500, 3_000)
                .expect_err("owner is never exported as a remote member card")
                .kind(),
            ServerMembershipErrorKind::InvalidInput
        );
    }

    #[test]
    fn revoked_device_record_requires_a_monotonic_revocation_time() {
        let mut revoked = device();
        revoked.status = ServerMemberDeviceStatus::Revoked;
        revoked.revoked_at_unix_ms = Some(revoked.added_at_unix_ms + 1);
        validate_device_record(&revoked).expect("stored revoked device");

        revoked.revoked_at_unix_ms = Some(revoked.added_at_unix_ms - 1);
        assert_eq!(
            validate_device_record(&revoked)
                .expect_err("revocation before enrollment")
                .kind(),
            ServerMembershipErrorKind::InvalidInput
        );
    }

    #[test]
    fn member_leave_rejects_owner_wrong_person_and_non_active_members() {
        let active = member();
        validate_leave_candidate(&active, &active.person_id, 1_001).expect("active member leaves");

        let mut owner = active.clone();
        owner.role = ServerMemberRole::Owner;
        assert_eq!(
            validate_leave_candidate(&owner, &owner.person_id, 1_001)
                .expect_err("owner cannot leave")
                .kind(),
            ServerMembershipErrorKind::StateConflict
        );
        assert_eq!(
            validate_leave_candidate(&active, &"9".repeat(64), 1_001)
                .expect_err("person binding")
                .kind(),
            ServerMembershipErrorKind::StateConflict
        );
        let mut suspended = active.clone();
        suspended.status = ServerMemberStatus::Suspended;
        assert_eq!(
            validate_leave_candidate(&suspended, &suspended.person_id, 1_001)
                .expect_err("only active member leaves")
                .kind(),
            ServerMembershipErrorKind::StateConflict
        );
    }

    #[test]
    fn reviewer_must_be_server_owner_device() {
        let owner = ServerOwnerRecord {
            workspace_id: "22222222222222222222222222222222".into(),
            person_id: "4444444444444444444444444444444444444444444444444444444444444444".into(),
            identity_public_key: "7777777777777777777777777777777777777777777777777777777777777777"
                .into(),
            device_id: "55555555555555555555555555555555".into(),
            device_public_key: "6666666666666666666666666666666666666666666666666666666666666666"
                .into(),
            bound_at_unix_ms: 1,
        };
        let request = ServerMemberReviewRequest {
            application_id: "88888888888888888888888888888888".into(),
            reviewer_person_id: owner.person_id.clone(),
            reviewer_device_id: "99999999999999999999999999999999".into(),
            approve: true,
            primary_role_id: SERVER_ROLE_MEMBER_ID.into(),
            group_ids: vec![SERVER_MEMBER_CARD_DEFAULT_GROUP.into()],
            decided_at_unix_ms: 1_000,
            member_card_expires_at_unix_ms: 2_000,
        };
        assert_eq!(
            ensure_owner_can_review(owner, &request)
                .expect_err("wrong device")
                .kind(),
            ServerMembershipErrorKind::ReviewerNotOwner
        );
    }
}
