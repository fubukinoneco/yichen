use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::encoding::{decode_array, encode, hex};
use crate::{
    IdentityCrypto, KdfParameters, KdfSalt, PasswordVerifier, ProtectedSecretRef,
    ProtectedSecretStore, ProtectedSecretStoreErrorKind, PublicSigningKey, SecretBytes,
    SecretInput, SignatureBytes, SignatureDomain, SigningKeyHandle,
};

const STORED_CREDENTIAL_VERSION: u16 = 1;
const REAUTH_SIGNATURE_DOMAIN: &str = "beichen.governance.reauth.v2";
const REAUTH_RECEIPT_TTL_MS: u64 = 5 * 60 * 1_000;
const MAX_IDENTIFIER_BYTES: usize = 160;
const MAX_KEY_ID_BYTES: usize = 96;
const CREDENTIAL_ID_RANDOM_BYTES: usize = 16;
const RECEIPT_ID_RANDOM_BYTES: usize = 16;
const NONCE_RANDOM_BYTES: usize = 16;
const RECEIPT_SIGNING_KEY_REFERENCE: &str = "beichen.governance.receiptsigner.v1";
const RECEIPT_SIGNING_KEY_ID_PREFIX: &str = "beichen.governance.receipt.";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceCredentialStatus {
    Ready,
    Locked,
    Revoked,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalCoreAdminCredentialState {
    credential_id: String,
    voter_person_id: String,
    credential_revision: u64,
    status: GovernanceCredentialStatus,
}

impl ExternalCoreAdminCredentialState {
    pub fn new(
        credential_id: impl Into<String>,
        voter_person_id: impl Into<String>,
        credential_revision: u64,
        status: GovernanceCredentialStatus,
    ) -> Result<Self, GovernanceCredentialError> {
        let state = Self {
            credential_id: credential_id.into(),
            voter_person_id: voter_person_id.into(),
            credential_revision,
            status,
        };
        state.validate()?;
        Ok(state)
    }

    #[must_use]
    pub fn credential_id(&self) -> &str {
        &self.credential_id
    }

    #[must_use]
    pub fn voter_person_id(&self) -> &str {
        &self.voter_person_id
    }

    #[must_use]
    pub const fn credential_revision(&self) -> u64 {
        self.credential_revision
    }

    #[must_use]
    pub const fn status(&self) -> GovernanceCredentialStatus {
        self.status
    }

    fn validate(&self) -> Result<(), GovernanceCredentialError> {
        validate_credential_id(&self.credential_id)?;
        validate_identifier(&self.voter_person_id, MAX_IDENTIFIER_BYTES)?;
        if self.credential_revision == 0 {
            return Err(invalid_request());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceVoteDecision {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReauthPurpose {
    Vote,
    OverrideContentAdopt,
    MemoryPrivilegedMaintain,
    MigrationMemoryReplace,
    BusinessPrivilegedSave,
    NotebookPrivilegedSave,
    WorkModePrivilegedSwitch,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReauthReceiptRequest {
    voter_person_id: String,
    proposal_id: String,
    proposal_hash: String,
    purpose: ReauthPurpose,
    decision: GovernanceVoteDecision,
    issued_at_unix_ms: u64,
}

impl ReauthReceiptRequest {
    pub fn new(
        voter_person_id: impl Into<String>,
        proposal_id: impl Into<String>,
        proposal_hash: impl Into<String>,
        purpose: ReauthPurpose,
        decision: GovernanceVoteDecision,
        issued_at_unix_ms: u64,
    ) -> Result<Self, GovernanceCredentialError> {
        let request = Self {
            voter_person_id: voter_person_id.into(),
            proposal_id: proposal_id.into(),
            proposal_hash: proposal_hash.into(),
            purpose,
            decision,
            issued_at_unix_ms,
        };
        request.validate()?;
        Ok(request)
    }

    fn validate(&self) -> Result<(), GovernanceCredentialError> {
        validate_identifier(&self.voter_person_id, MAX_IDENTIFIER_BYTES)?;
        validate_identifier(&self.proposal_id, MAX_IDENTIFIER_BYTES)?;
        validate_sha256(&self.proposal_hash)?;
        if self.issued_at_unix_ms == 0 {
            return Err(invalid_request());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReauthReceipt {
    receipt_id: String,
    voter_person_id: String,
    proposal_id: String,
    proposal_hash: String,
    purpose: ReauthPurpose,
    decision: GovernanceVoteDecision,
    credential_revision: u64,
    nonce: String,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    key_id: String,
    signature: String,
}

impl ReauthReceipt {
    #[must_use]
    pub fn receipt_id(&self) -> &str {
        &self.receipt_id
    }

    #[must_use]
    pub fn voter_person_id(&self) -> &str {
        &self.voter_person_id
    }

    #[must_use]
    pub fn proposal_id(&self) -> &str {
        &self.proposal_id
    }

    #[must_use]
    pub fn proposal_hash(&self) -> &str {
        &self.proposal_hash
    }

    #[must_use]
    pub const fn purpose(&self) -> ReauthPurpose {
        self.purpose
    }

    #[must_use]
    pub const fn decision(&self) -> GovernanceVoteDecision {
        self.decision
    }

    #[must_use]
    pub const fn credential_revision(&self) -> u64 {
        self.credential_revision
    }

    #[must_use]
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    #[must_use]
    pub const fn issued_at_unix_ms(&self) -> u64 {
        self.issued_at_unix_ms
    }

    #[must_use]
    pub const fn expires_at_unix_ms(&self) -> u64 {
        self.expires_at_unix_ms
    }

    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    #[must_use]
    pub fn signature(&self) -> &str {
        &self.signature
    }

    pub fn verify(
        &self,
        public_key: &PublicSigningKey,
        now_unix_ms: u64,
    ) -> Result<(), GovernanceCredentialError> {
        self.validate_unsigned()?;
        if now_unix_ms < self.issued_at_unix_ms || now_unix_ms >= self.expires_at_unix_ms {
            return Err(GovernanceCredentialError::new(
                GovernanceCredentialErrorKind::ReceiptExpired,
            ));
        }
        let signature = SignatureBytes::from_bytes(
            decode_array(&self.signature).map_err(|()| receipt_invalid())?,
        );
        public_key
            .verify(
                &reauth_signature_domain()?,
                &self.unsigned_bytes()?,
                &signature,
            )
            .map_err(|_| receipt_invalid())
    }

    fn unsigned(&self) -> ReauthReceiptUnsigned<'_> {
        ReauthReceiptUnsigned {
            receipt_id: &self.receipt_id,
            voter_person_id: &self.voter_person_id,
            proposal_id: &self.proposal_id,
            proposal_hash: &self.proposal_hash,
            purpose: self.purpose,
            decision: self.decision,
            credential_revision: self.credential_revision,
            nonce: &self.nonce,
            issued_at_unix_ms: self.issued_at_unix_ms,
            expires_at_unix_ms: self.expires_at_unix_ms,
            key_id: &self.key_id,
        }
    }

    fn unsigned_bytes(&self) -> Result<Vec<u8>, GovernanceCredentialError> {
        serde_json::to_vec(&self.unsigned()).map_err(|_| receipt_invalid())
    }

    fn validate_unsigned(&self) -> Result<(), GovernanceCredentialError> {
        validate_prefixed_hex(&self.receipt_id, "reauth_", RECEIPT_ID_RANDOM_BYTES * 2)?;
        validate_identifier(&self.voter_person_id, MAX_IDENTIFIER_BYTES)?;
        validate_identifier(&self.proposal_id, MAX_IDENTIFIER_BYTES)?;
        validate_sha256(&self.proposal_hash)?;
        validate_lower_hex(&self.nonce, NONCE_RANDOM_BYTES * 2)?;
        validate_identifier(&self.key_id, MAX_KEY_ID_BYTES)?;
        if self.credential_revision == 0
            || self.issued_at_unix_ms == 0
            || self.expires_at_unix_ms <= self.issued_at_unix_ms
            || self.expires_at_unix_ms - self.issued_at_unix_ms != REAUTH_RECEIPT_TTL_MS
        {
            return Err(receipt_invalid());
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct ReauthReceiptUnsigned<'a> {
    receipt_id: &'a str,
    voter_person_id: &'a str,
    proposal_id: &'a str,
    proposal_hash: &'a str,
    purpose: ReauthPurpose,
    decision: GovernanceVoteDecision,
    credential_revision: u64,
    nonce: &'a str,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    key_id: &'a str,
}

pub struct GovernanceCredentialHost {
    crypto: IdentityCrypto,
    secret_store: Arc<dyn ProtectedSecretStore>,
    signing_key: SigningKeyHandle,
    key_id: String,
    states: Mutex<BTreeMap<String, ExternalCoreAdminCredentialState>>,
    kdf_parameters: KdfParameters,
}

impl GovernanceCredentialHost {
    /// Loads the governance-only receipt signer, creating it in the protected store when absent.
    /// This deliberately never accepts or reuses the formal identity root key.
    pub fn load_or_create(
        secret_store: Arc<dyn ProtectedSecretStore>,
        initial_states: impl IntoIterator<Item = ExternalCoreAdminCredentialState>,
    ) -> Result<Self, GovernanceCredentialError> {
        let signing_key = load_or_create_receipt_signing_key(secret_store.as_ref())?;
        let key_id = receipt_signing_key_id(&signing_key.public_key());
        Self::new(secret_store, signing_key, key_id, initial_states)
    }

    pub fn new(
        secret_store: Arc<dyn ProtectedSecretStore>,
        signing_key: SigningKeyHandle,
        key_id: impl Into<String>,
        initial_states: impl IntoIterator<Item = ExternalCoreAdminCredentialState>,
    ) -> Result<Self, GovernanceCredentialError> {
        Self::with_parameters(
            secret_store,
            signing_key,
            key_id.into(),
            initial_states,
            KdfParameters::v1_default(),
        )
    }

    fn with_parameters(
        secret_store: Arc<dyn ProtectedSecretStore>,
        signing_key: SigningKeyHandle,
        key_id: String,
        initial_states: impl IntoIterator<Item = ExternalCoreAdminCredentialState>,
        kdf_parameters: KdfParameters,
    ) -> Result<Self, GovernanceCredentialError> {
        validate_identifier(&key_id, MAX_KEY_ID_BYTES)?;
        kdf_parameters.validate().map_err(|_| invalid_request())?;
        let mut states = BTreeMap::new();
        let mut credential_ids = BTreeMap::<String, String>::new();
        for state in initial_states {
            state.validate()?;
            if states
                .insert(state.voter_person_id.clone(), state.clone())
                .is_some()
                || credential_ids
                    .insert(state.credential_id.clone(), state.voter_person_id.clone())
                    .is_some()
            {
                return Err(invalid_request());
            }
        }
        Ok(Self {
            crypto: IdentityCrypto::new(),
            secret_store,
            signing_key,
            key_id,
            states: Mutex::new(states),
            kdf_parameters,
        })
    }

    #[must_use]
    pub fn public_signing_key(&self) -> PublicSigningKey {
        self.signing_key.public_key()
    }

    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn states(
        &self,
    ) -> Result<Vec<ExternalCoreAdminCredentialState>, GovernanceCredentialError> {
        let states = self.states.lock().map_err(|_| state_unavailable())?;
        Ok(states.values().cloned().collect())
    }

    pub fn state(
        &self,
        voter_person_id: &str,
    ) -> Result<Option<ExternalCoreAdminCredentialState>, GovernanceCredentialError> {
        validate_identifier(voter_person_id, MAX_IDENTIFIER_BYTES)?;
        let states = self.states.lock().map_err(|_| state_unavailable())?;
        Ok(states.get(voter_person_id).cloned())
    }

    pub fn register(
        &self,
        voter_person_id: &str,
        password: &SecretInput,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError> {
        self.register_persisted(voter_person_id, password, |_, _| Ok(()))
    }

    /// Copy-on-write registration. The protected verifier is prepared first, then the
    /// authoritative public state is committed, and only then is local state published.
    pub fn register_persisted<F>(
        &self,
        voter_person_id: &str,
        password: &SecretInput,
        persist: F,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError>
    where
        F: FnOnce(
            Option<&ExternalCoreAdminCredentialState>,
            &ExternalCoreAdminCredentialState,
        ) -> Result<(), GovernanceCredentialError>,
    {
        validate_identifier(voter_person_id, MAX_IDENTIFIER_BYTES)?;
        let mut states = self.states.lock().map_err(|_| state_unavailable())?;
        if states.contains_key(voter_person_id) {
            return Err(GovernanceCredentialError::new(
                GovernanceCredentialErrorKind::AlreadyRegistered,
            ));
        }
        let mut persist = Some(persist);
        for _ in 0..4 {
            let credential_id = self.new_credential_id()?;
            if states
                .values()
                .any(|state| state.credential_id == credential_id)
            {
                continue;
            }
            let state = ExternalCoreAdminCredentialState {
                credential_id,
                voter_person_id: voter_person_id.to_owned(),
                credential_revision: 1,
                status: GovernanceCredentialStatus::Ready,
            };
            let stored = self.build_stored_credential(&state, password)?;
            let reference = credential_secret_reference(&state)?;
            match self.secret_store.store_new(&reference, &stored) {
                Ok(()) => {
                    if let Err(error) = persist.take().ok_or_else(state_unavailable)?(None, &state)
                    {
                        delete_if_present(self.secret_store.as_ref(), &reference).map_err(|_| {
                            GovernanceCredentialError::new(
                                GovernanceCredentialErrorKind::RollbackFailed,
                            )
                        })?;
                        return Err(error);
                    }
                    states.insert(voter_person_id.to_owned(), state.clone());
                    return Ok(state);
                }
                Err(error) if error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists => {}
                Err(error) => return Err(map_secret_store_error(error.kind())),
            }
        }
        Err(GovernanceCredentialError::new(
            GovernanceCredentialErrorKind::SecretConflict,
        ))
    }

    pub fn rotate(
        &self,
        voter_person_id: &str,
        new_password: &SecretInput,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError> {
        self.rotate_persisted(voter_person_id, new_password, |_, _| Ok(()))
    }

    /// Copy-on-write rotation. The old verifier remains usable until the public-state
    /// commit succeeds, so a failed CAS or process interruption cannot leave durable
    /// state pointing at a verifier that was deleted first.
    pub fn rotate_persisted<F>(
        &self,
        voter_person_id: &str,
        new_password: &SecretInput,
        persist: F,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError>
    where
        F: FnOnce(
            Option<&ExternalCoreAdminCredentialState>,
            &ExternalCoreAdminCredentialState,
        ) -> Result<(), GovernanceCredentialError>,
    {
        validate_identifier(voter_person_id, MAX_IDENTIFIER_BYTES)?;
        let mut states = self.states.lock().map_err(|_| state_unavailable())?;
        let current = states
            .get(voter_person_id)
            .cloned()
            .ok_or_else(not_registered)?;
        if current.status == GovernanceCredentialStatus::Revoked {
            return Err(GovernanceCredentialError::new(
                GovernanceCredentialErrorKind::CredentialRevoked,
            ));
        }
        let next_revision = current
            .credential_revision
            .checked_add(1)
            .ok_or_else(invalid_request)?;
        let next = ExternalCoreAdminCredentialState {
            credential_id: current.credential_id.clone(),
            voter_person_id: current.voter_person_id.clone(),
            credential_revision: next_revision,
            status: GovernanceCredentialStatus::Ready,
        };
        let stored = self.build_stored_credential(&next, new_password)?;
        let current_reference = credential_secret_reference(&current)?;
        let next_reference = credential_secret_reference(&next)?;

        let next_created = match self.secret_store.store_new(&next_reference, &stored) {
            Ok(()) => true,
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists => {
                self.require_password_matches(&next, new_password)?;
                false
            }
            Err(error) => return Err(map_secret_store_error(error.kind())),
        };
        if let Err(error) = persist(Some(&current), &next) {
            if next_created {
                delete_if_present(self.secret_store.as_ref(), &next_reference).map_err(|_| {
                    GovernanceCredentialError::new(GovernanceCredentialErrorKind::RollbackFailed)
                })?;
            }
            return Err(error);
        }
        states.insert(voter_person_id.to_owned(), next.clone());
        if let Err(error) = delete_if_present(self.secret_store.as_ref(), &current_reference) {
            // The public commit already succeeded; cleanup failure must not invite rotation replay.
            eprintln!(
                "YICHEN-GOVERNANCE-CREDENTIAL-CLEANUP-FAILED stage=retire_previous kind={:?} committed=true",
                error.kind()
            );
        }
        Ok(next)
    }

    pub fn lock(
        &self,
        voter_person_id: &str,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError> {
        self.lock_persisted(voter_person_id, |_, _| Ok(()))
    }

    pub fn lock_persisted<F>(
        &self,
        voter_person_id: &str,
        persist: F,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError>
    where
        F: FnOnce(
            Option<&ExternalCoreAdminCredentialState>,
            &ExternalCoreAdminCredentialState,
        ) -> Result<(), GovernanceCredentialError>,
    {
        self.set_status_persisted(voter_person_id, GovernanceCredentialStatus::Locked, persist)
    }

    pub fn revoke(
        &self,
        voter_person_id: &str,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError> {
        self.revoke_persisted(voter_person_id, |_, _| Ok(()))
    }

    pub fn revoke_persisted<F>(
        &self,
        voter_person_id: &str,
        persist: F,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError>
    where
        F: FnOnce(
            Option<&ExternalCoreAdminCredentialState>,
            &ExternalCoreAdminCredentialState,
        ) -> Result<(), GovernanceCredentialError>,
    {
        self.set_status_persisted(
            voter_person_id,
            GovernanceCredentialStatus::Revoked,
            persist,
        )
    }

    pub fn verify_and_issue(
        &self,
        password: &SecretInput,
        request: &ReauthReceiptRequest,
    ) -> Result<ReauthReceipt, GovernanceCredentialError> {
        request.validate()?;
        let state = {
            let states = self.states.lock().map_err(|_| state_unavailable())?;
            states
                .get(&request.voter_person_id)
                .cloned()
                .ok_or_else(not_registered)?
        };
        require_ready(&state)?;
        self.require_password_matches(&state, password)?;

        let states = self.states.lock().map_err(|_| state_unavailable())?;
        let current = states
            .get(&request.voter_person_id)
            .ok_or_else(not_registered)?;
        if current != &state {
            return Err(GovernanceCredentialError::new(
                GovernanceCredentialErrorKind::StateChanged,
            ));
        }
        require_ready(current)?;
        self.issue_receipt(current, request)
    }

    fn set_status_persisted<F>(
        &self,
        voter_person_id: &str,
        status: GovernanceCredentialStatus,
        persist: F,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError>
    where
        F: FnOnce(
            Option<&ExternalCoreAdminCredentialState>,
            &ExternalCoreAdminCredentialState,
        ) -> Result<(), GovernanceCredentialError>,
    {
        validate_identifier(voter_person_id, MAX_IDENTIFIER_BYTES)?;
        let mut states = self.states.lock().map_err(|_| state_unavailable())?;
        let current = states
            .get(voter_person_id)
            .cloned()
            .ok_or_else(not_registered)?;
        if current.status == GovernanceCredentialStatus::Revoked
            && status != GovernanceCredentialStatus::Revoked
        {
            return Err(GovernanceCredentialError::new(
                GovernanceCredentialErrorKind::CredentialRevoked,
            ));
        }
        let updated = ExternalCoreAdminCredentialState { status, ..current };
        persist(states.get(voter_person_id), &updated)?;
        states.insert(voter_person_id.to_owned(), updated.clone());
        Ok(updated)
    }

    fn build_stored_credential(
        &self,
        state: &ExternalCoreAdminCredentialState,
        password: &SecretInput,
    ) -> Result<SecretBytes, GovernanceCredentialError> {
        let salt = self
            .crypto
            .generate_kdf_salt()
            .map_err(|_| crypto_unavailable())?;
        let verifier = self
            .crypto
            .derive_password_verifier(password, &salt, self.kdf_parameters)
            .map_err(|_| crypto_unavailable())?;
        let wire = StoredCredentialWire {
            version: STORED_CREDENTIAL_VERSION,
            credential_id: state.credential_id.clone(),
            voter_person_id: state.voter_person_id.clone(),
            credential_revision: state.credential_revision,
            kdf_memory_kib: self.kdf_parameters.memory_kib,
            kdf_iterations: self.kdf_parameters.iterations,
            kdf_parallelism: self.kdf_parameters.parallelism,
            salt: encode(salt.as_bytes()),
            verifier: encode(verifier.as_bytes()),
        };
        let bytes = serde_json::to_vec(&wire).map_err(|_| secret_invalid())?;
        SecretBytes::from_bytes(bytes).map_err(|_| secret_invalid())
    }

    fn require_password_matches(
        &self,
        state: &ExternalCoreAdminCredentialState,
        password: &SecretInput,
    ) -> Result<(), GovernanceCredentialError> {
        let reference = credential_secret_reference(state)?;
        let secret = self
            .secret_store
            .load(&reference)
            .map_err(|error| map_secret_store_error(error.kind()))?;
        let wire: StoredCredentialWire =
            serde_json::from_slice(secret.expose()).map_err(|_| secret_invalid())?;
        let canonical = serde_json::to_vec(&wire).map_err(|_| secret_invalid())?;
        if canonical != secret.expose()
            || wire.version != STORED_CREDENTIAL_VERSION
            || wire.credential_id != state.credential_id
            || wire.voter_person_id != state.voter_person_id
            || wire.credential_revision != state.credential_revision
        {
            return Err(secret_invalid());
        }
        let parameters = KdfParameters {
            memory_kib: wire.kdf_memory_kib,
            iterations: wire.kdf_iterations,
            parallelism: wire.kdf_parallelism,
        };
        parameters.validate().map_err(|_| secret_invalid())?;
        let salt = KdfSalt::from_bytes(decode_array(&wire.salt).map_err(|()| secret_invalid())?);
        let expected = PasswordVerifier::from_bytes(
            decode_array(&wire.verifier).map_err(|()| secret_invalid())?,
        );
        let actual = self
            .crypto
            .derive_password_verifier(password, &salt, parameters)
            .map_err(|_| crypto_unavailable())?;
        if !constant_time_equal(actual.as_bytes(), expected.as_bytes()) {
            return Err(GovernanceCredentialError::new(
                GovernanceCredentialErrorKind::AuthenticationFailed,
            ));
        }
        Ok(())
    }

    fn issue_receipt(
        &self,
        state: &ExternalCoreAdminCredentialState,
        request: &ReauthReceiptRequest,
    ) -> Result<ReauthReceipt, GovernanceCredentialError> {
        let expires_at_unix_ms = request
            .issued_at_unix_ms
            .checked_add(REAUTH_RECEIPT_TTL_MS)
            .ok_or_else(invalid_request)?;
        let receipt_id = format!(
            "reauth_{}",
            hex(&self.random_bytes::<RECEIPT_ID_RANDOM_BYTES>()?)
        );
        let nonce = hex(&self.random_bytes::<NONCE_RANDOM_BYTES>()?);
        let mut receipt = ReauthReceipt {
            receipt_id,
            voter_person_id: request.voter_person_id.clone(),
            proposal_id: request.proposal_id.clone(),
            proposal_hash: request.proposal_hash.clone(),
            purpose: request.purpose,
            decision: request.decision,
            credential_revision: state.credential_revision,
            nonce,
            issued_at_unix_ms: request.issued_at_unix_ms,
            expires_at_unix_ms,
            key_id: self.key_id.clone(),
            signature: String::new(),
        };
        receipt.validate_unsigned()?;
        let signature = self
            .signing_key
            .sign(&reauth_signature_domain()?, &receipt.unsigned_bytes()?);
        receipt.signature = encode(signature.as_bytes());
        Ok(receipt)
    }

    fn new_credential_id(&self) -> Result<String, GovernanceCredentialError> {
        Ok(format!(
            "gcred{}",
            hex(&self.random_bytes::<CREDENTIAL_ID_RANDOM_BYTES>()?)
        ))
    }

    fn random_bytes<const N: usize>(&self) -> Result<[u8; N], GovernanceCredentialError> {
        self.crypto
            .random_identifier::<N>()
            .map_err(|_| crypto_unavailable())
    }
}

fn load_or_create_receipt_signing_key(
    secret_store: &dyn ProtectedSecretStore,
) -> Result<SigningKeyHandle, GovernanceCredentialError> {
    let reference =
        ProtectedSecretRef::new(RECEIPT_SIGNING_KEY_REFERENCE).map_err(|_| crypto_unavailable())?;
    match secret_store.load(&reference) {
        Ok(secret) => SigningKeyHandle::from_secret_bytes(secret).map_err(|_| secret_invalid()),
        Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => {
            let generated = IdentityCrypto::new()
                .generate_signing_key()
                .map_err(|_| crypto_unavailable())?;
            let secret = generated.export_secret();
            match secret_store.store_new(&reference, &secret) {
                Ok(()) => Ok(generated),
                Err(error) if error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists => {
                    let stored = secret_store
                        .load(&reference)
                        .map_err(|error| map_secret_store_error(error.kind()))?;
                    SigningKeyHandle::from_secret_bytes(stored).map_err(|_| secret_invalid())
                }
                Err(error) => Err(map_secret_store_error(error.kind())),
            }
        }
        Err(error) => Err(map_secret_store_error(error.kind())),
    }
}

fn receipt_signing_key_id(public_key: &PublicSigningKey) -> String {
    let digest: [u8; 32] = Sha256::digest(public_key.as_bytes()).into();
    format!("{RECEIPT_SIGNING_KEY_ID_PREFIX}{}", hex(&digest[..16]))
}

fn delete_if_present(
    secret_store: &dyn ProtectedSecretStore,
    reference: &ProtectedSecretRef,
) -> Result<(), crate::ProtectedSecretStoreError> {
    match secret_store.delete(reference) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredCredentialWire {
    version: u16,
    credential_id: String,
    voter_person_id: String,
    credential_revision: u64,
    kdf_memory_kib: u32,
    kdf_iterations: u32,
    kdf_parallelism: u32,
    salt: String,
    verifier: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GovernanceCredentialErrorKind {
    InvalidRequest,
    AlreadyRegistered,
    NotRegistered,
    CredentialLocked,
    CredentialRevoked,
    AuthenticationFailed,
    StateChanged,
    StateUnavailable,
    RollbackFailed,
    SecretUnavailable,
    SecretConflict,
    SecretInvalid,
    CryptoUnavailable,
    ReceiptInvalid,
    ReceiptExpired,
}

pub struct GovernanceCredentialError {
    kind: GovernanceCredentialErrorKind,
}

impl GovernanceCredentialError {
    #[must_use]
    pub const fn new(kind: GovernanceCredentialErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> GovernanceCredentialErrorKind {
        self.kind
    }
}

impl fmt::Debug for GovernanceCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GovernanceCredentialError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for GovernanceCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "governance credential operation failed: {:?}",
            self.kind
        )
    }
}

impl Error for GovernanceCredentialError {}

fn credential_secret_reference(
    state: &ExternalCoreAdminCredentialState,
) -> Result<ProtectedSecretRef, GovernanceCredentialError> {
    ProtectedSecretRef::new(format!(
        "beichengovernance.{}.{}",
        state.credential_id, state.credential_revision
    ))
    .map_err(|_| secret_invalid())
}

fn require_ready(
    state: &ExternalCoreAdminCredentialState,
) -> Result<(), GovernanceCredentialError> {
    match state.status {
        GovernanceCredentialStatus::Ready => Ok(()),
        GovernanceCredentialStatus::Locked => Err(GovernanceCredentialError::new(
            GovernanceCredentialErrorKind::CredentialLocked,
        )),
        GovernanceCredentialStatus::Revoked => Err(GovernanceCredentialError::new(
            GovernanceCredentialErrorKind::CredentialRevoked,
        )),
    }
}

fn reauth_signature_domain() -> Result<SignatureDomain, GovernanceCredentialError> {
    SignatureDomain::new(REAUTH_SIGNATURE_DOMAIN).map_err(|_| crypto_unavailable())
}

fn validate_identifier(value: &str, max_bytes: usize) -> Result<(), GovernanceCredentialError> {
    if value.is_empty()
        || value.len() > max_bytes
        || !value.is_ascii()
        || value.bytes().any(|byte| {
            !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
        })
    {
        return Err(invalid_request());
    }
    Ok(())
}

fn validate_credential_id(value: &str) -> Result<(), GovernanceCredentialError> {
    validate_prefixed_hex(value, "gcred", CREDENTIAL_ID_RANDOM_BYTES * 2)
}

fn validate_sha256(value: &str) -> Result<(), GovernanceCredentialError> {
    validate_lower_hex(value, 64)
}

fn validate_prefixed_hex(
    value: &str,
    prefix: &str,
    hex_len: usize,
) -> Result<(), GovernanceCredentialError> {
    let Some(suffix) = value.strip_prefix(prefix) else {
        return Err(invalid_request());
    };
    validate_lower_hex(suffix, hex_len)
}

fn validate_lower_hex(value: &str, expected_len: usize) -> Result<(), GovernanceCredentialError> {
    if value.len() != expected_len
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid_request());
    }
    Ok(())
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

const fn invalid_request() -> GovernanceCredentialError {
    GovernanceCredentialError::new(GovernanceCredentialErrorKind::InvalidRequest)
}

const fn not_registered() -> GovernanceCredentialError {
    GovernanceCredentialError::new(GovernanceCredentialErrorKind::NotRegistered)
}

const fn state_unavailable() -> GovernanceCredentialError {
    GovernanceCredentialError::new(GovernanceCredentialErrorKind::StateUnavailable)
}

const fn secret_invalid() -> GovernanceCredentialError {
    GovernanceCredentialError::new(GovernanceCredentialErrorKind::SecretInvalid)
}

const fn crypto_unavailable() -> GovernanceCredentialError {
    GovernanceCredentialError::new(GovernanceCredentialErrorKind::CryptoUnavailable)
}

const fn receipt_invalid() -> GovernanceCredentialError {
    GovernanceCredentialError::new(GovernanceCredentialErrorKind::ReceiptInvalid)
}

const fn map_secret_store_error(kind: ProtectedSecretStoreErrorKind) -> GovernanceCredentialError {
    GovernanceCredentialError::new(match kind {
        ProtectedSecretStoreErrorKind::AlreadyExists => {
            GovernanceCredentialErrorKind::SecretConflict
        }
        ProtectedSecretStoreErrorKind::InvalidSecret => {
            GovernanceCredentialErrorKind::SecretInvalid
        }
        ProtectedSecretStoreErrorKind::NotFound
        | ProtectedSecretStoreErrorKind::Unavailable
        | ProtectedSecretStoreErrorKind::ResourceExhausted => {
            GovernanceCredentialErrorKind::SecretUnavailable
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{ProtectedSecretStoreError, SecretInput};

    struct MemorySecretStore {
        values: Mutex<BTreeMap<String, Vec<u8>>>,
        delete_failure: Mutex<Option<ProtectedSecretStoreErrorKind>>,
        delete_attempts: Mutex<Vec<String>>,
    }

    impl MemorySecretStore {
        fn new() -> Self {
            Self {
                values: Mutex::new(BTreeMap::new()),
                delete_failure: Mutex::new(None),
                delete_attempts: Mutex::new(Vec::new()),
            }
        }

        fn fail_deletes(&self, kind: ProtectedSecretStoreErrorKind) {
            *self.delete_failure.lock().expect("delete failure lock") = Some(kind);
        }

        fn contains(&self, reference: &ProtectedSecretRef) -> bool {
            self.values
                .lock()
                .expect("secret store lock")
                .contains_key(reference.as_str())
        }
    }

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.values.lock().expect("secret store lock");
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.values.lock().expect("secret store lock");
            let value = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(value.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.delete_attempts
                .lock()
                .expect("delete attempts lock")
                .push(reference.as_str().to_owned());
            if let Some(kind) = *self.delete_failure.lock().expect("delete failure lock") {
                return Err(ProtectedSecretStoreError::new(kind));
            }
            let mut values = self.values.lock().expect("secret store lock");
            if values.remove(reference.as_str()).is_none() {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::NotFound,
                ));
            }
            Ok(())
        }
    }

    fn password(value: &str) -> SecretInput {
        SecretInput::from_utf8(value.to_owned()).expect("test password")
    }

    fn host(store: Arc<MemorySecretStore>) -> GovernanceCredentialHost {
        GovernanceCredentialHost::with_parameters(
            store,
            IdentityCrypto::new()
                .generate_signing_key()
                .expect("signing key"),
            "beichen.governance.test.v1".to_owned(),
            [],
            KdfParameters::testing(),
        )
        .expect("credential host")
    }

    fn request(voter_person_id: &str, decision: GovernanceVoteDecision) -> ReauthReceiptRequest {
        ReauthReceiptRequest::new(
            voter_person_id,
            "proposal_01",
            "a".repeat(64),
            ReauthPurpose::Vote,
            decision,
            1_000_000,
        )
        .expect("receipt request")
    }

    #[test]
    fn successful_verification_returns_only_a_signed_bounded_receipt() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store);
        let state = host
            .register("PID_ADMIN01", &password("correct password"))
            .expect("register");
        let public_key = host.public_signing_key();
        let receipt = host
            .verify_and_issue(
                &password("correct password"),
                &request("PID_ADMIN01", GovernanceVoteDecision::Yes),
            )
            .expect("receipt");

        assert_eq!(receipt.voter_person_id(), "PID_ADMIN01");
        assert_eq!(receipt.credential_revision(), state.credential_revision());
        assert_eq!(receipt.decision(), GovernanceVoteDecision::Yes);
        assert!(receipt.verify(&public_key, 1_000_001).is_ok());

        let value = serde_json::to_value(&receipt).expect("receipt JSON");
        let object = value.as_object().expect("receipt object");
        assert_eq!(
            object.keys().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "credential_revision",
                "decision",
                "expires_at_unix_ms",
                "issued_at_unix_ms",
                "key_id",
                "nonce",
                "proposal_hash",
                "proposal_id",
                "purpose",
                "receipt_id",
                "signature",
                "voter_person_id",
            ]
        );
        let encoded = serde_json::to_string(&receipt).expect("receipt text");
        for forbidden in ["correct password", "verifier", "salt", "secret_ref"] {
            assert!(!encoded.contains(forbidden));
        }
    }

    #[test]
    fn work_mode_switch_receipt_rejects_a_wrong_password_and_binds_candidate() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store);
        host.register("PID_WORK_MODE", &password("correct password"))
            .expect("register");
        let request = ReauthReceiptRequest::new(
            "PID_WORK_MODE",
            "workmodeswitch:candidate",
            "b".repeat(64),
            ReauthPurpose::WorkModePrivilegedSwitch,
            GovernanceVoteDecision::Yes,
            1_000_000,
        )
        .expect("work-mode receipt request");

        assert!(
            host.verify_and_issue(&password("wrong password"), &request)
                .is_err()
        );
        let receipt = host
            .verify_and_issue(&password("correct password"), &request)
            .expect("work-mode receipt");
        assert_eq!(receipt.purpose(), ReauthPurpose::WorkModePrivilegedSwitch);
        assert_eq!(receipt.proposal_hash(), "b".repeat(64));
        assert!(
            receipt
                .verify(&host.public_signing_key(), 1_000_001)
                .is_ok()
        );
    }

    #[test]
    fn wrong_password_and_receipt_tampering_fail_without_secret_disclosure() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store);
        host.register("PID_ADMIN02", &password("original password"))
            .expect("register");
        assert_eq!(
            host.verify_and_issue(
                &password("wrong password"),
                &request("PID_ADMIN02", GovernanceVoteDecision::No),
            )
            .expect_err("wrong password")
            .kind(),
            GovernanceCredentialErrorKind::AuthenticationFailed
        );

        let mut receipt = host
            .verify_and_issue(
                &password("original password"),
                &request("PID_ADMIN02", GovernanceVoteDecision::No),
            )
            .expect("receipt");
        receipt.proposal_id = "proposal_02".to_owned();
        assert_eq!(
            receipt
                .verify(&host.public_signing_key(), 1_000_001)
                .expect_err("tampered receipt")
                .kind(),
            GovernanceCredentialErrorKind::ReceiptInvalid
        );
        assert_eq!(
            receipt
                .verify(&host.public_signing_key(), receipt.expires_at_unix_ms())
                .expect_err("expired receipt")
                .kind(),
            GovernanceCredentialErrorKind::ReceiptExpired
        );
    }

    #[test]
    fn reauth_purpose_is_signed_and_cannot_cross_privileged_operation_kinds() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store);
        host.register("PID_ADMIN_PURPOSE", &password("purpose password"))
            .expect("register");
        let request = ReauthReceiptRequest::new(
            "PID_ADMIN_PURPOSE",
            "proposal_01",
            "a".repeat(64),
            ReauthPurpose::Vote,
            GovernanceVoteDecision::Yes,
            1_000_000,
        )
        .expect("vote receipt request");
        let mut receipt = host
            .verify_and_issue(&password("purpose password"), &request)
            .expect("signed vote receipt");
        assert_eq!(receipt.purpose(), ReauthPurpose::Vote);
        receipt.purpose = ReauthPurpose::OverrideContentAdopt;
        assert_eq!(
            receipt
                .verify(&host.public_signing_key(), 1_000_001)
                .expect_err("purpose tampering")
                .kind(),
            GovernanceCredentialErrorKind::ReceiptInvalid
        );
        for purpose in [
            ReauthPurpose::MemoryPrivilegedMaintain,
            ReauthPurpose::MigrationMemoryReplace,
            ReauthPurpose::BusinessPrivilegedSave,
            ReauthPurpose::NotebookPrivilegedSave,
            ReauthPurpose::WorkModePrivilegedSwitch,
        ] {
            receipt.purpose = purpose;
            assert_eq!(
                receipt
                    .verify(&host.public_signing_key(), 1_000_001)
                    .expect_err("privileged-purpose tampering")
                    .kind(),
                GovernanceCredentialErrorKind::ReceiptInvalid
            );
        }
    }

    #[test]
    fn migration_memory_replace_is_a_distinct_signed_short_lived_purpose() {
        let host = host(Arc::new(MemorySecretStore::new()));
        host.register("PID_MIGRATION_CORE", &password("synthetic migration password")).unwrap();
        let request = ReauthReceiptRequest::new("PID_MIGRATION_CORE", "migration:candidate", "c".repeat(64),
            ReauthPurpose::MigrationMemoryReplace, GovernanceVoteDecision::Yes, 1_000_000).unwrap();
        let mut receipt = host.verify_and_issue(&password("synthetic migration password"), &request).unwrap();
        receipt.verify(&host.public_signing_key(), 1_000_001).unwrap();
        assert_eq!(receipt.purpose(), ReauthPurpose::MigrationMemoryReplace);
        assert!(receipt.expires_at_unix_ms() > receipt.issued_at_unix_ms());
        receipt.purpose = ReauthPurpose::MemoryPrivilegedMaintain;
        assert_eq!(receipt.verify(&host.public_signing_key(), 1_000_001).unwrap_err().kind(),
            GovernanceCredentialErrorKind::ReceiptInvalid);
    }

    #[test]
    fn lock_rotation_and_revocation_have_explicit_fail_closed_states() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store);
        host.register("PID_ADMIN03", &password("first password"))
            .expect("register");
        let locked = host.lock("PID_ADMIN03").expect("lock");
        assert_eq!(locked.status(), GovernanceCredentialStatus::Locked);
        assert_eq!(
            host.verify_and_issue(
                &password("first password"),
                &request("PID_ADMIN03", GovernanceVoteDecision::Yes),
            )
            .expect_err("locked credential")
            .kind(),
            GovernanceCredentialErrorKind::CredentialLocked
        );

        let rotated = host
            .rotate("PID_ADMIN03", &password("second password"))
            .expect("rotate locked credential");
        assert_eq!(rotated.status(), GovernanceCredentialStatus::Ready);
        assert_eq!(rotated.credential_revision(), 2);
        assert_eq!(
            host.verify_and_issue(
                &password("first password"),
                &request("PID_ADMIN03", GovernanceVoteDecision::Yes),
            )
            .expect_err("old password")
            .kind(),
            GovernanceCredentialErrorKind::AuthenticationFailed
        );
        assert!(
            host.verify_and_issue(
                &password("second password"),
                &request("PID_ADMIN03", GovernanceVoteDecision::Yes),
            )
            .is_ok()
        );

        let revoked = host.revoke("PID_ADMIN03").expect("revoke");
        assert_eq!(revoked.status(), GovernanceCredentialStatus::Revoked);
        assert_eq!(
            host.verify_and_issue(
                &password("second password"),
                &request("PID_ADMIN03", GovernanceVoteDecision::Yes),
            )
            .expect_err("revoked credential")
            .kind(),
            GovernanceCredentialErrorKind::CredentialRevoked
        );
        assert_eq!(
            host.rotate("PID_ADMIN03", &password("third password"))
                .expect_err("revoked rotation")
                .kind(),
            GovernanceCredentialErrorKind::CredentialRevoked
        );
    }

    #[test]
    fn dedicated_receipt_signer_is_persisted_and_reloaded_without_a_root_key() {
        let store = Arc::new(MemorySecretStore::new());
        let first = GovernanceCredentialHost::load_or_create(store.clone(), [])
            .expect("create governance signer");
        let first_key = first.public_signing_key();
        let first_key_id = first.key_id().to_owned();
        drop(first);

        let second = GovernanceCredentialHost::load_or_create(store.clone(), [])
            .expect("reload governance signer");
        assert_eq!(second.public_signing_key().as_bytes(), first_key.as_bytes());
        assert_eq!(second.key_id(), first_key_id);
        assert!(store.contains(
            &ProtectedSecretRef::new(RECEIPT_SIGNING_KEY_REFERENCE).expect("signer reference")
        ));
    }

    #[test]
    fn failed_public_state_commit_keeps_the_previous_rotation_usable() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store.clone());
        let original = host
            .register("PID_ADMIN04", &password("first password"))
            .expect("register");
        let original_reference = credential_secret_reference(&original).expect("original ref");

        let error = host
            .rotate_persisted(
                "PID_ADMIN04",
                &password("second password"),
                |previous, next| {
                    assert_eq!(previous, Some(&original));
                    assert_eq!(next.credential_revision(), 2);
                    Err(GovernanceCredentialError::new(
                        GovernanceCredentialErrorKind::StateChanged,
                    ))
                },
            )
            .expect_err("CAS failure");
        assert_eq!(error.kind(), GovernanceCredentialErrorKind::StateChanged);
        assert_eq!(host.state("PID_ADMIN04").expect("state"), Some(original));
        assert!(store.contains(&original_reference));
        assert!(
            host.verify_and_issue(
                &password("first password"),
                &request("PID_ADMIN04", GovernanceVoteDecision::Yes),
            )
            .is_ok()
        );
    }

    #[test]
    fn failed_registration_rollback_reports_cleanup_failure_without_publishing_state() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store.clone());
        store.fail_deletes(ProtectedSecretStoreErrorKind::Unavailable);
        let mut prepared_reference = None;
        let error = host
            .register_persisted("PID_REGISTER_ROLLBACK", &password("password"), |_, next| {
                prepared_reference = Some(credential_secret_reference(next).expect("prepared ref"));
                Err(GovernanceCredentialError::new(GovernanceCredentialErrorKind::StateChanged))
            })
            .expect_err("failed rollback");

        assert_eq!(error.kind(), GovernanceCredentialErrorKind::RollbackFailed);
        assert_eq!(host.state("PID_REGISTER_ROLLBACK").expect("state"), None);
        assert!(store.contains(&prepared_reference.expect("prepared verifier retained")));
    }

    #[test]
    fn failed_rotation_rollback_reports_cleanup_failure_and_keeps_original_state() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store.clone());
        let original = host.register("PID_ROTATE_ROLLBACK", &password("first password")).expect("register");
        let original_reference = credential_secret_reference(&original).expect("original ref");
        store.fail_deletes(ProtectedSecretStoreErrorKind::ResourceExhausted);
        let mut prepared_reference = None;
        let error = host
            .rotate_persisted("PID_ROTATE_ROLLBACK", &password("second password"), |previous, next| {
                assert_eq!(previous, Some(&original));
                prepared_reference = Some(credential_secret_reference(next).expect("prepared ref"));
                Err(GovernanceCredentialError::new(GovernanceCredentialErrorKind::StateChanged))
            })
            .expect_err("failed rollback");

        assert_eq!(error.kind(), GovernanceCredentialErrorKind::RollbackFailed);
        assert_eq!(host.state("PID_ROTATE_ROLLBACK").expect("state"), Some(original));
        assert!(store.contains(&original_reference));
        assert!(store.contains(&prepared_reference.expect("prepared verifier retained")));
        assert!(host.verify_and_issue(&password("first password"),
            &request("PID_ROTATE_ROLLBACK", GovernanceVoteDecision::Yes)).is_ok());
    }

    #[test]
    fn committed_rotation_remains_successful_when_previous_secret_retirement_fails() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store.clone());
        let original = host.register("PID_ROTATE_COMMITTED", &password("first password")).expect("register");
        let original_reference = credential_secret_reference(&original).expect("original ref");
        store.fail_deletes(ProtectedSecretStoreErrorKind::Unavailable);
        let mut commits = 0;
        let next = host
            .rotate_persisted("PID_ROTATE_COMMITTED", &password("second password"), |previous, next| {
                commits += 1;
                assert_eq!(previous, Some(&original));
                assert_eq!(next.credential_revision(), 2);
                Ok(())
            })
            .expect("public state committed; do not replay rotation");

        assert_eq!(commits, 1);
        assert_eq!(host.state("PID_ROTATE_COMMITTED").expect("state"), Some(next.clone()));
        assert!(store.contains(&original_reference));
        assert!(store.contains(&credential_secret_reference(&next).expect("next ref")));
        assert!(host.verify_and_issue(&password("second password"),
            &request("PID_ROTATE_COMMITTED", GovernanceVoteDecision::Yes)).is_ok());
        assert_eq!(host.verify_and_issue(&password("first password"),
            &request("PID_ROTATE_COMMITTED", GovernanceVoteDecision::Yes))
            .expect_err("old password must not authenticate").kind(),
            GovernanceCredentialErrorKind::AuthenticationFailed);
    }

    #[test]
    fn failed_rotation_commit_never_deletes_a_preexisting_next_verifier() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store.clone());
        let original = host.register("PID_ROTATE_REUSED", &password("first password")).expect("register");
        let mut next = original.clone();
        next.credential_revision += 1;
        let next_reference = credential_secret_reference(&next).expect("next ref");
        store.store_new(&next_reference, &host.build_stored_credential(&next,
            &password("second password")).expect("preexisting verifier")).expect("prepare preexisting verifier");
        store.fail_deletes(ProtectedSecretStoreErrorKind::Unavailable);

        let error = host
            .rotate_persisted("PID_ROTATE_REUSED", &password("second password"), |_, _| {
                Err(GovernanceCredentialError::new(GovernanceCredentialErrorKind::StateChanged))
            })
            .expect_err("public state not committed");

        assert_eq!(error.kind(), GovernanceCredentialErrorKind::StateChanged);
        assert_eq!(host.state("PID_ROTATE_REUSED").expect("state"), Some(original));
        assert!(store.contains(&next_reference));
        assert!(store.delete_attempts.lock().expect("delete attempts lock").is_empty());
        assert_eq!(host.rotate_persisted("PID_ROTATE_REUSED", &password("wrong password"), |_, _| {
            panic!("mismatched preexisting verifier must not reach public commit");
        }).expect_err("wrong preexisting password").kind(), GovernanceCredentialErrorKind::AuthenticationFailed);
        assert!(store.delete_attempts.lock().expect("delete attempts lock").is_empty());
    }

    #[test]
    fn already_absent_rollback_secrets_preserve_the_original_commit_error() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store.clone());
        let error = host.register_persisted("PID_ABSENT_ROLLBACK", &password("first password"), |_, next| {
            store.delete(&credential_secret_reference(next).expect("prepared ref")).expect("verifier already absent");
            Err(GovernanceCredentialError::new(GovernanceCredentialErrorKind::StateChanged))
        }).expect_err("register public commit failed");
        assert_eq!(error.kind(), GovernanceCredentialErrorKind::StateChanged);
        assert_eq!(host.state("PID_ABSENT_ROLLBACK").expect("state"), None);

        let original = host.register("PID_ABSENT_ROLLBACK", &password("first password")).expect("register");
        let error = host.rotate_persisted("PID_ABSENT_ROLLBACK", &password("second password"), |_, next| {
            store.delete(&credential_secret_reference(next).expect("prepared ref")).expect("verifier already absent");
            Err(GovernanceCredentialError::new(GovernanceCredentialErrorKind::StateChanged))
        }).expect_err("rotation public commit failed");
        assert_eq!(error.kind(), GovernanceCredentialErrorKind::StateChanged);
        assert_eq!(host.state("PID_ABSENT_ROLLBACK").expect("state"), Some(original.clone()));
        assert!(store.contains(&credential_secret_reference(&original).expect("original ref")));
    }

    #[test]
    fn failed_public_state_commit_does_not_publish_register_or_lock() {
        let store = Arc::new(MemorySecretStore::new());
        let host = host(store);
        assert_eq!(
            host.register_persisted("PID_ADMIN05", &password("password"), |_, _| {
                Err(GovernanceCredentialError::new(
                    GovernanceCredentialErrorKind::StateChanged,
                ))
            })
            .expect_err("register CAS failure")
            .kind(),
            GovernanceCredentialErrorKind::StateChanged
        );
        assert_eq!(host.state("PID_ADMIN05").expect("state"), None);

        host.register("PID_ADMIN05", &password("password"))
            .expect("register");
        assert_eq!(
            host.lock_persisted("PID_ADMIN05", |_, _| {
                Err(GovernanceCredentialError::new(
                    GovernanceCredentialErrorKind::StateChanged,
                ))
            })
            .expect_err("lock CAS failure")
            .kind(),
            GovernanceCredentialErrorKind::StateChanged
        );
        assert_eq!(
            host.state("PID_ADMIN05")
                .expect("state")
                .expect("registered")
                .status(),
            GovernanceCredentialStatus::Ready
        );
    }
}
