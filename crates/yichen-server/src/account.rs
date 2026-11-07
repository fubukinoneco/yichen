use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use postgres::{Client, GenericClient};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use yichen_contracts::{
    RemoteRegistrationSecret, SERVER_MEMBER_CARD_MAX_DEVICES, ServerAccountAuthentication,
    ServerAccountAuthorization, ServerAccountGrant, ServerAccountManagementRequest,
    ServerAccountManagementResult, ServerAccountRegistration, ServerMemberCard, ServerMemberRole,
    ServerMemberStatus, ServerRegistrationDeviceType, ServerSessionEstablished,
    validate_server_account_password,
};
use yichen_identity::{IdentityCrypto, KdfParameters, KdfSalt, SecretInput, SigningKeyHandle};

use crate::membership::{
    ServerMemberDeviceRecord, ServerMemberDeviceStatus, ServerMemberRecord,
    create_account_member_card,
};
use crate::session::VerifiedServerHandshake;

const GRANT_LIFETIME_MS: u64 = 30 * 24 * 60 * 60 * 1_000;
const CARD_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;
const PASSWORD_DOMAIN: &[u8] = b"yichen.server.account.argon2id.v1\0";
const GRANT_DOMAIN: &[u8] = b"yichen.server.account.grant.v1\0";
const RATE_WINDOW_MS: u64 = 60_000;
const MAX_ATTEMPTS_PER_KEY: usize = 12;
const MAX_TRACKED_ATTEMPT_KEYS: usize = 4_096;
static ACTIVE_KDFS: AtomicUsize = AtomicUsize::new(0);
static ACCOUNT_ATTEMPTS: OnceLock<Mutex<BTreeMap<String, (u64, usize)>>> = OnceLock::new();

pub struct PostgresServerAccountStore {
    client: Mutex<Client>,
}

#[derive(Debug)]
pub struct ServerAccountLogin {
    pub member_card: ServerMemberCard,
    pub grant: Option<ServerAccountGrant>,
}

#[derive(Clone)]
pub(crate) struct PreparedServerAccountRegistration {
    pub account_id: String,
    pub account_name: String,
    pub salt_hex: String,
    pub verifier_hex: String,
    pub grant: ServerAccountGrant,
}

impl PreparedServerAccountRegistration {
    pub(crate) fn create(
        workspace_id: &str,
        registration: &ServerAccountRegistration,
        now: u64,
    ) -> Result<Self, ServerAccountError> {
        registration.validate().map_err(|_| invalid())?;
        validate_hex(workspace_id, 32)?;
        if now == 0 {
            return Err(invalid());
        }
        let account_id = random_hex::<16>()?;
        let salt_hex = random_hex::<16>()?;
        let verifier_hex = hash_password(
            workspace_id,
            &registration.account_name,
            &salt_hex,
            &registration.password,
        )?;
        let grant = new_grant(&registration.account_name, &account_id, 1, now)?;
        Ok(Self {
            account_id,
            account_name: registration.account_name.clone(),
            salt_hex,
            verifier_hex,
            grant,
        })
    }
    pub(crate) fn existing(
        workspace: &str,
        registration: &ServerAccountRegistration,
        account_id: String,
        salt_hex: String,
        verifier_hex: String,
        generation: u64,
        now: u64,
    ) -> Result<Self, ServerAccountError> {
        registration.validate().map_err(|_| invalid())?;
        if !constant_time_hash_eq(
            &hash_password(
                workspace,
                &registration.account_name,
                &salt_hex,
                &registration.password,
            )?,
            &verifier_hex,
        )? {
            return Err(rejected());
        }
        let grant = new_grant(&registration.account_name, &account_id, generation, now)?;
        Ok(Self {
            account_id,
            account_name: registration.account_name.clone(),
            salt_hex,
            verifier_hex,
            grant,
        })
    }
}

#[derive(Clone)]
struct AccountPasswordRecord {
    account_id: String,
    workspace_id: String,
    account_name: String,
    application_id: String,
    member_id: Option<String>,
    salt_hex: String,
    verifier_hex: String,
    generation: u64,
}

impl PostgresServerAccountStore {
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn authenticate(
        &self,
        verified: &VerifiedServerHandshake<'_>,
        authentication: &ServerAccountAuthentication,
        signing_key: &SigningKeyHandle,
        now: u64,
    ) -> Result<ServerAccountLogin, ServerAccountError> {
        authentication.validate().map_err(|_| invalid())?;
        if now == 0 || !verified.valid_at(now) {
            return Err(invalid());
        }
        let workspace = verified.workspace_id();
        let actor = verified.person_id();
        let device = verified.device_id();
        record_attempt(workspace, actor, device, now)?;
        let (account, password_login) = match authentication {
            ServerAccountAuthentication::Password {
                account_name,
                password,
            } => {
                // Apply the target budget before lookup, even for nonexistent accounts.
                record_password_target_attempt(workspace, account_name, now)?;
                let record = self.load_by_name(workspace, account_name)?;
                // Missing accounts consume the same bounded Argon2id work, without exposing existence.
                let salt = record
                    .as_ref()
                    .map_or("01010101010101010101010101010101", |value| {
                        value.salt_hex.as_str()
                    });
                let candidate = hash_password(workspace, account_name, salt, password)?;
                let Some(record) = record else {
                    return Err(rejected());
                };
                if !constant_time_hash_eq(&candidate, &record.verifier_hex)? {
                    return Err(rejected());
                }
                (record, true)
            }
            ServerAccountAuthentication::Refresh {
                member_id,
                grant_id,
                secret,
            } => {
                let mut client = self.lock()?;
                let row = client.query_opt("SELECT a.account_id, a.workspace_id, a.account_name, a.application_id, a.member_id, a.salt_hex, a.verifier_hex, a.credential_generation, g.secret_hash_hex, g.person_id, g.device_id, g.device_public_key, g.credential_generation, g.expires_at_unix_ms, g.revoked FROM yichen_server.accounts a JOIN yichen_server.account_grants g ON g.account_id = a.account_id WHERE a.workspace_id = $1 AND a.account_id = $2 AND g.grant_id = $3", &[&workspace, &member_id, &grant_id]).map_err(|_| database())?.ok_or_else(rejected)?;
                let record = row_to_password(&row)?;
                if row.get::<_, String>(9) != actor
                    || row.get::<_, String>(10) != device
                    || row.get::<_, String>(11) != verified.device_public_key()
                    || from_i64(row.get(12))? != record.generation
                    || from_i64(row.get(13))? <= now
                    || row.get::<_, bool>(14)
                    || !constant_time_hash_eq(
                        &row.get::<_, String>(8),
                        &hash_grant(grant_id, secret.expose()),
                    )?
                {
                    return Err(rejected());
                }
                (record, false)
            }
        };
        if account.member_id.is_none() {
            let mut client = self.lock()?;
            if client.query_opt("SELECT 1 FROM yichen_server.registration_applications WHERE application_id=$1 AND status IN ('submitted','pending_review') AND expires_at_unix_ms>$2", &[&account.application_id, &to_i64(now)?]).map_err(|_| database())?.is_none() { return Err(rejected()); }
            return Err(ServerAccountError::pending(account.application_id));
        }
        let issued_grant = password_login
            .then(|| {
                new_grant(
                    &account.account_name,
                    &account.account_id,
                    account.generation,
                    now,
                )
            })
            .transpose()?;
        let authorization = match (&issued_grant, authentication) {
            (Some(grant), _) => ServerAccountAuthorization {
                grant_id: grant.grant_id.clone(),
                credential_generation: grant.credential_generation,
            },
            (None, ServerAccountAuthentication::Refresh { grant_id, .. }) => {
                ServerAccountAuthorization {
                    grant_id: grant_id.clone(),
                    credential_generation: account.generation,
                }
            }
            _ => return Err(invalid()),
        };
        let mut client = self.lock()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        crate::authorization::membership_authorization_scope(&mut tx, workspace).map_err(|_| database())?;
        lock_account(&mut tx, &account.account_id)?;
        let row = tx.query_opt("SELECT a.credential_generation, a.salt_hex, a.verifier_hex, m.server_id, m.person_id, m.display_name, m.role, m.status, m.group_ids_json, m.policy_generation, m.created_at_unix_ms, m.updated_at_unix_ms, m.primary_role_id FROM yichen_server.accounts a JOIN yichen_server.members m ON m.member_id = a.member_id JOIN yichen_server.workspaces w ON w.workspace_id = a.workspace_id WHERE a.account_id = $1 AND a.workspace_id = $2 AND w.state = 'active' FOR UPDATE OF a", &[&account.account_id, &workspace]).map_err(|_| database())?.ok_or_else(rejected)?;
        if from_i64(row.get(0))? != account.generation
            || row.get::<_, String>(1) != account.salt_hex
            || row.get::<_, String>(2) != account.verifier_hex
            || row.get::<_, String>(6) == "owner"
            || row.get::<_, String>(7) != "active"
        {
            return Err(rejected());
        }
        if let Some(grant) = &issued_grant {
            authorize_device(&mut tx, &account, verified, now)?;
            insert_grant(
                &mut tx,
                &account.account_id,
                actor,
                device,
                verified.device_public_key(),
                grant,
                now,
            )?;
        } else if !authorization_current(
            &mut tx,
            workspace,
            &account.account_id,
            actor,
            device,
            Some(&authorization),
            now,
        )
        .map_err(|_| database())?
        {
            return Err(rejected());
        }
        let role_id: String = row.get(12);
        let member = ServerMemberRecord {
            member_id: account.account_id.clone(),
            workspace_id: workspace.to_owned(),
            server_id: row.get(3),
            person_id: actor.to_owned(),
            display_name: row.get(5),
            role: role_from_id(&role_id),
            primary_role_id: role_id,
            status: ServerMemberStatus::Active,
            group_ids: serde_json::from_str(&row.get::<_, String>(8)).map_err(|_| database())?,
            policy_generation: from_i64(row.get(9))?,
            created_at_unix_ms: from_i64(row.get(10))?,
            updated_at_unix_ms: from_i64(row.get(11))?,
        };
        let device_record = ServerMemberDeviceRecord {
            workspace_id: workspace.to_owned(),
            member_id: account.account_id.clone(),
            device_id: device.to_owned(),
            device_public_key: verified.device_public_key().to_owned(),
            device_name: verified.device_name().to_owned(),
            device_type: registration_device_type(verified.device_type()),
            status: ServerMemberDeviceStatus::Allowed,
            added_at_unix_ms: now,
            revoked_at_unix_ms: None,
        };
        let card = create_account_member_card(
            signing_key,
            &member,
            &device_record,
            authorization,
            now,
            now.saturating_add(CARD_LIFETIME_MS),
        )
        .map_err(|_| database())?;
        tx.execute("INSERT INTO yichen_server.member_cards (card_id, workspace_id, member_id, person_id, device_id, card_json, issued_at_unix_ms, expires_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)", &[&random_hex::<16>()?, &workspace, &account.account_id, &actor, &device, &serde_json::to_string(&card).map_err(|_| invalid())?, &to_i64(now)?, &to_i64(card.claims.expires_at_unix_ms)?]).map_err(|_| database())?;
        tx.commit().map_err(|_| database())?;
        Ok(ServerAccountLogin {
            member_card: card,
            grant: issued_grant,
        })
    }

    pub fn manage(
        &self,
        session: &ServerSessionEstablished,
        request: &ServerAccountManagementRequest,
        now: u64,
    ) -> Result<ServerAccountManagementResult, ServerAccountError> {
        request.validate().map_err(|_| invalid())?;
        session.validate().map_err(|_| invalid())?;
        if now == 0 {
            return Err(invalid());
        }
        if matches!(
            request,
            ServerAccountManagementRequest::ChangePassword { .. }
        ) {
            record_attempt(
                &session.workspace_id,
                &session.person_id,
                &session.device_id,
                now,
            )?;
        }
        let account = self
            .load_by_member(&session.workspace_id, &session.member_id)?
            .ok_or_else(rejected)?;
        let replacement = if let ServerAccountManagementRequest::ChangePassword {
            current_password,
            new_password,
        } = request
        {
            record_password_target_attempt(&account.workspace_id, &account.account_name, now)?;
            if !constant_time_hash_eq(
                &hash_password(
                    &account.workspace_id,
                    &account.account_name,
                    &account.salt_hex,
                    current_password,
                )?,
                &account.verifier_hex,
            )? {
                return Err(rejected());
            }
            let salt = random_hex::<16>()?;
            Some((
                salt.clone(),
                hash_password(
                    &account.workspace_id,
                    &account.account_name,
                    &salt,
                    new_password,
                )?,
            ))
        } else {
            None
        };
        let mut client = self.lock()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        if matches!(request, ServerAccountManagementRequest::ChangePassword { .. } | ServerAccountManagementRequest::Logout { all_devices: true }) {
            crate::authorization::protect_member_identity(&mut tx, &session.workspace_id, &session.member_id).map_err(|_| rejected())?;
        } else {
            crate::authorization::membership_authorization_scope(&mut tx, &session.workspace_id).map_err(|_| database())?;
        }
        lock_account(&mut tx, &account.account_id)?;
        let row = tx.query_opt("SELECT account_authorization_json FROM yichen_server.short_sessions WHERE session_id=$1 AND workspace_id=$2 AND member_id=$3 AND person_id=$4 AND device_id=$5 AND state='active' AND idle_expires_at_unix_ms>$6 AND expires_at_unix_ms>$6", &[&session.session_id, &session.workspace_id, &session.member_id, &session.person_id, &session.device_id, &to_i64(now)?]).map_err(|_| database())?.ok_or_else(rejected)?;
        let authorization: ServerAccountAuthorization =
            serde_json::from_str(&row.get::<_, Option<String>>(0).ok_or_else(rejected)?)
                .map_err(|_| rejected())?;
        if authorization.credential_generation != account.generation
            || !authorization_current(
                &mut tx,
                &session.workspace_id,
                &session.member_id,
                &session.person_id,
                &session.device_id,
                Some(&authorization),
                now,
            )
            .map_err(|_| database())?
        {
            return Err(rejected());
        }
        if let Some((salt, verifier)) = replacement {
            replace_password(&mut tx, &account, &salt, &verifier, now)?;
        } else {
            let all = matches!(
                request,
                ServerAccountManagementRequest::Logout { all_devices: true }
            );
            if all {
                let changed = tx.execute("UPDATE yichen_server.accounts SET credential_generation=credential_generation+1,updated_at_unix_ms=$2 WHERE account_id=$1 AND credential_generation=$3 AND credential_generation<9223372036854775807 AND updated_at_unix_ms<=$2", &[&account.account_id, &to_i64(now)?, &to_i64(account.generation)?]).map_err(|_| database())?;
                if changed != 1 {
                    return Err(ServerAccountError::new(
                        ServerAccountErrorKind::StateConflict,
                    ));
                }
            }
            revoke_grants_and_sessions(
                &mut tx,
                &account.account_id,
                (!all).then_some((&session.person_id, &session.device_id)),
                now,
            )?;
        }
        tx.commit().map_err(|_| database())?;
        Ok(ServerAccountManagementResult {
            member_id: session.member_id.clone(),
            login_required: true,
        })
    }

    pub fn owner_reset_password(
        &self,
        workspace: &str,
        actor_person: &str,
        actor_device: &str,
        member_id: &str,
        password: &RemoteRegistrationSecret,
        now: u64,
    ) -> Result<ServerAccountManagementResult, ServerAccountError> {
        validate_hex(workspace, 32)?;
        validate_hex(actor_person, 64)?;
        validate_hex(actor_device, 32)?;
        validate_hex(member_id, 32)?;
        validate_server_account_password(password).map_err(|_| invalid())?;
        record_attempt(workspace, actor_person, actor_device, now)?;
        {
            let mut client = self.lock()?;
            if client.query_opt("SELECT 1 FROM yichen_server.owners WHERE workspace_id=$1 AND person_id=$2 AND device_id=$3", &[&workspace, &actor_person, &actor_device]).map_err(|_| database())?.is_none() { return Err(ServerAccountError::new(ServerAccountErrorKind::OwnerRequired)); }
        }
        let account = self
            .load_by_member(workspace, member_id)?
            .ok_or_else(rejected)?;
        let salt = random_hex::<16>()?;
        let verifier = hash_password(workspace, &account.account_name, &salt, password)?;
        let mut client = self.lock()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        crate::authorization::membership_authorization_scope(&mut tx, workspace).map_err(|_| database())?;
        lock_account(&mut tx, &account.account_id)?;
        if tx.query_opt("SELECT 1 FROM yichen_server.owners WHERE workspace_id=$1 AND person_id=$2 AND device_id=$3 FOR SHARE", &[&workspace, &actor_person, &actor_device]).map_err(|_| database())?.is_none() { return Err(ServerAccountError::new(ServerAccountErrorKind::OwnerRequired)); }
        replace_password(&mut tx, &account, &salt, &verifier, now)?;
        tx.commit().map_err(|_| database())?;
        Ok(ServerAccountManagementResult {
            member_id: member_id.to_owned(),
            login_required: true,
        })
    }

    fn load_by_name(
        &self,
        workspace: &str,
        name: &str,
    ) -> Result<Option<AccountPasswordRecord>, ServerAccountError> {
        let mut client = self.lock()?;
        client.query_opt("SELECT account_id,workspace_id,account_name,application_id,member_id,salt_hex,verifier_hex,credential_generation FROM yichen_server.accounts WHERE workspace_id=$1 AND account_name=$2", &[&workspace, &name]).map_err(|_| database())?.as_ref().map(row_to_password).transpose()
    }
    fn load_by_member(
        &self,
        workspace: &str,
        member_id: &str,
    ) -> Result<Option<AccountPasswordRecord>, ServerAccountError> {
        let mut client = self.lock()?;
        client.query_opt("SELECT account_id,workspace_id,account_name,application_id,member_id,salt_hex,verifier_hex,credential_generation FROM yichen_server.accounts WHERE workspace_id=$1 AND member_id=$2", &[&workspace, &member_id]).map_err(|_| database())?.as_ref().map(row_to_password).transpose()
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerAccountError> {
        self.client
            .lock()
            .map_err(|_| ServerAccountError::new(ServerAccountErrorKind::Unavailable))
    }
}

fn row_to_password(row: &postgres::Row) -> Result<AccountPasswordRecord, ServerAccountError> {
    Ok(AccountPasswordRecord {
        account_id: row.get(0),
        workspace_id: row.get(1),
        account_name: row.get(2),
        application_id: row.get(3),
        member_id: row.get(4),
        salt_hex: row.get(5),
        verifier_hex: row.get(6),
        generation: from_i64(row.get(7))?,
    })
}

fn lock_account(tx: &mut postgres::Transaction<'_>, id: &str) -> Result<(), ServerAccountError> {
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        &[&format!("yichen.account:{id}")],
    )
    .map_err(|_| database())?;
    Ok(())
}

fn authorize_device(
    tx: &mut postgres::Transaction<'_>,
    account: &AccountPasswordRecord,
    verified: &VerifiedServerHandshake<'_>,
    now: u64,
) -> Result<(), ServerAccountError> {
    let row = tx.query_opt("SELECT actor_person_id,device_public_key,status FROM yichen_server.member_devices WHERE member_id=$1 AND device_id=$2 FOR UPDATE", &[&account.account_id, &verified.device_id()]).map_err(|_| database())?;
    if let Some(row) = &row
        && (row.get::<_, String>(0) != verified.person_id()
            || row.get::<_, String>(1) != verified.device_public_key()
            || row.get::<_, String>(2) != "allowed")
    {
        return Err(rejected());
    }
    let count: i64 = tx.query_one("SELECT count(*) FROM yichen_server.member_devices WHERE member_id=$1 AND status='allowed' AND device_id<>$2", &[&account.account_id, &verified.device_id()]).map_err(|_| database())?.get(0);
    if usize::try_from(count).unwrap_or(usize::MAX) >= SERVER_MEMBER_CARD_MAX_DEVICES {
        return Err(ServerAccountError::new(
            ServerAccountErrorKind::DeviceLimitReached,
        ));
    }
    tx.execute("INSERT INTO yichen_server.member_devices (workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,revoked_at_unix_ms,actor_person_id) VALUES ($1,$2,$3,$4,$7,$8,'allowed',$5,NULL,$6) ON CONFLICT (member_id,device_id) DO UPDATE SET device_name=EXCLUDED.device_name,device_type=EXCLUDED.device_type WHERE yichen_server.member_devices.status='allowed'", &[&account.workspace_id, &account.account_id, &verified.device_id(), &verified.device_public_key(), &to_i64(now)?, &verified.person_id(), &verified.device_name(), &device_type_storage(verified.device_type())]).map_err(|_| database())?;
    Ok(())
}

pub(crate) fn insert_grant(
    tx: &mut postgres::Transaction<'_>,
    account_id: &str,
    person: &str,
    device: &str,
    device_key: &str,
    grant: &ServerAccountGrant,
    now: u64,
) -> Result<(), ServerAccountError> {
    tx.execute("DELETE FROM yichen_server.account_grants WHERE account_id=$1 AND person_id=$2 AND device_id=$3 AND (revoked OR expires_at_unix_ms<=$4)", &[&account_id, &person, &device, &to_i64(now)?]).map_err(|_| database())?;
    tx.execute("UPDATE yichen_server.account_grants SET revoked=true WHERE account_id=$1 AND person_id=$2 AND device_id=$3 AND NOT revoked", &[&account_id, &person, &device]).map_err(|_| database())?;
    tx.execute("INSERT INTO yichen_server.account_grants (grant_id,account_id,person_id,device_id,device_public_key,secret_hash_hex,credential_generation,created_at_unix_ms,expires_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)", &[&grant.grant_id, &account_id, &person, &device, &device_key, &hash_grant(&grant.grant_id, grant.secret.expose()), &to_i64(grant.credential_generation)?, &to_i64(now)?, &to_i64(grant.expires_at_unix_ms)?]).map_err(|_| database())?;
    tx.execute("UPDATE yichen_server.short_sessions SET state='revoked' WHERE member_id=$1 AND person_id=$2 AND device_id=$3 AND state='active'", &[&account_id, &person, &device]).map_err(|_| database())?;
    Ok(())
}

fn revoke_grants_and_sessions(
    tx: &mut postgres::Transaction<'_>,
    account_id: &str,
    actor_device: Option<(&str, &str)>,
    _now: u64,
) -> Result<(), ServerAccountError> {
    if let Some((person, device)) = actor_device {
        tx.execute("UPDATE yichen_server.account_grants SET revoked=true WHERE account_id=$1 AND person_id=$2 AND device_id=$3", &[&account_id, &person, &device]).map_err(|_| database())?;
        tx.execute("UPDATE yichen_server.short_sessions SET state='revoked' WHERE member_id=$1 AND person_id=$2 AND device_id=$3", &[&account_id, &person, &device]).map_err(|_| database())?;
    } else {
        tx.execute(
            "UPDATE yichen_server.account_grants SET revoked=true WHERE account_id=$1",
            &[&account_id],
        )
        .map_err(|_| database())?;
        tx.execute(
            "UPDATE yichen_server.short_sessions SET state='revoked' WHERE member_id=$1",
            &[&account_id],
        )
        .map_err(|_| database())?;
    }
    Ok(())
}

fn replace_password(
    tx: &mut postgres::Transaction<'_>,
    account: &AccountPasswordRecord,
    salt: &str,
    verifier: &str,
    now: u64,
) -> Result<(), ServerAccountError> {
    let count = tx.execute("UPDATE yichen_server.accounts SET salt_hex=$2,verifier_hex=$3,credential_generation=credential_generation+1,updated_at_unix_ms=$4 WHERE account_id=$1 AND credential_generation=$5 AND credential_generation<9223372036854775807 AND updated_at_unix_ms<=$4", &[&account.account_id, &salt, &verifier, &to_i64(now)?, &to_i64(account.generation)?]).map_err(|_| database())?;
    if count != 1 {
        return Err(ServerAccountError::new(
            ServerAccountErrorKind::StateConflict,
        ));
    }
    revoke_grants_and_sessions(tx, &account.account_id, None, now)
}

pub(crate) fn authorization_current(
    client: &mut impl GenericClient,
    workspace: &str,
    member: &str,
    actor: &str,
    device: &str,
    authorization: Option<&ServerAccountAuthorization>,
    now: u64,
) -> Result<bool, postgres::Error> {
    if let Some(auth) = authorization {
        let generation = i64::try_from(auth.credential_generation).unwrap_or(-1);
        let now = i64::try_from(now).unwrap_or(i64::MAX);
        Ok(client.query_opt("SELECT 1 FROM yichen_server.accounts a JOIN yichen_server.account_grants g ON g.account_id=a.account_id JOIN yichen_server.members m ON m.member_id=a.member_id JOIN yichen_server.member_devices d ON d.member_id=m.member_id AND d.device_id=$4 WHERE a.workspace_id=$1 AND a.member_id=$2 AND g.grant_id=$5 AND a.credential_generation=$6 AND g.credential_generation=$6 AND g.person_id=$3 AND g.device_id=$4 AND g.device_public_key=d.device_public_key AND NOT g.revoked AND g.expires_at_unix_ms>$7 AND d.actor_person_id=$3 AND d.status='allowed' AND m.status='active' AND m.role<>'owner'", &[&workspace, &member, &actor, &device, &auth.grant_id, &generation, &now])?.is_some())
    } else {
        Ok(client.query_opt("SELECT 1 FROM yichen_server.members m JOIN yichen_server.member_devices d ON d.member_id=m.member_id AND d.device_id=$4 WHERE m.workspace_id=$1 AND m.member_id=$2 AND m.person_id=$3 AND d.actor_person_id=$3 AND NOT m.account_managed AND NOT EXISTS (SELECT 1 FROM yichen_server.accounts a WHERE a.member_id=m.member_id)", &[&workspace, &member, &actor, &device])?.is_some())
    }
}

fn role_from_id(id: &str) -> ServerMemberRole {
    match id {
        "core_administrator" => ServerMemberRole::CoreAdministrator,
        "administrator" => ServerMemberRole::Administrator,
        "member" => ServerMemberRole::Member,
        _ => ServerMemberRole::Custom,
    }
}

fn registration_device_type(kind: yichen_identity::DeviceType) -> ServerRegistrationDeviceType {
    match kind {
        yichen_identity::DeviceType::Desktop => ServerRegistrationDeviceType::Desktop,
        yichen_identity::DeviceType::Laptop => ServerRegistrationDeviceType::Laptop,
        yichen_identity::DeviceType::Phone => ServerRegistrationDeviceType::Phone,
        yichen_identity::DeviceType::Tablet => ServerRegistrationDeviceType::Tablet,
        yichen_identity::DeviceType::Server => ServerRegistrationDeviceType::Server,
    }
}

fn device_type_storage(kind: yichen_identity::DeviceType) -> &'static str {
    match kind {
        yichen_identity::DeviceType::Desktop => "desktop",
        yichen_identity::DeviceType::Laptop => "laptop",
        yichen_identity::DeviceType::Phone => "phone",
        yichen_identity::DeviceType::Tablet => "tablet",
        yichen_identity::DeviceType::Server => "server",
    }
}

fn new_grant(
    name: &str,
    member: &str,
    generation: u64,
    now: u64,
) -> Result<ServerAccountGrant, ServerAccountError> {
    Ok(ServerAccountGrant {
        account_name: name.to_owned(),
        member_id: member.to_owned(),
        grant_id: random_hex::<16>()?,
        secret: RemoteRegistrationSecret::new(random_hex::<32>()?).map_err(|_| invalid())?,
        credential_generation: generation,
        expires_at_unix_ms: now.saturating_add(GRANT_LIFETIME_MS),
    })
}

pub(crate) struct KdfPermit;
impl Drop for KdfPermit {
    fn drop(&mut self) {
        ACTIVE_KDFS.fetch_sub(1, Ordering::AcqRel);
    }
}
pub(crate) fn acquire_kdf() -> Result<KdfPermit, ServerAccountError> {
    // Two 64-MiB verifications at a time; admission never waits while holding a store lock.
    ACTIVE_KDFS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
            (active < 2).then_some(active + 1)
        })
        .map_err(|_| ServerAccountError::new(ServerAccountErrorKind::Busy))?;
    Ok(KdfPermit)
}

fn hash_password(
    workspace: &str,
    name: &str,
    salt: &str,
    password: &RemoteRegistrationSecret,
) -> Result<String, ServerAccountError> {
    let _permit = acquire_kdf()?;
    let salt = decode_hex::<16>(salt).ok_or_else(invalid)?;
    let mut input = Sha256::new();
    input.update(PASSWORD_DOMAIN);
    input.update(workspace.as_bytes());
    input.update([0]);
    input.update(name.as_bytes());
    input.update([0]);
    input.update(password.expose().as_bytes());
    let secret = SecretInput::from_bytes(input.finalize().to_vec()).map_err(|_| invalid())?;
    let verifier = IdentityCrypto::new()
        .derive_password_verifier(
            &secret,
            &KdfSalt::from_bytes(salt),
            KdfParameters::v1_default(),
        )
        .map_err(|_| ServerAccountError::new(ServerAccountErrorKind::CryptoFailure))?;
    Ok(hex(verifier.as_bytes()))
}

fn hash_grant(id: &str, secret: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(GRANT_DOMAIN);
    digest.update(id.as_bytes());
    digest.update(secret.as_bytes());
    hex(&digest.finalize())
}

fn constant_time_hash_eq(a: &str, b: &str) -> Result<bool, ServerAccountError> {
    Ok(bool::from(
        decode_hex::<32>(a)
            .ok_or_else(invalid)?
            .ct_eq(&decode_hex::<32>(b).ok_or_else(invalid)?),
    ))
}
fn random_hex<const N: usize>() -> Result<String, ServerAccountError> {
    IdentityCrypto::new()
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerAccountError::new(ServerAccountErrorKind::CryptoFailure))
}
fn hex(bytes: &[u8]) -> String {
    const CHARS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|b| {
            [
                CHARS[(b >> 4) as usize] as char,
                CHARS[(b & 15) as usize] as char,
            ]
        })
        .collect()
}
fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2 {
        return None;
    }
    let mut bytes = [0; N];
    for (i, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let nibble = |v: u8| match v {
            b'0'..=b'9' => Some(v - b'0'),
            b'a'..=b'f' => Some(v - b'a' + 10),
            _ => None,
        };
        bytes[i] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(bytes)
}
fn validate_hex(value: &str, size: usize) -> Result<(), ServerAccountError> {
    if value.len() != size
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || value.bytes().all(|b| b == b'0')
    {
        Err(invalid())
    } else {
        Ok(())
    }
}
fn to_i64(value: u64) -> Result<i64, ServerAccountError> {
    i64::try_from(value).map_err(|_| invalid())
}
fn from_i64(value: i64) -> Result<u64, ServerAccountError> {
    u64::try_from(value).map_err(|_| database())
}
fn record_attempt(
    workspace: &str,
    actor: &str,
    device: &str,
    now: u64,
) -> Result<(), ServerAccountError> {
    record_attempt_key(actor_attempt_key(workspace, actor, device), now)
}

fn record_password_target_attempt(
    workspace: &str,
    account_name: &str,
    now: u64,
) -> Result<(), ServerAccountError> {
    record_attempt_key(password_target_attempt_key(workspace, account_name), now)
}

fn actor_attempt_key(workspace: &str, actor: &str, device: &str) -> String {
    format!("actor:{workspace}:{actor}:{device}")
}

fn password_target_attempt_key(workspace: &str, account_name: &str) -> String {
    format!("password-target:{workspace}:{account_name}")
}

fn record_attempt_key(key: String, now: u64) -> Result<(), ServerAccountError> {
    let mut attempts = ACCOUNT_ATTEMPTS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .map_err(|_| database())?;
    admit_attempt(&mut attempts, key, now)
}

fn admit_attempt(
    attempts: &mut BTreeMap<String, (u64, usize)>,
    key: String,
    now: u64,
) -> Result<(), ServerAccountError> {
    if now == 0 {
        return Err(invalid());
    }
    attempts.retain(|_, (start, _)| now < start.saturating_add(RATE_WINDOW_MS));
    if !attempts.contains_key(&key) && attempts.len() >= MAX_TRACKED_ATTEMPT_KEYS {
        return Err(ServerAccountError::new(ServerAccountErrorKind::Busy));
    }
    let value = attempts.entry(key).or_insert((now, 0));
    if value.1 >= MAX_ATTEMPTS_PER_KEY {
        return Err(ServerAccountError::new(ServerAccountErrorKind::RateLimited));
    }
    value.1 += 1;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerAccountErrorKind {
    InvalidInput,
    CredentialsRejected,
    PendingReview,
    NameUnavailable,
    StateConflict,
    DeviceLimitReached,
    OwnerRequired,
    RateLimited,
    Busy,
    Unavailable,
    DatabaseFailure,
    CryptoFailure,
}
pub struct ServerAccountError {
    kind: ServerAccountErrorKind,
    application_id: Option<String>,
}
impl ServerAccountError {
    pub(crate) const fn new(kind: ServerAccountErrorKind) -> Self {
        Self {
            kind,
            application_id: None,
        }
    }
    fn pending(id: String) -> Self {
        Self {
            kind: ServerAccountErrorKind::PendingReview,
            application_id: Some(id),
        }
    }
    pub const fn kind(&self) -> ServerAccountErrorKind {
        self.kind
    }
    pub fn pending_application_id(&self) -> Option<&str> {
        self.application_id.as_deref()
    }
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ServerAccountErrorKind::InvalidInput => "server.account.request_invalid",
            ServerAccountErrorKind::CredentialsRejected => "server.account.credentials_rejected",
            ServerAccountErrorKind::PendingReview => "server.account.pending_review",
            ServerAccountErrorKind::NameUnavailable => "server.account.name_unavailable",
            ServerAccountErrorKind::StateConflict => "server.account.state_conflict",
            ServerAccountErrorKind::DeviceLimitReached => "server.account.device_limit_reached",
            ServerAccountErrorKind::OwnerRequired => "server.account.owner_required",
            ServerAccountErrorKind::RateLimited => "server.account.rate_limited",
            ServerAccountErrorKind::Busy => "server.account.busy",
            ServerAccountErrorKind::Unavailable
            | ServerAccountErrorKind::DatabaseFailure
            | ServerAccountErrorKind::CryptoFailure => "server.account.unavailable",
        }
    }
}
impl fmt::Debug for ServerAccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerAccountError")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}
impl fmt::Display for ServerAccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "server account operation failed: {:?}", self.kind)
    }
}
impl Error for ServerAccountError {}
fn invalid() -> ServerAccountError {
    ServerAccountError::new(ServerAccountErrorKind::InvalidInput)
}
fn database() -> ServerAccountError {
    ServerAccountError::new(ServerAccountErrorKind::DatabaseFailure)
}
fn rejected() -> ServerAccountError {
    ServerAccountError::new(ServerAccountErrorKind::CredentialsRejected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn password_hash_is_salted_and_domain_separated_from_grants() {
        let secret = RemoteRegistrationSecret::new("test-password-123").unwrap();
        let first = hash_password(&"1".repeat(32), "alice", &"2".repeat(32), &secret).unwrap();
        let second = hash_password(&"1".repeat(32), "bob", &"2".repeat(32), &secret).unwrap();
        assert_ne!(first, second);
        assert_ne!(first, hash_grant(&"2".repeat(32), secret.expose()));
        assert!(constant_time_hash_eq(&first, &first).unwrap());
        assert!(!constant_time_hash_eq(&first, &second).unwrap());
    }
    #[test]
    fn grants_are_random_bounded_and_debug_redacted() {
        let a = new_grant("alice", &"1".repeat(32), 1, 1_000).unwrap();
        let b = new_grant("alice", &"1".repeat(32), 1, 1_000).unwrap();
        a.validate().unwrap();
        assert_ne!(a.secret, b.secret);
        assert_ne!(a.grant_id, b.grant_id);
        assert!(!format!("{a:?}").contains(a.secret.expose()));
    }

    #[test]
    fn password_target_budget_is_shared_across_native_actors_and_devices() {
        let mut attempts = BTreeMap::new();
        for index in 0..MAX_ATTEMPTS_PER_KEY {
            admit_attempt(
                &mut attempts,
                actor_attempt_key(
                    "workspace",
                    &format!("actor-{index}"),
                    &format!("device-{index}"),
                ),
                1_000,
            )
            .unwrap();
            admit_attempt(
                &mut attempts,
                password_target_attempt_key("workspace", "alice"),
                1_000,
            )
            .unwrap();
        }
        admit_attempt(
            &mut attempts,
            actor_attempt_key("workspace", "new-actor", "new-device"),
            1_000,
        )
        .unwrap();
        assert_eq!(
            admit_attempt(
                &mut attempts,
                password_target_attempt_key("workspace", "alice"),
                1_000,
            )
            .unwrap_err()
            .kind(),
            ServerAccountErrorKind::RateLimited,
        );
    }

    #[test]
    fn password_target_budgets_are_isolated_by_name_and_workspace() {
        let mut attempts = BTreeMap::new();
        for _ in 0..MAX_ATTEMPTS_PER_KEY {
            admit_attempt(
                &mut attempts,
                password_target_attempt_key("workspace", "alice"),
                1_000,
            )
            .unwrap();
        }
        admit_attempt(
            &mut attempts,
            password_target_attempt_key("workspace", "bob"),
            1_000,
        )
        .unwrap();
        admit_attempt(
            &mut attempts,
            password_target_attempt_key("another-workspace", "alice"),
            1_000,
        )
        .unwrap();
        admit_attempt(
            &mut attempts,
            actor_attempt_key("workspace", "alice", "device"),
            1_000,
        )
        .unwrap();
    }

    #[test]
    fn password_target_budget_releases_at_window_boundary() {
        let mut attempts = BTreeMap::new();
        let key = password_target_attempt_key("workspace", "alice");
        for _ in 0..MAX_ATTEMPTS_PER_KEY {
            admit_attempt(&mut attempts, key.clone(), 1_000).unwrap();
        }
        assert_eq!(
            admit_attempt(&mut attempts, key.clone(), 1_000 + RATE_WINDOW_MS - 1)
                .unwrap_err()
                .kind(),
            ServerAccountErrorKind::RateLimited,
        );
        admit_attempt(&mut attempts, key.clone(), 1_000 + RATE_WINDOW_MS).unwrap();
        assert_eq!(attempts.get(&key), Some(&(1_000 + RATE_WINDOW_MS, 1)));
    }

    #[test]
    fn account_attempt_tracking_bounds_both_actor_and_password_target_keys() {
        let mut attempts = (0..MAX_TRACKED_ATTEMPT_KEYS)
            .map(|index| {
                (
                    actor_attempt_key("workspace", &format!("actor-{index}"), "device"),
                    (1_000, 1),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            admit_attempt(
                &mut attempts,
                password_target_attempt_key("workspace", "alice"),
                1_000,
            )
            .unwrap_err()
            .kind(),
            ServerAccountErrorKind::Busy,
        );
        admit_attempt(
            &mut attempts,
            actor_attempt_key("workspace", "actor-0", "device"),
            1_000,
        )
        .unwrap();
        admit_attempt(
            &mut attempts,
            password_target_attempt_key("workspace", "alice"),
            1_000 + RATE_WINDOW_MS,
        )
        .unwrap();
        assert_eq!(attempts.len(), 1);
    }
}
