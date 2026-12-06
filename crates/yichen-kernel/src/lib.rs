#![forbid(unsafe_code)]

/// Stable package name exposed to build and health-reporting adapters.
pub const KERNEL_CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Build version supplied by the workspace package metadata.
pub const KERNEL_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::{KERNEL_CRATE_NAME, KERNEL_VERSION};

    #[test]
    fn build_identity_matches_workspace_metadata() {
        assert_eq!(KERNEL_CRATE_NAME, "yichen-kernel");
        assert_eq!(KERNEL_VERSION, "0.2.1");
    }
}
