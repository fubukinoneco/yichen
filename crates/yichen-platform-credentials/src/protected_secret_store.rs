use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, SecretBytes,
};
use std::io::Write;

const SERVICE_NAME: &str = "yichen.protected.secret.v1";

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[derive(Clone, Copy)]
enum CredentialOperation {
    EntryBuild,
    ReplaceWrite,
    CreateRead,
    CreateWrite,
    LoadRead,
    Delete,
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl CredentialOperation {
    const fn code(self) -> &'static str {
        match self {
            Self::EntryBuild => "entry_build",
            Self::ReplaceWrite => "replace_write",
            Self::CreateRead => "create_read",
            Self::CreateWrite => "create_write",
            Self::LoadRead => "load_read",
            Self::Delete => "delete",
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn whitelisted_windows_code(error: &keyring::Error) -> Option<u32> {
    #[cfg(windows)]
    {
        let code = match error {
            keyring::Error::PlatformFailure(inner) | keyring::Error::NoStorageAccess(inner) =>
                inner.downcast_ref::<keyring::windows::Error>().map(|error| error.0),
            _ => None,
        };
        match code {
            Some(code @ (5 | 8 | 87 | 1004 | 1168 | 1312 | 2202)) => Some(code),
            _ => None,
        }
    }
    #[cfg(not(windows))]
    { let _ = error; None }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn backend_failure_diagnostic(operation: CredentialOperation, error: &keyring::Error) -> String {
    let kind = match error {
        keyring::Error::PlatformFailure(_) => "platform_failure",
        keyring::Error::NoStorageAccess(_) => "no_storage_access",
        keyring::Error::NoEntry => "no_entry",
        keyring::Error::BadEncoding(_) => "bad_encoding",
        keyring::Error::TooLong(_, _) => "too_long",
        keyring::Error::Invalid(_, _) => "invalid",
        keyring::Error::Ambiguous(_) => "ambiguous",
        _ => "other",
    };
    let code = whitelisted_windows_code(error).map_or_else(|| "other".to_owned(), |code| code.to_string());
    format!("YICHEN-PROTECTED-CREDENTIAL-FAILED stage={} kind={kind} windows_code={code}", operation.code())
}

pub struct SystemProtectedSecretStore {
    service: &'static str,
}

impl SystemProtectedSecretStore {
    #[must_use]
    pub const fn new() -> Self {
        Self { service: SERVICE_NAME }
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    fn entry(&self, reference: &ProtectedSecretRef) -> Result<keyring::Entry, ProtectedSecretStoreError> {
        // Use the concrete OS builder, never the process-wide mock/default override.
        #[cfg(target_os = "windows")]
        {
            let mut credential = keyring::windows::WinCredential::new_with_target(
                None, self.service, reference.as_str(),
            ).map_err(|error| self.backend_error(CredentialOperation::EntryBuild, error))?;
            // Generic identity is the original TargetName + Type, not these optional copies.
            // Redundant text can make CredWriteW return code 8 even with a valid target/blob.
            credential.username.clear();
            credential.comment.clear();
            Ok(keyring::Entry::new_with_credential(Box::new(credential)))
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            #[cfg(target_os = "macos")]
            let builder = keyring::macos::default_credential_builder();
            #[cfg(target_os = "linux")]
            let builder = keyring::secret_service::default_credential_builder();
            builder.build(None, self.service, reference.as_str())
                .map(keyring::Entry::new_with_credential)
                .map_err(|error| self.backend_error(CredentialOperation::EntryBuild, error))
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    fn backend_error(&self, operation: CredentialOperation, error: keyring::Error) -> ProtectedSecretStoreError {
        // Never format the backend error: some variants contain attributes, messages or bytes.
        let _ = writeln!(std::io::stderr().lock(), "{}", backend_failure_diagnostic(operation, &error));
        #[cfg(all(test, windows))]
        if self.service.starts_with("yichen.synthetic.credentials.") {
            let code = whitelisted_windows_code(&error).unwrap_or(0);
            let _ = writeln!(std::io::stderr().lock(), "credential_gate stage={} windows_code={code}", operation.code());
        }
        map_keyring_error(error)
    }

    /// Replace one runtime credential without deleting the previous value first.
    pub fn store_replace(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        { self.entry(reference)?.set_secret(secret.expose()).map_err(|error| self.backend_error(CredentialOperation::ReplaceWrite, error)) }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        { let _ = (reference, secret); Err(unavailable()) }
    }
}

impl Default for SystemProtectedSecretStore {
    fn default() -> Self { Self::new() }
}

impl ProtectedSecretStore for SystemProtectedSecretStore {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        {
            let entry = self.entry(reference)?;
            match entry.get_secret() {
                Ok(existing) => {
                    let _existing = SecretBytes::from_bytes(existing);
                    return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists));
                }
                Err(keyring::Error::NoEntry) => {}
                Err(error) => return Err(self.backend_error(CredentialOperation::CreateRead, error)),
            }
            #[cfg(all(windows, feature = "f14-real-thread-diagnostics"))]
            let written = crate::write_context_diagnostics::observe_create_write(|| entry.set_secret(secret.expose()));
            #[cfg(not(all(windows, feature = "f14-real-thread-diagnostics")))]
            let written = entry.set_secret(secret.expose());
            written.map_err(|error| self.backend_error(CredentialOperation::CreateWrite, error))
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        { let _ = (reference, secret); Err(unavailable()) }
    }

    fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        {
            let secret = self.entry(reference)?.get_secret().map_err(|error| self.backend_error(CredentialOperation::LoadRead, error))?;
            SecretBytes::from_bytes(secret).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        { let _ = reference; Err(unavailable()) }
    }

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        { self.entry(reference)?.delete_credential().map_err(|error| self.backend_error(CredentialOperation::Delete, error)) }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        { let _ = reference; Err(unavailable()) }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn unavailable() -> ProtectedSecretStoreError {
    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn map_keyring_error(error: keyring::Error) -> ProtectedSecretStoreError {
    let kind = match error {
        keyring::Error::NoEntry => ProtectedSecretStoreErrorKind::NotFound,
        keyring::Error::BadEncoding(bytes) => {
            let _secret = SecretBytes::from_bytes(bytes);
            ProtectedSecretStoreErrorKind::InvalidSecret
        }
        #[cfg(windows)]
        keyring::Error::PlatformFailure(error)
            if error.downcast_ref::<keyring::windows::Error>().is_some_and(|error| error.0 == 8) =>
        { ProtectedSecretStoreErrorKind::ResourceExhausted }
        _ => ProtectedSecretStoreErrorKind::Unavailable,
    };
    ProtectedSecretStoreError::new(kind)
}

#[cfg(all(test, any(target_os = "windows", target_os = "macos", target_os = "linux")))]
#[path = "tests.rs"]
mod tests;
