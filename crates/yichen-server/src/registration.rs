use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use base64ct::{Base64UrlUnpadded, Encoding};
use postgres::{Client, GenericClient};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use yichen_contracts::{
    SERVER_REGISTRATION_MAX_LONG_ANSWER_CHARS, SERVER_REGISTRATION_MAX_SHORT_ANSWER_CHARS,
    SERVER_REGISTRATION_NICKNAME_FIELD_ID, SERVER_REGISTRATION_POLICY_SCHEMA_VERSION,
    ServerRegistrationApplication, ServerRegistrationApplicationStatus,
    ServerRegistrationDeviceType, ServerRegistrationFieldDefinition,
    ServerRegistrationFieldInputKind, ServerRegistrationPolicy,
    ServerRegistrationPolicyUpdateRequest, ServerRegistrationSubmissionResult,
};
use yichen_identity::{
    DeviceId, DeviceLicense, DeviceType, IdentityCrypto, KdfParameters, KdfSalt, PersonId,
    PublicSigningKey, SecretBytes, SecretInput, SignatureBytes, SignatureDomain,
};
use crate::account::{PreparedServerAccountRegistration, insert_grant};

const REGISTRATION_SIGNATURE_DOMAIN: &str = "server.registration";
const ENTRY_SECRET_HASH_PREFIX: &[u8] = b"yichen.server.entry_secret.v1\0";
const ENTRY_SECRET_ARGON2_PREFIX: &[u8] = b"yichen.server.entry_secret.argon2id.v1\0";
const REQUEST_FINGERPRINT_PREFIX: &[u8] = b"yichen.server.registration_request.v1\0";
const SOURCE_KEY_HASH_PREFIX: &[u8] = b"yichen.server.registration_source.v1\0";
const REGISTRATION_MAX_FUTURE_SKEW_MS: u64 = 5 * 60 * 1_000;
const REGISTRATION_MAX_APPLICATION_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerEntrySecretHashAlgorithm {
    Sha256V1,
    Argon2idV1,
}

impl ServerEntrySecretHashAlgorithm {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Sha256V1 => "sha256_v1",
            Self::Argon2idV1 => "argon2id_v1",
        }
    }

    fn parse(value: &str) -> Result<Self, ServerRegistrationError> {
        match value {
            "sha256_v1" => Ok(Self::Sha256V1),
            "argon2id_v1" => Ok(Self::Argon2idV1),
            _ => Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::CorruptRecord,
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEntrySecretRecord {
    pub workspace_id: String,
    pub salt_hex: String,
    pub secret_hash_hex: String,
    pub hash_algorithm: ServerEntrySecretHashAlgorithm,
    pub updated_at_unix_ms: u64,
}

impl ServerEntrySecretRecord {
    pub fn create(
        workspace_id: String,
        secret: &SecretBytes,
        updated_at_unix_ms: u64,
    ) -> Result<Self, ServerRegistrationError> {
        validate_hex(&workspace_id, 32)?;
        if updated_at_unix_ms == 0 {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::InvalidInput,
            ));
        }
        let crypto = IdentityCrypto::new();
        let salt_hex = random_hex::<16>(&crypto)?;
        let secret_hash_hex = hash_entry_secret_argon2id_v1(&workspace_id, &salt_hex, secret)?;
        Ok(Self {
            workspace_id,
            salt_hex,
            secret_hash_hex,
            hash_algorithm: ServerEntrySecretHashAlgorithm::Argon2idV1,
            updated_at_unix_ms,
        })
    }

    pub fn verify(&self, secret: &SecretBytes) -> Result<bool, ServerRegistrationError> {
        validate_entry_secret(self)?;
        let candidate = match self.hash_algorithm {
            ServerEntrySecretHashAlgorithm::Sha256V1 => {
                hash_entry_secret_sha256_v1(&self.workspace_id, &self.salt_hex, secret)?
            }
            ServerEntrySecretHashAlgorithm::Argon2idV1 => {
                hash_entry_secret_argon2id_v1(&self.workspace_id, &self.salt_hex, secret)?
            }
        };
        constant_time_hex_eq(&candidate, &self.secret_hash_hex)
    }

    #[must_use]
    pub const fn needs_upgrade(&self) -> bool {
        matches!(
            self.hash_algorithm,
            ServerEntrySecretHashAlgorithm::Sha256V1
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistrationApplicationRecord {
    pub application_id: String,
    pub workspace_id: String,
    pub server_id: String,
    pub person_id: String,
    pub identity_public_key: String,
    pub display_name: String,
    pub device_id: String,
    pub device_public_key: String,
    pub device_name: String,
    pub device_type: ServerRegistrationDeviceType,
    pub device_license_base64: String,
    pub client_note: Option<String>,
    pub registration_policy_revision: Option<u64>,
    pub answers: Vec<RegistrationAnswerRecord>,
    pub status: ServerRegistrationApplicationStatus,
    pub request_fingerprint: String,
    pub submitted_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistrationAnswerRecord {
    pub field_id: String,
    pub title: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistrationSecurityEventRecord {
    pub event_id: String,
    pub workspace_id: String,
    pub event_kind: RegistrationSecurityEventKind,
    pub source_key_hash: String,
    pub outcome: String,
    pub occurred_at_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationSecurityEventKind {
    RateLimited,
    SecretRejected,
    InvalidApplication,
    Accepted,
}

impl RegistrationSecurityEventKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::RateLimited => "rate_limited",
            Self::SecretRejected => "secret_rejected",
            Self::InvalidApplication => "invalid_application",
            Self::Accepted => "accepted",
        }
    }
}

pub struct ServerRegistrationGateway<'a> {
    store: &'a PostgresRegistrationStore,
    limiter: &'a RegistrationRateLimiter,
    crypto: IdentityCrypto,
}

impl<'a> ServerRegistrationGateway<'a> {
    #[must_use]
    pub const fn new(
        store: &'a PostgresRegistrationStore,
        limiter: &'a RegistrationRateLimiter,
    ) -> Self {
        Self {
            store,
            limiter,
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn submit(
        &self,
        source_key: &str,
        entry_secret: &SecretBytes,
        application: &ServerRegistrationApplication,
        now_unix_ms: u64,
    ) -> Result<ServerRegistrationSubmissionResult, ServerRegistrationError> {
        self.submit_with_password(source_key, Some(entry_secret), application, now_unix_ms)
    }

    pub fn submit_with_password(
        &self,
        source_key: &str,
        join_password: Option<&SecretBytes>,
        application: &ServerRegistrationApplication,
        now_unix_ms: u64,
    ) -> Result<ServerRegistrationSubmissionResult, ServerRegistrationError> {
        self.submit_internal(source_key, join_password, application, None, now_unix_ms)
    }

    pub fn submit_with_account(
        &self,
        source_key: &str,
        join_password: Option<&SecretBytes>,
        application: &ServerRegistrationApplication,
        account: &yichen_contracts::ServerAccountRegistration,
        now_unix_ms: u64,
    ) -> Result<ServerRegistrationSubmissionResult, ServerRegistrationError> {
        account.validate().map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::InvalidInput))?;
        if application.claims.account_name.as_deref() != Some(account.account_name.as_str()) {
            return Err(ServerRegistrationError::new(ServerRegistrationErrorKind::ApplicationInvalid));
        }
        self.submit_internal(source_key, join_password, application, Some(account), now_unix_ms)
    }

    fn submit_internal(
        &self,
        source_key: &str,
        join_password: Option<&SecretBytes>,
        application: &ServerRegistrationApplication,
        account: Option<&yichen_contracts::ServerAccountRegistration>,
        now_unix_ms: u64,
    ) -> Result<ServerRegistrationSubmissionResult, ServerRegistrationError> {
        validate_source_key(source_key)?;
        if now_unix_ms == 0 {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::InvalidInput,
            ));
        }
        let source_key_hash = hash_source_key(source_key);
        if let RateLimitDecision::Limited {
            retry_after_unix_ms,
        } = self.limiter.record_attempt(source_key, now_unix_ms)?
        {
            let _ = self.store.log_event(&RegistrationSecurityEventRecord {
                event_id: random_hex::<16>(&self.crypto)?,
                workspace_id: application.claims.workspace_id.clone(),
                event_kind: RegistrationSecurityEventKind::RateLimited,
                source_key_hash,
                outcome: "limited".to_owned(),
                occurred_at_unix_ms: now_unix_ms,
            });
            return Ok(ServerRegistrationSubmissionResult::limited(
                retry_after_unix_ms,
            ));
        }

        let policy = self
            .store
            .registration_policy(&application.claims.workspace_id)?;
        let validated_answers = validate_application_answers(&policy, application)?;
        let secret = match self.store.entry_secret(&application.claims.workspace_id) {
            Ok(secret) => Some(secret),
            Err(error) if error.kind() == ServerRegistrationErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if policy.password_required {
            let secret = secret.as_ref().ok_or_else(|| {
                ServerRegistrationError::new(ServerRegistrationErrorKind::SecretMissing)
            })?;
            let Some(join_password) = join_password else {
                return Err(ServerRegistrationError::new(
                    ServerRegistrationErrorKind::SecretMissing,
                ));
            };
            if !secret.verify(join_password)? {
                self.store.log_event(&RegistrationSecurityEventRecord {
                    event_id: random_hex::<16>(&self.crypto)?,
                    workspace_id: application.claims.workspace_id.clone(),
                    event_kind: RegistrationSecurityEventKind::SecretRejected,
                    source_key_hash,
                    outcome: "rejected".to_owned(),
                    occurred_at_unix_ms: now_unix_ms,
                })?;
                return Err(ServerRegistrationError::new(
                    ServerRegistrationErrorKind::SecretRejected,
                ));
            }
        }

        let verified = match verify_application(application, now_unix_ms).and_then(|verified| {
            self.store
                .ensure_workspace_binding(&verified.workspace_id, &verified.server_id)?;
            Ok(verified)
        }) {
            Ok(verified) => verified,
            Err(error) => {
                let _ = self.store.log_event(&RegistrationSecurityEventRecord {
                    event_id: random_hex::<16>(&self.crypto)?,
                    workspace_id: application.claims.workspace_id.clone(),
                    event_kind: RegistrationSecurityEventKind::InvalidApplication,
                    source_key_hash,
                    outcome: format!("{:?}", error.kind()),
                    occurred_at_unix_ms: now_unix_ms,
                });
                return Err(error);
            }
        };
        if let (Some(secret), Some(join_password)) = (&secret, join_password)
            && secret.needs_upgrade()
        {
            let upgraded = ServerEntrySecretRecord::create(
                secret.workspace_id.clone(),
                join_password,
                now_unix_ms,
            )?;
            self.store
                .upgrade_entry_secret_if_unchanged(secret, &upgraded)?;
        }
        let record = RegistrationApplicationRecord {
            application_id: random_hex::<16>(&self.crypto)?,
            workspace_id: verified.workspace_id,
            server_id: verified.server_id,
            person_id: verified.person_id,
            identity_public_key: verified.identity_public_key,
            display_name: verified.display_name,
            device_id: verified.device_id,
            device_public_key: verified.device_public_key,
            device_name: verified.device_name,
            device_type: verified.device_type,
            device_license_base64: verified.device_license_base64,
            client_note: verified.client_note,
            registration_policy_revision: Some(policy.revision),
            answers: validated_answers,
            status: ServerRegistrationApplicationStatus::PendingReview,
            request_fingerprint: verified.request_fingerprint,
            submitted_at_unix_ms: verified.submitted_at_unix_ms,
            updated_at_unix_ms: now_unix_ms,
            expires_at_unix_ms: verified.expires_at_unix_ms,
        };
        let prepared_account = account.map(|account| self.store.prepare_account(&record, account, now_unix_ms)).transpose()?;
        let inserted = self.store.submit_application_internal(&record, prepared_account.as_ref())?;
        self.store.log_event(&RegistrationSecurityEventRecord {
            event_id: random_hex::<16>(&self.crypto)?,
            workspace_id: inserted.workspace_id.clone(),
            event_kind: RegistrationSecurityEventKind::Accepted,
            source_key_hash,
            outcome: inserted.status_as_str().to_owned(),
            occurred_at_unix_ms: now_unix_ms,
        })?;
        let mut result = ServerRegistrationSubmissionResult::accepted(inserted.application_id);
        result.account_grant = prepared_account.map(|prepared| prepared.grant);
        Ok(result)
    }
}

pub struct PostgresRegistrationStore {
    client: Mutex<Client>,
}

impl PostgresRegistrationStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerRegistrationError> {
        self.client
            .into_inner()
            .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::Unavailable))
    }

    pub fn upsert_entry_secret(
        &self,
        record: &ServerEntrySecretRecord,
    ) -> Result<(), ServerRegistrationError> {
        validate_entry_secret(record)?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerRegistrationError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421095)", &[])
            .map_err(|_| ServerRegistrationError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.registration_entry_secrets (
                    workspace_id, salt_hex, secret_hash_hex, hash_algorithm, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (workspace_id) DO UPDATE
                 SET salt_hex = EXCLUDED.salt_hex,
                     secret_hash_hex = EXCLUDED.secret_hash_hex,
                     hash_algorithm = EXCLUDED.hash_algorithm,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &record.workspace_id,
                    &record.salt_hex,
                    &record.secret_hash_hex,
                    &record.hash_algorithm.as_str(),
                    &to_i64(record.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerRegistrationError::database())?;
        Ok(())
    }

    pub fn entry_secret(
        &self,
        workspace_id: &str,
    ) -> Result<ServerEntrySecretRecord, ServerRegistrationError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT workspace_id, salt_hex, secret_hash_hex, hash_algorithm,
                        updated_at_unix_ms
                 FROM yichen_server.registration_entry_secrets
                 WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerRegistrationError::database())?
            .ok_or_else(|| ServerRegistrationError::new(ServerRegistrationErrorKind::NotFound))?;
        let record = ServerEntrySecretRecord {
            workspace_id: row.get(0),
            salt_hex: row.get(1),
            secret_hash_hex: row.get(2),
            hash_algorithm: ServerEntrySecretHashAlgorithm::parse(row.get(3))?,
            updated_at_unix_ms: from_i64(row.get(4))?,
        };
        validate_entry_secret(&record)?;
        Ok(record)
    }

    pub fn delete_entry_secret(
        &self,
        workspace_id: &str,
        updated_at_unix_ms: u64,
    ) -> Result<bool, ServerRegistrationError> {
        validate_hex(workspace_id, 32)?;
        if updated_at_unix_ms == 0 {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerRegistrationError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421095)", &[])
            .map_err(|_| ServerRegistrationError::database())?;
        let deleted = transaction
            .execute(
                "DELETE FROM yichen_server.registration_entry_secrets WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        let policy_updated = transaction
            .execute(
                "UPDATE yichen_server.registration_policy
                 SET password_required = false,
                     revision = revision + 1,
                     updated_at_unix_ms = GREATEST(updated_at_unix_ms + 1, $2)
                 WHERE workspace_id = $1 AND password_required = true",
                &[&workspace_id, &to_i64(updated_at_unix_ms)?],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        if policy_updated == 0
            && transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.registration_policy WHERE workspace_id = $1",
                    &[&workspace_id],
                )
                .map_err(|_| ServerRegistrationError::database())?
                .is_none()
        {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::NotFound,
            ));
        }
        transaction
            .commit()
            .map_err(|_| ServerRegistrationError::database())?;
        Ok(deleted == 1)
    }

    pub fn registration_policy(
        &self,
        workspace_id: &str,
    ) -> Result<ServerRegistrationPolicy, ServerRegistrationError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self.lock_client()?;
        load_registration_policy(&mut *client, workspace_id)
    }

    pub fn configure_registration_policy(
        &self,
        request: &ServerRegistrationPolicyUpdateRequest,
    ) -> Result<ServerRegistrationPolicy, ServerRegistrationError> {
        request
            .validate()
            .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerRegistrationError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421095)", &[])
            .map_err(|_| ServerRegistrationError::database())?;
        let owner = transaction
            .query_opt(
                "SELECT 1 FROM yichen_server.owners
                 WHERE workspace_id = $1 AND person_id = $2 AND device_id = $3",
                &[
                    &request.workspace_id,
                    &request.actor_person_id,
                    &request.actor_device_id,
                ],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        if owner.is_none() {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::OwnerRequired,
            ));
        }
        if request.password_required
            && transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.registration_entry_secrets
                     WHERE workspace_id = $1",
                    &[&request.workspace_id],
                )
                .map_err(|_| ServerRegistrationError::database())?
                .is_none()
        {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::SecretMissing,
            ));
        }
        let current = transaction
            .query_opt(
                "SELECT revision FROM yichen_server.registration_policy
                 WHERE workspace_id = $1 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(|_| ServerRegistrationError::database())?
            .ok_or_else(|| ServerRegistrationError::new(ServerRegistrationErrorKind::NotFound))?
            .get::<_, i64>(0);
        if from_i64(current)? != request.expected_revision {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::StateConflict,
            ));
        }
        let next_revision = request.expected_revision.checked_add(1).ok_or_else(|| {
            ServerRegistrationError::new(ServerRegistrationErrorKind::StateConflict)
        })?;
        transaction
            .execute(
                "DELETE FROM yichen_server.registration_fields WHERE workspace_id = $1",
                &[&request.workspace_id],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        for field in &request.fields {
            transaction
                .execute(
                    "INSERT INTO yichen_server.registration_fields (
                        workspace_id, field_id, title, description, required,
                        input_kind, sort_order
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    &[
                        &request.workspace_id,
                        &field.field_id,
                        &field.title,
                        &field.description,
                        &field.required,
                        &field_input_kind_as_str(field.input_kind),
                        &i32::from(field.sort_order),
                    ],
                )
                .map_err(|_| ServerRegistrationError::database())?;
        }
        transaction
            .execute(
                "UPDATE yichen_server.registration_policy
                 SET revision = $2, password_required = $3, updated_at_unix_ms = $4
                 WHERE workspace_id = $1",
                &[
                    &request.workspace_id,
                    &to_i64(next_revision)?,
                    &request.password_required,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        transaction
            .commit()
            .map_err(|_| ServerRegistrationError::database())?;
        drop(client);
        self.registration_policy(&request.workspace_id)
    }

    pub fn upgrade_entry_secret_if_unchanged(
        &self,
        previous: &ServerEntrySecretRecord,
        upgraded: &ServerEntrySecretRecord,
    ) -> Result<bool, ServerRegistrationError> {
        validate_entry_secret(previous)?;
        validate_entry_secret(upgraded)?;
        if previous.workspace_id != upgraded.workspace_id
            || previous.hash_algorithm != ServerEntrySecretHashAlgorithm::Sha256V1
            || upgraded.hash_algorithm != ServerEntrySecretHashAlgorithm::Argon2idV1
            || upgraded.updated_at_unix_ms < previous.updated_at_unix_ms
        {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let updated = client
            .execute(
                "UPDATE yichen_server.registration_entry_secrets
                 SET salt_hex = $2, secret_hash_hex = $3, hash_algorithm = $4,
                     updated_at_unix_ms = $5
                 WHERE workspace_id = $1 AND salt_hex = $6 AND secret_hash_hex = $7
                   AND hash_algorithm = $8 AND updated_at_unix_ms = $9",
                &[
                    &upgraded.workspace_id,
                    &upgraded.salt_hex,
                    &upgraded.secret_hash_hex,
                    &upgraded.hash_algorithm.as_str(),
                    &to_i64(upgraded.updated_at_unix_ms)?,
                    &previous.salt_hex,
                    &previous.secret_hash_hex,
                    &previous.hash_algorithm.as_str(),
                    &to_i64(previous.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        Ok(updated == 1)
    }

    pub fn ensure_workspace_binding(
        &self,
        workspace_id: &str,
        server_id: &str,
    ) -> Result<(), ServerRegistrationError> {
        validate_hex(workspace_id, 32)?;
        validate_hex(server_id, 32)?;
        let mut client = self.lock_client()?;
        let matches = client
            .query_opt(
                "SELECT 1
                 FROM yichen_server.workspaces
                 WHERE workspace_id = $1 AND server_id = $2 AND state = 'active'",
                &[&workspace_id, &server_id],
            )
            .map_err(|_| ServerRegistrationError::database())?
            .is_some();
        if matches {
            Ok(())
        } else {
            Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::WorkspaceBindingMismatch,
            ))
        }
    }

    pub fn submit_application(
        &self,
        record: &RegistrationApplicationRecord,
    ) -> Result<RegistrationApplicationRecord, ServerRegistrationError> {
        self.submit_application_internal(record, None)
    }

    fn prepare_account(&self, record: &RegistrationApplicationRecord, account: &yichen_contracts::ServerAccountRegistration, now: u64) -> Result<PreparedServerAccountRegistration, ServerRegistrationError> {
        let existing = {
            let mut client = self.lock_client()?;
            client.query_opt("SELECT a.account_id,a.account_name,a.salt_hex,a.verifier_hex,a.credential_generation FROM yichen_server.accounts a JOIN yichen_server.registration_applications r ON r.application_id=a.application_id WHERE a.workspace_id=$1 AND r.person_id=$2 AND r.device_id=$3 AND r.status IN ('submitted','pending_review') AND r.expires_at_unix_ms>$4", &[&record.workspace_id,&record.person_id,&record.device_id,&to_i64(now)?]).map_err(|_| ServerRegistrationError::database())?
        };
        match existing {
            Some(row) if row.get::<_, String>(1) == account.account_name => PreparedServerAccountRegistration::existing(&record.workspace_id, account, row.get(0), row.get(2), row.get(3), from_i64(row.get(4))?, now),
            Some(_) => return Err(ServerRegistrationError::new(ServerRegistrationErrorKind::StateConflict)),
            None => PreparedServerAccountRegistration::create(&record.workspace_id, account, now),
        }.map_err(map_account_error)
    }

    fn submit_application_internal(&self, record: &RegistrationApplicationRecord, account: Option<&PreparedServerAccountRegistration>) -> Result<RegistrationApplicationRecord, ServerRegistrationError> {
        validate_application_record(record)?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerRegistrationError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421095)", &[])
            .map_err(|_| ServerRegistrationError::database())?;
        transaction.execute("DELETE FROM yichen_server.accounts a USING yichen_server.registration_applications r WHERE a.application_id=r.application_id AND a.member_id IS NULL AND r.expires_at_unix_ms<=$1", &[&to_i64(record.updated_at_unix_ms)?]).map_err(|_| ServerRegistrationError::database())?;
        transaction.execute("UPDATE yichen_server.registration_applications SET status='expired',updated_at_unix_ms=$1 WHERE status IN ('submitted','pending_review') AND expires_at_unix_ms<=$1", &[&to_i64(record.updated_at_unix_ms)?]).map_err(|_| ServerRegistrationError::database())?;
        if let Some(row) = transaction
            .query_opt(
                "SELECT application_id, workspace_id, server_id, person_id,
                        identity_public_key, display_name, device_id, device_public_key,
                        device_name, device_type, device_license_base64, client_note, status,
                        request_fingerprint, submitted_at_unix_ms, updated_at_unix_ms,
                        expires_at_unix_ms, registration_policy_revision
                 FROM yichen_server.registration_applications
                 WHERE workspace_id = $1 AND person_id = $2 AND device_id = $3
                   AND status IN ('submitted', 'pending_review')
                 ORDER BY submitted_at_unix_ms ASC
                 LIMIT 1",
                &[&record.workspace_id, &record.person_id, &record.device_id],
            )
            .map_err(|_| ServerRegistrationError::database())?
        {
            let mut existing = row_to_application(&row)?;
            if let Some(account) = account {
                let matches = transaction.query_opt("SELECT 1 FROM yichen_server.accounts WHERE account_id=$1 AND application_id=$2 AND account_name=$3 AND salt_hex=$4 AND verifier_hex=$5 AND credential_generation=$6 AND member_id IS NULL FOR UPDATE", &[&account.account_id,&existing.application_id,&account.account_name,&account.salt_hex,&account.verifier_hex,&to_i64(account.grant.credential_generation)?]).map_err(|_| ServerRegistrationError::database())?.is_some();
                if !matches { return Err(ServerRegistrationError::new(ServerRegistrationErrorKind::StateConflict)); }
                insert_grant(&mut transaction, &account.account_id, &record.person_id, &record.device_id, &record.device_public_key, &account.grant, record.updated_at_unix_ms).map_err(map_account_error)?;
            }
            existing.answers =
                load_application_answers(&mut transaction, &existing.application_id)?;
            transaction
                .commit()
                .map_err(|_| ServerRegistrationError::database())?;
            return Ok(existing);
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.registration_applications (
                    application_id, workspace_id, server_id, person_id, identity_public_key,
                    display_name, device_id, device_public_key, device_name, device_type,
                    device_license_base64, client_note, status, request_fingerprint,
                    submitted_at_unix_ms, updated_at_unix_ms, expires_at_unix_ms,
                    registration_policy_revision
                 ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                    $11, $12, $13, $14, $15, $16, $17, $18
                 )",
                &[
                    &record.application_id,
                    &record.workspace_id,
                    &record.server_id,
                    &record.person_id,
                    &record.identity_public_key,
                    &record.display_name,
                    &record.device_id,
                    &record.device_public_key,
                    &record.device_name,
                    &device_type_as_str(record.device_type),
                    &record.device_license_base64,
                    &record.client_note,
                    &record.status_as_str(),
                    &record.request_fingerprint,
                    &to_i64(record.submitted_at_unix_ms)?,
                    &to_i64(record.updated_at_unix_ms)?,
                    &to_i64(record.expires_at_unix_ms)?,
                    &record
                        .registration_policy_revision
                        .map(to_i64)
                        .transpose()?,
                ],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        for answer in &record.answers {
            transaction
                .execute(
                    "INSERT INTO yichen_server.registration_application_answers (
                        application_id, field_id, title_snapshot, answer_text
                     ) VALUES ($1, $2, $3, $4)",
                    &[
                        &record.application_id,
                        &answer.field_id,
                        &answer.title,
                        &answer.value,
                    ],
                )
                .map_err(|_| ServerRegistrationError::database())?;
        }
        if let Some(account) = account {
            let inserted = transaction.execute("INSERT INTO yichen_server.accounts (account_id,workspace_id,account_name,application_id,salt_hex,verifier_hex,credential_generation,created_at_unix_ms,updated_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,1,$7,$7) ON CONFLICT (workspace_id,account_name) DO NOTHING", &[&account.account_id,&record.workspace_id,&account.account_name,&record.application_id,&account.salt_hex,&account.verifier_hex,&to_i64(record.updated_at_unix_ms)?]).map_err(|_| ServerRegistrationError::database())?;
            if inserted != 1 { return Err(ServerRegistrationError::new(ServerRegistrationErrorKind::AccountNameUnavailable)); }
            insert_grant(&mut transaction, &account.account_id, &record.person_id, &record.device_id, &record.device_public_key, &account.grant, record.updated_at_unix_ms).map_err(map_account_error)?;
        }
        transaction
            .commit()
            .map_err(|_| ServerRegistrationError::database())?;
        Ok(record.clone())
    }

    pub fn pending_applications(
        &self,
        workspace_id: &str,
        limit: u32,
    ) -> Result<Vec<RegistrationApplicationRecord>, ServerRegistrationError> {
        validate_hex(workspace_id, 32)?;
        if limit == 0 || limit > 100 {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::InvalidInput,
            ));
        }
        let mut client = self.lock_client()?;
        let rows = client
            .query(
                "SELECT application_id, workspace_id, server_id, person_id,
                        identity_public_key, display_name, device_id, device_public_key,
                        device_name, device_type, device_license_base64, client_note, status,
                        request_fingerprint, submitted_at_unix_ms, updated_at_unix_ms,
                        expires_at_unix_ms, registration_policy_revision
                 FROM yichen_server.registration_applications
                 WHERE workspace_id = $1 AND status = 'pending_review'
                 ORDER BY submitted_at_unix_ms ASC
                 LIMIT $2",
                &[&workspace_id, &i64::from(limit)],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        let mut applications = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut application = row_to_application(row)?;
            application.answers =
                load_application_answers(&mut *client, &application.application_id)?;
            applications.push(application);
        }
        Ok(applications)
    }

    pub fn log_event(
        &self,
        record: &RegistrationSecurityEventRecord,
    ) -> Result<(), ServerRegistrationError> {
        validate_event_record(record)?;
        let mut client = self.lock_client()?;
        client
            .execute(
                "INSERT INTO yichen_server.registration_security_events (
                    event_id, workspace_id, event_kind, source_key_hash, outcome,
                    occurred_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6)",
                &[
                    &record.event_id,
                    &record.workspace_id,
                    &record.event_kind.as_str(),
                    &record.source_key_hash,
                    &record.outcome,
                    &to_i64(record.occurred_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerRegistrationError::database())?;
        Ok(())
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerRegistrationError> {
        self.client
            .lock()
            .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::Unavailable))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistrationRateLimitConfig {
    pub max_attempts_per_window: u32,
    pub window_ms: u64,
    pub block_ms: u64,
    pub max_sources: usize,
}

impl Default for RegistrationRateLimitConfig {
    fn default() -> Self {
        Self {
            max_attempts_per_window: 8,
            window_ms: 60_000,
            block_ms: 300_000,
            max_sources: 4096,
        }
    }
}

pub struct RegistrationRateLimiter {
    config: RegistrationRateLimitConfig,
    buckets: Mutex<BTreeMap<String, RateLimitBucket>>,
}

impl RegistrationRateLimiter {
    #[must_use]
    pub fn new(config: RegistrationRateLimitConfig) -> Self {
        Self {
            config,
            buckets: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn record_attempt(
        &self,
        source_key: &str,
        now_unix_ms: u64,
    ) -> Result<RateLimitDecision, ServerRegistrationError> {
        validate_source_key(source_key)?;
        if now_unix_ms == 0
            || self.config.max_attempts_per_window == 0
            || self.config.window_ms == 0
            || self.config.block_ms == 0
            || self.config.max_sources == 0
        {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::InvalidInput,
            ));
        }
        let mut buckets = self
            .buckets
            .lock()
            .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::Unavailable))?;
        if !buckets.contains_key(source_key) && buckets.len() >= self.config.max_sources {
            return Ok(RateLimitDecision::Limited {
                retry_after_unix_ms: now_unix_ms + self.config.block_ms,
            });
        }
        let bucket = buckets
            .entry(source_key.to_owned())
            .or_insert_with(|| RateLimitBucket {
                window_started_at_unix_ms: now_unix_ms,
                attempts: 0,
                blocked_until_unix_ms: 0,
            });
        if bucket.blocked_until_unix_ms > now_unix_ms {
            return Ok(RateLimitDecision::Limited {
                retry_after_unix_ms: bucket.blocked_until_unix_ms,
            });
        }
        if now_unix_ms.saturating_sub(bucket.window_started_at_unix_ms) >= self.config.window_ms {
            bucket.window_started_at_unix_ms = now_unix_ms;
            bucket.attempts = 0;
            bucket.blocked_until_unix_ms = 0;
        }
        bucket.attempts = bucket.attempts.saturating_add(1);
        if bucket.attempts > self.config.max_attempts_per_window {
            bucket.blocked_until_unix_ms = now_unix_ms + self.config.block_ms;
            return Ok(RateLimitDecision::Limited {
                retry_after_unix_ms: bucket.blocked_until_unix_ms,
            });
        }
        Ok(RateLimitDecision::Allowed)
    }
}

impl Default for RegistrationRateLimiter {
    fn default() -> Self {
        Self::new(RegistrationRateLimitConfig::default())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimitDecision {
    Allowed,
    Limited { retry_after_unix_ms: u64 },
}

#[derive(Clone, Copy)]
struct RateLimitBucket {
    window_started_at_unix_ms: u64,
    attempts: u32,
    blocked_until_unix_ms: u64,
}

fn load_registration_policy<C: GenericClient>(
    client: &mut C,
    workspace_id: &str,
) -> Result<ServerRegistrationPolicy, ServerRegistrationError> {
    let row = client
        .query_opt(
            "SELECT revision, password_required
             FROM yichen_server.registration_policy WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerRegistrationError::database())?
        .ok_or_else(|| ServerRegistrationError::new(ServerRegistrationErrorKind::NotFound))?;
    let field_rows = client
        .query(
            "SELECT field_id, title, description, required, input_kind, sort_order
             FROM yichen_server.registration_fields
             WHERE workspace_id = $1 ORDER BY sort_order ASC, field_id ASC",
            &[&workspace_id],
        )
        .map_err(|_| ServerRegistrationError::database())?;
    let fields = field_rows
        .into_iter()
        .map(|row| {
            let sort_order = row.get::<_, i32>(5);
            Ok(ServerRegistrationFieldDefinition {
                field_id: row.get(0),
                title: row.get(1),
                description: row.get(2),
                required: row.get(3),
                input_kind: parse_field_input_kind(row.get(4))?,
                sort_order: u16::try_from(sort_order).map_err(|_| {
                    ServerRegistrationError::new(ServerRegistrationErrorKind::CorruptRecord)
                })?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let policy = ServerRegistrationPolicy {
        schema_version: SERVER_REGISTRATION_POLICY_SCHEMA_VERSION,
        workspace_id: workspace_id.to_owned(),
        revision: from_i64(row.get(0))?,
        password_required: row.get(1),
        fields,
    };
    policy
        .validate()
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::CorruptRecord))?;
    Ok(policy)
}

pub(crate) fn load_application_answers<C: GenericClient>(
    client: &mut C,
    application_id: &str,
) -> Result<Vec<RegistrationAnswerRecord>, ServerRegistrationError> {
    let rows = client
        .query(
            "SELECT field_id, title_snapshot, answer_text
             FROM yichen_server.registration_application_answers
             WHERE application_id = $1 ORDER BY field_id ASC",
            &[&application_id],
        )
        .map_err(|_| ServerRegistrationError::database())?;
    let answers = rows
        .into_iter()
        .map(|row| RegistrationAnswerRecord {
            field_id: row.get(0),
            title: row.get(1),
            value: row.get(2),
        })
        .collect::<Vec<_>>();
    for answer in &answers {
        validate_answer_record(answer)?;
    }
    Ok(answers)
}

fn validate_application_answers(
    policy: &ServerRegistrationPolicy,
    application: &ServerRegistrationApplication,
) -> Result<Vec<RegistrationAnswerRecord>, ServerRegistrationError> {
    if application.claims.registration_policy_revision != Some(policy.revision) {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::PolicyRevisionMismatch,
        ));
    }
    let supplied = application
        .claims
        .answers
        .iter()
        .map(|answer| (answer.field_id.as_str(), answer))
        .collect::<BTreeMap<_, _>>();
    if supplied.len() != application.claims.answers.len() {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::ApplicationInvalid,
        ));
    }
    if supplied.keys().any(|field_id| {
        !policy
            .fields
            .iter()
            .any(|field| field.field_id == *field_id)
    }) {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::ApplicationInvalid,
        ));
    }
    let mut records = Vec::new();
    for field in &policy.fields {
        let value = supplied
            .get(field.field_id.as_str())
            .map_or("", |answer| answer.value.trim());
        if field.required && value.is_empty() {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::ApplicationInvalid,
            ));
        }
        let max_chars = match field.input_kind {
            ServerRegistrationFieldInputKind::ShortText => {
                SERVER_REGISTRATION_MAX_SHORT_ANSWER_CHARS
            }
            ServerRegistrationFieldInputKind::LongText => SERVER_REGISTRATION_MAX_LONG_ANSWER_CHARS,
        };
        if value.chars().count() > max_chars {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::ApplicationInvalid,
            ));
        }
        if field.field_id == SERVER_REGISTRATION_NICKNAME_FIELD_ID
            && value != application.claims.display_name
        {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::ApplicationInvalid,
            ));
        }
        if supplied.contains_key(field.field_id.as_str()) || field.required {
            records.push(RegistrationAnswerRecord {
                field_id: field.field_id.clone(),
                title: field.title.clone(),
                value: value.to_owned(),
            });
        }
    }
    records.sort_by(|left, right| left.field_id.cmp(&right.field_id));
    Ok(records)
}

fn validate_answer_record(
    record: &RegistrationAnswerRecord,
) -> Result<(), ServerRegistrationError> {
    if record.field_id.is_empty()
        || record.field_id.len() > 64
        || !record.field_id.is_ascii()
        || !record
            .field_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || record.title.is_empty()
        || record.title.chars().count() > 80
        || record.title.chars().any(char::is_control)
        || record.value.chars().count() > SERVER_REGISTRATION_MAX_LONG_ANSWER_CHARS
        || record
            .value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

const fn field_input_kind_as_str(value: ServerRegistrationFieldInputKind) -> &'static str {
    match value {
        ServerRegistrationFieldInputKind::ShortText => "short_text",
        ServerRegistrationFieldInputKind::LongText => "long_text",
    }
}

fn parse_field_input_kind(
    value: &str,
) -> Result<ServerRegistrationFieldInputKind, ServerRegistrationError> {
    match value {
        "short_text" => Ok(ServerRegistrationFieldInputKind::ShortText),
        "long_text" => Ok(ServerRegistrationFieldInputKind::LongText),
        _ => Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::CorruptRecord,
        )),
    }
}

struct VerifiedApplication {
    workspace_id: String,
    server_id: String,
    person_id: String,
    identity_public_key: String,
    display_name: String,
    device_id: String,
    device_public_key: String,
    device_name: String,
    device_type: ServerRegistrationDeviceType,
    device_license_base64: String,
    client_note: Option<String>,
    request_fingerprint: String,
    submitted_at_unix_ms: u64,
    expires_at_unix_ms: u64,
}

fn verify_application(
    application: &ServerRegistrationApplication,
    now_unix_ms: u64,
) -> Result<VerifiedApplication, ServerRegistrationError> {
    application.validate().map_err(|_| {
        ServerRegistrationError::new(ServerRegistrationErrorKind::ApplicationInvalid)
    })?;
    validate_application_window(
        application.claims.submitted_at_unix_ms,
        application.claims.expires_at_unix_ms,
        now_unix_ms,
    )?;
    let person_id = PersonId::parse(application.claims.person_id.clone()).map_err(|_| {
        ServerRegistrationError::new(ServerRegistrationErrorKind::ApplicationInvalid)
    })?;
    let identity_public_key = PublicSigningKey::from_bytes(
        decode_hex::<32>(&application.claims.identity_public_key).ok_or_else(|| {
            ServerRegistrationError::new(ServerRegistrationErrorKind::ApplicationInvalid)
        })?,
    )
    .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::ApplicationInvalid))?;
    if PersonId::from_public_key(&identity_public_key) != person_id {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::ApplicationInvalid,
        ));
    }
    let claims_bytes = serde_json::to_vec(&application.claims).map_err(|_| {
        ServerRegistrationError::new(ServerRegistrationErrorKind::ApplicationInvalid)
    })?;
    let signature =
        SignatureBytes::from_bytes(decode_hex::<64>(&application.signature).ok_or_else(|| {
            ServerRegistrationError::new(ServerRegistrationErrorKind::SignatureInvalid)
        })?);
    identity_public_key
        .verify(
            &SignatureDomain::new(REGISTRATION_SIGNATURE_DOMAIN).map_err(|_| {
                ServerRegistrationError::new(ServerRegistrationErrorKind::ApplicationInvalid)
            })?,
            &claims_bytes,
            &signature,
        )
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::SignatureInvalid))?;
    let license_bytes = Base64UrlUnpadded::decode_vec(&application.claims.device_license_base64)
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::DeviceInvalid))?;
    let device_license = DeviceLicense::from_bytes(&license_bytes)
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::DeviceInvalid))?;
    device_license
        .verify_public(&person_id, &identity_public_key)
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::DeviceInvalid))?;
    let device_id = DeviceId::parse(application.claims.device_id.clone())
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::DeviceInvalid))?;
    if device_license.device_id() != &device_id
        || hex(device_license.device_public_key().as_bytes())
            != application.claims.device_public_key
        || device_license.device_name() != application.claims.device_name
        || map_device_type(device_license.device_type()) != application.claims.device_type
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::DeviceInvalid,
        ));
    }
    Ok(VerifiedApplication {
        workspace_id: application.claims.workspace_id.clone(),
        server_id: application.claims.server_id.clone(),
        person_id: application.claims.person_id.clone(),
        identity_public_key: application.claims.identity_public_key.clone(),
        display_name: application.claims.display_name.clone(),
        device_id: application.claims.device_id.clone(),
        device_public_key: application.claims.device_public_key.clone(),
        device_name: application.claims.device_name.clone(),
        device_type: application.claims.device_type,
        device_license_base64: application.claims.device_license_base64.clone(),
        client_note: application.claims.client_note.clone(),
        request_fingerprint: request_fingerprint(application)?,
        submitted_at_unix_ms: application.claims.submitted_at_unix_ms,
        expires_at_unix_ms: application.claims.expires_at_unix_ms,
    })
}

impl RegistrationApplicationRecord {
    fn status_as_str(&self) -> &'static str {
        status_as_str(self.status)
    }
}

pub(crate) fn row_to_application(
    row: &postgres::Row,
) -> Result<RegistrationApplicationRecord, ServerRegistrationError> {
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
        answers: Vec::new(),
        status: parse_status(row.get(12))?,
        request_fingerprint: row.get(13),
        submitted_at_unix_ms: from_i64(row.get(14))?,
        updated_at_unix_ms: from_i64(row.get(15))?,
        expires_at_unix_ms: from_i64(row.get(16))?,
    };
    validate_application_record(&record)?;
    Ok(record)
}

fn validate_entry_secret(record: &ServerEntrySecretRecord) -> Result<(), ServerRegistrationError> {
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.salt_hex, 32)?;
    validate_hex(&record.secret_hash_hex, 64)?;
    if record.updated_at_unix_ms == 0 {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_application_record(
    record: &RegistrationApplicationRecord,
) -> Result<(), ServerRegistrationError> {
    validate_hex(&record.application_id, 32)?;
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.server_id, 32)?;
    validate_hex(&record.person_id, 64)?;
    validate_hex(&record.identity_public_key, 64)?;
    validate_visible("display_name", &record.display_name, 128)?;
    validate_hex(&record.device_id, 32)?;
    validate_hex(&record.device_public_key, 64)?;
    validate_visible("device_name", &record.device_name, 128)?;
    if record.device_license_base64.is_empty()
        || record.device_license_base64.len()
            > yichen_contracts::SERVER_REGISTRATION_MAX_DEVICE_LICENSE_BASE64_BYTES
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    if let Some(note) = &record.client_note {
        validate_visible(
            "client_note",
            note,
            yichen_contracts::SERVER_REGISTRATION_MAX_CLIENT_NOTE_CHARS,
        )?;
    }
    if record.registration_policy_revision == Some(0)
        || record.registration_policy_revision.is_none() && !record.answers.is_empty()
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    let mut previous_answer = None;
    for answer in &record.answers {
        validate_answer_record(answer)?;
        if previous_answer.is_some_and(|value: &String| value >= &answer.field_id) {
            return Err(ServerRegistrationError::new(
                ServerRegistrationErrorKind::InvalidInput,
            ));
        }
        previous_answer = Some(&answer.field_id);
    }
    validate_hex(&record.request_fingerprint, 64)?;
    if record.submitted_at_unix_ms == 0
        || record.updated_at_unix_ms == 0
        || record.expires_at_unix_ms <= record.submitted_at_unix_ms
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_event_record(
    record: &RegistrationSecurityEventRecord,
) -> Result<(), ServerRegistrationError> {
    validate_hex(&record.event_id, 32)?;
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.source_key_hash, 64)?;
    validate_visible("outcome", &record.outcome, 128)?;
    if record.occurred_at_unix_ms == 0 {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_source_key(value: &str) -> Result<(), ServerRegistrationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_visible(
    _field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ServerRegistrationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn map_device_type(value: DeviceType) -> ServerRegistrationDeviceType {
    match value {
        DeviceType::Desktop => ServerRegistrationDeviceType::Desktop,
        DeviceType::Laptop => ServerRegistrationDeviceType::Laptop,
        DeviceType::Phone => ServerRegistrationDeviceType::Phone,
        DeviceType::Tablet => ServerRegistrationDeviceType::Tablet,
        DeviceType::Server => ServerRegistrationDeviceType::Server,
    }
}

fn parse_device_type(value: &str) -> Result<ServerRegistrationDeviceType, ServerRegistrationError> {
    match value {
        "desktop" => Ok(ServerRegistrationDeviceType::Desktop),
        "laptop" => Ok(ServerRegistrationDeviceType::Laptop),
        "phone" => Ok(ServerRegistrationDeviceType::Phone),
        "tablet" => Ok(ServerRegistrationDeviceType::Tablet),
        "server" => Ok(ServerRegistrationDeviceType::Server),
        _ => Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::CorruptRecord,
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

fn parse_status(
    value: &str,
) -> Result<ServerRegistrationApplicationStatus, ServerRegistrationError> {
    match value {
        "submitted" => Ok(ServerRegistrationApplicationStatus::Submitted),
        "pending_review" => Ok(ServerRegistrationApplicationStatus::PendingReview),
        "approved" => Ok(ServerRegistrationApplicationStatus::Approved),
        "rejected" => Ok(ServerRegistrationApplicationStatus::Rejected),
        "expired" => Ok(ServerRegistrationApplicationStatus::Expired),
        "withdrawn" => Ok(ServerRegistrationApplicationStatus::Withdrawn),
        _ => Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::CorruptRecord,
        )),
    }
}

fn status_as_str(value: ServerRegistrationApplicationStatus) -> &'static str {
    match value {
        ServerRegistrationApplicationStatus::Submitted => "submitted",
        ServerRegistrationApplicationStatus::PendingReview => "pending_review",
        ServerRegistrationApplicationStatus::Approved => "approved",
        ServerRegistrationApplicationStatus::Rejected => "rejected",
        ServerRegistrationApplicationStatus::Expired => "expired",
        ServerRegistrationApplicationStatus::Withdrawn => "withdrawn",
    }
}

fn request_fingerprint(
    application: &ServerRegistrationApplication,
) -> Result<String, ServerRegistrationError> {
    let mut hasher = Sha256::new();
    hasher.update(REQUEST_FINGERPRINT_PREFIX);
    hasher
        .update(serde_json::to_vec(application).map_err(|_| {
            ServerRegistrationError::new(ServerRegistrationErrorKind::InvalidInput)
        })?);
    Ok(hex(&hasher.finalize()))
}

fn hash_entry_secret_sha256_v1(
    workspace_id: &str,
    salt_hex: &str,
    secret: &SecretBytes,
) -> Result<String, ServerRegistrationError> {
    validate_hex(workspace_id, 32)?;
    validate_hex(salt_hex, 32)?;
    let mut hasher = Sha256::new();
    hasher.update(ENTRY_SECRET_HASH_PREFIX);
    hasher.update(workspace_id.as_bytes());
    hasher.update(salt_hex.as_bytes());
    hasher.update(secret.expose());
    Ok(hex(&hasher.finalize()))
}

fn hash_entry_secret_argon2id_v1(
    workspace_id: &str,
    salt_hex: &str,
    secret: &SecretBytes,
) -> Result<String, ServerRegistrationError> {
    let _permit = crate::account::acquire_kdf().map_err(map_account_error)?;
    validate_hex(workspace_id, 32)?;
    let salt = decode_hex::<16>(salt_hex)
        .ok_or_else(|| ServerRegistrationError::new(ServerRegistrationErrorKind::InvalidInput))?;
    let mut prehash = Sha256::new();
    prehash.update(ENTRY_SECRET_ARGON2_PREFIX);
    prehash.update(workspace_id.as_bytes());
    prehash.update(secret.expose());
    let password = SecretInput::from_bytes(prehash.finalize().to_vec())
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::CryptoFailed))?;
    let output = IdentityCrypto::new()
        .derive_password_verifier(
            &password,
            &KdfSalt::from_bytes(salt),
            KdfParameters::v1_default(),
        )
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::CryptoFailed))?;
    Ok(hex(output.as_bytes()))
}

fn constant_time_hex_eq(left: &str, right: &str) -> Result<bool, ServerRegistrationError> {
    let left = decode_hex::<32>(left)
        .ok_or_else(|| ServerRegistrationError::new(ServerRegistrationErrorKind::InvalidInput))?;
    let right = decode_hex::<32>(right)
        .ok_or_else(|| ServerRegistrationError::new(ServerRegistrationErrorKind::InvalidInput))?;
    Ok(bool::from(left.ct_eq(&right)))
}

fn validate_application_window(
    submitted_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    now_unix_ms: u64,
) -> Result<(), ServerRegistrationError> {
    if now_unix_ms == 0
        || submitted_at_unix_ms == 0
        || expires_at_unix_ms <= submitted_at_unix_ms
        || submitted_at_unix_ms > now_unix_ms.saturating_add(REGISTRATION_MAX_FUTURE_SKEW_MS)
        || expires_at_unix_ms.saturating_sub(submitted_at_unix_ms)
            > REGISTRATION_MAX_APPLICATION_LIFETIME_MS
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::ApplicationInvalid,
        ));
    }
    if expires_at_unix_ms <= now_unix_ms {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::Expired,
        ));
    }
    Ok(())
}

fn hash_source_key(source_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SOURCE_KEY_HASH_PREFIX);
    hasher.update(source_key.as_bytes());
    hex(&hasher.finalize())
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, ServerRegistrationError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::CryptoFailed))
}

fn validate_hex(value: &str, length: usize) -> Result<(), ServerRegistrationError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ServerRegistrationError::new(
            ServerRegistrationErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn to_i64(value: u64) -> Result<i64, ServerRegistrationError> {
    i64::try_from(value)
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ServerRegistrationError> {
    u64::try_from(value)
        .map_err(|_| ServerRegistrationError::new(ServerRegistrationErrorKind::CorruptRecord))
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
pub enum ServerRegistrationErrorKind {
    AccountNameUnavailable,
    AccountCredentialsRejected,
    AccountBusy,
    InvalidInput,
    StateConflict,
    OwnerRequired,
    RateLimited,
    SecretMissing,
    SecretRejected,
    ApplicationInvalid,
    SignatureInvalid,
    DeviceInvalid,
    WorkspaceBindingMismatch,
    PolicyRevisionMismatch,
    Expired,
    NotFound,
    CorruptRecord,
    CryptoFailed,
    DatabaseFailure,
    Unavailable,
}

fn map_account_error(error: crate::account::ServerAccountError) -> ServerRegistrationError {
    use crate::account::ServerAccountErrorKind;
    ServerRegistrationError::new(match error.kind() {
        ServerAccountErrorKind::CredentialsRejected => ServerRegistrationErrorKind::AccountCredentialsRejected,
        ServerAccountErrorKind::Busy | ServerAccountErrorKind::RateLimited => ServerRegistrationErrorKind::AccountBusy,
        ServerAccountErrorKind::InvalidInput => ServerRegistrationErrorKind::InvalidInput,
        _ => ServerRegistrationErrorKind::DatabaseFailure,
    })
}

pub struct ServerRegistrationError {
    kind: ServerRegistrationErrorKind,
}

impl ServerRegistrationError {
    const fn new(kind: ServerRegistrationErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerRegistrationErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerRegistrationErrorKind {
        self.kind
    }
}

impl fmt::Debug for ServerRegistrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerRegistrationError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ServerRegistrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "server registration failed ({:?})", self.kind)
    }
}

impl Error for ServerRegistrationError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(value: &str) -> SecretBytes {
        SecretBytes::from_bytes(value.as_bytes().to_vec()).expect("test secret")
    }

    #[test]
    fn entry_secret_is_hashed_and_never_stored_as_plaintext() {
        let record = ServerEntrySecretRecord::create(
            "11111111111111111111111111111111".to_owned(),
            &secret("family phrase"),
            1_000,
        )
        .expect("secret record");

        assert!(record.verify(&secret("family phrase")).expect("verify"));
        assert!(!record.verify(&secret("wrong phrase")).expect("verify"));
        assert_eq!(
            record.hash_algorithm,
            ServerEntrySecretHashAlgorithm::Argon2idV1
        );
        assert!(!record.secret_hash_hex.contains("family"));
        assert_eq!(record.secret_hash_hex.len(), 64);
    }

    #[test]
    fn legacy_sha256_entry_secret_remains_verifiable_for_upgrade() {
        let workspace_id = "11111111111111111111111111111111".to_owned();
        let salt_hex = "22222222222222222222222222222222".to_owned();
        let value = secret("legacy family phrase");
        let record = ServerEntrySecretRecord {
            secret_hash_hex: hash_entry_secret_sha256_v1(&workspace_id, &salt_hex, &value)
                .expect("legacy hash"),
            workspace_id,
            salt_hex,
            hash_algorithm: ServerEntrySecretHashAlgorithm::Sha256V1,
            updated_at_unix_ms: 1_000,
        };

        assert!(record.verify(&value).expect("legacy verify"));
        assert!(record.needs_upgrade());
    }

    #[test]
    fn registration_window_rejects_far_future_and_unbounded_applications() {
        let now = 1_000_000;
        validate_application_window(now, now + 1_000, now).expect("current application");
        assert_eq!(
            validate_application_window(
                now + REGISTRATION_MAX_FUTURE_SKEW_MS + 1,
                now + REGISTRATION_MAX_FUTURE_SKEW_MS + 2,
                now,
            )
            .expect_err("far future")
            .kind(),
            ServerRegistrationErrorKind::ApplicationInvalid
        );
        assert_eq!(
            validate_application_window(
                now,
                now + REGISTRATION_MAX_APPLICATION_LIFETIME_MS + 1,
                now,
            )
            .expect_err("unbounded lifetime")
            .kind(),
            ServerRegistrationErrorKind::ApplicationInvalid
        );
        assert_eq!(
            validate_application_window(now - 10, now, now)
                .expect_err("expired")
                .kind(),
            ServerRegistrationErrorKind::Expired
        );
    }

    #[test]
    fn rate_limiter_blocks_after_window_budget_and_recovers_later() {
        let limiter = RegistrationRateLimiter::new(RegistrationRateLimitConfig {
            max_attempts_per_window: 2,
            window_ms: 100,
            block_ms: 500,
            max_sources: 8,
        });

        assert_eq!(
            limiter.record_attempt("127.0.0.1", 1).expect("attempt"),
            RateLimitDecision::Allowed
        );
        assert_eq!(
            limiter.record_attempt("127.0.0.1", 2).expect("attempt"),
            RateLimitDecision::Allowed
        );
        assert_eq!(
            limiter.record_attempt("127.0.0.1", 3).expect("attempt"),
            RateLimitDecision::Limited {
                retry_after_unix_ms: 503
            }
        );
        assert_eq!(
            limiter.record_attempt("127.0.0.1", 504).expect("attempt"),
            RateLimitDecision::Allowed
        );
    }
}
