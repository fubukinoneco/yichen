use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MODE_SCHEMA_VERSION: u16 = 1;
const MODE_SLOT_A: &str = "runtime-mode.a.json";
const MODE_SLOT_B: &str = "runtime-mode.b.json";
const MAX_MODE_FILE_BYTES: u64 = 16_384;
static MODE_WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    Personal,
    Server,
    Hybrid,
}

impl RuntimeMode {
    #[must_use]
    pub const fn capabilities(self) -> RuntimeModeCapabilities {
        match self {
            Self::Personal => RuntimeModeCapabilities {
                desktop_workspace: true,
                personal_workspace: true,
                workspace_client: true,
                personal_device_service: true,
                personal_browser: true,
                personal_beichen: true,
                circle_service: false,
                member_registration: false,
                server_forum: false,
                service_gateway: false,
            },
            Self::Server => RuntimeModeCapabilities {
                desktop_workspace: true,
                personal_workspace: true,
                workspace_client: true,
                personal_device_service: true,
                personal_browser: true,
                personal_beichen: true,
                circle_service: true,
                member_registration: true,
                server_forum: true,
                service_gateway: true,
            },
            Self::Hybrid => RuntimeModeCapabilities {
                desktop_workspace: true,
                personal_workspace: true,
                workspace_client: true,
                personal_device_service: true,
                personal_browser: true,
                personal_beichen: true,
                circle_service: true,
                member_registration: true,
                server_forum: true,
                service_gateway: true,
            },
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Server => "server",
            Self::Hybrid => "hybrid",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeModeCapabilities {
    pub desktop_workspace: bool,
    pub personal_workspace: bool,
    pub workspace_client: bool,
    pub personal_device_service: bool,
    pub personal_browser: bool,
    pub personal_beichen: bool,
    pub circle_service: bool,
    pub member_registration: bool,
    pub server_forum: bool,
    pub service_gateway: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeModeSnapshot {
    mode: RuntimeMode,
    revision: u64,
}

impl RuntimeModeSnapshot {
    #[must_use]
    pub const fn mode(self) -> RuntimeMode {
        self.mode
    }

    #[must_use]
    pub const fn revision(self) -> u64 {
        self.revision
    }

    #[must_use]
    pub const fn capabilities(self) -> RuntimeModeCapabilities {
        self.mode.capabilities()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeModeChange {
    Changed(RuntimeModeSnapshot),
    Unchanged(RuntimeModeSnapshot),
}

pub struct RuntimeModeController {
    system_root: PathBuf,
    snapshot: RuntimeModeSnapshot,
}

impl RuntimeModeController {
    pub fn open(system_root: &Path) -> Result<Self, RuntimeModeError> {
        let system_root = canonical_directory(system_root)?;
        let snapshot = load_snapshot(&system_root)?;
        Ok(Self {
            system_root,
            snapshot,
        })
    }

    #[must_use]
    pub const fn snapshot(&self) -> RuntimeModeSnapshot {
        self.snapshot
    }

    pub fn change_mode(
        &mut self,
        mode: RuntimeMode,
    ) -> Result<RuntimeModeChange, RuntimeModeError> {
        if self.snapshot.mode == mode {
            return Ok(RuntimeModeChange::Unchanged(self.snapshot));
        }
        let revision = self
            .snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| RuntimeModeError::new(RuntimeModeErrorKind::RevisionOverflow))?;
        let next = RuntimeModeSnapshot { mode, revision };
        write_snapshot(&self.system_root, next)?;
        self.snapshot = next;
        Ok(RuntimeModeChange::Changed(next))
    }
}

#[derive(Serialize, Deserialize)]
struct RuntimeModeWire {
    schema_version: u16,
    revision: u64,
    mode: RuntimeMode,
    checksum: String,
}

fn load_snapshot(system_root: &Path) -> Result<RuntimeModeSnapshot, RuntimeModeError> {
    let mut valid = Vec::new();
    let mut invalid_count = 0_u8;
    for slot in [MODE_SLOT_A, MODE_SLOT_B] {
        match read_slot(&system_root.join(slot)) {
            Ok(Some(snapshot)) => valid.push(snapshot),
            Ok(None) => {}
            Err(_) => invalid_count += 1,
        }
    }
    if valid.is_empty() {
        if invalid_count > 0 {
            return Err(RuntimeModeError::new(
                RuntimeModeErrorKind::CorruptConfiguration,
            ));
        }
        return Ok(RuntimeModeSnapshot {
            mode: RuntimeMode::Personal,
            revision: 0,
        });
    }
    valid.sort_unstable_by_key(|snapshot| snapshot.revision);
    if valid.len() == 2 && valid[0].revision == valid[1].revision && valid[0].mode != valid[1].mode
    {
        return Err(RuntimeModeError::new(
            RuntimeModeErrorKind::CorruptConfiguration,
        ));
    }
    valid
        .last()
        .copied()
        .ok_or_else(|| RuntimeModeError::new(RuntimeModeErrorKind::CorruptConfiguration))
}

fn read_slot(path: &Path) -> Result<Option<RuntimeModeSnapshot>, RuntimeModeError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(RuntimeModeError::new(RuntimeModeErrorKind::IoFailure)),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > MAX_MODE_FILE_BYTES
    {
        return Err(RuntimeModeError::new(
            RuntimeModeErrorKind::CorruptConfiguration,
        ));
    }
    let bytes =
        fs::read(path).map_err(|_| RuntimeModeError::new(RuntimeModeErrorKind::IoFailure))?;
    let wire: RuntimeModeWire = serde_json::from_slice(&bytes)
        .map_err(|_| RuntimeModeError::new(RuntimeModeErrorKind::CorruptConfiguration))?;
    if wire.schema_version != MODE_SCHEMA_VERSION {
        return Err(RuntimeModeError::new(
            RuntimeModeErrorKind::UnsupportedVersion,
        ));
    }
    if wire.checksum != checksum(wire.revision, wire.mode) {
        return Err(RuntimeModeError::new(
            RuntimeModeErrorKind::CorruptConfiguration,
        ));
    }
    Ok(Some(RuntimeModeSnapshot {
        mode: wire.mode,
        revision: wire.revision,
    }))
}

fn write_snapshot(
    system_root: &Path,
    snapshot: RuntimeModeSnapshot,
) -> Result<(), RuntimeModeError> {
    let slot = if snapshot.revision % 2 == 1 {
        MODE_SLOT_A
    } else {
        MODE_SLOT_B
    };
    let target = system_root.join(slot);
    let wire = RuntimeModeWire {
        schema_version: MODE_SCHEMA_VERSION,
        revision: snapshot.revision,
        mode: snapshot.mode,
        checksum: checksum(snapshot.revision, snapshot.mode),
    };
    let bytes = serde_json::to_vec(&wire)
        .map_err(|_| RuntimeModeError::new(RuntimeModeErrorKind::IoFailure))?;
    let sequence = MODE_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = system_root.join(format!(
        ".runtime-mode-{}-{sequence}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| RuntimeModeError::new(RuntimeModeErrorKind::IoFailure))?;
    if file
        .write_all(&bytes)
        .and_then(|()| file.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(&temporary);
        return Err(RuntimeModeError::new(RuntimeModeErrorKind::IoFailure));
    }
    if target.exists() && fs::remove_file(&target).is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(RuntimeModeError::new(RuntimeModeErrorKind::IoFailure));
    }
    if fs::rename(&temporary, &target).is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(RuntimeModeError::new(RuntimeModeErrorKind::IoFailure));
    }
    Ok(())
}

fn checksum(revision: u64, mode: RuntimeMode) -> String {
    let mut digest = Sha256::new();
    digest.update(b"yichen.runtime.mode.v1\0");
    digest.update(revision.to_le_bytes());
    digest.update(mode.as_str().as_bytes());
    format!("{:x}", digest.finalize())
}

fn canonical_directory(path: &Path) -> Result<PathBuf, RuntimeModeError> {
    if !path.is_absolute() || !path.is_dir() {
        return Err(RuntimeModeError::new(RuntimeModeErrorKind::InvalidRoot));
    }
    path.canonicalize()
        .map_err(|_| RuntimeModeError::new(RuntimeModeErrorKind::IoFailure))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeModeErrorKind {
    InvalidRoot,
    IoFailure,
    CorruptConfiguration,
    UnsupportedVersion,
    RevisionOverflow,
}

pub struct RuntimeModeError {
    kind: RuntimeModeErrorKind,
}

impl RuntimeModeError {
    const fn new(kind: RuntimeModeErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> RuntimeModeErrorKind {
        self.kind
    }
}

impl fmt::Debug for RuntimeModeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeModeError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for RuntimeModeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "runtime mode operation failed: {:?}", self.kind)
    }
}

impl Error for RuntimeModeError {}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-runtime-mode-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create mode root");
            Self(path.canonicalize().expect("canonical mode root"))
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove mode root");
        }
    }

    #[test]
    fn default_mode_is_personal_without_creating_configuration() {
        let root = TestRoot::new();
        let controller = RuntimeModeController::open(&root.0).expect("mode controller");

        assert_eq!(controller.snapshot().mode(), RuntimeMode::Personal);
        assert_eq!(controller.snapshot().revision(), 0);
        assert_eq!(fs::read_dir(&root.0).expect("mode root").count(), 0);
    }

    #[test]
    fn server_mode_temporarily_keeps_personal_capabilities_available() {
        let personal = RuntimeMode::Personal.capabilities();
        assert!(personal.desktop_workspace);
        assert!(personal.personal_workspace);
        assert!(personal.workspace_client);
        assert!(personal.personal_device_service);
        assert!(!personal.circle_service);
        assert!(!personal.server_forum);

        let server = RuntimeMode::Server.capabilities();
        assert!(server.desktop_workspace);
        assert!(server.personal_workspace);
        assert!(server.workspace_client);
        assert!(server.personal_device_service);
        assert!(server.personal_browser);
        assert!(server.personal_beichen);
        assert!(server.circle_service);
        assert!(server.server_forum);

        let hybrid = RuntimeMode::Hybrid.capabilities();
        assert_eq!(server, hybrid);
    }

    #[test]
    fn transitions_persist_and_same_mode_is_not_rewritten() {
        let root = TestRoot::new();
        let mut controller = RuntimeModeController::open(&root.0).expect("mode controller");
        let RuntimeModeChange::Changed(server) = controller
            .change_mode(RuntimeMode::Server)
            .expect("server mode")
        else {
            panic!("mode must change");
        };
        assert_eq!(server.revision(), 1);
        let RuntimeModeChange::Unchanged(same) = controller
            .change_mode(RuntimeMode::Server)
            .expect("same mode")
        else {
            panic!("same mode must not rewrite");
        };
        assert_eq!(same.revision(), 1);
        controller
            .change_mode(RuntimeMode::Hybrid)
            .expect("hybrid mode");

        let reopened = RuntimeModeController::open(&root.0).expect("reopen mode");
        assert_eq!(reopened.snapshot().mode(), RuntimeMode::Hybrid);
        assert_eq!(reopened.snapshot().revision(), 2);
    }

    #[test]
    fn corrupt_inactive_slot_does_not_replace_last_valid_mode() {
        let root = TestRoot::new();
        let mut controller = RuntimeModeController::open(&root.0).expect("mode controller");
        controller
            .change_mode(RuntimeMode::Server)
            .expect("server mode");
        fs::write(root.0.join(MODE_SLOT_B), b"corrupt inactive slot")
            .expect("corrupt inactive slot");

        let reopened = RuntimeModeController::open(&root.0).expect("recover valid slot");
        assert_eq!(reopened.snapshot().mode(), RuntimeMode::Server);
        assert_eq!(reopened.snapshot().revision(), 1);
    }

    #[test]
    fn corrupt_only_slot_blocks_silent_default_reset() {
        let root = TestRoot::new();
        fs::write(root.0.join(MODE_SLOT_A), b"corrupt only slot").expect("corrupt slot");

        let Err(error) = RuntimeModeController::open(&root.0) else {
            panic!("corrupt mode must fail");
        };
        assert_eq!(error.kind(), RuntimeModeErrorKind::CorruptConfiguration);
    }
}
