#![forbid(unsafe_code)]

mod protected_secret_store;
#[cfg(all(windows, feature = "f14-real-thread-diagnostics"))]
mod write_context_diagnostics;

pub use protected_secret_store::SystemProtectedSecretStore;

// Preserve the full desktop's original type and constructor on Windows.
#[cfg(windows)]
pub use protected_secret_store::SystemProtectedSecretStore as WindowsProtectedSecretStore;
