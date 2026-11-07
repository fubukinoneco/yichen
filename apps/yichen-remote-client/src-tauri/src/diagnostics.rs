use std::collections::VecDeque;
use std::sync::Mutex;

use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackStage {
    Identity, IdentityPackageRead, IdentityPackageInstall, IdentityProfileOpen, IdentityRegistryRead, IdentityRegistryWrite,
    DeviceRegistrationRead, DeviceRegistrationWrite, ProtectedSecretRead, ProtectedSecretWrite,
    Connect, Authenticate, Refresh, Keepalive, Conversation, Forum, PixelRoom, Authorization, LocalFiles, Transfer, Component, Disconnect, Logout, Forget, Exit,
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn capacity_feedback_preserves_the_precise_fixed_code_without_paths_or_connectivity_claims() {
        let diagnostics = Diagnostics::default();
        diagnostics.record(FeedbackStage::Transfer, Err("transfer.storage_insufficient"), 1);
        diagnostics.record(FeedbackStage::Transfer, Err("transfer.storage_unavailable"), 2);
        let package = serde_json::to_value(diagnostics.package().unwrap()).unwrap();
        assert_eq!(package["events"][0]["outcome"], "transfer.storage_insufficient");
        assert_eq!(package["events"][1]["outcome"], "transfer.storage_unavailable");
        assert_eq!(package["events"][0]["stage"], "transfer");
        assert_eq!(package["events"][1]["stage"], "transfer");
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SecretBackend { WindowsCredentialManager, MacosKeychain, LinuxSecretServiceEncrypted, Unavailable, InjectedStore }

impl SecretBackend {
    pub fn system() -> Self {
        if cfg!(windows) { Self::WindowsCredentialManager }
        else if cfg!(target_os = "macos") { Self::MacosKeychain }
        else if cfg!(target_os = "linux") { Self::LinuxSecretServiceEncrypted }
        else { Self::Unavailable }
    }
}

const KNOWN_ERRORS: &[&str] = &[
    "remote.request_context_changed", "remote.session_expired", "remote.request_timeout", "remote.control_busy",
    "remote.request_invalid", "remote.request_send_failed", "remote.response_receive_failed", "remote.response_invalid",
    "remote.response_binding_invalid", "remote.idempotency_response_invalid", "remote.authentication_rejected",
    "remote.authentication_binding_invalid", "remote.authentication_result_invalid", "remote.challenge_rejected",
    "remote.challenge_proof_failed", "remote.member_card_binding_invalid", "remote.member_card_missing", "remote.member_card_invalid",
    "remote.account_grant_binding_invalid", "remote.account_grant_invalid", "remote.account_grant_expired",
    "remote.connection_failed", "remote.connection_closed", "remote.no_candidate_addresses", "remote.candidate_address_invalid",
    "remote.name_resolution_failed", "remote.connection_timed_out", "remote.port_closed_or_unreachable",
    "remote.tls_configuration_failed", "remote.tls_handshake_failed", "remote.tls_handshake_timed_out", "remote.protocol_mismatch",
    "remote.effect_unknown", "remote.mutation_outcome_unknown", "remote.idempotency_conflict", "remote.content_unavailable", "remote.capability_forbidden", "remote.capability_response_invalid",
    "remote.mutation_effect_uncertain", "server.owner_required", "server.authorization_conflict", "server.authorization_denied",
    "server.authorization_not_active", "server.authorization_invalid", "server.authorization_not_found", "server.authorization_group_not_empty",
    "server.authorization_limit", "server.authorization_unavailable", "server.authorization_effect_uncertain",
    "server.account_login_required", "server.membership_required", "server.policy_generation_changed", "server.invitation_invalid",
    "server.account.credentials_rejected", "server.account.pending_review", "server.account.rate_limited", "server.account.unavailable", "server.account.request_invalid",
    "server.account_credential_invalid", "server.account_credential_store_unavailable", "server.account_action_invalid",
    "client.identity_unlock_failed", "client.identity_profile_invalid", "client.identity_registry_invalid", "client.identity_install_failed",
    "client.device_unavailable", "client.storage_unavailable", "client.source_metadata_invalid", "client.shutdown_pending",
    "client.pixel_room_arguments_invalid",
    "transfer.invalid_request", "transfer.denied", "transfer.revoked", "transfer.expired", "transfer.invalid_state",
    "transfer.conflict", "transfer.integrity", "transfer.limited", "transfer.effect_uncertain", "transfer.source_unavailable", "transfer.paused",
    "transfer.receiver_data_corrupt",
    "transfer.storage_unavailable", "transfer.storage_insufficient", "local_files.invalid_request", "local_files.denied", "local_files.not_found",
    "local_files.stale_reference", "local_files.conflict", "local_files.unavailable", "local_files.storage_unavailable",
    "local_files.limit_exceeded", "local_files.storage_integrity",
    "component.author_operation_failed", "component.port_request_invalid", "component.port_unavailable",
    "identity_package.invalid_path", "identity_package.target_exists", "identity_package.io_failure", "identity_package.too_large",
    "identity_package.malformed", "identity_package.unsupported_version", "identity_package.unsupported_algorithm",
    "identity_package.invalid_metadata", "identity_package.authentication_failed", "identity_package.identity_mismatch",
    "identity_package.crypto_unavailable", "identity_package.backup_required", "identity_package.rollback_failed",
    "identity_profile.invalid_root", "identity_profile.io_failure", "identity_profile.malformed", "identity_profile.unsupported_version",
    "identity_profile.identity_mismatch", "identity_profile.already_exists", "identity_profile.random_unavailable", "identity_profile.rollback_failed",
    "identity_registry.invalid_root", "identity_registry.io_failure", "identity_registry.malformed", "identity_registry.unsupported_version",
    "identity_registry.account_conflict", "identity_registry.identity_mismatch", "identity_registry.identity_not_found",
    "identity_registry.capacity_exceeded", "identity_registry.concurrent_modification", "identity_registry.prepared_mutation_mismatch",
    "identity_registry.recovery_failed",
    "device.invalid_path", "device.already_registered", "device.io_failure", "device.invalid_metadata", "device.registration_malformed",
    "device.license_malformed", "device.identity_mismatch", "device.signature_invalid", "device.secret_missing", "device.secret_invalid",
    "device.secret_store_unavailable", "device.secret_store_resource_exhausted", "device.crypto_unavailable", "device.rollback_failed",
];

#[derive(Clone, Serialize)]
struct FeedbackEvent { unix_ms: u64, stage: FeedbackStage, outcome: &'static str, elapsed_ms: u64 }

#[derive(Serialize)]
pub struct FeedbackPackage {
    schema_version: u16,
    app_version: &'static str,
    platform: &'static str,
    architecture: &'static str,
    remote_protocol: yichen_contracts::RemoteProtocolVersion,
    remote_wire_schema: u16,
    secret_backend: SecretBackend,
    plaintext_fallback: bool,
    events: Vec<FeedbackEvent>,
}

pub(crate) struct Diagnostics { events: Mutex<VecDeque<FeedbackEvent>>, backend: SecretBackend }

impl Default for Diagnostics {
    fn default() -> Self { Self::new(SecretBackend::InjectedStore) }
}

impl Diagnostics {
    pub fn new(backend: SecretBackend) -> Self { Self { events: Mutex::new(VecDeque::new()), backend } }

    pub fn record(&self, stage: FeedbackStage, result: Result<(), &str>, elapsed_ms: u64) {
        let outcome = match result {
            Ok(()) => "ok",
            Err(error) => KNOWN_ERRORS.iter().copied().find(|known| *known == error).unwrap_or("rejected"),
        };
        if let Ok(mut events) = self.events.lock() {
            events.push_back(FeedbackEvent {
                unix_ms: yichen_interconnect::client::unix_time_ms().unwrap_or(0),
                stage, outcome, elapsed_ms,
            });
            while events.len() > 256 { events.pop_front(); }
        }
    }

    pub fn package(&self) -> Result<FeedbackPackage, &'static str> {
        let events = self.events.lock().map_err(|_| "client.diagnostics_unavailable")?;
        Ok(FeedbackPackage {
            schema_version: 1, app_version: env!("CARGO_PKG_VERSION"),
            platform: std::env::consts::OS, architecture: std::env::consts::ARCH,
            remote_protocol: yichen_contracts::REMOTE_PROTOCOL_CURRENT_VERSION,
            remote_wire_schema: yichen_contracts::REMOTE_WIRE_SCHEMA_VERSION,
            secret_backend: self.backend, plaintext_fallback: false,
            events: events.iter().cloned().collect(),
        })
    }

    pub fn package_error(&self, stage: FeedbackStage, kind: yichen_identity::IdentityPackageErrorKind, elapsed_ms: u64) {
        use yichen_identity::IdentityPackageErrorKind as Kind;
        let code = match kind {
            Kind::InvalidPath => "identity_package.invalid_path", Kind::TargetExists => "identity_package.target_exists",
            Kind::IoFailure => "identity_package.io_failure", Kind::PackageTooLarge => "identity_package.too_large",
            Kind::MalformedPackage => "identity_package.malformed", Kind::UnsupportedVersion => "identity_package.unsupported_version",
            Kind::UnsupportedAlgorithm => "identity_package.unsupported_algorithm", Kind::InvalidMetadata => "identity_package.invalid_metadata",
            Kind::PackageAuthenticationFailed => "identity_package.authentication_failed", Kind::IdentityMismatch => "identity_package.identity_mismatch",
            Kind::CryptoUnavailable => "identity_package.crypto_unavailable", Kind::BackupConfirmationRequired => "identity_package.backup_required",
            Kind::RollbackFailed => "identity_package.rollback_failed",
        };
        self.record(stage, Err(code), elapsed_ms);
    }

    pub fn profile_error(&self, kind: yichen_identity::IdentityProfileErrorKind, elapsed_ms: u64) {
        use yichen_identity::IdentityProfileErrorKind as Kind;
        let code = match kind {
            Kind::InvalidRoot => "identity_profile.invalid_root", Kind::IoFailure => "identity_profile.io_failure",
            Kind::MalformedProfile => "identity_profile.malformed", Kind::UnsupportedVersion => "identity_profile.unsupported_version",
            Kind::IdentityMismatch => "identity_profile.identity_mismatch", Kind::ProfileAlreadyExists => "identity_profile.already_exists",
            Kind::RandomUnavailable => "identity_profile.random_unavailable", Kind::RollbackFailed => "identity_profile.rollback_failed",
        };
        self.record(FeedbackStage::IdentityProfileOpen, Err(code), elapsed_ms);
    }

    pub fn registry_error(&self, writing: bool, kind: yichen_identity::LocalIdentityRegistryErrorKind, elapsed_ms: u64) {
        use yichen_identity::LocalIdentityRegistryErrorKind as Kind;
        let code = match kind {
            Kind::InvalidRoot => "identity_registry.invalid_root", Kind::IoFailure => "identity_registry.io_failure",
            Kind::MalformedRegistry => "identity_registry.malformed", Kind::UnsupportedVersion => "identity_registry.unsupported_version",
            Kind::AccountConflict => "identity_registry.account_conflict", Kind::IdentityMismatch => "identity_registry.identity_mismatch",
            Kind::IdentityNotFound => "identity_registry.identity_not_found", Kind::CapacityExceeded => "identity_registry.capacity_exceeded",
            Kind::ConcurrentModification => "identity_registry.concurrent_modification",
            Kind::PreparedMutationMismatch => "identity_registry.prepared_mutation_mismatch", Kind::RecoveryFailed => "identity_registry.recovery_failed",
        };
        self.record(if writing { FeedbackStage::IdentityRegistryWrite } else { FeedbackStage::IdentityRegistryRead }, Err(code), elapsed_ms);
    }

    pub fn device_error(&self, writing: bool, kind: yichen_identity::DeviceRegistrationErrorKind, elapsed_ms: u64) {
        use yichen_identity::DeviceRegistrationErrorKind as Kind;
        let secret = matches!(kind, Kind::SecretMissing | Kind::SecretInvalid | Kind::SecretStoreUnavailable | Kind::SecretStoreResourceExhausted);
        let stage = match (writing, secret) {
            (true, true) => FeedbackStage::ProtectedSecretWrite, (false, true) => FeedbackStage::ProtectedSecretRead,
            (true, false) => FeedbackStage::DeviceRegistrationWrite, (false, false) => FeedbackStage::DeviceRegistrationRead,
        };
        let code = match kind {
            Kind::InvalidPath => "device.invalid_path", Kind::AlreadyRegistered => "device.already_registered",
            Kind::IoFailure => "device.io_failure", Kind::InvalidMetadata => "device.invalid_metadata",
            Kind::RegistrationMalformed => "device.registration_malformed", Kind::LicenseMalformed => "device.license_malformed",
            Kind::IdentityMismatch => "device.identity_mismatch", Kind::SignatureInvalid => "device.signature_invalid",
            Kind::SecretMissing => "device.secret_missing", Kind::SecretInvalid => "device.secret_invalid",
            Kind::SecretStoreUnavailable => "device.secret_store_unavailable", Kind::SecretStoreResourceExhausted => "device.secret_store_resource_exhausted",
            Kind::CryptoUnavailable => "device.crypto_unavailable", Kind::RollbackFailed => "device.rollback_failed",
        };
        self.record(stage, Err(code), elapsed_ms);
    }
}
