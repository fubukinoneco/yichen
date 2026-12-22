use crate::wire::{Continuity, Error, Identity, Root, Scheme, Snapshot};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const VERSION: u32 = crate::FILE_WORKER_PROTOCOL_VERSION;
pub(crate) const READ_SLOTS: usize = 2;
pub(crate) const READ_QUEUE: usize = 4;
pub(crate) const CAP_LIMIT: usize = 2048;
pub(crate) const BATCH_LIMIT: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Kind {
    Directory,
    MoveDirectoryStage,
    PrivateDirectory,
    File,
    MoveFileSource,
    MoveFileStage,
    MoveFilePublicationReady,
    OwnedStaging,
    Overwrite,
    PurgeCursor,
    DisplayCursor,
    MemberNameSnapshot,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ViewKey {
    pub id: u64,
    pub epoch: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cap {
    pub generation: String,
    pub source: String,
    pub root: String,
    pub id: u64,
    pub kind: Kind,
}
impl Cap {
    pub fn validate(&self, generation: &str, source: &str) -> bool {
        self.generation == generation && self.source == source && self.id != 0 && key(&self.root)
    }
}
pub(crate) fn key(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(crate) fn root_key(root: &Root) -> String {
    let mut digest = Sha256::new();
    for value in [&root.path, &root.source] {
        digest.update((value.len() as u64).to_le_bytes());
        for c in value {
            digest.update(c.to_le_bytes());
        }
    }
    digest.update([u8::from(root.network)]);
    format!("{:x}", digest.finalize())
}
pub(crate) fn root_slow(root: &Root) -> bool {
    root.network
        || !matches!(std::path::PathBuf::from(crate::wire::os(&root.path)).components().next(),
        Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Discover,
    LogicalDrives,
    ResolveDrive { letter: u8 },
    OpenRoot {
        root: Root,
        expected: Option<Scheme>,
    },
    Snapshot {
        cap: Cap,
    },
    Continuity {
        cap: Cap,
    },
    AvailableSpace { cap: Cap },
    OpenDirectory {
        cap: Cap,
        name: Vec<u16>,
    },
    OpenFile {
        cap: Cap,
        name: Vec<u16>,
        movable: bool,
    },
    List {
        cap: Cap,
        skip: usize,
        limit: usize,
    },
    ListObserved {
        cap: Cap,
        skip: usize,
        limit: usize,
    },
    OpenDisplayCursor { cap: Cap },
    NextDisplayPage { cap: Cap, limit: usize },
    CaptureMemberNames { cap: Cap, start: usize },
    ReadMemberNames { cap: Cap, directory: Cap, offset: usize, limit: usize },
    Metadata {
        cap: Cap,
        names: Vec<Vec<u16>>,
    },
    CreateDirectory {
        cap: Cap,
        name: String,
    },
    CreateFile {
        cap: Cap,
        name: String,
    },
    CreatePrivate {
        cap: Cap,
        name: String,
    },
    OpenPrivate {
        cap: Cap,
        name: Vec<u16>,
        expected: Identity,
    },
    CreateStaging {
        cap: Cap,
        name: String,
    },
    OpenStaging {
        cap: Cap,
        name: Vec<u16>,
    },
    OpenOwnedStaging {
        cap: Cap,
        name: Vec<u16>,
        expected: Identity,
        birth: i64,
        max_bytes: u64,
    },
    ConsumeLiveOwnedStaging { cap: Cap, file: Cap, name: Vec<u16>, expected: Snapshot, max_bytes: u64 },
    RemoveOwnedStaging { cap: Cap },
    Receive {
        cap: Cap,
        file: Cap,
        name: String,
    },
    ReceiveDirectory { cap: Cap, parent: Cap, name: Vec<u16>, expected: Snapshot, recycle_name: String },
    RestoreDirectory { cap: Cap, parent: Cap, recycle_name: Vec<u16>, expected: Snapshot, new_name: String },
    RestoreFile { cap: Cap, parent: Cap, recycle_name: Vec<u16>, expected: Snapshot, new_name: String },
    PurgeSnapshot { cap: Cap, name: Vec<u16>, expected: Snapshot },
    OpenPurgeCursor { cap: Cap, name: Vec<u16>, expected: Snapshot, relative: Vec<crate::purge_wire::Entry> },
    NextPurgePage { cap: Cap, limit: usize },
    PurgeEntry { cap: Cap, name: Vec<u16>, expected: Snapshot, relative: Vec<crate::purge_wire::Entry> },
    Read {
        cap: Cap,
        expected: Snapshot,
        offset: u64,
        length: u32,
    },
    Write {
        cap: Cap,
        offset: u64,
    },
    Sync {
        cap: Cap,
    },
    Rename {
        cap: Cap,
        parent: Cap,
        name: String,
    },
    PublishNewFile { cap: Cap, parent: Cap, name: String, expected_stage: Snapshot },
    RenameDirectory { cap: Cap, name: Vec<u16>, expected: Snapshot, new_name: String },
    MoveDirectory { cap: Cap, parent: Cap, name: Vec<u16>, expected: Snapshot, new_name: String },
    PreserveSecurity {
        cap: Cap,
        source_file: Cap,
    },
    BeginOverwrite {
        cap: Cap, parent: Cap, stage: Cap, name: Vec<u16>, expected: Snapshot,
        expected_original: [u8; 32], expected_stage: Snapshot, expected_new: [u8; 32],
        backup_name: String, max_backup_bytes: u64,
    },
    OverwriteInfo { cap: Cap },
    OverwriteStep { cap: Cap, step: crate::overwrite_wire::Step },
    RetireOverwriteBackup { cap: Cap },
    OpenMoveFileSource { cap: Cap, name: Vec<u16>, expected: Snapshot, max_bytes: u64 },
    ReopenMoveFileSource { cap: Cap, name: Vec<u16>, digest: [u8; 32], max_bytes: u64 },
    MoveFileSourceMetadata { cap: Cap },
    VerifyMoveFileSource { cap: Cap, digest: [u8; 32] },
    ReadMoveFileSource { cap: Cap, digest: [u8; 32], offset: u64, length: u32 },
    RetireMoveFileSource { cap: Cap, private: Cap, name: String, digest: [u8; 32] },
    PrepareMoveFileStage { cap: Cap, file: Cap, name: Vec<u16>, expected: Snapshot, digest: [u8; 32], max_bytes: u64 },
    ReopenMoveFileStage { cap: Cap, file: Cap, name: Vec<u16>, original: Snapshot, digest: [u8; 32], max_bytes: u64 },
    ReadMoveFileStage { cap: Cap, digest: [u8; 32], offset: u64, length: u32 },
    WriteMoveFileStage { cap: Cap, digest: [u8; 32], offset: u64 },
    ApplyMoveFileMetadata { cap: Cap, digest: [u8; 32] },
    ReopenMoveFileReady { cap: Cap, name: Vec<u16>, proof: crate::move_file_streams::StageProof, digest: [u8; 32], max_bytes: u64 },
    MoveFileReadyProof { cap: Cap },
    PublishMoveFileReady { cap: Cap, parent: Cap, name: String, digest: [u8; 32] },
    MoveDirectoryMetadata { cap: Cap },
    ApplyMoveDirectoryMetadata { cap: Cap, expected: Snapshot, digest: [u8; 32] },
    CreateMoveDirectoryStage { cap: Cap, parent: Cap, name: String },
    OpenMoveDirectory { cap: Cap, name: Vec<u16>, expected: Snapshot, stage: bool },
    PublishMoveDirectoryStage { cap: Cap, parent: Cap, stage_name: Vec<u16>, expected: Snapshot,
        name: String, parent_dacl_sha256: [u8; 32] },
    #[cfg(feature = "worker-proof")]
    ProofReadDelay {
        cap: Cap,
        delay_ms: u64,
        slow: bool,
    },
    #[cfg(feature = "worker-proof")]
    ProofCreateThenExit {
        cap: Cap,
        name: String,
    },
    #[cfg(feature = "worker-proof")]
    ProofSyncDelay {
        cap: Cap,
        delay_ms: u64,
    },
    #[cfg(feature = "worker-proof")]
    ProofArmCreateExit {
        root: Root,
        name: String,
        delay_ms: u64,
    },
}
impl Command {
    pub fn primary(&self) -> Option<&Cap> {
        match self {
            Self::Discover | Self::LogicalDrives | Self::ResolveDrive { .. } | Self::OpenRoot { .. } => None,
            Self::Snapshot { cap }
            | Self::Continuity { cap }
            | Self::AvailableSpace { cap }
            | Self::OpenDirectory { cap, .. }
            | Self::OpenFile { cap, .. }
            | Self::List { cap, .. }
            | Self::ListObserved { cap, .. }
            | Self::OpenDisplayCursor { cap }
            | Self::NextDisplayPage { cap, .. }
            | Self::CaptureMemberNames { cap, .. }
            | Self::ReadMemberNames { cap, .. }
            | Self::Metadata { cap, .. }
            | Self::CreateDirectory { cap, .. }
            | Self::CreateFile { cap, .. }
            | Self::CreatePrivate { cap, .. }
            | Self::OpenPrivate { cap, .. }
            | Self::CreateStaging { cap, .. }
            | Self::OpenStaging { cap, .. }
            | Self::OpenOwnedStaging { cap, .. }
            | Self::ConsumeLiveOwnedStaging { cap, .. }
            | Self::RemoveOwnedStaging { cap }
            | Self::Receive { cap, .. }
            | Self::ReceiveDirectory { cap, .. }
            | Self::RestoreDirectory { cap, .. }
            | Self::RestoreFile { cap, .. }
            | Self::PurgeSnapshot { cap, .. }
            | Self::OpenPurgeCursor { cap, .. }
            | Self::NextPurgePage { cap, .. }
            | Self::PurgeEntry { cap, .. }
            | Self::Read { cap, .. }
            | Self::Write { cap, .. }
            | Self::Sync { cap }
            | Self::Rename { cap, .. }
            | Self::PublishNewFile { cap, .. }
            | Self::RenameDirectory { cap, .. }
            | Self::MoveDirectory { cap, .. }
            | Self::PreserveSecurity { cap, .. }
            | Self::BeginOverwrite { cap, .. }
            | Self::OverwriteInfo { cap }
            | Self::OverwriteStep { cap, .. }
            | Self::RetireOverwriteBackup { cap }
            | Self::OpenMoveFileSource { cap, .. }
            | Self::ReopenMoveFileSource { cap, .. }
            | Self::MoveFileSourceMetadata { cap }
            | Self::VerifyMoveFileSource { cap, .. }
            | Self::ReadMoveFileSource { cap, .. }
            | Self::RetireMoveFileSource { cap, .. }
            | Self::PrepareMoveFileStage { cap, .. }
            | Self::ReopenMoveFileStage { cap, .. }
            | Self::ReadMoveFileStage { cap, .. }
            | Self::WriteMoveFileStage { cap, .. }
            | Self::ApplyMoveFileMetadata { cap, .. }
            | Self::ReopenMoveFileReady { cap, .. }
            | Self::MoveFileReadyProof { cap }
            | Self::PublishMoveFileReady { cap, .. }
            | Self::MoveDirectoryMetadata { cap } | Self::ApplyMoveDirectoryMetadata { cap, .. }
            | Self::CreateMoveDirectoryStage { cap, .. } | Self::OpenMoveDirectory { cap, .. }
            | Self::PublishMoveDirectoryStage { cap, .. } => Some(cap),
            #[cfg(feature = "worker-proof")]
            Self::ProofReadDelay { cap, .. } | Self::ProofCreateThenExit { cap, .. }
                | Self::ProofSyncDelay { cap, .. } => Some(cap),
            #[cfg(feature = "worker-proof")]
            Self::ProofArmCreateExit { .. } => None,
        }
    }
    pub fn secondary(&self) -> Option<&Cap> {
        match self {
            Self::Receive { file, .. } | Self::ConsumeLiveOwnedStaging { file, .. } => Some(file),
            Self::Rename { parent, .. } => Some(parent),
            Self::ReadMemberNames { directory, .. } => Some(directory),
            Self::PublishNewFile { parent, .. } => Some(parent),
            Self::MoveDirectory { parent, .. } => Some(parent),
            Self::ReceiveDirectory { parent, .. } | Self::RestoreDirectory { parent, .. }
                | Self::RestoreFile { parent, .. } => Some(parent),
            Self::PreserveSecurity { source_file, .. } => Some(source_file),
            Self::BeginOverwrite { parent, .. } => Some(parent),
            Self::RetireMoveFileSource { private, .. } => Some(private),
            Self::PrepareMoveFileStage { file, .. } | Self::ReopenMoveFileStage { file, .. } => Some(file),
            Self::PublishMoveFileReady { parent, .. } => Some(parent),
            Self::CreateMoveDirectoryStage { parent, .. } | Self::PublishMoveDirectoryStage { parent, .. } => Some(parent),
            _ => None,
        }
    }
    pub fn tertiary(&self) -> Option<&Cap> {
        match self { Self::BeginOverwrite { stage, .. } => Some(stage), _ => None }
    }
    pub fn effect(&self) -> bool {
        matches!(
            self,
            Self::CreateDirectory { .. }
                | Self::CreateFile { .. }
                | Self::CreatePrivate { .. }
                | Self::CreateStaging { .. }
                | Self::ConsumeLiveOwnedStaging { .. }
                | Self::RemoveOwnedStaging { .. }
                | Self::Receive { .. }
                | Self::ReceiveDirectory { .. }
                | Self::RestoreDirectory { .. }
                | Self::RestoreFile { .. }
                | Self::PurgeEntry { .. }
                | Self::Write { .. }
                | Self::Sync { .. }
                | Self::Rename { .. }
                | Self::PublishNewFile { .. }
                | Self::RenameDirectory { .. }
                | Self::MoveDirectory { .. }
                | Self::PreserveSecurity { .. }
                | Self::BeginOverwrite { .. } | Self::OverwriteInfo { .. }
                | Self::OverwriteStep { .. } | Self::RetireOverwriteBackup { .. }
                | Self::RetireMoveFileSource { .. } | Self::PrepareMoveFileStage { .. }
                | Self::ReopenMoveFileStage { .. } | Self::WriteMoveFileStage { .. }
                | Self::ApplyMoveFileMetadata { .. } | Self::PublishMoveFileReady { .. }
                | Self::ApplyMoveDirectoryMetadata { .. } | Self::CreateMoveDirectoryStage { .. }
                | Self::PublishMoveDirectoryStage { .. }
        ) || {
            #[cfg(feature = "worker-proof")]
            {
                matches!(self, Self::ProofCreateThenExit { .. } | Self::ProofSyncDelay { .. })
            }
            #[cfg(not(feature = "worker-proof"))]
            {
                false
            }
        }
    }
    pub fn allocates(&self) -> bool {
        matches!(
            self,
            Self::OpenRoot { .. }
                | Self::OpenDirectory { .. }
                | Self::OpenFile { .. }
                | Self::CreateDirectory { .. }
                | Self::CreateFile { .. }
                | Self::CreatePrivate { .. }
                | Self::OpenPrivate { .. }
                | Self::CreateStaging { .. }
                | Self::OpenStaging { .. }
                | Self::OpenOwnedStaging { .. }
                | Self::ConsumeLiveOwnedStaging { .. }
                | Self::BeginOverwrite { .. }
                | Self::OpenPurgeCursor { .. }
                | Self::OpenDisplayCursor { .. }
                | Self::CaptureMemberNames { .. }
                | Self::OpenMoveFileSource { .. } | Self::ReopenMoveFileSource { .. }
                | Self::PrepareMoveFileStage { .. } | Self::ReopenMoveFileStage { .. }
                | Self::ApplyMoveFileMetadata { .. } | Self::ReopenMoveFileReady { .. }
                | Self::CreateMoveDirectoryStage { .. } | Self::OpenMoveDirectory { .. }
        )
    }
    pub fn scope(&self) -> String {
        match self {
            Self::OpenRoot { root, .. } => root_key(root),
            #[cfg(feature = "worker-proof")]
            Self::ProofArmCreateExit { root, .. } => root_key(root),
            Self::Discover => "0".repeat(64),
            Self::LogicalDrives => "1".repeat(64),
            Self::ResolveDrive { letter } => format!("{:x}", Sha256::digest([b'D', *letter])),
            _ => self.primary().map(|c| c.root.clone()).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Value {
    Unit,
    Opened {
        cap: Cap,
        scheme: Scheme,
    },
    Snapshot {
        snapshot: Snapshot,
    },
    NewFilePublished { snapshot: Snapshot, dacl_sha256: [u8; 32], parent_dacl_sha256: [u8; 32] },
    Roots {
        roots: Vec<Root>,
    },
    Drives { letters: Vec<u8> },
    ResolvedDrive { root: Root },
    Continuity {
        evidence: Continuity,
    },
    AvailableSpace { observation: crate::capacity_wire::Observation },
    Names {
        names: Vec<Vec<u16>>,
        more: bool,
    },
    MemberNamesMiss,
    ObservedEntries {
        entries: Vec<crate::list_observed_wire::Entry>,
        more: bool,
    },
    DisplayEntries { entries: Vec<crate::list_observed_wire::Entry>, more: bool },
    Metadata {
        snapshots: Vec<Result<Snapshot, Error>>,
    },
    Bytes {
        length: u32,
    },
    Overwrite { info: crate::overwrite_wire::Info },
    PurgeOpened { cap: Cap, scheme: Scheme, root_snapshot: Snapshot, directory_snapshot: Snapshot },
    PurgePage { page: crate::purge_wire::Page },
    PurgeRemoved { removal: crate::purge_wire::Removal },
    MoveFileMetadata { digest: [u8; 32] },
    MoveFileStageProof { proof: crate::move_file_streams::StageProof },
    MoveFileRetirementProof { proof: crate::move_file_streams::RetirementProof },
    MoveFilePublicationProof { proof: crate::move_file_streams::PublicationProof },
    MoveDirectoryMetadata { digest: [u8; 32] },
    MoveDirectoryOpened { cap: Cap, scheme: Scheme, proof: crate::move_directory::StageProof },
}
impl Value {
    pub fn opened(&self) -> Option<&Cap> {
        match self {
            Self::Opened { cap, .. } | Self::PurgeOpened { cap, .. } | Self::MoveDirectoryOpened { cap, .. } => Some(cap),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionStatus {
    pub active_reads: usize,
    // None while no write is executing; queued writes never appear here.
    pub active_write: Option<u64>,
    pub queued_reads: usize,
    pub queued_writes: usize,
    pub retained_objects: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Header {
    Bootstrap {
        version: u32,
        generation: String,
        source: String,
        child_lease: u64,
    },
    Ready {
        version: u32,
        build: crate::FileWorkerBuildInfo,
        generation: String,
        source: String,
        pid: u32,
    },
    Request {
        generation: String,
        source: String,
        id: u64,
        view: Option<ViewKey>,
        command: Command,
    },
    Reply {
        generation: String,
        source: String,
        id: u64,
        result: Result<Value, Error>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        counts: Option<crate::read_diagnostics::Counts>,
    },
    Ping {
        generation: String,
    },
    Pong {
        generation: String,
        status: ExecutionStatus,
    },
    Cancel {
        generation: String,
        id: u64,
    },
    CloseView {
        generation: String,
        view: ViewKey,
    },
    Release {
        generation: String,
        caps: Vec<Cap>,
    },
    Stop {
        generation: String,
    },
}
