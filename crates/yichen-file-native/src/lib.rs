//! Audited Windows handle boundary. No member IDs, permissions, SQL or wire paths.
//! Non-Windows hosts are deliberately unsupported, not path-based fallbacks.
use std::ffi::OsStr;
mod read_diagnostics;
#[cfg(feature = "read-diagnostics")]
pub use read_diagnostics::{NativeReadObservation, observe_native_reads};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeError {
    InvalidName,
    Unavailable,
    /// Required fixed-width network identity API is unsupported, not a mismatch.
    SourceUnsupported,
    /// The current Windows network source/mapping query failed, not worker status.
    SourceUnavailable,
    Conflict,
    NotFound,
    AccessDenied,
    EffectUncertain,
    UnsafeObject,
    UnsupportedIdentityProfile,
    VersionConflict,
    LimitExceeded,
}
impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "native_file.{self:?}")
    }
}
impl std::error::Error for NativeError {}

/// New user-supplied names only. Existing names remain raw OS names internally.
pub fn validate_new_name(name: &str) -> Result<(), NativeError> {
    if name.is_empty()
        || name.encode_utf16().count() > 255
        || name == "."
        || name == ".."
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c <= '\u{1f}' || "<>:\"/\\|?*".contains(c))
    {
        return Err(NativeError::InvalidName);
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{00b9}"
                    | "\u{00b2}"
                    | "\u{00b3}"
            )
        })
    });
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered_device
    {
        return Err(NativeError::InvalidName);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsIdentityScheme {
    WindowsFileId128,
    WindowsFileIndex64,
}

/// Width is part of identity; an index64 is never padded into an ID128.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsFileIdentity {
    WindowsFileId128 { volume: u64, file_id: [u8; 16] },
    WindowsFileIndex64 { volume: u32, file_index: u64 },
}
pub type ObjectIdentity = WindowsFileIdentity;

impl WindowsFileIdentity {
    pub fn scheme(self) -> WindowsIdentityScheme {
        match self {
            Self::WindowsFileId128 { .. } => WindowsIdentityScheme::WindowsFileId128,
            Self::WindowsFileIndex64 { .. } => WindowsIdentityScheme::WindowsFileIndex64,
        }
    }

    pub fn volume(self) -> u64 {
        match self {
            Self::WindowsFileId128 { volume, .. } => volume,
            Self::WindowsFileIndex64 { volume, .. } => u64::from(volume),
        }
    }

    pub fn id128_parts(self) -> Option<(u64, [u8; 16])> {
        match self {
            Self::WindowsFileId128 { volume, file_id } => Some((volume, file_id)),
            Self::WindowsFileIndex64 { .. } => None,
        }
    }

    fn nonzero(self) -> bool {
        match self {
            Self::WindowsFileId128 { volume, file_id } => volume != 0 && file_id != [0; 16],
            Self::WindowsFileIndex64 { volume, file_index } => volume != 0 && file_index != 0,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectSnapshot {
    pub identity: ObjectIdentity,
    pub directory: bool,
    pub length: u64,
    pub creation_time: i64,
    pub last_write_time: i64,
    pub change_time: i64,
    pub attributes: u32,
}

/// Finite network directory observations, not retained child capabilities.
pub const OBSERVED_LIST_PAGE_LIMIT: usize = 128;

#[cfg(windows)]
mod windows;
#[cfg(all(windows, feature = "read-diagnostics"))]
pub use windows::DiagnosticDisplayRecord;
#[cfg(windows)]
pub use windows::{
    ConnectedRoot, LogicalDrive, NativeConnectedRootIdentityEvidence, NativeDirectory, NativeDomainOwnerLease,
    NativeEntry, NativeFile, NativePrivateDirectory, NativePrivateLibraryTarget, NativePrivateControlSecurity,
    NativePrivateCopyDirectory,
    NativeOwnedStaging, NativeStagedFileWriter, PrivateStagingFile, WindowsApiEvidence, WindowsContinuityProfile,
    WindowsDirectoryIdentityProof, WindowsHandleIdentityEvidence, WindowsObjectMetadata,
    WindowsAvailableSpace, WindowsCapacityNamespace,
    WindowsRemoteProtocolEvidence, WindowsRootContinuityEvidence, WindowsRouteKind,
    WindowsSourceProvider, WindowsVolumeEvidence, discover_connected_roots, discover_logical_drives, resolve_logical_drive,
    equivalent_existing_names,
    NativeOverwrite, OverwriteInfo, OverwritePhase, OverwriteStep, NewFilePublication,
    NativeFixedWebView2ReadExecuteGrant,
    Windows11X64SupportError, require_windows_11_x64,
    NativeCopiedSecurity, NativeCopySecurity, NativeCopySecurityError, NativeCopySourceDifference,
    NativePurgeCursor, NativePurgeEntry, NativePurgePage, NativePurgeRefusal, NativePurgeRemoval, PURGE_PAGE_LIMIT,
    NativeDisplayCursor, NativeMemberNameSnapshot, DISPLAY_LIST_PAGE_LIMIT, DISPLAY_SCAN_LIMIT,
    DISPLAY_SNAPSHOT_BYTE_LIMIT, DISPLAY_METADATA_POOL_BYTE_LIMIT,
    MoveDirectoryMetadata, MoveDirectoryStageProof, MoveFileExtendedAttribute, MoveFileMetadata, MoveFileMetadataCheck, MoveFilePublicationProof,
    MoveFileRetirementProof, MoveFileStageMetadataProof, MoveFileStream, NativeMoveFilePublicationReady,
    NativeMoveFileSource, NativeMoveFileStage,
};

/// Do not turn lossy display text back into an operational OS name.
pub fn display_name(name: &OsStr) -> String {
    name.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn display_cursor_exports_preserve_the_native_and_worker_budgets() {
        let _open: fn(&NativeDirectory) -> Result<NativeDisplayCursor, NativeError> = NativeDirectory::open_display_cursor;
        assert_eq!(DISPLAY_LIST_PAGE_LIMIT, 64);
        assert_eq!(DISPLAY_SCAN_LIMIT, 65_536);
        assert_eq!(DISPLAY_SNAPSHOT_BYTE_LIMIT, 32 * 1024 * 1024);
        assert_eq!(DISPLAY_METADATA_POOL_BYTE_LIMIT, 128 * 1024 * 1024);
    }
    #[test]
    fn new_names_reject_aliases_and_superscript_devices() {
        for name in [
            "../x",
            "C:x",
            "a:b",
            "a\\b",
            ".",
            "..",
            "NUL.txt",
            "COM1",
            "LPT\u{00b2}.dat",
            "a.",
            "a ",
        ] {
            assert!(validate_new_name(name).is_err(), "{name}");
        }
        for name in ["report.txt", "\u{4e2d}\u{6587}.txt", "COM10", "normal file"] {
            assert!(validate_new_name(name).is_ok(), "{name}");
        }
    }
}
