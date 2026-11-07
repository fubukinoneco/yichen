use std::error::Error;
use std::fmt;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use postgres::Client;
use yichen_contracts::{
    RemoteChallengeProof, RemoteHandshakeChallenge, RemoteHandshakeHello, RemoteHandshakeIntent,
    SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS, SERVER_SESSION_MAX_ABSOLUTE_MS, ServerMemberCard,
    ServerMemberStatus, ServerSessionEstablished, ServerSessionState,
};
use yichen_identity::{DeviceLicense, IdentityCrypto};
use yichen_interconnect::{ChallengeError, RemoteChallengeService};

use crate::membership::verify_member_card;

const MAX_SESSIONS_PER_MEMBER_DEVICE: i64 = 8;

#[path = "session/device_connection.rs"]
mod device_connection;
pub use device_connection::{ServerDeviceConnectionKey, ServerDeviceConnectionState, ServerDeviceConnectionObservation};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortSessionRecord {
    pub session_id: String,
    pub workspace_id: String,
    pub server_id: String,
    pub member_id: String,
    pub person_id: String,
    pub device_id: String,
    pub policy_generation: u64,
    pub account_authorization: Option<yichen_contracts::ServerAccountAuthorization>,
    pub state: ServerSessionState,
    pub created_at_unix_ms: u64,
    pub last_seen_at_unix_ms: u64,
    pub idle_expires_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

impl ShortSessionRecord {
    pub fn active_projection(&self) -> Result<ServerSessionEstablished, ServerSessionError> {
        validate_session_record(self)?;
        if self.state != ServerSessionState::Active {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionInactive,
            ));
        }
        let established = ServerSessionEstablished {
            session_id: self.session_id.clone(),
            server_id: self.server_id.clone(),
            workspace_id: self.workspace_id.clone(),
            member_id: self.member_id.clone(),
            person_id: self.person_id.clone(),
            device_id: self.device_id.clone(),
            state: self.state,
            policy_generation: self.policy_generation,
            created_at_unix_ms: self.created_at_unix_ms,
            idle_expires_at_unix_ms: self.idle_expires_at_unix_ms,
            expires_at_unix_ms: self.expires_at_unix_ms,
        };
        established
            .validate()
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
        Ok(established)
    }

    fn expired_at(&self, now_unix_ms: u64) -> bool {
        now_unix_ms >= self.idle_expires_at_unix_ms || now_unix_ms >= self.expires_at_unix_ms
    }
}

pub struct ServerSessionService<'a> {
    store: &'a PostgresSessionStore,
    challenges: &'a mut RemoteChallengeService,
    crypto: IdentityCrypto,
}

/// Only a successfully consumed signed challenge can produce this authorization.
pub struct VerifiedServerHandshake<'a> {
    hello: &'a RemoteHandshakeHello,
    challenge: &'a RemoteHandshakeChallenge,
    proof: &'a RemoteChallengeProof,
    device_license: &'a DeviceLicense,
    device_public_key: String,
    verified_at_unix_ms: u64,
}

impl VerifiedServerHandshake<'_> {
    pub fn workspace_id(&self) -> &str {
        &self.hello.target_workspace_id
    }
    pub fn person_id(&self) -> &str {
        &self.hello.person_id
    }
    pub fn device_id(&self) -> &str {
        &self.hello.device_id
    }
    pub fn device_public_key(&self) -> &str {
        &self.device_public_key
    }
    pub fn device_name(&self) -> &str {
        self.device_license.device_name()
    }
    pub fn device_type(&self) -> yichen_identity::DeviceType {
        self.device_license.device_type()
    }
    pub(crate) fn valid_at(&self, now: u64) -> bool {
        now >= self.verified_at_unix_ms && now < self.challenge.expires_at_unix_ms
    }
}

impl<'a> ServerSessionService<'a> {
    #[must_use]
    pub fn new(
        store: &'a PostgresSessionStore,
        challenges: &'a mut RemoteChallengeService,
    ) -> Self {
        Self {
            store,
            challenges,
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn establish(
        &mut self,
        hello: &RemoteHandshakeHello,
        challenge: &RemoteHandshakeChallenge,
        proof: &RemoteChallengeProof,
        device_license: &DeviceLicense,
        member_card: &ServerMemberCard,
        now_unix_ms: u64,
    ) -> Result<ServerSessionEstablished, ServerSessionError> {
        validate_handshake_bindings(hello, challenge, proof, device_license, member_card)?;
        let verified =
            self.verify_handshake(hello, challenge, proof, device_license, now_unix_ms)?;
        self.establish_verified(verified, member_card, now_unix_ms)
    }

    pub fn verify_handshake<'h>(
        &mut self,
        hello: &'h RemoteHandshakeHello,
        challenge: &'h RemoteHandshakeChallenge,
        proof: &'h RemoteChallengeProof,
        device_license: &'h DeviceLicense,
        now_unix_ms: u64,
    ) -> Result<VerifiedServerHandshake<'h>, ServerSessionError> {
        if hello.intent != RemoteHandshakeIntent::MemberAuthentication {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::BindingMismatch,
            ));
        }
        self.challenges
            .verify_and_consume(hello, challenge, proof, device_license, now_unix_ms)
            .map_err(map_challenge_error)?;
        Ok(VerifiedServerHandshake {
            hello,
            challenge,
            proof,
            device_license,
            device_public_key: hex(device_license.device_public_key().as_bytes()),
            verified_at_unix_ms: now_unix_ms,
        })
    }

    pub fn establish_verified(
        &self,
        verified: VerifiedServerHandshake<'_>,
        member_card: &ServerMemberCard,
        now_unix_ms: u64,
    ) -> Result<ServerSessionEstablished, ServerSessionError> {
        self.establish_verified_context(verified, member_card, now_unix_ms)
            .map(|context| context.session)
    }

    pub fn establish_verified_context(
        &self,
        verified: VerifiedServerHandshake<'_>,
        member_card: &ServerMemberCard,
        now_unix_ms: u64,
    ) -> Result<AuthenticatedServerSession, ServerSessionError> {
        if member_card.claims.role == yichen_contracts::ServerMemberRole::Owner {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::MemberPolicyRejected,
            ));
        }
        if !verified.valid_at(now_unix_ms) {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::BindingMismatch,
            ));
        }
        validate_handshake_bindings(
            verified.hello,
            verified.challenge,
            verified.proof,
            verified.device_license,
            member_card,
        )?;
        let proof = verified.proof;
        let workspace = self
            .store
            .workspace_public_key(&member_card.claims.workspace_id)?;
        if workspace.server_id != member_card.claims.server_id {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::BindingMismatch,
            ));
        }
        verify_member_card(member_card, &workspace.server_public_key)
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::MemberCardInvalid))?;
        let device_type = self.store
            .verify_member_device_policy_at(member_card, &proof.device_id, now_unix_ms)?;
        if member_card.claims.expires_at_unix_ms <= now_unix_ms {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::MemberCardExpired,
            ));
        }
        let idle_expires_at_unix_ms =
            now_unix_ms.saturating_add(SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS);
        let absolute_expires_at_unix_ms = now_unix_ms
            .saturating_add(SERVER_SESSION_MAX_ABSOLUTE_MS)
            .min(member_card.claims.expires_at_unix_ms);
        if absolute_expires_at_unix_ms < idle_expires_at_unix_ms {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::MemberCardExpired,
            ));
        }
        let session = ShortSessionRecord {
            session_id: random_hex::<16>(&self.crypto)?,
            workspace_id: member_card.claims.workspace_id.clone(),
            server_id: member_card.claims.server_id.clone(),
            member_id: member_card.claims.member_id.clone(),
            person_id: member_card.claims.person_id.clone(),
            device_id: proof.device_id.clone(),
            policy_generation: member_card.claims.policy_generation,
            account_authorization: member_card.claims.account_authorization.clone(),
            state: ServerSessionState::Active,
            created_at_unix_ms: now_unix_ms,
            last_seen_at_unix_ms: now_unix_ms,
            idle_expires_at_unix_ms,
            expires_at_unix_ms: absolute_expires_at_unix_ms,
        };
        Ok(AuthenticatedServerSession {
            session: self.store.insert_bounded_session(&session)?.active_projection()?,
            device_type,
        })
    }

    pub fn refresh(
        &self,
        session_id: &str,
        now_unix_ms: u64,
    ) -> Result<ServerSessionEstablished, ServerSessionError> {
        self.store.refresh_session(session_id, now_unix_ms)
    }

    pub fn refresh_context(
        &self,
        session_id: &str,
        now_unix_ms: u64,
    ) -> Result<AuthenticatedServerSession, ServerSessionError> {
        self.store.refresh_session_context(session_id, now_unix_ms)
    }

    pub fn revoke(&self, session_id: &str, now_unix_ms: u64) -> Result<(), ServerSessionError> {
        self.store.revoke_session(session_id, now_unix_ms)
    }

    pub fn record_successful_interaction(
        &self,
        session_id: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<(), ServerSessionError> {
        self.store
            .record_successful_interaction(session_id, occurred_at_unix_ms)
    }
}

pub struct WorkspacePublicKeyRecord {
    pub workspace_id: String,
    pub server_id: String,
    pub server_public_key: String,
}

/// Current registered device signal, qualified by the original session policy
/// JOIN. It selects content projections, not an additional identity grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedServerSession {
    pub session: ServerSessionEstablished,
    pub device_type: yichen_identity::DeviceType,
}

impl std::ops::Deref for AuthenticatedServerSession {
    type Target = ServerSessionEstablished;

    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

pub struct PostgresSessionStore {
    client: Mutex<Client>,
}

impl PostgresSessionStore {
    /// Shared transport cannot consume native-owner sessions, including pre-migration sessions.
    pub fn assert_shared_session(
        &self,
        workspace: &str,
        session: &str,
    ) -> Result<(), ServerSessionError> {
        let mut client = self.lock_client()?;
        if client.query_opt("SELECT 1 FROM yichen_server.short_sessions s JOIN yichen_server.members m ON m.workspace_id=s.workspace_id AND m.member_id=s.member_id WHERE s.workspace_id=$1 AND s.session_id=$2 AND s.state='active' AND m.role<>'owner' AND m.status='active'", &[&workspace, &session]).map_err(|_| ServerSessionError::database())?.is_some() { Ok(()) } else { Err(ServerSessionError::new(ServerSessionErrorKind::MemberPolicyRejected)) }
    }

    /// Current registered device evidence, not a new authentication grant.
    /// The effect owner must still hold its current authorization fence when
    /// accepting a signed claim; this read cannot close a later revoke race.
    pub fn shared_session_device_public_key(
        &self,
        workspace_id: &str,
        session_id: &str,
        now_unix_ms: u64,
    ) -> Result<String, ServerSessionError> {
        let established = self.refresh_session(session_id, now_unix_ms)?;
        self.shared_session_device_public_key_after_refresh(workspace_id, &established, now_unix_ms)
    }

    pub fn shared_session_device_public_key_current(
        &self,
        workspace_id: &str,
        session_id: &str,
    ) -> Result<(String, u64), ServerSessionError> {
        let (established, qualified_at_unix_ms) = self.refresh_current_session(session_id)?;
        let key = self.shared_session_device_public_key_after_refresh(workspace_id, &established, qualified_at_unix_ms)?;
        Ok((key, qualified_at_unix_ms))
    }

    fn shared_session_device_public_key_after_refresh(
        &self,
        workspace_id: &str,
        established: &ServerSessionEstablished,
        now_unix_ms: u64,
    ) -> Result<String, ServerSessionError> {
        let session_id = &established.session_id;
        if established.workspace_id != workspace_id {
            return Err(ServerSessionError::new(ServerSessionErrorKind::BindingMismatch));
        }
        let mut client = self.lock_client()?;
        let row = client.query_opt(
            "SELECT d.device_public_key FROM yichen_server.short_sessions s
             JOIN yichen_server.members m ON m.workspace_id=s.workspace_id AND m.member_id=s.member_id
             JOIN yichen_server.member_devices d ON d.workspace_id=s.workspace_id
              AND d.member_id=s.member_id AND d.device_id=s.device_id AND d.actor_person_id=s.person_id
             JOIN yichen_server.workspaces w ON w.workspace_id=s.workspace_id AND w.server_id=s.server_id
             WHERE s.workspace_id=$1 AND s.session_id=$2 AND s.member_id=$3
              AND s.device_id=$4 AND s.person_id=$5 AND s.state='active'
              AND s.policy_generation=m.policy_generation AND m.status='active' AND m.role<>'owner'
              AND d.status='allowed' AND w.state='active'
              AND s.idle_expires_at_unix_ms>$6 AND s.expires_at_unix_ms>$6",
            &[&workspace_id, &session_id, &established.member_id, &established.device_id,
              &established.person_id, &to_i64(now_unix_ms)?],
        ).map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::MemberPolicyRejected))?;
        let key: String = row.get(0);
        validate_hex(&key, 64)?;
        Ok(key)
    }
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerSessionError> {
        self.client
            .into_inner()
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::Unavailable))
    }

    pub fn establish_owner_local(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
        now_unix_ms: u64,
    ) -> Result<ServerSessionEstablished, ServerSessionError> {
        validate_hex(workspace_id, 32)?;
        validate_hex(person_id, 64)?;
        validate_hex(device_id, 32)?;
        if now_unix_ms == 0 {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerSessionError::database())?;
        let row = transaction
            .query_opt(
                "SELECT w.server_id, m.member_id, p.policy_generation
                 FROM yichen_server.workspaces w
                 JOIN yichen_server.owners o ON o.workspace_id = w.workspace_id
                 JOIN yichen_server.members m
                   ON m.workspace_id = w.workspace_id AND m.person_id = o.person_id
                 JOIN yichen_server.member_devices d
                   ON d.workspace_id = w.workspace_id AND d.member_id = m.member_id
                  AND d.device_id = o.device_id
                 JOIN yichen_server.policy_state p ON p.workspace_id = w.workspace_id
                 WHERE w.workspace_id = $1 AND o.person_id = $2 AND o.device_id = $3
                   AND w.state = 'active' AND m.role = 'owner' AND m.status = 'active'
                   AND m.policy_generation = p.policy_generation
                   AND d.status = 'allowed' AND d.device_public_key = o.device_public_key
                 FOR SHARE OF w, o, m, d, p",
                &[&workspace_id, &person_id, &device_id],
            )
            .map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::MemberPolicyRejected))?;
        let server_id: String = row.get(0);
        let member_id: String = row.get(1);
        let policy_generation = from_i64(row.get::<_, i64>(2))?;
        let lock_identity = format!("{workspace_id}:{member_id}:{device_id}");
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&lock_identity],
            )
            .map_err(|_| ServerSessionError::database())?;
        let reusable_session = transaction
            .query_opt(
                "SELECT session_id, workspace_id, server_id, member_id, person_id, device_id,
                        policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                        idle_expires_at_unix_ms, expires_at_unix_ms, account_authorization_json
                 FROM yichen_server.short_sessions
                 WHERE workspace_id = $1 AND member_id = $2 AND person_id = $3
                   AND device_id = $4 AND policy_generation = $5 AND state = 'active'
                   AND idle_expires_at_unix_ms > $6 AND expires_at_unix_ms > $6
                   AND expires_at_unix_ms > $7
                   AND last_seen_at_unix_ms <= $6
                 ORDER BY last_seen_at_unix_ms DESC, session_id DESC
                 LIMIT 1
                 FOR UPDATE",
                &[
                    &workspace_id,
                    &member_id,
                    &person_id,
                    &device_id,
                    &to_i64(policy_generation)?,
                    &to_i64(now_unix_ms)?,
                    &to_i64(owner_local_reuse_expiry_floor(now_unix_ms))?,
                ],
            )
            .map_err(|_| ServerSessionError::database())?
            .map(|row| row_to_session(&row))
            .transpose()?;
        if let Some(mut session) = reusable_session {
            let next_idle = now_unix_ms
                .saturating_add(SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS)
                .min(session.expires_at_unix_ms);
            if next_idle <= now_unix_ms {
                return Err(ServerSessionError::new(
                    ServerSessionErrorKind::SessionExpired,
                ));
            }
            transaction
                .execute(
                    "UPDATE yichen_server.short_sessions
                     SET last_seen_at_unix_ms = $2, idle_expires_at_unix_ms = $3
                     WHERE session_id = $1 AND state = 'active'",
                    &[
                        &session.session_id,
                        &to_i64(now_unix_ms)?,
                        &to_i64(next_idle)?,
                    ],
                )
                .map_err(|_| ServerSessionError::database())?;
            transaction
                .commit()
                .map_err(|_| ServerSessionError::database())?;
            session.last_seen_at_unix_ms = now_unix_ms;
            session.idle_expires_at_unix_ms = next_idle;
            return session.active_projection();
        }
        let session = ShortSessionRecord {
            session_id: random_hex::<16>(&IdentityCrypto::new())?,
            workspace_id: workspace_id.to_owned(),
            server_id,
            member_id,
            person_id: person_id.to_owned(),
            device_id: device_id.to_owned(),
            policy_generation,
            account_authorization: None,
            state: ServerSessionState::Active,
            created_at_unix_ms: now_unix_ms,
            last_seen_at_unix_ms: now_unix_ms,
            idle_expires_at_unix_ms: now_unix_ms
                .saturating_add(SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS),
            expires_at_unix_ms: now_unix_ms.saturating_add(SERVER_SESSION_MAX_ABSOLUTE_MS),
        };
        validate_session_record(&session)?;
        insert_bounded_session_in_transaction(&mut transaction, &session)?;
        transaction
            .commit()
            .map_err(|_| ServerSessionError::database())?;
        session.active_projection()
    }

    pub fn workspace_public_key(
        &self,
        workspace_id: &str,
    ) -> Result<WorkspacePublicKeyRecord, ServerSessionError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT workspace_id, server_id, server_public_key
                 FROM yichen_server.workspaces
                 WHERE workspace_id = $1 AND state = 'active'",
                &[&workspace_id],
            )
            .map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::NotFound))?;
        let record = WorkspacePublicKeyRecord {
            workspace_id: row.get(0),
            server_id: row.get(1),
            server_public_key: row.get(2),
        };
        validate_hex(&record.workspace_id, 32)?;
        validate_hex(&record.server_id, 32)?;
        validate_hex(&record.server_public_key, 64)?;
        Ok(record)
    }

    pub fn verify_member_device_policy(
        &self,
        card: &ServerMemberCard,
        device_id: &str,
    ) -> Result<(), ServerSessionError> {
        self.verify_member_device_policy_at(card, device_id, card.claims.issued_at_unix_ms).map(|_| ())
    }

    fn verify_member_device_policy_at(
        &self,
        card: &ServerMemberCard,
        device_id: &str,
        now: u64,
    ) -> Result<yichen_identity::DeviceType, ServerSessionError> {
        card.validate()
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::MemberCardInvalid))?;
        if card.claims.status != ServerMemberStatus::Active {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::MemberCardInvalid,
            ));
        }
        validate_hex(device_id, 32)?;
        let device = card_device_claim(card, device_id)?;
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT m.policy_generation, m.status, d.status, d.device_public_key, d.device_type
                 FROM yichen_server.members m
                 JOIN yichen_server.member_devices d
                   ON d.member_id = m.member_id AND d.device_id = $4
                 WHERE m.workspace_id = $1 AND m.member_id = $2 AND d.actor_person_id = $3 AND m.role<>'owner'",
                &[
                    &card.claims.workspace_id,
                    &card.claims.member_id,
                    &card.claims.person_id,
                    &device.device_id,
                ],
            )
            .map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::MemberPolicyRejected))?;
        let policy_generation = from_i64(row.get(0))?;
        let member_status: String = row.get(1);
        let device_status: String = row.get(2);
        let device_public_key: String = row.get(3);
        let device_type = parse_session_device_type(row.get(4))?;
        if policy_generation != card.claims.policy_generation
            || member_status != "active"
            || device_status != "allowed"
            || device_public_key != device.device_public_key
            || !crate::account::authorization_current(
                &mut *client,
                &card.claims.workspace_id,
                &card.claims.member_id,
                &card.claims.person_id,
                device_id,
                card.claims.account_authorization.as_ref(),
                now,
            )
            .map_err(|_| ServerSessionError::database())?
        {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::MemberPolicyRejected,
            ));
        }
        Ok(device_type)
    }

    /// Installs an immutable token scope while bounding retained sessions per device.
    /// A new authentication always receives a new ID, so later negotiations cannot
    /// silently widen the capabilities of an older bearer token.
    pub fn insert_bounded_session(
        &self,
        record: &ShortSessionRecord,
    ) -> Result<ShortSessionRecord, ServerSessionError> {
        validate_session_record(record)?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerSessionError::database())?;
        let lock_identity = format!(
            "{}:{}:{}",
            record.workspace_id, record.member_id, record.device_id
        );
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&lock_identity],
            )
            .map_err(|_| ServerSessionError::database())?;
        insert_bounded_session_in_transaction(&mut transaction, record)?;
        transaction
            .commit()
            .map_err(|_| ServerSessionError::database())?;
        Ok(record.clone())
    }

    pub fn refresh_session(
        &self,
        session_id: &str,
        now_unix_ms: u64,
    ) -> Result<ServerSessionEstablished, ServerSessionError> {
        validate_hex(session_id, 32)?;
        if now_unix_ms == 0 {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        self.refresh_session_context(session_id, now_unix_ms).map(|context| context.session)
    }

    pub fn refresh_session_context(
        &self,
        session_id: &str,
        now_unix_ms: u64,
    ) -> Result<AuthenticatedServerSession, ServerSessionError> {
        self.refresh_session_with_time(session_id, || Ok(now_unix_ms)).map(|(session, _)| session)
    }

    /// Live qualification samples its time only after the current session row
    /// is locked. Explicit event-time refresh retains its original contract.
    pub fn refresh_current_session(
        &self,
        session_id: &str,
    ) -> Result<(ServerSessionEstablished, u64), ServerSessionError> {
        self.refresh_current_session_context(session_id)
            .map(|(context, now)| (context.session, now))
    }

    pub fn refresh_current_session_context(
        &self,
        session_id: &str,
    ) -> Result<(AuthenticatedServerSession, u64), ServerSessionError> {
        self.refresh_session_with_time(session_id, || {
            let elapsed = SystemTime::now().duration_since(UNIX_EPOCH)
                .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
            u64::try_from(elapsed.as_millis())
                .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))
        })
    }

    /// Recheck current qualification without renewing or changing the session.
    /// A caller holding an effect's shared session fence must not upgrade it
    /// through a second connection. Activity renewal remains at request entry.
    pub fn qualify_current_session_readonly(
        &self,
        session_id: &str,
    ) -> Result<(ServerSessionEstablished, u64), ServerSessionError> {
        self.qualify_current_session_context_readonly(session_id)
            .map(|(context, now)| (context.session, now))
    }

    pub fn qualify_current_session_context_readonly(
        &self,
        session_id: &str,
    ) -> Result<(AuthenticatedServerSession, u64), ServerSessionError> {
        validate_hex(session_id, 32)?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerSessionError::database())?;
        let row = transaction
            .query_opt(
                "SELECT session_id, workspace_id, server_id, member_id, person_id, device_id,
                        policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                        idle_expires_at_unix_ms, expires_at_unix_ms, account_authorization_json
                 FROM yichen_server.short_sessions
                 WHERE session_id = $1
                 FOR SHARE",
                &[&session_id],
            )
            .map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::NotFound))?;
        let record = row_to_session(&row)?;
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
        let now_unix_ms = u64::try_from(elapsed.as_millis())
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
        if record.state != ServerSessionState::Active {
            return Err(ServerSessionError::new(ServerSessionErrorKind::SessionInactive));
        }
        if now_unix_ms == 0 || now_unix_ms < record.last_seen_at_unix_ms {
            return Err(ServerSessionError::new(ServerSessionErrorKind::InvalidInput));
        }
        if record.expired_at(now_unix_ms) {
            return Err(ServerSessionError::new(ServerSessionErrorKind::SessionExpired));
        }
        let device_type = session_policy_device_type(&mut transaction, &record, now_unix_ms)?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::MemberPolicyRejected))?;
        let established = record.active_projection()?;
        transaction
            .commit()
            .map_err(|_| ServerSessionError::database())?;
        Ok((AuthenticatedServerSession { session: established, device_type }, now_unix_ms))
    }

    fn refresh_session_with_time(
        &self,
        session_id: &str,
        current_time: impl FnOnce() -> Result<u64, ServerSessionError>,
    ) -> Result<(AuthenticatedServerSession, u64), ServerSessionError> {
        validate_hex(session_id, 32)?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerSessionError::database())?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&session_id],
            )
            .map_err(|_| ServerSessionError::database())?;
        let row = transaction
            .query_opt(
                "SELECT session_id, workspace_id, server_id, member_id, person_id, device_id,
                        policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                        idle_expires_at_unix_ms, expires_at_unix_ms, account_authorization_json
                 FROM yichen_server.short_sessions
                 WHERE session_id = $1
                 FOR UPDATE",
                &[&session_id],
            )
            .map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::NotFound))?;
        let mut record = row_to_session(&row)?;
        let now_unix_ms = current_time()?;
        if now_unix_ms == 0 {
            return Err(ServerSessionError::new(ServerSessionErrorKind::InvalidInput));
        }
        if record.state != ServerSessionState::Active {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionInactive,
            ));
        }
        if now_unix_ms < record.last_seen_at_unix_ms {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        if record.expired_at(now_unix_ms) {
            transaction
                .execute(
                    "UPDATE yichen_server.short_sessions
                     SET state = 'expired'
                     WHERE session_id = $1 AND state = 'active'",
                    &[&session_id],
                )
                .map_err(|_| ServerSessionError::database())?;
            transaction
                .commit()
                .map_err(|_| ServerSessionError::database())?;
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionExpired,
            ));
        }
        let device_type = session_policy_device_type(&mut transaction, &record, now_unix_ms)?;
        let Some(device_type) = device_type else {
            transaction
                .execute(
                    "UPDATE yichen_server.short_sessions
                     SET state = 'revoked'
                     WHERE session_id = $1 AND state = 'active'",
                    &[&session_id],
                )
                .map_err(|_| ServerSessionError::database())?;
            transaction
                .commit()
                .map_err(|_| ServerSessionError::database())?;
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::MemberPolicyRejected,
            ));
        };
        let next_idle = now_unix_ms
            .saturating_add(SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS)
            .min(record.expires_at_unix_ms);
        if next_idle <= now_unix_ms {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionExpired,
            ));
        }
        let updated = transaction
            .execute(
                "UPDATE yichen_server.short_sessions
                 SET last_seen_at_unix_ms = $2, idle_expires_at_unix_ms = $3
                 WHERE session_id = $1 AND state = 'active'
                   AND last_seen_at_unix_ms <= $2",
                &[&session_id, &to_i64(now_unix_ms)?, &to_i64(next_idle)?],
            )
            .map_err(|_| ServerSessionError::database())?;
        if updated != 1 {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionInactive,
            ));
        }
        transaction
            .commit()
            .map_err(|_| ServerSessionError::database())?;
        record.last_seen_at_unix_ms = now_unix_ms;
        record.idle_expires_at_unix_ms = next_idle;
        Ok((AuthenticatedServerSession { session: record.active_projection()?, device_type }, now_unix_ms))
    }

    pub fn revoke_session(
        &self,
        session_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), ServerSessionError> {
        validate_hex(session_id, 32)?;
        if now_unix_ms == 0 {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let updated = client
            .execute(
                "UPDATE yichen_server.short_sessions
                 SET state = 'revoked'
                 WHERE session_id = $1 AND state = 'active'",
                &[&session_id],
            )
            .map_err(|_| ServerSessionError::database())?;
        if updated == 1 {
            Ok(())
        } else {
            Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionInactive,
            ))
        }
    }

    pub fn install_session_capabilities(
        &self,
        session_id: &str,
        capabilities: &[String],
        now_unix_ms: u64,
    ) -> Result<(), ServerSessionError> {
        validate_hex(session_id, 32)?;
        validate_capabilities(capabilities)?;
        if now_unix_ms == 0 {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        let encoded = serde_json::to_string(capabilities)
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerSessionError::database())?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&session_id],
            )
            .map_err(|_| ServerSessionError::database())?;
        let row = transaction
            .query_opt(
                "SELECT c.capabilities_json
                 FROM yichen_server.short_sessions s
                 LEFT JOIN yichen_server.session_capabilities c
                   ON c.session_id = s.session_id
                 WHERE s.session_id = $1 AND s.state = 'active'
                 FOR UPDATE OF s",
                &[&session_id],
            )
            .map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::SessionInactive))?;
        let existing = row.get::<_, Option<String>>(0);
        if let Some(existing) = existing {
            if existing != encoded {
                return Err(ServerSessionError::new(
                    ServerSessionErrorKind::BindingMismatch,
                ));
            }
        } else {
            transaction
                .execute(
                    "INSERT INTO yichen_server.session_capabilities (
                        session_id, capabilities_json, updated_at_unix_ms
                     ) VALUES ($1, $2, $3)",
                    &[&session_id, &encoded, &to_i64(now_unix_ms)?],
                )
                .map_err(|_| ServerSessionError::database())?;
        }
        transaction
            .commit()
            .map_err(|_| ServerSessionError::database())?;
        Ok(())
    }

    pub fn session_has_capability(
        &self,
        session_id: &str,
        capability: &str,
        now_unix_ms: u64,
    ) -> Result<bool, ServerSessionError> {
        validate_hex(session_id, 32)?;
        validate_capability_name(capability)?;
        if now_unix_ms == 0 {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT c.capabilities_json
                 FROM yichen_server.short_sessions s
                 JOIN yichen_server.session_capabilities c ON c.session_id = s.session_id
                 WHERE s.session_id = $1 AND s.state = 'active'
                   AND s.idle_expires_at_unix_ms > $2 AND s.expires_at_unix_ms > $2",
                &[&session_id, &to_i64(now_unix_ms)?],
            )
            .map_err(|_| ServerSessionError::database())?;
        let Some(row) = row else {
            return Ok(false);
        };
        let capabilities = serde_json::from_str::<Vec<String>>(row.get(0))
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::CorruptRecord))?;
        validate_capabilities(&capabilities)
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::CorruptRecord))?;
        Ok(capabilities
            .binary_search_by(|candidate| candidate.as_str().cmp(capability))
            .is_ok())
    }

    pub fn record_successful_interaction(
        &self,
        session_id: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<(), ServerSessionError> {
        self.record_successful_interaction_with_time(session_id, occurred_at_unix_ms, || {
            Ok(occurred_at_unix_ms)
        })
    }

    /// Qualify after the session row lock without rewriting the interaction's
    /// event time or renewing the session. Explicit event-time writes stay strict.
    pub fn record_current_successful_interaction(
        &self,
        session_id: &str,
        occurred_at_unix_ms: u64,
    ) -> Result<(), ServerSessionError> {
        self.record_successful_interaction_with_time(session_id, occurred_at_unix_ms, || {
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
            u64::try_from(elapsed.as_millis())
                .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))
        })
    }

    fn record_successful_interaction_with_time(
        &self,
        session_id: &str,
        occurred_at_unix_ms: u64,
        current_time: impl FnOnce() -> Result<u64, ServerSessionError>,
    ) -> Result<(), ServerSessionError> {
        validate_hex(session_id, 32)?;
        if occurred_at_unix_ms == 0 {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerSessionError::database())?;
        let row = transaction
            .query_opt(
                "SELECT session_id, workspace_id, server_id, member_id, person_id, device_id,
                        policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                        idle_expires_at_unix_ms, expires_at_unix_ms, account_authorization_json
                 FROM yichen_server.short_sessions
                 WHERE session_id = $1
                 FOR UPDATE",
                &[&session_id],
            )
            .map_err(|_| ServerSessionError::database())?
            .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::NotFound))?;
        let record = row_to_session(&row)?;
        let qualification_now = current_time()?;
        if record.state != ServerSessionState::Active {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionInactive,
            ));
        }
        if qualification_now == 0
            || qualification_now < record.last_seen_at_unix_ms
            || occurred_at_unix_ms < record.created_at_unix_ms
            || occurred_at_unix_ms > qualification_now
        {
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::InvalidInput,
            ));
        }
        if record.expired_at(qualification_now) {
            transaction
                .execute(
                    "UPDATE yichen_server.short_sessions
                     SET state = 'expired'
                     WHERE session_id = $1 AND state = 'active'",
                    &[&session_id],
                )
                .map_err(|_| ServerSessionError::database())?;
            transaction
                .commit()
                .map_err(|_| ServerSessionError::database())?;
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::SessionExpired,
            ));
        }
        if !session_policy_is_current(&mut transaction, &record, qualification_now)? {
            transaction
                .execute(
                    "UPDATE yichen_server.short_sessions
                     SET state = 'revoked'
                     WHERE session_id = $1 AND state = 'active'",
                    &[&session_id],
                )
                .map_err(|_| ServerSessionError::database())?;
            transaction
                .commit()
                .map_err(|_| ServerSessionError::database())?;
            return Err(ServerSessionError::new(
                ServerSessionErrorKind::MemberPolicyRejected,
            ));
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.member_device_interactions (
                    workspace_id, member_id, device_id,
                    last_successful_interaction_at_unix_ms
                 ) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (workspace_id, member_id, device_id) DO UPDATE
                 SET last_successful_interaction_at_unix_ms = GREATEST(
                     yichen_server.member_device_interactions.last_successful_interaction_at_unix_ms,
                     EXCLUDED.last_successful_interaction_at_unix_ms
                 )",
                &[
                    &record.workspace_id,
                    &record.member_id,
                    &record.device_id,
                    &to_i64(occurred_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerSessionError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerSessionError::database())
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerSessionError> {
        self.client
            .lock()
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::Unavailable))
    }
}

const fn owner_local_reuse_expiry_floor(now_unix_ms: u64) -> u64 {
    now_unix_ms.saturating_add(SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS)
}

fn insert_bounded_session_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    record: &ShortSessionRecord,
) -> Result<(), ServerSessionError> {
    transaction
        .execute(
            "DELETE FROM yichen_server.short_sessions
             WHERE ctid IN (
                SELECT ctid FROM yichen_server.short_sessions
                WHERE state <> 'active'
                   OR idle_expires_at_unix_ms <= $1
                   OR expires_at_unix_ms <= $1
                ORDER BY expires_at_unix_ms ASC
                LIMIT 256
             )",
            &[&to_i64(record.created_at_unix_ms)?],
        )
        .map_err(|_| ServerSessionError::database())?;
    transaction
        .execute(
            "DELETE FROM yichen_server.short_sessions
             WHERE session_id IN (
                SELECT session_id FROM yichen_server.short_sessions
                WHERE workspace_id = $1 AND member_id = $2 AND device_id = $3
                ORDER BY created_at_unix_ms DESC, session_id DESC
                OFFSET $4
             )",
            &[
                &record.workspace_id,
                &record.member_id,
                &record.device_id,
                &(MAX_SESSIONS_PER_MEMBER_DEVICE - 1),
            ],
        )
        .map_err(|_| ServerSessionError::database())?;
    transaction
        .execute(
            "INSERT INTO yichen_server.short_sessions (
                session_id, workspace_id, server_id, member_id, person_id, device_id,
                policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                idle_expires_at_unix_ms, expires_at_unix_ms, account_authorization_json
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            &[
                &record.session_id,
                &record.workspace_id,
                &record.server_id,
                &record.member_id,
                &record.person_id,
                &record.device_id,
                &to_i64(record.policy_generation)?,
                &session_state_as_str(record.state),
                &to_i64(record.created_at_unix_ms)?,
                &to_i64(record.last_seen_at_unix_ms)?,
                &to_i64(record.idle_expires_at_unix_ms)?,
                &to_i64(record.expires_at_unix_ms)?,
                &record
                    .account_authorization
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?,
            ],
        )
        .map_err(|_| ServerSessionError::database())?;
    Ok(())
}

fn session_policy_is_current(
    transaction: &mut postgres::Transaction<'_>,
    record: &ShortSessionRecord,
    now_unix_ms: u64,
) -> Result<bool, ServerSessionError> {
    session_policy_device_type(transaction, record, now_unix_ms).map(|device_type| device_type.is_some())
}

fn session_policy_device_type(
    transaction: &mut postgres::Transaction<'_>,
    record: &ShortSessionRecord,
    now_unix_ms: u64,
) -> Result<Option<yichen_identity::DeviceType>, ServerSessionError> {
    let row = transaction
        .query_opt(
            "SELECT m.policy_generation, m.status, d.status, w.server_id, d.device_type
             FROM yichen_server.members m
             JOIN yichen_server.member_devices d
               ON d.workspace_id = m.workspace_id
              AND d.member_id = m.member_id
              AND d.device_id = $4
             JOIN yichen_server.workspaces w
               ON w.workspace_id = m.workspace_id
             WHERE m.workspace_id = $1 AND m.member_id = $2 AND d.actor_person_id = $3
               AND w.state = 'active'",
            &[
                &record.workspace_id,
                &record.member_id,
                &record.person_id,
                &record.device_id,
            ],
        )
        .map_err(|_| ServerSessionError::database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    let policy_generation = from_i64(row.get(0))?;
    let member_status: String = row.get(1);
    let device_status: String = row.get(2);
    let server_id: String = row.get(3);
    let device_type = parse_session_device_type(row.get(4))?;
    let current = policy_generation == record.policy_generation
        && member_status == "active"
        && device_status == "allowed"
        && server_id == record.server_id
        && crate::account::authorization_current(
            transaction,
            &record.workspace_id,
            &record.member_id,
            &record.person_id,
            &record.device_id,
            record.account_authorization.as_ref(),
            now_unix_ms,
        )
        .map_err(|_| ServerSessionError::database())?;
    Ok(current.then_some(device_type))
}

fn parse_session_device_type(value: &str) -> Result<yichen_identity::DeviceType, ServerSessionError> {
    match value {
        "desktop" => Ok(yichen_identity::DeviceType::Desktop),
        "laptop" => Ok(yichen_identity::DeviceType::Laptop),
        "phone" => Ok(yichen_identity::DeviceType::Phone),
        "tablet" => Ok(yichen_identity::DeviceType::Tablet),
        "server" => Ok(yichen_identity::DeviceType::Server),
        _ => Err(ServerSessionError::new(ServerSessionErrorKind::CorruptRecord)),
    }
}

fn validate_handshake_bindings(
    hello: &RemoteHandshakeHello,
    challenge: &RemoteHandshakeChallenge,
    proof: &RemoteChallengeProof,
    device_license: &DeviceLicense,
    member_card: &ServerMemberCard,
) -> Result<(), ServerSessionError> {
    hello
        .validate()
        .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
    challenge
        .validate()
        .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
    proof
        .validate()
        .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
    member_card
        .validate()
        .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::MemberCardInvalid))?;
    let device = card_device_claim(member_card, &proof.device_id)?;
    if hello.intent != RemoteHandshakeIntent::MemberAuthentication
        || challenge.workspace_id != member_card.claims.workspace_id
        || challenge.server_id != member_card.claims.server_id
        || proof.person_id != member_card.claims.person_id
        || proof.device_id != device.device_id
        || hello.person_id != proof.person_id
        || hello.device_id != proof.device_id
        || hello.target_workspace_id != member_card.claims.workspace_id
        || device_license.person_id().as_str() != proof.person_id
        || device_license.device_id().as_str() != proof.device_id
        || hex(device_license.device_public_key().as_bytes()) != device.device_public_key
    {
        return Err(ServerSessionError::new(
            ServerSessionErrorKind::BindingMismatch,
        ));
    }
    Ok(())
}

fn card_device_claim<'a>(
    card: &'a ServerMemberCard,
    device_id: &str,
) -> Result<&'a yichen_contracts::ServerMemberDeviceClaim, ServerSessionError> {
    card.claims
        .allowed_devices
        .iter()
        .find(|device| device.device_id == device_id)
        .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::MemberCardInvalid))
}

fn row_to_session(row: &postgres::Row) -> Result<ShortSessionRecord, ServerSessionError> {
    let record = ShortSessionRecord {
        session_id: row.get(0),
        workspace_id: row.get(1),
        server_id: row.get(2),
        member_id: row.get(3),
        person_id: row.get(4),
        device_id: row.get(5),
        policy_generation: from_i64(row.get(6))?,
        state: parse_session_state(row.get(7))?,
        created_at_unix_ms: from_i64(row.get(8))?,
        last_seen_at_unix_ms: from_i64(row.get(9))?,
        idle_expires_at_unix_ms: from_i64(row.get(10))?,
        expires_at_unix_ms: from_i64(row.get(11))?,
        account_authorization: row
            .get::<_, Option<String>>(12)
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::CorruptRecord))?,
    };
    validate_session_record(&record)?;
    Ok(record)
}

fn validate_session_record(record: &ShortSessionRecord) -> Result<(), ServerSessionError> {
    validate_hex(&record.session_id, 32)?;
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.server_id, 32)?;
    validate_hex(&record.member_id, 32)?;
    validate_hex(&record.person_id, 64)?;
    validate_hex(&record.device_id, 32)?;
    if let Some(authorization) = &record.account_authorization {
        authorization
            .validate()
            .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))?;
    }
    if record.policy_generation == 0
        || record.created_at_unix_ms == 0
        || record.last_seen_at_unix_ms < record.created_at_unix_ms
        || record.idle_expires_at_unix_ms <= record.last_seen_at_unix_ms
        || record.expires_at_unix_ms < record.idle_expires_at_unix_ms
    {
        return Err(ServerSessionError::new(
            ServerSessionErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn parse_session_state(value: &str) -> Result<ServerSessionState, ServerSessionError> {
    match value {
        "active" => Ok(ServerSessionState::Active),
        "expired" => Ok(ServerSessionState::Expired),
        "revoked" => Ok(ServerSessionState::Revoked),
        _ => Err(ServerSessionError::new(
            ServerSessionErrorKind::CorruptRecord,
        )),
    }
}

fn session_state_as_str(value: ServerSessionState) -> &'static str {
    match value {
        ServerSessionState::Active => "active",
        ServerSessionState::Expired => "expired",
        ServerSessionState::Revoked => "revoked",
    }
}

fn map_challenge_error(error: ChallengeError) -> ServerSessionError {
    match error.kind() {
        yichen_interconnect::ChallengeErrorKind::Expired => {
            ServerSessionError::new(ServerSessionErrorKind::ChallengeExpired)
        }
        _ => ServerSessionError::new(ServerSessionErrorKind::ChallengeRejected),
    }
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, ServerSessionError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerSessionError::new(ServerSessionErrorKind::CryptoFailed))
}

fn validate_hex(value: &str, length: usize) -> Result<(), ServerSessionError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ServerSessionError::new(
            ServerSessionErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_capabilities(capabilities: &[String]) -> Result<(), ServerSessionError> {
    if capabilities.is_empty()
        || capabilities.len() > 64
        || capabilities.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(ServerSessionError::new(
            ServerSessionErrorKind::InvalidInput,
        ));
    }
    for capability in capabilities {
        validate_capability_name(capability)?;
    }
    Ok(())
}

/// Validates the immutable capability scope before it is persisted on a short session.
/// Adapter negotiation tests use this same boundary to prevent protocol grammar drift.
pub fn validate_session_capability_scope(
    capabilities: &[String],
) -> Result<(), ServerSessionError> {
    validate_capabilities(capabilities)
}

fn validate_capability_name(capability: &str) -> Result<(), ServerSessionError> {
    let mut segments = capability.split('.');
    let has_namespace = segments.next().is_some() && segments.next().is_some();
    let segments_are_valid = capability.split('.').all(|segment| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    });
    if capability.is_empty() || capability.len() > 128 || !has_namespace || !segments_are_valid {
        return Err(ServerSessionError::new(
            ServerSessionErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn to_i64(value: u64) -> Result<i64, ServerSessionError> {
    i64::try_from(value).map_err(|_| ServerSessionError::new(ServerSessionErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ServerSessionError> {
    u64::try_from(value).map_err(|_| ServerSessionError::new(ServerSessionErrorKind::CorruptRecord))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerSessionErrorKind {
    InvalidInput,
    BindingMismatch,
    ChallengeRejected,
    ChallengeExpired,
    MemberCardInvalid,
    MemberCardExpired,
    MemberPolicyRejected,
    SessionInactive,
    SessionExpired,
    NotFound,
    CorruptRecord,
    CryptoFailed,
    DatabaseFailure,
    Unavailable,
}

pub struct ServerSessionError {
    kind: ServerSessionErrorKind,
}

impl ServerSessionError {
    const fn new(kind: ServerSessionErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerSessionErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerSessionErrorKind {
        self.kind
    }
}

impl fmt::Debug for ServerSessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerSessionError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ServerSessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "server session failed ({:?})", self.kind)
    }
}

impl Error for ServerSessionError {}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        SERVER_MEMBER_CARD_DEFAULT_GROUP, SERVER_MEMBER_CARD_SCHEMA_VERSION,
        ServerMemberCardClaims, ServerMemberDeviceClaim, ServerMemberRole,
    };

    use super::*;

    #[test]
    fn mobile_content_profile_session_device_signal_uses_existing_closed_registration_values() {
        for (stored, expected) in [("desktop", yichen_identity::DeviceType::Desktop),
            ("laptop", yichen_identity::DeviceType::Laptop), ("phone", yichen_identity::DeviceType::Phone),
            ("tablet", yichen_identity::DeviceType::Tablet), ("server", yichen_identity::DeviceType::Server)] {
            assert_eq!(parse_session_device_type(stored).unwrap(), expected);
        }
        for invalid in ["", "unknown", "android", "Phone", "phone "] {
            assert_eq!(parse_session_device_type(invalid).unwrap_err().kind(), ServerSessionErrorKind::CorruptRecord);
        }
        let original = session().active_projection().unwrap();
        let qualified = AuthenticatedServerSession {session: original.clone(), device_type: yichen_identity::DeviceType::Phone};
        assert_eq!(qualified.member_id, original.member_id);
        assert_eq!(serde_json::to_value(&qualified.session).unwrap(), serde_json::to_value(&original).unwrap());
    }

    fn session() -> ShortSessionRecord {
        ShortSessionRecord {
            session_id: "11111111111111111111111111111111".into(),
            workspace_id: "22222222222222222222222222222222".into(),
            server_id: "33333333333333333333333333333333".into(),
            member_id: "44444444444444444444444444444444".into(),
            person_id: "5555555555555555555555555555555555555555555555555555555555555555".into(),
            account_authorization: None,
            device_id: "66666666666666666666666666666666".into(),
            policy_generation: 1,
            state: ServerSessionState::Active,
            created_at_unix_ms: 1_000,
            last_seen_at_unix_ms: 1_000,
            idle_expires_at_unix_ms: 2_000,
            expires_at_unix_ms: 3_000,
        }
    }

    #[test]
    fn session_expires_on_idle_or_absolute_boundary() {
        let record = session();
        assert!(!record.expired_at(1_999));
        assert!(record.expired_at(2_000));
        let mut absolute = session();
        absolute.idle_expires_at_unix_ms = 3_000;
        absolute.expires_at_unix_ms = 3_000;
        assert!(absolute.expired_at(3_000));
    }

    #[test]
    fn owner_local_reuse_requires_a_full_idle_window_before_absolute_expiry() {
        let now = 1_000;
        assert_eq!(
            owner_local_reuse_expiry_floor(now),
            now + SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS
        );
        assert_eq!(owner_local_reuse_expiry_floor(u64::MAX), u64::MAX);
    }

    #[test]
    fn active_projection_contains_only_session_scope() {
        let projection = session().active_projection().expect("projection");
        let json = serde_json::to_string(&projection).expect("json");
        assert!(!json.contains("member_card"));
        assert!(!json.contains("private"));
        assert!(!json.contains("password"));
        assert!(!json.contains("database"));
    }

    #[test]
    fn capability_names_follow_the_contract_namespace_grammar() {
        for capability in [
            "workspace.read",
            "conversation.presence",
            "pixel_room.content.write",
        ] {
            validate_capability_name(capability).expect("valid capability namespace");
        }

        for capability in [
            "workspace",
            ".workspace.read",
            "workspace.read.",
            "workspace..read",
            "Pixel_room.read",
            "pixel-room.read",
        ] {
            assert_eq!(
                validate_capability_name(capability)
                    .expect_err("invalid capability namespace")
                    .kind(),
                ServerSessionErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn card_device_lookup_accepts_a_non_first_allowed_device() {
        let card = ServerMemberCard {
            claims: ServerMemberCardClaims {
                schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
                server_id: "11111111111111111111111111111111".into(),
                workspace_id: "22222222222222222222222222222222".into(),
                member_id: "33333333333333333333333333333333".into(),
                person_id: "4444444444444444444444444444444444444444444444444444444444444444"
                    .into(),
                account_authorization: None,
                role: ServerMemberRole::Member,
                primary_role_id: yichen_contracts::SERVER_ROLE_MEMBER_ID.into(),
                status: ServerMemberStatus::Active,
                group_ids: vec![SERVER_MEMBER_CARD_DEFAULT_GROUP.into()],
                allowed_devices: vec![
                    ServerMemberDeviceClaim {
                        device_id: "55555555555555555555555555555555".into(),
                        device_public_key:
                            "6666666666666666666666666666666666666666666666666666666666666666"
                                .into(),
                    },
                    ServerMemberDeviceClaim {
                        device_id: "77777777777777777777777777777777".into(),
                        device_public_key:
                            "8888888888888888888888888888888888888888888888888888888888888888"
                                .into(),
                    },
                ],
                policy_generation: 1,
                issued_at_unix_ms: 1_000,
                expires_at_unix_ms: 2_000,
            },
            signature: "9".repeat(128),
        };

        assert_eq!(
            card_device_claim(&card, "77777777777777777777777777777777")
                .expect("second device")
                .device_public_key,
            "8888888888888888888888888888888888888888888888888888888888888888"
        );
    }
}
