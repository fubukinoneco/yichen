//! Owner-scoped storage for the optional Baidu Baike AppBuilder API key.
//!
//! The key is kept exclusively in Windows Credential Manager. Public commands
//! expose only whether a valid key is configured; the key itself never enters a
//! response, diagnostic, or log message.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::State;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, Retryability, TraceContext,
};
use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, SecretBytes,
};
use yichen_platform_windows::WindowsProtectedSecretStore;

use crate::auth::DesktopIdentityState;
use crate::resource_manager::{
    authentication_required, failed, identity_unavailable, validate_request,
};

pub(crate) const RESOURCE_STAGE2_BAIDU_BAIKE_CREDENTIAL_STATUS_COMMAND: &str =
    "resource.stage2.baidu_baike_credential.status";
pub(crate) const RESOURCE_STAGE2_BAIDU_BAIKE_CREDENTIAL_SAVE_COMMAND: &str =
    "resource.stage2.baidu_baike_credential.save";
pub(crate) const RESOURCE_STAGE2_BAIDU_BAIKE_CREDENTIAL_DELETE_COMMAND: &str =
    "resource.stage2.baidu_baike_credential.delete";

const CREDENTIAL_REFERENCE_PREFIX: &str = "resource.stage2.baidu.baike";
const CREDENTIAL_INVALID: &str = "resource.stage2.baidu_baike_credential_invalid";
const CREDENTIAL_STORE_UNAVAILABLE: &str =
    "resource.stage2.baidu_baike_credential_store_unavailable";
const MAX_API_KEY_BYTES: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ResourceStage2BaiduBaikeCredentialStatus {
    pub configured: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceStage2BaiduBaikeCredentialStatusRequest {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceStage2BaiduBaikeCredentialSaveRequest {
    pub api_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceStage2BaiduBaikeCredentialDeleteRequest {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CredentialError {
    Invalid,
    StoreUnavailable,
}

trait BaiduBaikeCredentialStore {
    fn load_secret(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError>;

    fn replace_secret(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError>;

    fn delete_secret(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<(), ProtectedSecretStoreError>;
}

impl BaiduBaikeCredentialStore for WindowsProtectedSecretStore {
    fn load_secret(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError> {
        ProtectedSecretStore::load(self, reference)
    }

    fn replace_secret(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        self.store_replace(reference, secret)
    }

    fn delete_secret(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<(), ProtectedSecretStoreError> {
        ProtectedSecretStore::delete(self, reference)
    }
}

/// Loads the current authenticated person's key for the Stage 2 host gateway.
/// A missing, malformed, or currently inaccessible credential is deliberately
/// indistinguishable here so a stale Baidu tool call can return an ordinary
/// unavailable result rather than aborting its containing LLM run.
pub(crate) fn load_baidu_baike_api_key_for_owner(owner_id: &str) -> Option<SecretBytes> {
    let store = WindowsProtectedSecretStore::new();
    load_api_key_with_store(&store, owner_id).ok().flatten()
}

/// This exposure predicate intentionally fails closed. A storage outage must
/// not expose a credential-dependent tool that cannot be served safely.
pub(crate) fn baidu_baike_credential_configured_for_owner(owner_id: &str) -> bool {
    load_baidu_baike_api_key_for_owner(owner_id).is_some()
}

#[tauri::command]
pub(crate) fn resource_stage2_baidu_baike_credential_status(
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ResourceStage2BaiduBaikeCredentialStatusRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage2BaiduBaikeCredentialStatus>, &'static str> {
    let trace = validate_request(
        &request,
        RESOURCE_STAGE2_BAIDU_BAIKE_CREDENTIAL_STATUS_COMMAND,
    )?;
    let command_id = request.command_id;
    let owner_id = match identity.authenticated_person_id() {
        Ok(Some(owner_id)) => owner_id,
        Ok(None) => return authentication_required(trace, command_id),
        Err(_) => return identity_unavailable(trace, command_id),
    };
    let store = WindowsProtectedSecretStore::new();
    let configured = match credential_configured_with_store(&store, &owner_id) {
        Ok(configured) => configured,
        Err(error) => return credential_failure(trace, command_id, error),
    };
    CommandResponseEnvelope::succeeded(
        trace,
        command_id,
        ResourceStage2BaiduBaikeCredentialStatus { configured },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn resource_stage2_baidu_baike_credential_save(
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ResourceStage2BaiduBaikeCredentialSaveRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage2BaiduBaikeCredentialStatus>, &'static str> {
    let trace = validate_request(
        &request,
        RESOURCE_STAGE2_BAIDU_BAIKE_CREDENTIAL_SAVE_COMMAND,
    )?;
    let command_id = request.command_id;
    let owner_id = match identity.authenticated_person_id() {
        Ok(Some(owner_id)) => owner_id,
        Ok(None) => return authentication_required(trace, command_id),
        Err(_) => return identity_unavailable(trace, command_id),
    };
    let store = WindowsProtectedSecretStore::new();
    if let Err(error) = save_api_key_with_store(&store, &owner_id, request.payload.api_key) {
        return credential_failure(trace, command_id, error);
    }
    CommandResponseEnvelope::succeeded(
        trace,
        command_id,
        ResourceStage2BaiduBaikeCredentialStatus { configured: true },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn resource_stage2_baidu_baike_credential_delete(
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ResourceStage2BaiduBaikeCredentialDeleteRequest>,
) -> Result<CommandResponseEnvelope<ResourceStage2BaiduBaikeCredentialStatus>, &'static str> {
    let trace = validate_request(
        &request,
        RESOURCE_STAGE2_BAIDU_BAIKE_CREDENTIAL_DELETE_COMMAND,
    )?;
    let command_id = request.command_id;
    let owner_id = match identity.authenticated_person_id() {
        Ok(Some(owner_id)) => owner_id,
        Ok(None) => return authentication_required(trace, command_id),
        Err(_) => return identity_unavailable(trace, command_id),
    };
    let store = WindowsProtectedSecretStore::new();
    if let Err(error) = delete_api_key_with_store(&store, &owner_id) {
        return credential_failure(trace, command_id, error);
    }
    CommandResponseEnvelope::succeeded(
        trace,
        command_id,
        ResourceStage2BaiduBaikeCredentialStatus { configured: false },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn credential_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: CredentialError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    match error {
        CredentialError::Invalid => failed(
            trace,
            command_id,
            CREDENTIAL_INVALID,
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        CredentialError::StoreUnavailable => failed(
            trace,
            command_id,
            CREDENTIAL_STORE_UNAVAILABLE,
            ErrorCategory::DependencyUnavailable,
            Retryability::AfterCondition,
        ),
    }
}

fn credential_reference_for_owner(owner_id: &str) -> Result<ProtectedSecretRef, CredentialError> {
    if owner_id.is_empty()
        || owner_id.len() > 128
        || !owner_id.is_ascii()
        || owner_id.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(CredentialError::Invalid);
    }
    let owner_digest = Sha256::digest(owner_id.as_bytes());
    ProtectedSecretRef::new(format!("{CREDENTIAL_REFERENCE_PREFIX}.{owner_digest:x}"))
        .map_err(|_| CredentialError::Invalid)
}

fn api_key_is_valid(value: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= MAX_API_KEY_BYTES
        && value.iter().all(|byte| (0x21..=0x7e).contains(byte))
}

fn load_api_key_with_store<S: BaiduBaikeCredentialStore>(
    store: &S,
    owner_id: &str,
) -> Result<Option<SecretBytes>, CredentialError> {
    let reference = credential_reference_for_owner(owner_id)?;
    match store.load_secret(&reference) {
        Ok(secret) if api_key_is_valid(secret.expose()) => Ok(Some(secret)),
        Ok(_) => Err(CredentialError::Invalid),
        Err(error) => match error.kind() {
            ProtectedSecretStoreErrorKind::NotFound => Ok(None),
            ProtectedSecretStoreErrorKind::InvalidSecret => Err(CredentialError::Invalid),
            ProtectedSecretStoreErrorKind::AlreadyExists
            | ProtectedSecretStoreErrorKind::ResourceExhausted
            | ProtectedSecretStoreErrorKind::Unavailable => Err(CredentialError::StoreUnavailable),
        },
    }
}

fn credential_configured_with_store<S: BaiduBaikeCredentialStore>(
    store: &S,
    owner_id: &str,
) -> Result<bool, CredentialError> {
    Ok(load_api_key_with_store(store, owner_id)?.is_some())
}

fn save_api_key_with_store<S: BaiduBaikeCredentialStore>(
    store: &S,
    owner_id: &str,
    api_key: String,
) -> Result<(), CredentialError> {
    let reference = credential_reference_for_owner(owner_id)?;
    let bytes = api_key.into_bytes();
    if !api_key_is_valid(&bytes) {
        return Err(CredentialError::Invalid);
    }
    let secret = SecretBytes::from_bytes(bytes).map_err(|_| CredentialError::Invalid)?;
    store
        .replace_secret(&reference, &secret)
        .map_err(|_| CredentialError::StoreUnavailable)
}

fn delete_api_key_with_store<S: BaiduBaikeCredentialStore>(
    store: &S,
    owner_id: &str,
) -> Result<(), CredentialError> {
    let reference = credential_reference_for_owner(owner_id)?;
    match store.delete_secret(&reference) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(()),
        Err(_) => Err(CredentialError::StoreUnavailable),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct MemoryCredentialStore {
        secret: Mutex<Option<Vec<u8>>>,
    }

    impl MemoryCredentialStore {
        fn with_secret(secret: Vec<u8>) -> Self {
            Self {
                secret: Mutex::new(Some(secret)),
            }
        }
    }

    impl BaiduBaikeCredentialStore for MemoryCredentialStore {
        fn load_secret(
            &self,
            _reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let value = self
                .secret
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .clone()
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })?;
            SecretBytes::from_bytes(value).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn replace_secret(
            &self,
            _reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            *self.secret.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })? = Some(secret.expose().to_vec());
            Ok(())
        }

        fn delete_secret(
            &self,
            _reference: &ProtectedSecretRef,
        ) -> Result<(), ProtectedSecretStoreError> {
            *self.secret.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })? = None;
            Ok(())
        }
    }

    #[test]
    fn credential_reference_is_stable_owner_scoped_and_nonreversible() {
        let first = credential_reference_for_owner("owner-alpha").expect("first reference");
        let repeated = credential_reference_for_owner("owner-alpha").expect("repeat reference");
        let second = credential_reference_for_owner("owner-beta").expect("second reference");

        assert_eq!(first.as_str(), repeated.as_str());
        assert_ne!(first.as_str(), second.as_str());
        assert!(!first.as_str().contains("owner-alpha"));
    }

    #[test]
    fn memory_store_round_trip_reports_only_configuration_state() {
        let store = MemoryCredentialStore::default();
        assert!(!credential_configured_with_store(&store, "owner-1").expect("initial status"));

        save_api_key_with_store(&store, "owner-1", "test-token.123_ABC".to_owned())
            .expect("save test key");
        assert!(credential_configured_with_store(&store, "owner-1").expect("configured status"));

        delete_api_key_with_store(&store, "owner-1").expect("delete test key");
        assert!(!credential_configured_with_store(&store, "owner-1").expect("deleted status"));
        assert_eq!(
            serde_json::to_value(ResourceStage2BaiduBaikeCredentialStatus { configured: true })
                .expect("serialize status"),
            serde_json::json!({"configured": true})
        );
    }

    #[test]
    fn key_validation_rejects_unbounded_or_non_header_safe_values() {
        let store = MemoryCredentialStore::default();
        for invalid in [
            "",
            " leading",
            "trailing ",
            "contains space",
            "line\nbreak",
            "\u{4e2d}\u{6587}",
        ] {
            assert_eq!(
                save_api_key_with_store(&store, "owner-1", invalid.to_owned()),
                Err(CredentialError::Invalid)
            );
        }
        assert_eq!(
            save_api_key_with_store(&store, "owner-1", "a".repeat(MAX_API_KEY_BYTES + 1)),
            Err(CredentialError::Invalid)
        );
    }

    #[test]
    fn malformed_stored_key_fails_closed() {
        let store = MemoryCredentialStore::with_secret(vec![0xff]);
        assert_eq!(
            credential_configured_with_store(&store, "owner-1"),
            Err(CredentialError::Invalid)
        );
    }
}
