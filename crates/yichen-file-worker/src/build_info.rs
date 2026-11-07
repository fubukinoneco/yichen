use serde::{Deserialize, Serialize};

pub const FILE_WORKER_PROTOCOL_VERSION: u32 = 14;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileWorkerBuildInfo {
    pub protocol_version: u32,
    pub package_version: String,
    pub operating_system: String,
    pub architecture: String,
    pub pointer_width: u32,
    pub profile: String,
    pub worker_proof: bool,
    pub read_diagnostics: bool,
}
impl FileWorkerBuildInfo {
    pub fn current() -> Self {
        Self {
            protocol_version: FILE_WORKER_PROTOCOL_VERSION,
            package_version: env!("CARGO_PKG_VERSION").into(),
            operating_system: std::env::consts::OS.into(),
            architecture: std::env::consts::ARCH.into(),
            pointer_width: usize::BITS,
            profile: if cfg!(debug_assertions) { "debug" } else { "release" }.into(),
            worker_proof: cfg!(feature = "worker-proof"),
            read_diagnostics: cfg!(feature = "read-diagnostics"),
        }
    }
    pub fn matches_host(&self, production: bool) -> bool {
        self.protocol_version == FILE_WORKER_PROTOCOL_VERSION
            && self.package_version == env!("CARGO_PKG_VERSION")
            && self.operating_system == "windows"
            && self.architecture == std::env::consts::ARCH
            && self.pointer_width == usize::BITS
            && self.profile == if cfg!(debug_assertions) { "debug" } else { "release" }
            && (!production || (!self.worker_proof && !self.read_diagnostics))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn trusted_build_requires_exact_version_architecture_profile_and_no_instrumentation() {
        assert_eq!(FILE_WORKER_PROTOCOL_VERSION, 14);
        let mut valid = FileWorkerBuildInfo::current();
        valid.worker_proof = false;
        valid.read_diagnostics = false;
        assert!(valid.matches_host(true));
        let mut older = valid.clone();
        older.protocol_version = FILE_WORKER_PROTOCOL_VERSION - 1;
        assert!(!older.matches_host(true));
        for field in ["protocol", "package", "architecture", "profile", "proof", "diagnostics"] {
            let mut invalid = valid.clone();
            match field {
                "protocol" => invalid.protocol_version += 1,
                "package" => invalid.package_version.push_str(".unexpected"),
                "architecture" => invalid.architecture.push_str(".unexpected"),
                "profile" => invalid.profile = "unexpected".into(),
                "proof" => invalid.worker_proof = true,
                "diagnostics" => invalid.read_diagnostics = true,
                _ => unreachable!(),
            }
            assert!(!invalid.matches_host(true), "{field}");
        }
    }
}
