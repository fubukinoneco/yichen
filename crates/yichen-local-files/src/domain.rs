use crate::{
    FileError, LocalFileHostBinding, LocalFileSharedSourceBinding, PostgresLocalFileStore,
    PrivateControlBinding, RootBinding, StoredIdentity, StoredSnapshot, hex, identity_anchor,
    object_revision,
    RootContinuityEvidence, RootIdentityContradiction, RootRemoteProtocolObservation,
    RootWindowsProvider, StoredDirectoryIdentityProof,
    storage::{StoredIntent, root_lock},
    private_control::{PrivateControlExclusion, PrivateControlLocation, PrivateControlReservation,
        new_private_directory_name, validate_continuity_evidence},
    token,
};
use postgres::Transaction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use yichen_contracts::*;
use yichen_file_native::{
    ConnectedRoot,
    display_name, validate_new_name,
};
use crate::native_backend::{NativeBackend, Directory as NativeDirectory, File as NativeFile, PrivateDirectory as NativePrivateDirectory};
use crate::{FileWorkerConfig, LocalFileReadView, NativeWorkerSnapshot};
mod root_choices;
mod mutation_support;
mod publications;
mod sharing_boundary;
mod browse_views;
use browse_views::{BrowseScope, BrowseState, FileWindow};
mod owner_browse_navigation;
use owner_browse_navigation::{OwnerBrowseInstall, OwnerBrowseLineage};
mod root_publication;
mod published_entries;
mod publication_recovery;
mod selection_admission;
mod download_preparation;
pub use download_preparation::{DownloadPreparationSource, DownloadReceiverPreparation};
use download_preparation::check_staging_entity;
mod upload_preparation;
pub use upload_preparation::{UploadPreparationSource, UploadReceiverPreparation};
mod receiver_retirement;
mod receiver_commit;
mod transfer_qualification;
mod local_media;
mod native_transfer_request;
pub use native_transfer_request::{NativeFileTransferRequestBinding, NativeFileUploadFinishIntent};
pub use receiver_commit::DownloadCommitReservation;
pub(crate) use receiver_commit::persistent_download_commit_reservation;
pub use receiver_retirement::{HostCancelledReceiverEvidence, HostExpiredReceiverEvidence, NativeReceiverConnectionState,
    ReceiverRetirementBinding, ReceiverRetirementEvidence, ReceiverRetirementReceipt,
    UnfinishedReceiverRetirementAuthority};
mod selected_source;
mod selected_destination;
mod selected_destination_commit;
mod selected_overwrite;
pub use selected_destination::SelectedSlotPreparation;
mod sink_destination;
use sink_destination::{BoundSinkDestination, SinkDestination};
pub use selected_source::NativeFileSourcePreparation;
use selected_source::{SourceLocation, SelectedSourceAncestors};
mod source_checkpoint;
pub use source_checkpoint::LocalFileTransferSourceCheckpoint;
mod personal_transfer_pair;
pub(crate) use personal_transfer_pair::{check_personal_upload_pair, check_personal_download_pair,
    check_personal_transfer_effect};
mod overwrite_commit;
mod directory_rename;
mod directory_move;
mod cross_volume_move;
pub use cross_volume_move::{LocalFileMoveAdmission, LocalFileMoveAuthorization, LocalFileMovePreparation, LocalFileMovePreparationFacts, LocalFileMoveResult,
    LocalFileMoveTransferSink, LocalFileMoveTransferSource};
mod recycle;
mod remote_directory_delete;
pub use recycle::{LocalFileRecycleEntry, LocalFileRecyclePage, LocalFileRecycleRestoreRequest};
pub use recycle::{LocalFileRecycleAvailability, LocalFileRecycleRestoreOriginalRequest};
pub use recycle::{LocalFileRecyclePurgeControl, LocalFileRecyclePurgeOutcome, LocalFileRecyclePurgeProgress,
    LocalFileRecyclePurgeReason, LocalFileRecyclePurgeReceipt, LocalFileRecyclePurgeRequest};
mod directory_binding;
mod directory_observation_index;
mod list_observed;
mod member_name_snapshots;
mod display_listing;
mod request_admission;
use request_admission::{RequestAttempt, RequestAttemptFailure, RequestPhase, in_phase};
use root_choices::{ChoiceSource, RootChoice};
use publications::{DirectoryBindingStamp, RootPublicationStamp};

const REF_LIMIT: usize = 8192;
const CURSOR_LIMIT: usize = 1024;
const ROOT_CHOICE_LIMIT: usize = 512;
const SCAN_BATCH: usize = 256;
const SCAN_LIMIT: usize = 4096;

fn root_continuity(native: &NativeDirectory) -> Result<RootContinuityEvidence, yichen_file_native::NativeError> {
    use yichen_file_native::{WindowsApiEvidence, WindowsSourceProvider};
    let evidence = native.continuity_evidence()?;
    let provider = match evidence.profile.provider {
        WindowsSourceProvider::LocalKernelVolume => RootWindowsProvider::LocalKernelVolume,
        WindowsSourceProvider::WindowsLanmanRedirector { remote_source } => RootWindowsProvider::WindowsLanmanRedirector {
            remote_source_utf16: remote_source.encode_wide().collect(),
        },
        WindowsSourceProvider::Unverified => return Err(yichen_file_native::NativeError::UnsupportedIdentityProfile),
    };
    let remote_protocol = match evidence.profile.remote_protocol {
        WindowsApiEvidence::Available(value) => RootRemoteProtocolObservation::Available {
            protocol: value.protocol, major_version: value.major_version,
            minor_version: value.minor_version, revision: value.revision, flags: value.flags,
        },
        WindowsApiEvidence::Unavailable { windows_error } => RootRemoteProtocolObservation::Unavailable { windows_error },
    };
    let network = matches!(provider, RootWindowsProvider::WindowsLanmanRedirector { .. });
    let (filesystem_name_utf16, volume_serial, volume_observation) = match evidence.profile.volume {
        WindowsApiEvidence::Available(volume) => {
            let name: Vec<u16> = volume.filesystem_name.encode_wide().collect();
            let observation = network.then(|| crate::RootVolumeObservation::Available {
                filesystem_name_utf16: name.clone(), volume_serial: volume.volume_serial,
                flags: volume.flags, maximum_component_length: volume.maximum_component_length,
            });
            (name, volume.volume_serial, observation)
        }
        WindowsApiEvidence::Unavailable { windows_error } if network =>
            (vec![], 0, Some(crate::RootVolumeObservation::Unavailable { windows_error })),
        WindowsApiEvidence::Unavailable { .. } => return Err(yichen_file_native::NativeError::Unavailable),
    };
    Ok(RootContinuityEvidence {
        version: if network { 2 } else { 1 },
        scheme: match evidence.profile.scheme {
            yichen_file_native::WindowsIdentityScheme::WindowsFileId128 => "windows_file_id_128",
            yichen_file_native::WindowsIdentityScheme::WindowsFileIndex64 => "windows_file_index_64",
        }.into(),
        provider,
        filesystem_name_utf16,
        volume_serial,
        volume_observation,
        directories: evidence.directories.into_iter().map(|proof| StoredDirectoryIdentityProof {
            identity: proof.identity.into(), creation_time: proof.creation_time,
        }).collect(),
        remote_protocol,
        session_encryption: None,
    })
}

fn validate_root_continuity(root: &RootBinding) -> Result<(), FileError> {
    root.shared_name()?;
    if root.publication_epoch > i64::MAX as u64 || root.pending_publication.as_ref().is_some_and(|pending|
        !root.published || pending.actor_binding.len() != 64
            || !pending.actor_binding.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || validate_operation(&pending.operation_id).is_err()) {
        return Err(FileError::StorageIntegrity);
    }
    if root.identity_quarantine.as_ref().is_some_and(|marker| marker.version != 1
        || marker.security_generation != root.security_generation) {
        return Err(FileError::StorageIntegrity);
    }
    let Some(evidence) = &root.continuity else {
        return if matches!(root.identity, StoredIdentity::WindowsFileId128 { .. }) {
            Ok(())
        } else { Err(FileError::StorageIntegrity) };
    };
    validate_continuity_evidence(evidence, root.identity, root.network, &root.trusted_source_utf16)
}

fn qualify_writable_root(root: &RootBinding) -> Result<(), FileError> {
    validate_root_continuity(root)?;
    if root.identity_quarantine.is_some() { return Err(FileError::Conflict); }
    if root.network && root.continuity.is_none() { return Err(FileError::SourceUnsupported); }
    if !root.network && !matches!(root.identity, StoredIdentity::WindowsFileId128 { .. }) {
        return Err(FileError::SourceUnsupported);
    }
    Ok(())
}

fn observed_volume(evidence: &RootContinuityEvidence) -> Option<(&[u16], u32)> {
    match evidence.version {
        1 if evidence.volume_serial != 0 => Some((&evidence.filesystem_name_utf16, evidence.volume_serial)),
        2 => match &evidence.volume_observation {
            Some(crate::RootVolumeObservation::Available { filesystem_name_utf16, volume_serial, .. }) =>
                Some((filesystem_name_utf16, *volume_serial)),
            _ => None,
        },
        _ => None,
    }
}

fn require_strict_continuity_v1(mut evidence: RootContinuityEvidence)
    -> Result<RootContinuityEvidence, FileError> {
    let (name, serial) = observed_volume(&evidence).ok_or(FileError::Unavailable)?;
    let filesystem = OsString::from_wide(name);
    let filesystem = filesystem.to_str().ok_or(FileError::SourceUnsupported)?;
    if serial == 0 || (!filesystem.eq_ignore_ascii_case("NTFS")
        && !(filesystem.eq_ignore_ascii_case("ReFS") && evidence.scheme == "windows_file_id_128"))
        || evidence.directories.iter().any(|proof| matches!(proof.identity,
            StoredIdentity::WindowsFileIndex64 { volume, file_index }
                if volume != serial || file_index == 0)) {
        return Err(FileError::SourceUnsupported);
    }
    evidence.version = 1;
    evidence.volume_observation = None;
    Ok(evidence)
}

fn continuity_contradiction(expected: &RootContinuityEvidence, current: &RootContinuityEvidence)
    -> Result<Option<RootIdentityContradiction>, FileError> {
    if expected.provider != current.provider { return Ok(Some(RootIdentityContradiction::SourceProviderChanged)); }
    if !matches!(expected.version, 1 | 2) || !matches!(current.version, 1 | 2)
        || expected.scheme != current.scheme {
        return Ok(Some(RootIdentityContradiction::ProfileChanged));
    }
    // Historical strict bindings still require their actual volume proof. An
    // unavailable new observation is neither a match nor a contradiction.
    if expected.version == 1 {
        let (name, serial) = observed_volume(current).ok_or(FileError::Unavailable)?;
        if expected.filesystem_name_utf16.as_slice() != name || expected.volume_serial != serial {
            return Ok(Some(RootIdentityContradiction::ProfileChanged));
        }
    }
    if expected.directories.len() != current.directories.len() { return Ok(Some(RootIdentityContradiction::AncestorChanged)); }
    for (index, (expected, current)) in expected.directories.iter().zip(&current.directories).enumerate() {
        if expected.identity != current.identity || (expected.creation_time > 0 && expected.creation_time != current.creation_time) {
            return Ok(Some(if index == 0 { RootIdentityContradiction::EntityOrBirthChanged } else { RootIdentityContradiction::AncestorChanged }));
        }
    }
    // Query availability/protocol diagnostics are not identity contradictions or
    // proof of session encryption. Only the supported authority fields above bind.
    Ok(None)
}

fn observed_root_native_contradiction(error: yichen_file_native::NativeError, has_continuity: bool)
    -> Option<RootIdentityContradiction> {
    use yichen_file_native::NativeError;
    match error {
        NativeError::UnsupportedIdentityProfile if has_continuity => Some(RootIdentityContradiction::ProfileChanged),
        NativeError::UnsafeObject => Some(RootIdentityContradiction::UnsafeCurrentObject),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootRegistrationConflict {
    SameSource,
    SameLocalVolume,
    AmbiguousVolumeNamespace,
    MissingCommonVolumeEvidence,
}

fn root_registration_conflict(
    old: &RootBinding,
    identity: StoredIdentity,
    continuity: Option<&RootContinuityEvidence>,
    source: &[u16],
    network: bool,
) -> Option<RootRegistrationConflict> {
    if old.network && network && old.trusted_source_utf16 == source {
        return Some(RootRegistrationConflict::SameSource);
    }
    if old.identity.scheme() == identity.scheme() {
        return (old.identity.volume() == identity.volume()).then_some(
            if !old.network && !network { RootRegistrationConflict::SameLocalVolume }
            else { RootRegistrationConflict::AmbiguousVolumeNamespace });
    }
    // The ID128 volume field and BIF64 serial have different API contracts.
    // Only same-handle common evidence can separate mixed-width registrations.
    match (old.continuity.as_ref(), continuity) {
        // A serial collision across sources is insufficient separation evidence,
        // never a claim that independent remote servers share a physical volume.
        (Some(old), Some(current)) => match (observed_volume(old), observed_volume(current)) {
            (Some((_, old)), Some((_, current))) if old != 0 && current != 0 =>
                (old == current).then_some(RootRegistrationConflict::AmbiguousVolumeNamespace),
            _ => Some(RootRegistrationConflict::MissingCommonVolumeEvidence),
        },
        _ => Some(RootRegistrationConflict::MissingCommonVolumeEvidence),
    }
}

fn source_namespace_conflict(old: &RootBinding, kind: crate::RootSourceKind,
    identity: StoredIdentity, continuity: Option<&RootContinuityEvidence>, source: &[u16], network: bool)
    -> Option<RootRegistrationConflict> {
    let conflict = root_registration_conflict(old, identity, continuity, source, network)?;
    // Historical subtrees retain their physical/FK history, not a second ACL
    // namespace. Only the one mapped local-volume source may coexist with them.
    if old.source_kind != kind && !old.network && !network
        && old.identity.scheme() == identity.scheme()
        && conflict == RootRegistrationConflict::SameLocalVolume {
        None
    } else { Some(conflict) }
}

fn component_anchor(root: &RootBinding, component: &BoundComponent) -> String {
    let identity = identity_anchor(component.identity);
    if root.continuity.is_none() { return identity; }
    match component.creation_time {
        Some(birth) if birth > 0 => format!("birth:{identity}:{birth:016x}"),
        _ => format!("unproved:{identity}"),
    }
}
const REF_TTL_MS: u64 = 300_000;

/// Only the trusted composition root constructs these contexts. A shared
/// authorization adapter must revalidate its session against A1 on every call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustedFileActor {
    LocalOwner {
        owner_id: String,
        personal_workspace_id: String,
        device_id: String,
    },
    ServerMember {
        workspace_id: String,
        session_id: String,
        member_id: String,
        device_id: String,
        connection_epoch: u64,
    },
}
impl TrustedFileActor {
    fn binding(&self) -> String {
        hex(&Sha256::digest(format!("{self:?}").as_bytes()))
    }
    pub(crate) fn task_owner(&self) -> String {
        let identity = match self {
            Self::LocalOwner {
                owner_id,
                personal_workspace_id,
                device_id,
            } => serde_json::json!(["local", owner_id, personal_workspace_id, device_id]),
            Self::ServerMember {
                workspace_id,
                member_id,
                device_id,
                ..
            } => serde_json::json!(["shared", workspace_id, member_id, device_id]),
        };
        hex(&Sha256::digest(identity.to_string().as_bytes()))
    }
    pub fn is_local_owner(&self) -> bool {
        matches!(self, Self::LocalOwner { .. })
    }
    fn navigation_owner(&self) -> String {
        let identity = match self {
            Self::LocalOwner { owner_id, personal_workspace_id, .. } =>
                serde_json::json!(["local", owner_id, personal_workspace_id]),
            Self::ServerMember { workspace_id, member_id, .. } =>
                serde_json::json!(["shared", workspace_id, member_id]),
        };
        hex(&Sha256::digest(identity.to_string().as_bytes()))
    }
    fn display_binding(&self) -> String {
        // Display liveness follows the existing authenticated device, not a
        // short RPC session or the lifetime of a frontend component.
        self.task_owner()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAuthorizationTarget {
    pub root_id: String,
    pub root_security_generation: u64,
    pub definition_version: u64,
    pub directory_anchor: String,
    pub ancestor_anchors: BTreeSet<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileAuthorizationStamp {
    pub member_revision: u64,
}
pub struct LocalFileRootAuthorizationProjection {
    pub root_id: String,
    pub security_generation: u64,
    pub definition_version: u64,
    pub published: bool,
    pub root_anchor: String,
    pub directory_anchors: BTreeSet<String>,
}

pub struct LocalFileDirectoryCatalogRoot {
    pub root_id: String,
    pub security_generation: u64,
    pub definition_version: u64,
    pub directory_anchors: BTreeSet<String>,
}

/// A request-local, qualified policy view. It never holds database locks during
/// native enumeration; a fresh view must match before metadata is released.
pub trait LocalFileActionSnapshot: Send + Sync {
    fn revision_key(&self) -> &str;
    /// Trusted catalog from this already-qualified request, not an editable
    /// registry or an authorization-manager metadata callback.
    fn published_roots(&self) -> Option<Vec<LocalFileDirectoryCatalogRoot>> { None }
    fn list_candidates(&self) -> Option<Vec<LocalFileDirectoryCatalogRoot>> { None }
    fn decision(&self, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<ServerFileActionDecision, FileError> {
        match self.authorize(target, action) {
            Ok(_) => Ok(ServerFileActionDecision::Allow),
            Err(FileError::Denied) => Ok(ServerFileActionDecision::NoGrant),
            Err(error) => Err(error),
        }
    }
    fn authorize(
        &self,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError>;
    /// The source's current Delete rule must cover unregistered children too.
    /// This is pure policy inspection, not an additional permission or A1 call.
    fn authorize_directory_delete_inheritance(&self, _target: &FileAuthorizationTarget)
        -> Result<FileAuthorizationStamp, FileError> { Err(FileError::Unavailable) }
    /// MoveRename at the source must also cover unregistered descendants.
    /// This inspects only the current policy; it never borrows Delete/Download.
    fn authorize_directory_move_inheritance(&self, _target: &FileAuthorizationTarget)
        -> Result<FileAuthorizationStamp, FileError> { Err(FileError::Unavailable) }
}

/// A1 owns current qualification and its independent authorization transaction.
/// After an effect reaches its turn, the adapter retains that transaction across
/// the callback. The file module still commits its own database.
pub trait LocalFileAuthorizationPort: Send + Sync {
    /// Current actor plus the native file owner's exclusive catalog fence.
    /// Only domain-proved invalidations use this callback; no caller rule or
    /// path is accepted, and no FIFO/native work may be entered inside it.
    fn fenced_directory_binding_reconciliation(
        &self,
        _actor: &TrustedFileActor,
        _effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> { Err(FileError::Unavailable) }
    /// Strict current authorization-editor metadata. The callback is read-only,
    /// cannot enter native IO/FIFO/A1 again and must not issue browse references.
    fn fenced_directory_catalog(
        &self,
        _actor: &TrustedFileActor,
        _read: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>,
    ) -> Result<(), FileError> { Err(FileError::Unavailable) }
    /// Only the native owner can reconcile the same operation's existing ACK.
    /// The callback cannot publish, enter the FIFO or invoke native/A1 again.
    fn fenced_directory_publication_ack(
        &self,
        _actor: &TrustedFileActor,
        _ack: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>,
    ) -> Result<(), FileError> { Err(FileError::Unavailable) }
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError>;
    fn action_snapshot(
        &self,
        _actor: &TrustedFileActor,
    ) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        Ok(None)
    }
    fn fenced_effect(
        &self,
        actor: &TrustedFileActor,
        checks: &[(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError>;
    /// One qualified member/catalog under the existing A1 S lease after FIFO
    /// admission. Only directory Delete uses the callback; it cannot enter A1
    /// again. Descendant metadata and native effect retain this same lease.
    fn fenced_directory_delete(
        &self,
        _actor: &TrustedFileActor,
        _source: &FileAuthorizationTarget,
        _stamp: FileAuthorizationStamp,
        _effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot)
            -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> { Err(FileError::Unavailable) }
    /// Current MoveRename source inheritance and destination under one A1 S
    /// lease, acquired only after FIFO admission. The callback uses this pure
    /// snapshot for the complete registered scope and must not enter A1 again.
    fn fenced_directory_move(
        &self,
        _actor: &TrustedFileActor,
        _source: &FileAuthorizationTarget,
        _parent: &FileAuthorizationTarget,
        _stamp: FileAuthorizationStamp,
        _effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot)
            -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> { Err(FileError::Unavailable) }
    /// A short, current Download fence for a trusted canonical-task CAS, not a
    /// file effect. The callback must never wait on the effect queue or perform
    /// network IO, nested authorization, or another source/sink operation.
    fn fenced_download_acceptance(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp,
        expected_device_public_key: Option<&str>,
        accept: &mut dyn FnMut() -> Result<(), FileError>,
    ) -> Result<(), FileError> {
        if !actor.is_local_owner() || expected_device_public_key.is_some() {
            return Err(FileError::Unavailable);
        }
        if self.authorize(actor, target, ServerFileAction::Download)? != stamp {
            return Err(FileError::Conflict);
        }
        accept()
    }
    /// Called after this catalog change reaches its effect turn, or to restore
    /// only the metadata of its already-Applied original publication operation.
    /// The recovery callback must never replay native IO or enter FIFO again.
    /// A composed adapter retains its A1 exclusive owner lease during callback.
    fn fenced_root_change(
        &self,
        actor: &TrustedFileActor,
        affects_published_root: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        if affects_published_root {
            return Err(FileError::Unavailable);
        }
        effect()
    }
    /// Trusted composition must prove this is the captured native owner's own
    /// actual server source before the queued domain callback is allowed to run.
    fn fenced_shared_source_attach(
        &self,
        _actor: &TrustedFileActor,
        _workspace_id: &str,
        _effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        Err(FileError::Unavailable)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BoundComponent {
    name: Vec<u16>,
    identity: StoredIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creation_time: Option<i64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BoundEntry {
    root_id: String,
    generation: u64,
    path: Vec<BoundComponent>,
    snapshot: StoredSnapshot,
    #[serde(default)]
    directory_bindings: BTreeMap<String, DirectoryBindingStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_publication: Option<RootPublicationStamp>,
}
#[derive(Clone)]
struct EntryLease {
    actor: String,
    expires: u64,
    entry: BoundEntry,
    scope: Option<BrowseScope>,
}
struct Cursor {
    actor: String,
    directory_ref: String,
    revision: String,
    stamp: FileAuthorizationStamp,
    offset: usize,
    expires: u64,
    scope: Option<BrowseScope>,
    member_names: Option<Arc<member_name_snapshots::MemberNameChain>>,
}
#[derive(Default)]
struct Registry {
    entries: BTreeMap<String, EntryLease>,
    cursors: BTreeMap<String, Cursor>,
    root_choices: BTreeMap<String, RootChoice>,
    browse_views: BTreeMap<String, BrowseState>,
    file_windows: BTreeMap<String, FileWindow>,
    display_directories: BTreeMap<String, display_listing::DisplayDirectory>,
    display_cursors: BTreeMap<String, display_listing::DisplayScan>,
    display_qualified: BTreeMap<String, display_listing::DisplayQualified>,
    display_issue_order: u64,
}
impl Registry {
    fn issue_batch(
        &mut self,
        entries: Vec<(String, EntryLease)>,
        cursor: Option<(String, Cursor)>,
        now: u64,
    ) -> Result<(), FileError> {
        if entries.len() > usize::from(LOCAL_FILE_LIST_PAGE_MAX) {
            return Err(FileError::LimitExceeded);
        }
        for (_, entry) in &entries {
            if let Some(scope) = &entry.scope { self.check_browse_scope(&entry.actor, scope, now)?; }
        }
        if let Some((_, cursor)) = &cursor {
            if let Some(scope) = &cursor.scope { self.check_browse_scope(&cursor.actor, scope, now)?; }
        }
        crate::read_diagnostics::registry(crate::read_diagnostics::ReadRegistryEvent::ExpireEntries {
            entries: self.entries.len(),
        });
        self.entries.retain(|_, lease| lease.expires > now);
        if cursor.is_some() {
            crate::read_diagnostics::registry(crate::read_diagnostics::ReadRegistryEvent::ExpireCursors {
                cursors: self.cursors.len(),
            });
            self.cursors.retain(|_, cursor| cursor.expires > now);
        }
        // A failed page must not install a prefix or evict another live lease.
        if entries.len() > REF_LIMIT.saturating_sub(self.entries.len())
            || (cursor.is_some() && self.cursors.len() >= CURSOR_LIMIT)
        {
            return Err(FileError::LimitExceeded);
        }
        let ids: BTreeSet<_> = entries.iter().map(|(id, _)| id).collect();
        if ids.len() != entries.len()
            || ids.iter().any(|id| self.entries.contains_key(*id))
            || cursor.as_ref().is_some_and(|(id, _)| self.cursors.contains_key(id))
        {
            return Err(FileError::Unavailable);
        }
        crate::read_diagnostics::registry(crate::read_diagnostics::ReadRegistryEvent::IssueEntries {
            entries: entries.len(),
        });
        self.entries.extend(entries);
        if let Some((id, cursor)) = cursor {
            self.cursors.insert(id, cursor);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum DirectoryChecks {
    PathBindings,
    PathBindingsAlreadyChecked,
    OverwritePath,
}

pub struct LocalFileManager {
    host: LocalFileHostBinding,
    native: NativeBackend,
    shared_source: Mutex<LocalFileSharedSourceBinding>,
    store: Arc<PostgresLocalFileStore>,
    authorization: Arc<dyn LocalFileAuthorizationPort>,
    registry: Mutex<Registry>,
    /// After the ordered turn, A1 precedes the domain/native short-effect locks.
    effect: Mutex<()>,
    identity_quarantines: Mutex<BTreeSet<(String, u64)>>,
    permission_invalidations: Mutex<BTreeMap<(String, String), directory_binding::StoredDirectoryPermissionInvalidation>>,
    permission_observations_incomplete: std::sync::atomic::AtomicBool,
    display_signing_key: [u8; 32],
}

impl LocalFileManager {
    pub fn new(
        store: Arc<PostgresLocalFileStore>,
        authorization: Arc<dyn LocalFileAuthorizationPort>,
        host: LocalFileHostBinding,
    ) -> Result<Self, FileError> {
        store.bind_host(&host)?;
        Self::from_bound(store, authorization, host, NativeBackend::InProcess)
    }
    pub fn new_with_worker(
        store: Arc<PostgresLocalFileStore>,
        authorization: Arc<dyn LocalFileAuthorizationPort>,
        host: LocalFileHostBinding,
        config: FileWorkerConfig,
    ) -> Result<Self, FileError> {
        Self::new_with_worker_observed(store, authorization, host, config, |_| Ok(()))
    }
    pub fn new_with_worker_observed(
        store: Arc<PostgresLocalFileStore>,
        authorization: Arc<dyn LocalFileAuthorizationPort>,
        host: LocalFileHostBinding,
        config: FileWorkerConfig,
        observe: impl FnOnce(crate::LocalFileNativeLifecycle) -> Result<(), FileError>,
    ) -> Result<Self, FileError> {
        store.bind_host(&host)?;
        let mut observation_error = None;
        let worker = yichen_file_worker::NativeWorker::launch_observed(
            config, store.native_owner_lease()?, |worker| {
                observe(crate::LocalFileNativeLifecycle { worker: Some(worker), store: Arc::downgrade(&store) })
                    .map_err(|error| { observation_error = Some(error); yichen_file_native::NativeError::Unavailable })
            },
        ).map_err(|error| observation_error.unwrap_or_else(|| error.into()))?;
        Self::from_bound(store, authorization, host, NativeBackend::Worker(worker))
    }
    fn from_bound(store: Arc<PostgresLocalFileStore>, authorization: Arc<dyn LocalFileAuthorizationPort>,
        host: LocalFileHostBinding, native: NativeBackend) -> Result<Self, FileError> {
        let shared_source = store.shared_source_binding()?;
        let permission_invalidations = directory_binding::recover_permission_invalidations(&store)?;
        let mut display_signing_key = [0u8; 32];
        getrandom::fill(&mut display_signing_key).map_err(|_| FileError::Unavailable)?;
        Ok(Self {
            host,
            native,
            shared_source: Mutex::new(shared_source),
            store,
            authorization,
            registry: Mutex::new(Registry::default()),
            effect: Mutex::new(()),
            identity_quarantines: Mutex::new(BTreeSet::new()),
            permission_invalidations: Mutex::new(permission_invalidations),
            permission_observations_incomplete: std::sync::atomic::AtomicBool::new(false),
            display_signing_key,
        })
    }
    pub fn host_binding(&self) -> &LocalFileHostBinding {
        &self.host
    }
    pub fn open_read_view(&self) -> Result<LocalFileReadView, FileError> {
        match &self.native { NativeBackend::Worker(worker) => Ok(worker.open_view()), NativeBackend::InProcess => Err(FileError::Unavailable) }
    }
    pub fn native_worker_snapshot(&self) -> Option<NativeWorkerSnapshot> {
        match &self.native { NativeBackend::Worker(worker) => Some(worker.snapshot()), NativeBackend::InProcess => None }
    }
    /// Host composition only: the path comes from the captured native profile,
    /// never from a shared-file request or a member supplied path.
    pub fn open_native_owner_storage_parent(&self, actor: &TrustedFileActor,
        native_parent: &std::path::Path) -> Result<yichen_file_worker::RemoteDirectory, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() || !native_parent.is_absolute() { return Err(FileError::Denied); }
        self.authorization.action_snapshot(actor)?;
        let NativeBackend::Worker(worker) = &self.native else { return Err(FileError::Unavailable); };
        let root = if let Some(drive) = yichen_file_native::LogicalDrive::from_path(native_parent) {
            let mut root = worker.resolve_drive(drive, None)?;
            root.path = native_parent.to_owned();
            root
        } else {
            ConnectedRoot { path: native_parent.to_owned(), source: native_parent.as_os_str().to_owned(),
                label: String::new(), network: true }
        };
        let parent = worker.open_connected(&root, None, None)?;
        self.authorization.action_snapshot(actor)?;
        Ok(parent)
    }
    pub fn native_lifecycle(&self) -> crate::LocalFileNativeLifecycle {
        crate::LocalFileNativeLifecycle {
            worker: match &self.native {
                NativeBackend::Worker(worker) => Some(worker.lifecycle()),
                NativeBackend::InProcess => None,
            },
            store: Arc::downgrade(&self.store),
        }
    }
    #[cfg(feature = "worker-proof")]
    pub fn proof_native_worker(&self) -> Option<Arc<yichen_file_worker::NativeWorker>> {
        match &self.native { NativeBackend::InProcess => None, NativeBackend::Worker(worker) => Some(worker.clone()) }
    }
    pub fn shared_source_binding(&self) -> Result<LocalFileSharedSourceBinding, FileError> {
        self.shared_source
            .lock()
            .map_err(|_| FileError::Unavailable)
            .map(|binding| binding.clone())
    }
    pub fn attach_shared_source(
        &self,
        actor: &TrustedFileActor,
        operation_id: &str,
        actual_workspace_id: &str,
        expected_version: u64,
    ) -> Result<LocalFileSharedSourceBinding, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        validate_operation(operation_id)?;
        if actual_workspace_id.is_empty()
            || actual_workspace_id.len() > 128
            || actual_workspace_id.chars().any(char::is_control)
        {
            return Err(FileError::InvalidRequest);
        }
        let payload = serde_json::json!({"attach_shared_source":actual_workspace_id,"expected_version":expected_version});
        let intent = self.store.prepare(&StoredIntent {
            actor_binding: actor.task_owner(),
            operation_id: operation_id.into(),
            request_digest: hex(&Sha256::digest(
                serde_json::to_vec(&payload).map_err(|_| FileError::InvalidRequest)?,
            )),
            payload,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })?;
        self.with_ordered_file_effect(actor, &intent, |admitted| {
            self.authorization
                .fenced_shared_source_attach(actor, actual_workspace_id, &mut || {
                    self.store.with_effect_transaction(|tx| {
                        crate::storage::catalog_lock(tx)?;
                        let binding = PostgresLocalFileStore::attach_shared_source(
                            tx,
                            actual_workspace_id,
                            expected_version,
                        )?;
                        self.store.start_effect(
                            admitted,
                            &serde_json::json!({"source_workspace":actual_workspace_id}),
                        )?;
                        let receipt = LocalFileEffectReceipt {
                            operation_id: operation_id.into(),
                            state: LocalFileEffectState::Applied,
                            accepted_sequence: admitted.accepted_sequence,
                            failure: None,
                            entry: None,
                            recycle_id: None,
                        };
                        PostgresLocalFileStore::finish(
                            tx,
                            admitted,
                            &receipt,
                            &serde_json::json!({"shared_source_binding":binding}),
                        )?;
                        Ok(receipt)
                    })
                })
        })?;
        let binding = self.store.shared_source_binding()?;
        *self
            .shared_source
            .lock()
            .map_err(|_| FileError::Unavailable)? = binding.clone();
        Ok(binding)
    }
    fn check_actor(&self, actor: &TrustedFileActor) -> Result<(), FileError> {
        let valid = match actor {
            TrustedFileActor::LocalOwner {
                owner_id,
                personal_workspace_id,
                device_id,
            } => {
                owner_id == &self.host.owner_person_id
                    && personal_workspace_id == &self.host.personal_workspace_id
                    && !device_id.is_empty()
            }
            TrustedFileActor::ServerMember {
                workspace_id,
                session_id,
                member_id,
                device_id,
                ..
            } => {
                self.shared_source_binding()?.workspace_id.as_ref() == Some(workspace_id)
                    && !session_id.is_empty()
                    && !member_id.is_empty()
                    && !device_id.is_empty()
            }
        };
        if valid {
            Ok(())
        } else {
            Err(FileError::Denied)
        }
    }
    fn check_transfer_context(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), FileError> {
        self.check_actor(actor)?;
        let valid = match (actor, &context.actor) {
            (
                TrustedFileActor::LocalOwner {
                    owner_id,
                    device_id,
                    ..
                },
                TransferActor::LocalCaller {
                    caller_id,
                    device_id: device,
                },
            ) => {
                owner_id == caller_id
                    && device_id == device
                    && context.source_id == self.host.personal_workspace_id
            }
            (
                TrustedFileActor::ServerMember {
                    workspace_id,
                    session_id,
                    member_id,
                    device_id,
                    connection_epoch,
                },
                TransferActor::ServerMember {
                    member_id: member,
                    device_id: device,
                },
            ) => {
                context.source_id == *workspace_id
                    && context.session_binding == *session_id
                    && member_id == member
                    && device_id == device
                    && context.connection_epoch == *connection_epoch
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(FileError::Denied)
        }
    }
    /// Trusted local discovery reads mount indexes, not directory contents.
    /// Roots remain unchecked until entered; personal browsing needs no publish.
    pub fn discover(&self, actor: &TrustedFileActor) -> Result<Vec<ConnectedRoot>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        self.native.discover().map_err(Into::into)
    }
    /// The local view gets opaque choices, never a filesystem selector. Native
    /// root IO is delayed until this exact captured choice is explicitly entered.
    pub fn discover_root_views(
        &self,
        actor: &TrustedFileActor,
        now: u64,
    ) -> Result<Vec<LocalFileRootView>, FileError> {
        self.discover_root_views_scoped(actor, now, None)
    }
    fn discover_root_views_scoped(&self, actor: &TrustedFileActor, now: u64, scope: Option<&BrowseScope>)
        -> Result<Vec<LocalFileRootView>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let drives = self.native.logical_drives()?;
        self.check_actor(actor)?;
        let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        if let Some(scope) = scope { registry.check_browse_scope(&actor.binding(), scope, now)?; }
        root_choices::issue_scoped(&mut registry.root_choices, &actor.binding(), &drives, now, scope, token)
    }
    pub fn enter_discovered_root(
        &self,
        actor: &TrustedFileActor,
        choice_id: &str,
        now: u64,
    ) -> Result<LocalFileEntryView, FileError> {
        self.enter_discovered_root_resolving(actor, choice_id, now,
            |drive| self.native.resolve_drive(drive, None).map_err(Into::into))
    }
    fn enter_discovered_root_resolving(
        &self,
        actor: &TrustedFileActor,
        choice_id: &str,
        now: u64,
        resolve: impl FnOnce(yichen_file_native::LogicalDrive) -> Result<ConnectedRoot, FileError>,
    ) -> Result<LocalFileEntryView, FileError> {
        self.enter_discovered_root_resolving_scoped(actor, choice_id, now, None, resolve)
    }
    fn enter_discovered_root_resolving_scoped(&self, actor: &TrustedFileActor, choice_id: &str, now: u64,
        scope: Option<&BrowseScope>, resolve: impl FnOnce(yichen_file_native::LogicalDrive) -> Result<ConnectedRoot, FileError>)
        -> Result<LocalFileEntryView, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        let started = std::time::Instant::now();
        let binding = actor.binding();
        let observed = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            if let Some(scope) = scope { registry.check_browse_scope(&binding, scope, now)?; }
            let choice = root_choices::get(&registry.root_choices, choice_id, &binding, now)?;
            if choice.scope.as_ref() != scope { return Err(FileError::Denied); }
            choice
        };
        let choice = match &observed.source {
            ChoiceSource::Deferred(drive) => {
                let source = resolve(*drive)?;
                self.check_actor(actor)?;
                let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
                if let Some(scope) = scope { registry.check_browse_scope(&binding, scope, elapsed_now(now, started))?; }
                root_choices::capture(&mut registry.root_choices, choice_id, &binding,
                    elapsed_now(now, started), &observed, source)?
            }
            ChoiceSource::Captured { .. } => observed,
        };
        let source = choice.captured_source()?;
        let roots = self.store.roots()?;
        let root_id = if let Some(root_id) = &choice.bound_root_id {
            let root = roots.iter().find(|root| &root.root_id == root_id).ok_or(FileError::StaleReference)?;
            if root.source_kind != crate::RootSourceKind::MappedDrive || !root_matches_source(root, source) {
                return Err(FileError::Conflict);
            }
            root_id.clone()
        } else if let Some(root) = roots.iter().find(|root| root.source_kind == crate::RootSourceKind::MappedDrive
            && root_matches_source(root, source)) {
            root.root_id.clone()
        } else {
            // Capture has already fixed the immutable payload/original op. A
            // failed or unknown configure never resolves this choice to a new route.
            self.configure_root_kind(actor, &format!("root-choice.{choice_id}"), choice_id, source,
                false, None, false, crate::RootSourceKind::MappedDrive)?.root_id
        };
        self.check_actor(actor)?;
        {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            if let Some(scope) = scope { registry.check_browse_scope(&binding, scope, elapsed_now(now, started))?; }
            root_choices::bind(&mut registry.root_choices, choice_id, &binding, elapsed_now(now, started), &choice, &root_id)?;
        }
        self.enter_root_generation_scoped(actor, &root_id, None, elapsed_now(now, started), scope)
    }
    /// Owner catalog only; no root is opened or counted to render This PC.
    /// Capability differs from grants and unsupported effects are not permission
    /// denials. Shared root discovery belongs to the injected A1 projection.
    pub fn known_root_views(
        &self,
        actor: &TrustedFileActor,
    ) -> Result<Vec<LocalFileRootView>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        Ok(self
            .store
            .roots()?
            .into_iter()
            .map(|root| LocalFileRootView {
                root_id: root.root_id,
                label: root.label,
                kind: if root.network {
                    LocalFileRootKind::ConnectedNetwork
                } else {
                    LocalFileRootKind::LocalVolume
                },
                security_generation: root.security_generation,
                availability: LocalFileAvailability::Unchecked,
                entry_ref: None,
                supported_actions: root_capabilities(root.network),
            })
            .collect())
    }
    /// Host-only publication facts. No path, directory enumeration or private
    /// control entity is returned to the server authorization projection.
    pub fn root_authorization_projection(
        &self,
        actor: &TrustedFileActor,
    ) -> Result<Vec<LocalFileRootAuthorizationProjection>, FileError> {
        self.publication_projection(actor, None)
    }
    /// Sequence intake precedes the independent A1 catalog lease. This method
    /// never accepts a caller's transaction and never stores permission copies.
    pub fn configure_root(
        &self,
        actor: &TrustedFileActor,
        operation_id: &str,
        root_id: &str,
        source: &ConnectedRoot,
        published: bool,
        expected_generation: Option<u64>,
        rebind: bool,
    ) -> Result<RootBinding, FileError> {
        self.configure_root_kind(actor, operation_id, root_id, source, published, expected_generation,
            rebind, crate::RootSourceKind::LegacySubtree)
    }
    fn configure_root_kind(&self, actor: &TrustedFileActor, operation_id: &str, root_id: &str,
        source: &ConnectedRoot, published: bool, expected_generation: Option<u64>, rebind: bool,
        source_kind: crate::RootSourceKind) -> Result<RootBinding, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        if published { return Err(FileError::Unavailable); }
        validate_operation(operation_id)?;
        let mut payload = serde_json::json!({"root_id":root_id,"path":source.path.as_os_str().encode_wide().collect::<Vec<_>>(),"source":source.source.encode_wide().collect::<Vec<_>>(),"network":source.network,"label":source.label,"published":published,"expected_generation":expected_generation,"rebind":rebind});
        if source_kind != crate::RootSourceKind::LegacySubtree { payload["source_kind"] = serde_json::json!(source_kind); }
        let intent = self.store.prepare(&StoredIntent {
            actor_binding: actor.task_owner(),
            operation_id: operation_id.into(),
            request_digest: hex(&Sha256::digest(
                serde_json::to_vec(&payload).map_err(|_| FileError::InvalidRequest)?,
            )),
            payload,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })?;
        self.with_ordered_file_effect(actor, &intent, |admitted| {
            let affects_published = match self.root(root_id) {
                Ok(root) => self.root_may_serve_shared(&root)?,
                Err(FileError::Denied) => false,
                Err(error) => return Err(error),
            };
            self.authorization
                .fenced_root_change(actor, affects_published, &mut || {
                    self.store.with_effect_transaction(|tx| {
                        let root = self.bind_discovered_root(
                            actor,
                            tx,
                            root_id,
                            source,
                            published,
                            expected_generation,
                            rebind,
                            source_kind,
                        )?;
                        self.store
                            .start_effect(admitted, &serde_json::json!({"catalog_root":root}))?;
                        let receipt = LocalFileEffectReceipt {
                            operation_id: operation_id.into(),
                            state: LocalFileEffectState::Applied,
                            accepted_sequence: admitted.accepted_sequence,
                            failure: None,
                            entry: None,
                            recycle_id: None,
                        };
                        PostgresLocalFileStore::finish(
                            tx,
                            admitted,
                            &receipt,
                            &serde_json::json!({"catalog_root":root}),
                        )?;
                        Ok(receipt)
                    })
                })
        })?;
        serde_json::from_value(
            self.store
                .evidence(&intent.actor_binding, operation_id)?
                .get("catalog_root")
                .cloned()
                .ok_or(FileError::StorageIntegrity)?,
        )
        .map_err(|_| FileError::StorageIntegrity)
    }
    fn bind_discovered_root(
        &self,
        actor: &TrustedFileActor,
        tx: &mut Transaction<'_>,
        root_id: &str,
        source: &ConnectedRoot,
        published: bool,
        expected_generation: Option<u64>,
        rebind: bool,
        source_kind: crate::RootSourceKind,
    ) -> Result<RootBinding, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() || root_id.is_empty() || root_id.len() > 128 {
            return Err(FileError::Denied);
        }
        crate::storage::catalog_lock(tx)?;
        root_lock(tx, root_id)?;
        let existing = if expected_generation.is_some() {
            Some(PostgresLocalFileStore::load_root(tx, root_id)?)
        } else {
            None
        };
        if existing.as_ref().is_some_and(|root| self.root_is_quarantined(root).unwrap_or(true)) && !rebind {
            return Err(FileError::Conflict);
        }
        let native = self.native.open_connected(source,
            existing.as_ref().filter(|_| !rebind).map(|root| root.identity.scheme()), None)?;
        let identity: StoredIdentity = native.snapshot()?.identity.into();
        let continuity = if existing.as_ref().is_some_and(|root| root.continuity.is_none()) && !rebind {
            None
        } else {
            let mut current = root_continuity(&native)?;
            if !rebind && existing.as_ref().and_then(|root| root.continuity.as_ref())
                .is_some_and(|proof| proof.version == 1) {
                current = require_strict_continuity_v1(current)?;
            }
            Some(current)
        };
        let host_path: Vec<_> = source.path.as_os_str().encode_wide().collect();
        let source_raw: Vec<_> = source.source.encode_wide().collect();
        if let Some(old) = &existing {
            if Some(old.security_generation) != expected_generation {
                return Err(FileError::Conflict);
            }
            let same = old.identity == identity
                && old.host_path_utf16 == host_path
                && old.trusted_source_utf16 == source_raw
                && old.network == source.network
                && match (&old.continuity, &continuity) {
                    (Some(old), Some(current)) if rebind =>
                        continuity_contradiction(old, current).is_ok_and(|reason| reason.is_none()),
                    (Some(old), Some(current)) => continuity_contradiction(old, current)?.is_none(),
                    (None, None) => true,
                    _ => false,
                };
            if !same && !rebind {
                return Err(FileError::Conflict);
            }
        }
        // Reject physical-root aliases, including UNC and mapped-drive aliases.
        // Overlapping subdirectory publication is not a supported trust boundary.
        for old in self.store.roots()? {
            if old.root_id != root_id && source_namespace_conflict(&old, source_kind, identity,
                continuity.as_ref(), &source_raw, source.network).is_some() {
                return Err(FileError::Unavailable);
            }
        }
        let generation = match &existing {
            Some(old)
                if !rebind && old.identity == identity
                    && old.host_path_utf16 == host_path
                    && old.trusted_source_utf16 == source_raw
                    && old.network == source.network
                    && old.published == published =>
            {
                old.security_generation
            }
            Some(old) => old
                .security_generation
                .checked_add(1)
                .ok_or(FileError::Conflict)?,
            None => 1,
        };
        let private_control = existing
            .as_ref()
            .filter(|old| {
                old.identity == identity
                    && old.host_path_utf16 == host_path
                    && old.trusted_source_utf16 == source_raw
                    && match (&old.continuity, &continuity) {
                        (Some(old), Some(current)) => continuity_contradiction(old, current).is_ok_and(|reason| reason.is_none()),
                        (None, None) => !rebind,
                        _ => false,
                    }
            })
            .and_then(|old| old.private_control.clone());
        let binding = RootBinding {
            root_id: root_id.into(),
            label: source.label.clone(),
            host_path_utf16: host_path,
            trusted_source_utf16: source_raw,
            network: source.network,
            identity,
            security_generation: generation,
            definition_version: match &existing {
                Some(old) if old.security_generation == generation => old.definition_version,
                Some(old) => old
                    .definition_version
                    .checked_add(1)
                    .ok_or(FileError::Conflict)?,
                None => 1,
            },
            published,
            shared_display_name: existing.as_ref().and_then(|root| root.shared_display_name.clone()),
            publication_epoch: existing.as_ref().map_or(0, |root| root.publication_epoch),
            pending_publication: existing.as_ref().filter(|root| root.security_generation == generation)
                .and_then(|root| root.pending_publication.clone()),
            private_control,
            continuity: existing.as_ref().filter(|_| !rebind).and_then(|root| root.continuity.clone()).or(continuity),
            identity_quarantine: None,
            source_kind: existing.as_ref().map_or(source_kind, |root| root.source_kind),
        };
        validate_root_continuity(&binding)?;
        PostgresLocalFileStore::save_root_with_rebind(tx, &binding, expected_generation, rebind)?;
        Ok(binding)
    }
    /// Creates only new app-owned data with an owner-only DACL. There is no
    /// member configuration endpoint and no recovery/empty/permanent-delete API.
    pub fn configure_private_control(
        &self,
        actor: &TrustedFileActor,
        operation_id: &str,
        root_id: &str,
    ) -> Result<RootBinding, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        validate_operation(operation_id)?;
        let payload = serde_json::json!({"root_id":root_id,"private_control":true});
        let intent = self.store.prepare(&StoredIntent {
            actor_binding: actor.task_owner(),
            operation_id: operation_id.into(),
            request_digest: hex(&Sha256::digest(
                serde_json::to_vec(&payload).map_err(|_| FileError::InvalidRequest)?,
            )),
            payload,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })?;
        self.with_ordered_file_effect(actor, &intent, |admitted| {
            let published = self.root_may_serve_shared(&self.root(root_id)?)?;
            self.authorization
                .fenced_root_change(actor, published, &mut || {
                    self.store.with_effect_transaction(|tx| {
                        // A private control is prepared before publication. A failed
                        // catalog ACK must not expose an unbound private directory.
                        root_lock(tx, root_id)?;
                        let root = PostgresLocalFileStore::load_root(tx, root_id)?;
                        if self.root_may_serve_shared(&root)? || root.private_control.is_some() {
                            return Err(FileError::Conflict);
                        }
                        let root = self
                            .bind_private_control(actor, tx, root_id, admitted)?;
                        let receipt = LocalFileEffectReceipt {
                            operation_id: operation_id.into(),
                            state: LocalFileEffectState::Applied,
                            accepted_sequence: admitted.accepted_sequence,
                            failure: None,
                            entry: None,
                            recycle_id: None,
                        };
                        PostgresLocalFileStore::finish(
                            tx,
                            admitted,
                            &receipt,
                            &serde_json::json!({"catalog_root":root}),
                        )?;
                        Ok(receipt)
                    })
                })
        })?;
        serde_json::from_value(
            self.store
                .evidence(&intent.actor_binding, operation_id)?
                .get("catalog_root")
                .cloned()
                .ok_or(FileError::StorageIntegrity)?,
        )
        .map_err(|_| FileError::StorageIntegrity)
    }
    fn bind_private_control(
        &self,
        actor: &TrustedFileActor,
        tx: &mut Transaction<'_>,
        root_id: &str,
        intent: &StoredIntent,
    ) -> Result<RootBinding, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        root_lock(tx, root_id)?;
        let mut root = PostgresLocalFileStore::load_root(tx, root_id)?;
        if root.private_control.is_some() {
            return Err(FileError::Conflict);
        }
        let native = self.open_root(&root)?;
        let parent = native.snapshot()?;
        let name = new_private_directory_name()?;
        let reserved = PrivateControlReservation {
            location: PrivateControlLocation::BoundRoot {
                root_id: root.root_id.clone(), root_generation: root.security_generation },
            parent: StoredDirectoryIdentityProof { identity: parent.identity.into(), creation_time: parent.creation_time },
            name_utf16: name.encode_utf16().collect(), created: None,
        };
        // This independent commit precedes the native create; catalog rollback
        // cannot forget the reserved namespace or authorize unknown-effect replay.
        self.store.reserve_private_control(intent, &reserved)?;
        let private = match native.create_private_directory(&name) {
            Ok(private) => private,
            Err(error) => {
                if let Some(refused) = native_refusal(error) {
                    self.store.refuse_private_control(intent)?;
                    self.store.reject_native_refusal(intent, refused)?;
                    return Err(refused);
                }
                return Err(FileError::EffectUncertain);
            }
        };
        let snapshot = private.snapshot().map_err(|_| FileError::EffectUncertain)?;
        let mut created = reserved.clone();
        created.created = Some(StoredDirectoryIdentityProof { identity: snapshot.identity.into(), creation_time: snapshot.creation_time });
        self.store.private_control_created(intent, &reserved, &created)?;
        root.private_control = Some(PrivateControlBinding {
            name_utf16: name.encode_utf16().collect(),
            identity: snapshot.identity.into(),
        });
        let generation = root.security_generation;
        PostgresLocalFileStore::save_root(tx, &root, Some(generation))?;
        PostgresLocalFileStore::bind_private_control_reservation(tx, intent, &created)?;
        Ok(root)
    }
    pub fn enter_root(
        &self,
        actor: &TrustedFileActor,
        root_id: &str,
        now: u64,
    ) -> Result<LocalFileEntryView, FileError> {
        self.enter_root_generation(actor, root_id, None, now)
    }
    fn enter_root_generation(&self, actor: &TrustedFileActor, root_id: &str, expected: Option<u64>, now: u64)
        -> Result<LocalFileEntryView, FileError> {
        self.enter_root_generation_scoped(actor, root_id, expected, now, None)
    }
    fn enter_root_generation_scoped(&self, actor: &TrustedFileActor, root_id: &str, expected: Option<u64>, now: u64,
        scope: Option<&BrowseScope>) -> Result<LocalFileEntryView, FileError> {
        let started = std::time::Instant::now();
        let root = self.root(root_id)?;
        if expected.is_some_and(|generation| generation != root.security_generation) {
            return Err(FileError::StaleReference);
        }
        self.check_published(actor, &root)?;
        let owner_view = if actor.is_local_owner() {
            scope.map(|scope| self.owner_browse_state(actor, scope, now)).transpose()?
        } else { None };
        let read = owner_view.as_ref().and_then(|(_, _, read)| read.as_ref());
        let target = self.root_authorization_target(actor, &root)?;
        let ((native, entry, allowed), qualified) = qualify_known_file_action(self.authorization.as_ref(), actor, target,
            ServerFileAction::List, |qualified| {
                let allowed = self.allowed_actions(qualified.snapshot.as_deref(), actor, &qualified.target, Some(qualified.stamp))?;
                let native = if owner_view.is_some() {
                    self.open_owner_browse_root(&root, read)?
                } else {
                    self.open_root_for_view(&root, read)?
                };
                let mut entry = BoundEntry {
                    root_id: root.root_id.clone(), generation: root.security_generation, path: vec![],
                    snapshot: native.snapshot()?.into(), directory_bindings: BTreeMap::new(), root_publication: None,
                };
                self.capture_directory_bindings(actor, &mut entry)?;
                self.check_directory_bindings(actor, &entry)?;
                let actual_target = self.target(&root, &entry);
                Ok(((native, entry, allowed), actual_target))
            })?;
        let name = if actor.is_local_owner() { root.label.clone() } else { "Shared directory".into() };
        if let (Some(scope), Some((expected_bookmark, _, read))) = (scope, owner_view) {
            let directory = OwnerBrowseLineage::from_strict_open(actor, &root, &entry, vec![(native, entry.snapshot)])?;
            self.validate_owner_browse_lineage(actor, scope, expected_bookmark.as_ref(), &entry, &directory, read.as_ref(), now)?;
            qualified.recheck(self.authorization.as_ref(), actor, &self.target(&root, &entry))?;
            let install = OwnerBrowseInstall { scope: scope.clone(), expected_bookmark, directory,
                bookmark: Some((entry.clone(), name.clone())) };
            let (mut views, _) = self.issue_views_scoped_with_owner(actor, vec![(entry, name, allowed)], None,
                elapsed_now(now, started), Some(scope), Some(install))?;
            views.pop().ok_or(FileError::Unavailable)
        } else {
            self.issue_view_scoped(actor, entry, name, allowed, elapsed_now(now, started), scope)
        }
    }
    pub fn list(
        &self,
        actor: &TrustedFileActor,
        request: &LocalFileListRequest,
        now: u64,
    ) -> Result<LocalFileListPage, FileError> {
        self.list_for_view(actor, request, now, None, None)
    }
    pub fn list_in_view(&self, actor: &TrustedFileActor, request: &LocalFileListRequest,
        now: u64, view: &LocalFileReadView) -> Result<LocalFileListPage, FileError> {
        self.list_for_view(actor, request, now, Some(view), None)
    }
    fn list_for_view(&self, actor: &TrustedFileActor, request: &LocalFileListRequest,
        now: u64, view: Option<&LocalFileReadView>, scope: Option<&BrowseScope>) -> Result<LocalFileListPage, FileError> {
        if let Some(scope) = scope {
            if self.has_display_directory(actor, scope, &request.directory_ref, now)? {
                return self.list_display_directory(actor, request, scope, view, now);
            }
        }
        let mut read_timer = crate::read_diagnostics::ReadTimer::new();
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        let entry = if let Some(scope) = scope { self.resolve_browse_entry(actor, &request.directory_ref, scope, now)? }
            else { self.resolve(actor, &request.directory_ref, now)? };
        if !entry.snapshot.directory {
            return Err(FileError::Denied);
        }
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        let target = self.target(&root, &entry);
        let policy = self.authorization.action_snapshot(actor)?;
        let stamp =
            self.authorize_in_snapshot(policy.as_deref(), actor, &target, ServerFileAction::List)?;
        read_timer.mark(crate::read_diagnostics::ReadStage::Preparation);
        let permission_observation = self.start_directory_permission_observation(&root)?;
        let owner_directory = if actor.is_local_owner() {
            scope.map(|scope| self.owner_directory_for_browse(actor, scope, &root, &entry, view, now)).transpose()?
        } else { None };
        let (directory, current) = match &owner_directory {
            Some((directory, actual)) => (directory.current_cap()?.clone(), *actual),
            None => {
                let directory = self.open_directory_for_view(actor, &root, &entry, view)?;
                let actual = directory.snapshot()?.into();
                (directory, actual)
            }
        };
        let exclusions = self.private_exclusions()?;
        read_timer.mark(crate::read_diagnostics::ReadStage::StrictDirectory);
        let revision = object_revision(current);
        let supports_member_names = matches!(actor, TrustedFileActor::ServerMember { .. }) && !root.network
            // A bare internal ReadView has no public BrowseScope in its old
            // cursor contract and may replay a stateless no-view offset.
            && (scope.is_some() || view.is_none())
            && matches!(root.identity, StoredIdentity::WindowsFileId128 { .. });
        let mut offset = 0;
        let mut member_names = None;
        if let Some(cursor) = &request.cursor {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            let cursor = registry.cursors.get(cursor).ok_or(FileError::Denied)?;
            if cursor.actor != actor.binding()
                || cursor.directory_ref != request.directory_ref
                || cursor.expires <= now
                || cursor.revision != revision
                || cursor.stamp != stamp
                || cursor.scope.as_ref() != scope
            {
                return Err(FileError::Conflict);
            }
            offset = cursor.offset;
            if supports_member_names { member_names = cursor.member_names.clone(); }
        }
        let mut member_snapshot = member_names.as_deref().map(|chain|
            chain.capture_once(|| directory.capture_member_names(offset))).transpose()?.flatten();
        let mut candidates = Vec::new();
        let mut more = false;
        let mut scanned = 0;
        let observed = root.network && matches!(root.identity, StoredIdentity::WindowsFileIndex64 { .. });
        let scan_batch = if observed { yichen_file_native::OBSERVED_LIST_PAGE_LIMIT } else { SCAN_BATCH };
        while candidates.len() < request.page_size as usize && scanned < SCAN_LIMIT {
            let take = scan_batch.min(SCAN_LIMIT - scanned);
            let (names, has_more): (Vec<_>, _) = if observed {
                let (entries, more) = directory.list_observed_page(offset, take)?;
                (entries.into_iter().map(|entry| (entry.name, Some(entry.snapshot))).collect(), more)
            } else {
                let retained = if let Some(snapshot) = member_snapshot.as_deref() {
                    match directory.member_names_page(snapshot, offset, take) {
                        Ok(Some(page)) => Some(page),
                        Ok(None) | Err(yichen_file_native::NativeError::Unavailable
                            | yichen_file_native::NativeError::LimitExceeded
                            | yichen_file_native::NativeError::UnsupportedIdentityProfile) => {
                            if let Some(chain) = &member_names { chain.disable(); }
                            member_snapshot = None;
                            None
                        }
                        Err(error) => {
                            if let Some(chain) = &member_names { chain.disable(); }
                            return Err(error.into());
                        }
                    }
                } else { None };
                let (names, more) = match retained { Some(page) => page, None => directory.list_page(offset, take)? };
                (names.into_iter().map(|name| (name, None)).collect(), more)
            };
            if names.is_empty() {
                more = false;
                break;
            }
            let mut names = names.into_iter();
            while candidates.len() < request.page_size as usize {
                let wanted = request.page_size as usize - candidates.len();
                let mut batch = Vec::with_capacity(wanted.min(SCAN_BATCH));
                while batch.len() < wanted.min(SCAN_BATCH) {
                    let Some((name, snapshot)) = names.next() else { break; };
                offset += 1;
                scanned += 1;
                let public_name = if owner_directory.is_some() {
                    Self::assert_owner_browse_public_name(&exclusions, current, &name.encode_wide().collect::<Vec<_>>())
                } else {
                    Self::assert_public_name(&exclusions, current, &name.encode_wide().collect::<Vec<_>>())
                };
                match public_name {
                    Ok(()) => {}, Err(FileError::Denied) => continue, Err(error) => return Err(error),
                }
                if root.private_control.as_ref().is_some_and(|private| {
                    private.name_utf16 == name.encode_wide().collect::<Vec<_>>()
                }) {
                    continue;
                }
                    batch.push((name, snapshot));
                }
                if batch.is_empty() { break; }
                // Local paths qualify only filtered names. ID64 observations
                // already hold the bounded page's fields and open no siblings.
                let metadata = list_observed::qualify_batch(observed, current.identity.into(), &batch,
                    |names| directory.metadata_batch(names))?;
                let mut children = Vec::with_capacity(batch.len());
                for ((name, _), snapshot) in batch.into_iter().zip(metadata) {
                let Some(snapshot) = snapshot else { continue; };
                if Self::assert_public_entity(&exclusions, &snapshot).is_err() { continue; }
                if root
                    .private_control
                    .as_ref()
                    .is_some_and(|private| private.identity == snapshot.identity)
                {
                    continue;
                }
                let mut child = entry.clone();
                child.path.push(BoundComponent {
                    name: name.encode_wide().collect(),
                    identity: snapshot.identity,
                    creation_time: (snapshot.creation_time > 0).then_some(snapshot.creation_time),
                });
                child.snapshot = snapshot;
                children.push((child, display_name(&name)));
                }
                let qualified = self.bind_child_batch(actor, &mut children, permission_observation)?;
                for ((child, name), qualified) in children.into_iter().zip(qualified) {
                if !qualified { continue; }
                let child_target = self.target(&root, &child);
                let visible =
                    self.allowed_actions(policy.as_deref(), actor, &child_target, Some(stamp))?;
                if !visible.contains(&ServerFileAction::List) {
                    continue;
                }
                candidates.push((child, name, visible));
                if candidates.len() == request.page_size as usize {
                    more = true;
                    break;
                }
                }
            }
            if candidates.len() == request.page_size as usize {
                break;
            }
            more = has_more;
            if !has_more {
                break;
            }
        }
        read_timer.mark(crate::read_diagnostics::ReadStage::ScanQualification);
        if current != directory.snapshot()?.into() {
            return Err(FileError::Conflict);
        }
        let mut checked = Vec::new();
        for (child, name, allowed) in candidates {
            let allowed = if policy.is_some() {
                allowed
            } else {
                self.allowed_actions(None, actor, &self.target(&root, &child), Some(stamp))?
            };
            if allowed.contains(&ServerFileAction::List) {
                checked.push((child, name, allowed));
            }
        }
        // One end qualification check covers the whole request-local matrix.
        // A changed catalog/member/session discards the entire page.
        self.recheck_snapshot(
            policy.as_deref(),
            actor,
            &target,
            ServerFileAction::List,
            stamp,
        )?;
        let mut terminal_entries = vec![&entry];
        terminal_entries.extend(checked.iter().map(|(child, _, _)| child));
        self.recheck_entry_batch(actor, &terminal_entries)?;
        read_timer.mark(crate::read_diagnostics::ReadStage::FinalQualification);
        let cursor = more.then(|| Cursor {
            actor: actor.binding(),
            directory_ref: request.directory_ref.clone(),
            revision: revision.clone(),
            stamp,
            offset,
            expires: now.saturating_add(REF_TTL_MS),
            scope: scope.cloned(),
            member_names: member_names.or_else(|| (supports_member_names && request.cursor.is_none())
                .then(|| Arc::new(member_name_snapshots::MemberNameChain::default()))),
        });
        let resolved_root = self.resolved_list_browse_root(
            actor, &root, &entry, &request.directory_ref, scope, now,
        )?;
        let owner_install = if let (Some(scope), Some((directory, _))) = (scope, owner_directory) {
            self.validate_owner_browse_lineage(actor, scope, Some(&entry), &entry, &directory, view, now)?;
            self.recheck_snapshot(policy.as_deref(), actor, &target, ServerFileAction::List, stamp)?;
            Some(OwnerBrowseInstall { scope: scope.clone(), expected_bookmark: Some(entry), directory, bookmark: None })
        } else { None };
        let (entries, next_cursor) = self.issue_views_scoped_with_owner(actor, checked, cursor, now, scope, owner_install)?;
        read_timer.mark(crate::read_diagnostics::ReadStage::IssuePage);
        Ok(LocalFileListPage {
            directory_ref: request.directory_ref.clone(),
            revision,
            entries,
            next_cursor,
            resolved_root,
        })
    }
    /// Bounded active read. No JSON/base64 data facade, execution or thumbnails.
    pub fn read_preview(
        &self,
        actor: &TrustedFileActor,
        entry_ref: &str,
        expected_revision: &str,
        max_bytes: u32,
        now: u64,
    ) -> Result<Vec<u8>, FileError> {
        if max_bytes > LOCAL_FILE_PREVIEW_MAX_BYTES {
            return Err(FileError::LimitExceeded);
        }
        let entry = self.resolve(actor, entry_ref, now)?;
        if entry.snapshot.directory || object_revision(entry.snapshot) != expected_revision {
            return Err(FileError::Conflict);
        }
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        let target = self.target(&root, &entry);
        let stamp = self
            .authorization
            .authorize(actor, &target, ServerFileAction::ReadPreview)?;
        let mut file = self.open_file(actor, &root, &entry, false)?;
        let bytes = file.read_range(
            entry.snapshot.into(),
            0,
            entry.snapshot.length.min(u64::from(max_bytes)) as u32,
        )?;
        if self
            .authorization
            .authorize(actor, &target, ServerFileAction::ReadPreview)?
            != stamp
        {
            return Err(FileError::Denied);
        }
        self.check_directory_bindings(actor, &entry)?;
        Ok(bytes)
    }
    pub fn lookup_effect(
        &self,
        actor: &TrustedFileActor,
        operation_id: &str,
    ) -> Result<Option<LocalFileEffectReceipt>, FileError> {
        self.check_actor(actor)?;
        validate_operation(operation_id)?;
        let stored = self.store.load(&actor.task_owner(), operation_id)?;
        if stored.as_ref().is_some_and(|intent|
            intent.state == LocalFileEffectState::Applied
                && intent.payload["source"]["snapshot"]["directory"] == true) {
            // Recover only this already-applied operation's catalog ACK. Its
            // original receipt and native dispatch state cannot change.
            if actor.is_local_owner() { let _ = self.reconcile_directory_move_catalog(actor, operation_id); }
            let _ = self.reconcile_directory_recycle_catalog(actor, operation_id);
        }
        Ok(stored.map(|intent| {
            Self::receipt_view(
                actor,
                intent.receipt.unwrap_or(LocalFileEffectReceipt {
                    operation_id: intent.operation_id,
                    state: intent.state,
                    accepted_sequence: intent.accepted_sequence,
                    failure: None,
                    entry: None,
                    recycle_id: None,
                }),
            )
        }))
    }
    fn receipt_view(
        actor: &TrustedFileActor,
        mut receipt: LocalFileEffectReceipt,
    ) -> LocalFileEffectReceipt {
        // Durable task ownership survives session renewal; stale result metadata
        // and old session-bound references do not become a new browse grant.
        if !actor.is_local_owner() {
            receipt.entry = None;
            receipt.recycle_id = None
        }
        receipt
    }
    fn replay_outcome(
        actor: &TrustedFileActor,
        receipt: LocalFileEffectReceipt,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        match receipt.state {
            LocalFileEffectState::Applied | LocalFileEffectState::Partial => Ok(Self::receipt_view(actor, receipt)),
            LocalFileEffectState::Rejected | LocalFileEffectState::Restored => Err(crate::storage::failure_error(
                receipt.failure.ok_or(FileError::StorageIntegrity)?,
            )),
            _ => Err(FileError::EffectUncertain),
        }
    }
    pub fn mutate(
        &self,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        now: u64,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.mutate_attempt(actor, request, now, None).map_err(|failure| {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("LOCAL_FILE_MUTATION_FAILURE operation={} now={now} failure={failure:?}", request.operation_id);
            failure.error()
        })
    }
    fn mutate_attempt(
        &self,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        now: u64,
        qualification: Option<&dyn LocalFileActionSnapshot>,
    ) -> RequestAttempt<LocalFileEffectReceipt> {
        self.check_actor(actor)?;
        validate_operation(&request.operation_id)?;
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
        ));
        if let Some(stored) = self
            .store
            .load(&actor.task_owner(), &request.operation_id)?
        {
            if stored.request_digest != digest {
                return Err(FileError::Conflict.into());
            }
            if stored.receipt.is_some() {
                return Self::replay_request_attempt(actor, &stored);
            }
            if stored.state != LocalFileEffectState::Prepared {
                return Err(FileError::EffectUncertain.into());
            }
        }
        let mut prepared = self.prepare_mutation_attempt(actor, request, now, qualification)?;
        if prepared.intent.receipt.is_some() {
            return Self::replay_request_attempt(actor, &prepared.intent);
        }
        if prepared.intent.state != LocalFileEffectState::Prepared {
            return Err(FileError::EffectUncertain.into());
        }
        let intent = prepared.intent.clone();
        let result = self.with_ordered_file_effect(actor, &intent, |admitted| {
            prepared.intent = admitted.clone();
            // No authorization transaction is retained during queue waiting.
            if !actor.is_local_owner() && prepared.action == ServerFileAction::Delete
                && prepared.source.as_ref().is_some_and(|source| source.snapshot.directory) {
                let (target, action, stamp) = prepared.checks.last().ok_or(FileError::StorageIntegrity)?;
                if *action != ServerFileAction::Delete { return Err(FileError::StorageIntegrity); }
                self.authorization.fenced_directory_delete(actor, target, *stamp, &mut |snapshot| {
                    self.store.with_effect_transaction(|tx| {
                        self.effect_mutation(actor, tx, &prepared, Some(snapshot), now)
                    })
                })
            } else {
                self.authorization.fenced_effect(actor, &prepared.checks, &mut || {
                    self.store.with_effect_transaction(|tx| {
                        self.effect_mutation(actor, tx, &prepared, None, now)
                    })
                })
            }
        });
        if prepared.source.as_ref().is_some_and(|source| source.snapshot.directory)
            && result.as_ref().is_ok_and(|receipt| receipt.state == LocalFileEffectState::Applied) {
            if actor.is_local_owner() { let _ = self.reconcile_directory_move_catalog(actor, &intent.operation_id); }
            let _ = self.reconcile_directory_recycle_catalog(actor, &intent.operation_id);
        }
        let result = if prepared.action == ServerFileAction::Delete {
            result.map(|receipt| Self::receipt_view(actor, receipt))
        } else { result };
        in_phase(RequestPhase::OrderedEffect, result)
    }
    fn prepare_mutation_attempt(
        &self,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        now: u64,
        qualification: Option<&dyn LocalFileActionSnapshot>,
    ) -> RequestAttempt<PreparedMutation> {
        let (source, parent, name, action) = match &request.mutation {
            LocalFileMutation::CreateFile { parent_ref, name } => (
                None,
                self.resolve_mutation_attempt(actor, parent_ref, now)?,
                Some(name.clone()),
                ServerFileAction::CreateFile,
            ),
            LocalFileMutation::Mkdir { parent_ref, name } => (
                None,
                self.resolve_mutation_attempt(actor, parent_ref, now)?,
                Some(name.clone()),
                ServerFileAction::Mkdir,
            ),
            LocalFileMutation::MoveRename {
                source_ref,
                expected_revision,
                parent_ref,
                name,
            } => {
                let source = self.resolve_mutation_attempt(actor, source_ref, now)?;
                in_phase(RequestPhase::Qualification, if object_revision(source.snapshot) == *expected_revision {
                    Ok(())
                } else { Err(FileError::Conflict) })?;
                (
                    Some(source),
                    self.resolve_mutation_attempt(actor, parent_ref, now)?,
                    Some(name.clone()),
                    ServerFileAction::MoveRename,
                )
            }
            LocalFileMutation::Delete {
                entry_ref,
                expected_revision,
            } => {
                let source = self.resolve_mutation_attempt(actor, entry_ref, now)?;
                in_phase(RequestPhase::Qualification, if object_revision(source.snapshot) == *expected_revision {
                    Ok(())
                } else { Err(FileError::Conflict) })?;
                let mut parent = source.clone();
                in_phase(RequestPhase::Qualification, parent.path.pop().ok_or(FileError::Denied))?;
                parent.snapshot.directory = true;
                if !actor.is_local_owner() { self.capture_mutation_directory_bindings(actor, &mut parent)?; }
                (Some(source), parent, None, ServerFileAction::Delete)
            }
        };
        let mut prepared = in_phase(RequestPhase::Qualification, (|| -> Result<PreparedMutation, FileError> {
        if let Some(name) = &name {
            validate_new_name(name)?
        }
        let directory_source = source.as_ref().filter(|source| source.snapshot.directory);
        if !parent.snapshot.directory || directory_source.is_some_and(|source|
            !matches!(action, ServerFileAction::MoveRename | ServerFileAction::Delete)
                || (action == ServerFileAction::MoveRename && !actor.is_local_owner())
                || source.path.is_empty() || source.root_id != parent.root_id)
        {
            return Err(FileError::Unavailable);
        }
        if action == ServerFileAction::MoveRename {
            if let Some(source) = directory_source { directory_move::validate_destination(source, &parent)?; }
        }
        let root = self.root(&parent.root_id)?;
        self.check_published(actor, &root)?;
        qualify_writable_root(&root)?;
        if source
            .as_ref()
            .is_some_and(|source| source.root_id != parent.root_id)
        {
            return Err(FileError::Unavailable);
        }
        if action == ServerFileAction::MoveRename && !actor.is_local_owner() {
            let source = source.as_ref().ok_or(FileError::InvalidRequest)?;
            let source_parent: Vec<_> = source.path[..source.path.len() - 1]
                .iter()
                .map(|component| component.identity)
                .collect();
            let destination: Vec<_> = parent
                .path
                .iter()
                .map(|component| component.identity)
                .collect();
            if source_parent != destination {
                return Err(FileError::Unavailable);
            }
        }
        if action == ServerFileAction::Delete && root.private_control.is_none() {
            return Err(FileError::Unavailable);
        }
        let mut checks = vec![];
        if action != ServerFileAction::Delete {
            let target = self.target(&root, &parent);
            let stamp = self.authorize_in_snapshot(qualification, actor, &target, action)?;
            checks.push((target, action, stamp));
        }
        if let Some(source) = &source {
            let target = self.target(&root, source);
            let stamp = self.authorize_in_snapshot(qualification, actor, &target, action)?;
            checks.push((target, action, stamp));
        }
        let payload =
            serde_json::json!({"source":source,"parent":parent,"name":name,"action":action});
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
        ));
        let intent = StoredIntent {
            actor_binding: actor.task_owner(),
            operation_id: request.operation_id.clone(),
            request_digest: digest,
            payload,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        };
        Ok(PreparedMutation {
            intent,
            root,
            source,
            parent,
            name,
            action,
            checks,
        })
        })())?;
        prepared.intent = in_phase(RequestPhase::OwnPrepare, self.store.prepare(&prepared.intent))?;
        Ok(prepared)
    }
    fn effect_mutation(
        &self,
        actor: &TrustedFileActor,
        tx: &mut Transaction<'_>,
        prepared: &PreparedMutation,
        directory_delete_snapshot: Option<&dyn LocalFileActionSnapshot>,
        now: u64,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        root_lock(tx, &prepared.root.root_id)?;
        let _effect = self.effect.lock().map_err(|_| FileError::Unavailable)?;
        let root = PostgresLocalFileStore::load_root(tx, &prepared.root.root_id)?;
        qualify_writable_root(&root)?;
        if root.security_generation != prepared.root.security_generation
            || root.identity != prepared.root.identity
        {
            return Err(FileError::StaleReference);
        }
        self.check_published(actor, &root)?;
        let stored = self
            .store
            .load(
                &prepared.intent.actor_binding,
                &prepared.intent.operation_id,
            )?
            .ok_or(FileError::StorageIntegrity)?;
        if let Some(receipt) = stored.receipt {
            return Ok(receipt);
        }
        if stored.state != LocalFileEffectState::Prepared {
            return Err(FileError::EffectUncertain);
        }
        let parent = self.open_directory(actor, &root, &prepared.parent).inspect_err(|_error| {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("LOCAL_FILE_MUTATION_FAILURE operation={} phase=open_parent error={_error:?}", prepared.intent.operation_id);
        })?;
        if let Some(name) = &prepared.name {
            Self::assert_public_name(&self.private_exclusions()?, parent.snapshot()?.into(), &name.encode_utf16().collect::<Vec<_>>())?;
        }
        if prepared.action == ServerFileAction::Delete {
            return self.effect_directory_recycle(actor, tx, prepared, &root, &parent, directory_delete_snapshot, now);
        }
        if prepared.source.as_ref().is_some_and(|entry| entry.snapshot.directory) {
            return match prepared.action {
                ServerFileAction::MoveRename => self.effect_directory_move(actor, tx, prepared, &root, &parent, now),
                _ => Err(FileError::Unavailable),
            };
        }
        let source = prepared
            .source
            .as_ref()
            .map(|entry| self.open_file(actor, &root, entry, true))
            .transpose().inspect_err(|_error| {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("LOCAL_FILE_MUTATION_FAILURE operation={} phase=open_source error={_error:?}", prepared.intent.operation_id);
            })?;
        let recycle_id: Option<String> = None;
        let evidence = serde_json::json!({"root":root.root_id,"generation":root.security_generation,"source":prepared.source,"parent":prepared.parent,"name":prepared.name,"recycle_id":recycle_id});
        self.store.start_effect(&prepared.intent, &evidence)?;
        let actual = match prepared.action {
            ServerFileAction::CreateFile => match parent
                .create_file(prepared.name.as_deref().ok_or(FileError::InvalidRequest)?)
            {
                Ok(file) => file
                    .sync()
                    .and_then(|_| file.snapshot())
                    .map_err(|_| yichen_file_native::NativeError::EffectUncertain),
                Err(error) => Err(error),
            },
            ServerFileAction::Mkdir => match parent
                .create_directory(prepared.name.as_deref().ok_or(FileError::InvalidRequest)?)
            {
                Ok(directory) => directory
                    .snapshot()
                    .map_err(|_| yichen_file_native::NativeError::EffectUncertain),
                Err(error) => Err(error),
            },
            ServerFileAction::MoveRename => {
                source.as_ref().ok_or(FileError::InvalidRequest)?.rename_to(
                    &parent,
                    prepared.name.as_deref().ok_or(FileError::InvalidRequest)?,
                )
            }
            _ => return Err(FileError::Unavailable),
        };
        let snapshot: StoredSnapshot = match actual {
            Ok(snapshot) => snapshot.into(),
            Err(error) => {
                if let Some(refused) = native_refusal(error) {
                    self.store
                        .reject_native_refusal(&prepared.intent, refused)?;
                    return Err(refused);
                }
                return Err(FileError::EffectUncertain);
            }
        };
        let entry = {
            let name = prepared.name.as_deref().ok_or(FileError::InvalidRequest)?;
            let mut bound = prepared.parent.clone();
            bound.path.push(BoundComponent {
                name: name.encode_utf16().collect(),
                identity: snapshot.identity,
                creation_time: (snapshot.creation_time > 0).then_some(snapshot.creation_time),
            });
            bound.snapshot = snapshot;
            Some(self.issue_view(actor, bound, name.into(), vec![], now)?)
        };
        let receipt = LocalFileEffectReceipt {
            operation_id: prepared.intent.operation_id.clone(),
            state: LocalFileEffectState::Applied,
            accepted_sequence: prepared.intent.accepted_sequence,
            failure: None,
            entry,
            recycle_id,
        };
        PostgresLocalFileStore::finish(
            tx,
            &prepared.intent,
            &receipt,
            &serde_json::json!({"intent":evidence,"actual":snapshot}),
        )?;
        Ok(receipt)
    }
    fn root(&self, id: &str) -> Result<RootBinding, FileError> {
        self.store
            .roots()?
            .into_iter()
            .find(|root| root.root_id == id)
            .ok_or(FileError::Denied)
    }
    fn check_published(
        &self,
        actor: &TrustedFileActor,
        root: &RootBinding,
    ) -> Result<(), FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() && root.source_kind != crate::RootSourceKind::MappedDrive {
            Err(FileError::Denied)
        } else {
            Ok(())
        }
    }
    fn open_root(&self, root: &RootBinding) -> Result<NativeDirectory, FileError> {
        self.open_root_for_view(root, None)
    }
    fn open_root_for_view(&self, root: &RootBinding, view: Option<&LocalFileReadView>) -> Result<NativeDirectory, FileError> {
        self.open_root_for_view_with_exclusions(root, view, false)
    }
    fn open_root_for_view_with_exclusions(&self, root: &RootBinding, view: Option<&LocalFileReadView>,
        scoped_recycle: bool) -> Result<NativeDirectory, FileError> {
        self.qualify_root_source_for_view(root, view).inspect_err(|_error| {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=current_source error={_error:?}", root.root_id);
        })?;
        let directory = self.native.open_connected(&ConnectedRoot {
            path: PathBuf::from(OsString::from_wide(&root.host_path_utf16)),
            source: OsString::from_wide(&root.trusted_source_utf16),
            label: root.label.clone(),
            network: root.network,
        }, Some(root.identity.scheme()), view);
        let directory = match directory {
            Ok(directory) => directory,
            // A raced metadata/mapping query is not a proved entity contradiction.
            Err(yichen_file_native::NativeError::VersionConflict) => {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=open_connected native=VersionConflict mapped=Unavailable", root.root_id);
                return Err(FileError::Unavailable);
            }
            Err(error) => {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=open_connected native={error:?} mapped={:?}", root.root_id, FileError::from(error));
                if let Some(reason) = observed_root_native_contradiction(error, root.continuity.is_some()) {
                    return self.quarantine_root(root, reason);
                }
                return Err(error.into());
            }
        };
        self.qualify_open_root_with_exclusions(root, &directory, scoped_recycle).inspect_err(|_error| {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=held_qualification error={_error:?}", root.root_id);
        })?;
        Ok(directory)
    }
    fn qualify_root_source_for_view(&self, root: &RootBinding, view: Option<&LocalFileReadView>) -> Result<(), FileError> {
        validate_root_continuity(root)?;
        if self.root_is_quarantined(root)? { return Err(FileError::Conflict); }
        // Historical catalogs must not bypass the enrollment alias boundary.
        for other in self.store.roots()? {
            if other.root_id != root.root_id && source_namespace_conflict(&other, root.source_kind,
                root.identity, root.continuity.as_ref(), &root.trusted_source_utf16, root.network).is_some() {
                return Err(FileError::Unavailable);
            }
        }
        if root.network {
            // Revalidate the current Windows mapping index before opening it;
            // same-letter reconnection to a different share never inherits grants.
            let host_path = PathBuf::from(OsString::from_wide(&root.host_path_utf16));
            let source = if let Some(drive) = yichen_file_native::LogicalDrive::from_path(&host_path) {
                let source = self.native.resolve_drive(drive, view).inspect_err(|_error| {
                    #[cfg(feature = "read-diagnostics")]
                    eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=resolve_drive native={_error:?} mapped={:?}", root.root_id, FileError::from(*_error));
                })?;
                if !source.network { return Err(FileError::Unavailable); }
                source
            } else {
                // Existing explicit UNC contract only; never a This PC prerequisite.
                self.native.discover_in_view(view)?.into_iter()
                    .find(|source| source.network && source.path.components().next() == host_path.components().next())
                    .ok_or(FileError::Unavailable)?
            };
            if source.source.encode_wide().collect::<Vec<_>>() != root.trusted_source_utf16 {
                return self.quarantine_root(root, RootIdentityContradiction::SourceProviderChanged);
            }
        }
        Ok(())
    }
    fn qualify_open_root(&self, root: &RootBinding, directory: &NativeDirectory) -> Result<StoredSnapshot, FileError> {
        self.qualify_open_root_with_exclusions(root, directory, false)
    }
    fn qualify_open_root_with_exclusions(&self, root: &RootBinding, directory: &NativeDirectory,
        scoped_recycle: bool) -> Result<StoredSnapshot, FileError> {
        let snapshot = directory.snapshot().inspect_err(|_error| {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=first_snapshot native={_error:?} mapped={:?}", root.root_id, FileError::from(*_error));
        })?;
        if StoredIdentity::from(snapshot.identity) != root.identity {
            return self.quarantine_root(root, RootIdentityContradiction::EntityOrBirthChanged);
        }
        if let Some(expected) = &root.continuity {
            let current = match root_continuity(directory) {
                Ok(current) => current,
                Err(yichen_file_native::NativeError::VersionConflict) => {
                    #[cfg(feature = "read-diagnostics")]
                    eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=continuity native=VersionConflict mapped=Unavailable", root.root_id);
                    return Err(FileError::Unavailable);
                }
                Err(error) => {
                    #[cfg(feature = "read-diagnostics")]
                    eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=continuity native={error:?} mapped={:?}", root.root_id, FileError::from(error));
                    if let Some(reason) = observed_root_native_contradiction(error, true) {
                        return self.quarantine_root(root, reason);
                    }
                    return Err(error.into());
                }
            };
            if let Some(reason) = continuity_contradiction(expected, &current).inspect_err(|_error| {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=continuity_comparison error={_error:?}", root.root_id);
            })? {
                return self.quarantine_root(root, reason);
            }
        }
        let actual: StoredSnapshot = directory.snapshot().inspect_err(|_error| {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("LOCAL_FILE_ROOT_FAILURE root={} phase=final_snapshot native={_error:?} mapped={:?}", root.root_id, FileError::from(*_error));
        })?.into();
        let exclusions = if scoped_recycle {
            self.private_exclusions_with_move(None, Some(&[actual.identity]))?
        } else {
            self.private_exclusions()?
        };
        Self::assert_public_entity(&exclusions, &actual)?;
        Ok(actual)
    }
    fn private_exclusions(&self) -> Result<Vec<PrivateControlExclusion>, FileError> {
        self.private_exclusions_with_move(None, None)
    }
    fn private_exclusions_for_move(&self, actor: &str, operation: &str) -> Result<Vec<PrivateControlExclusion>, FileError> {
        self.private_exclusions_with_move(Some((actor, operation)), None)
    }
    fn private_exclusions_with_move(&self, own: Option<(&str, &str)>, recycle_entities: Option<&[StoredIdentity]>)
        -> Result<Vec<PrivateControlExclusion>, FileError> {
        let mut exclusions = Vec::new();
        for root in self.store.roots()? {
            if let Some(private) = root.private_control {
                exclusions.push(PrivateControlExclusion {
                    parent: root.identity,
                    parent_birth: root.continuity.as_ref().and_then(|proof| proof.directories.first().map(|proof| proof.creation_time)),
                    name_utf16: private.name_utf16,
                    identity: Some(private.identity),
                    entity_birth: None,
                });
            }
        }
        for reservation in self.store.private_control_reservations()? {
            exclusions.push(PrivateControlExclusion {
                parent: reservation.parent.identity, parent_birth: Some(reservation.parent.creation_time),
                name_utf16: reservation.name_utf16,
                identity: reservation.created.map(|proof| proof.identity),
                entity_birth: None,
            });
        }
        exclusions.extend(self.store.overwrite_exclusions()?);
        exclusions.extend(self.store.directory_move_exclusions()?);
        exclusions.extend(self.store.directory_recycle_exclusions(recycle_entities)?);
        exclusions.extend(self.store.directory_purge_exclusions()?);
        exclusions.extend(self.store.cross_volume_exclusions(own)?);
        exclusions.extend(self.store.tree_move_exclusions(own)?);
        Ok(exclusions)
    }
    fn assert_public_name(exclusions: &[PrivateControlExclusion], parent: StoredSnapshot, name: &[u16]) -> Result<(), FileError> {
        for exclusion in exclusions {
            if !exclusion.name_utf16.is_empty() && exclusion.parent == parent.identity
                && exclusion.parent_birth.is_none_or(|birth| birth == parent.creation_time)
                && yichen_file_native::equivalent_existing_names(&exclusion.name_utf16, name)? {
                return Err(FileError::Denied);
            }
        }
        Ok(())
    }
    fn assert_owner_browse_public_name(exclusions: &[PrivateControlExclusion], parent: StoredSnapshot, name: &[u16]) -> Result<(), FileError> {
        if parent.creation_time > 0 {
            return Self::assert_public_name(exclusions, parent, name);
        }
        // Unknown birth in an owner read cap cannot clear a reserved private name.
        for exclusion in exclusions {
            if !exclusion.name_utf16.is_empty() && exclusion.parent == parent.identity
                && yichen_file_native::equivalent_existing_names(&exclusion.name_utf16, name)? {
                return Err(FileError::Denied);
            }
        }
        Ok(())
    }
    fn assert_public_entity(exclusions: &[PrivateControlExclusion], entity: &StoredSnapshot) -> Result<(), FileError> {
        // Private-control IDs remain conservative exclusions. A quarantined
        // overwrite additionally binds birth so a distinct entity is not held.
        if exclusions.iter().any(|exclusion| exclusion.identity == Some(entity.identity)
            && exclusion.entity_birth.is_none_or(|birth| birth == entity.creation_time)) {
            return Err(FileError::Denied);
        }
        Ok(())
    }
    fn root_is_quarantined(&self, root: &RootBinding) -> Result<bool, FileError> {
        Ok(root.identity_quarantine.is_some() || self.identity_quarantines.lock()
            .map_err(|_| FileError::Unavailable)?.contains(&(root.root_id.clone(), root.security_generation)))
    }
    fn quarantine_root<T>(&self, root: &RootBinding, reason: RootIdentityContradiction) -> Result<T, FileError> {
        self.identity_quarantines.lock().map_err(|_| FileError::Unavailable)?
            .insert((root.root_id.clone(), root.security_generation));
        match self.store.quarantine_root(root, reason) {
            Ok(()) => Err(FileError::Conflict),
            Err(FileError::StaleReference) => Err(FileError::StaleReference),
            _ => Err(FileError::IntakeUncertain),
        }
    }
    fn open_directory(
        &self,
        actor: &TrustedFileActor,
        root: &RootBinding,
        entry: &BoundEntry,
    ) -> Result<NativeDirectory, FileError> {
        self.open_directory_for_view(actor, root, entry, None)
    }
    fn open_directory_for_view(&self, actor: &TrustedFileActor, root: &RootBinding, entry: &BoundEntry,
        view: Option<&LocalFileReadView>) -> Result<NativeDirectory, FileError> {
        self.open_directory_capturing_parent(actor, root, entry, view, false).map(|(directory, _)| directory)
    }
    fn open_directory_capturing_parent(&self, actor: &TrustedFileActor, root: &RootBinding, entry: &BoundEntry,
        view: Option<&LocalFileReadView>, retain_parent: bool) -> Result<(NativeDirectory, Option<NativeDirectory>), FileError> {
        self.open_directory_checked(actor, root, entry, view, retain_parent, DirectoryChecks::PathBindings, None)
    }
    /// Only a request with an exact metadata batch may use this path. It must
    /// recheck the same batch before releasing any qualified view to the caller.
    fn open_directory_after_binding_batch(&self, actor: &TrustedFileActor, root: &RootBinding,
        entry: &BoundEntry) -> Result<NativeDirectory, FileError> {
        self.open_directory_checked(actor, root, entry, None, false, DirectoryChecks::PathBindingsAlreadyChecked, None)
            .map(|(directory, _)| directory)
    }
    fn open_directory_checked(&self, actor: &TrustedFileActor, root: &RootBinding, entry: &BoundEntry,
        view: Option<&LocalFileReadView>, retain_parent: bool, checks: DirectoryChecks,
        mut opened: Option<&mut Vec<(NativeDirectory, StoredSnapshot)>>)
        -> Result<(NativeDirectory, Option<NativeDirectory>), FileError> {
        if root.security_generation != entry.generation {
            return Err(FileError::StaleReference);
        }
        publications::check_root_publication(actor, root, entry)?;
        if !matches!(checks, DirectoryChecks::PathBindingsAlreadyChecked) {
            self.check_directory_path_bindings(actor, entry)?;
        }
        // Capturing an owner view proves only its held route. Fresh List
        // metadata retains the original request's location-proof watermark.
        let permission_observation = if opened.is_none() {
            Some(self.start_directory_permission_observation(root)?)
        } else { None };
        let scoped_recycle = matches!(checks, DirectoryChecks::OverwritePath);
        let mut directory = if opened.is_some() && actor.is_local_owner() {
            self.open_owner_browse_root(root, view)?
        } else if scoped_recycle {
            self.open_root_for_view_with_exclusions(root, view, true)?
        } else {
            self.open_root_for_view(root, view)?
        };
        if let Some(opened) = opened.as_deref_mut() {
            opened.push((directory.clone(), directory.snapshot()?.into()));
        }
        let exclusions = if scoped_recycle {
            let identities: Vec<_> = entry.path.iter().map(|part| part.identity).collect();
            self.private_exclusions_with_move(None, Some(&identities))?
        } else {
            self.private_exclusions()?
        };
        let mut parent = None;
        for (index, component) in entry.path.iter().enumerate() {
            if root.private_control.as_ref().is_some_and(|private| {
                private.identity == component.identity || private.name_utf16 == component.name
            }) {
                return Err(FileError::Denied);
            }
            Self::assert_public_name(&exclusions, directory.snapshot()?.into(), &component.name)?;
            let child = directory.open_directory(&OsString::from_wide(&component.name))?;
            if retain_parent && index + 1 == entry.path.len() {
                parent = Some(std::mem::replace(&mut directory, child));
            } else {
                directory = child;
            }
            let actual = directory.snapshot()?;
            Self::assert_public_entity(&exclusions, &actual.into())?;
            let actual_identity = StoredIdentity::from(actual.identity);
            if actual_identity != component.identity
                || (root.continuity.is_some() && component.creation_time.is_none())
                || component.creation_time.is_some_and(|birth| actual.creation_time != birth) {
                if actual_identity != component.identity && scoped_recycle {
                    // An externally moved, private identity must not be learned
                    // as a public permission-path replacement.
                    let actual_exclusions = self.store.directory_recycle_exclusions(Some(&[actual_identity]))?;
                    Self::assert_public_entity(&actual_exclusions, &actual.into())?;
                }
                if let Some(observation) = permission_observation {
                    self.observe_directory_mismatch(actor, root, &entry.path[..=index], actual.into(), observation)?;
                }
                return Err(FileError::StaleReference);
            }
            if let Some(opened) = opened.as_deref_mut() {
                opened.push((directory.clone(), actual.into()));
            }
        }
        Ok((directory, parent))
    }
    fn open_file(
        &self,
        actor: &TrustedFileActor,
        root: &RootBinding,
        entry: &BoundEntry,
        movable: bool,
    ) -> Result<NativeFile, FileError> {
        let mut parent = entry.clone();
        let name = parent.path.pop().ok_or(FileError::Denied)?;
        let directory = self.open_directory(actor, root, &parent)?;
        let exclusions = self.private_exclusions()?;
        Self::assert_public_name(&exclusions, directory.snapshot()?.into(), &name.name)?;
        let file = directory.open_file(&OsString::from_wide(&name.name), movable)?;
        let actual = StoredSnapshot::from(file.snapshot()?);
        Self::assert_public_entity(&exclusions, &actual)?;
        if actual.identity != entry.snapshot.identity {
            return Err(FileError::StaleReference);
        }
        if actual != entry.snapshot {
            return Err(FileError::Conflict);
        }
        Ok(file)
    }
    fn check_public_held_entity(&self, actor: &TrustedFileActor, root: &RootBinding, entry: &BoundEntry, actual: StoredSnapshot) -> Result<(), FileError> {
        let mut parent = entry.clone();
        let component = parent.path.pop().ok_or(FileError::Denied)?;
        let directory = self.open_directory(actor, root, &parent)?;
        let exclusions = self.private_exclusions()?;
        Self::assert_public_name(&exclusions, directory.snapshot()?.into(), &component.name)?;
        Self::assert_public_entity(&exclusions, &actual)
    }
    fn open_private(&self, root: &RootBinding) -> Result<NativePrivateDirectory, FileError> {
        let binding = root
            .private_control
            .as_ref()
            .ok_or(FileError::Unavailable)?;
        Ok(self.open_root(root)?.open_private_directory(
            &OsString::from_wide(&binding.name_utf16),
            binding.identity.into(),
        )?)
    }
    fn target(&self, root: &RootBinding, entry: &BoundEntry) -> FileAuthorizationTarget {
        directory_binding::authorization_target(root, entry)
    }
    fn authorize_in_snapshot(
        &self,
        snapshot: Option<&dyn LocalFileActionSnapshot>,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        authorize_file_action_snapshot(self.authorization.as_ref(), snapshot, actor, target, action)
    }
    fn recheck_snapshot(
        &self,
        snapshot: Option<&dyn LocalFileActionSnapshot>,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
        stamp: FileAuthorizationStamp,
    ) -> Result<(), FileError> {
        recheck_file_action_snapshot(self.authorization.as_ref(), snapshot, actor, target, action, stamp)
    }
    fn allowed_actions(
        &self,
        snapshot: Option<&dyn LocalFileActionSnapshot>,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        expected: Option<FileAuthorizationStamp>,
    ) -> Result<Vec<ServerFileAction>, FileError> {
        let mut allowed = Vec::new();
        let mut revision = expected;
        for action in file_actions() {
            match self.authorize_in_snapshot(snapshot, actor, target, action) {
                Ok(stamp) if revision.is_none_or(|expected| stamp == expected) => {
                    revision = Some(stamp);
                    allowed.push(action);
                }
                Ok(_) => return Err(FileError::Conflict),
                Err(FileError::Denied) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(allowed)
    }
    fn entry_view(
        &self,
        actor: &TrustedFileActor,
        root: &RootBinding,
        entry: BoundEntry,
        name: String,
        now: u64,
    ) -> Result<LocalFileEntryView, FileError> {
        let target = self.target(root, &entry);
        let snapshot = self.authorization.action_snapshot(actor)?;
        let allowed = self.allowed_actions(snapshot.as_deref(), actor, &target, None)?;
        if let Some(action) = allowed.first() {
            let stamp = self.authorize_in_snapshot(snapshot.as_deref(), actor, &target, *action)?;
            self.recheck_snapshot(snapshot.as_deref(), actor, &target, *action, stamp)?;
        }
        self.issue_view(actor, entry, name, allowed, now)
    }
    fn issue_view(
        &self,
        actor: &TrustedFileActor,
        entry: BoundEntry,
        name: String,
        allowed: Vec<ServerFileAction>,
        now: u64,
    ) -> Result<LocalFileEntryView, FileError> {
        self.issue_view_scoped(actor, entry, name, allowed, now, None)
    }
    fn issue_view_scoped(&self, actor: &TrustedFileActor, entry: BoundEntry, name: String,
        allowed: Vec<ServerFileAction>, now: u64, scope: Option<&BrowseScope>) -> Result<LocalFileEntryView, FileError> {
        let bookmark = entry.snapshot.directory.then(|| (entry.clone(), name.clone()));
        let (mut views, _) = self.issue_views_scoped(actor, vec![(entry, name, allowed)], None, now, scope)?;
        if let (Some(scope), Some((entry, name))) = (scope, bookmark) {
            let old_directory = {
                self.registry.lock().map_err(|_| FileError::Unavailable)?.bookmark(&actor.binding(), scope, entry, name, now)?
            };
            drop(old_directory);
        }
        let mut result = views.pop().ok_or(FileError::Unavailable)?;
        if let Some(scope) = scope { self.attach_display_directory(actor, &scope.lease(), &mut result, now)?; }
        Ok(result)
    }
    fn issue_views_scoped(&self, actor: &TrustedFileActor, entries: Vec<(BoundEntry, String, Vec<ServerFileAction>)>,
        cursor: Option<Cursor>, now: u64, scope: Option<&BrowseScope>) -> Result<(Vec<LocalFileEntryView>, Option<String>), FileError> {
        self.issue_views_scoped_with_owner(actor, entries, cursor, now, scope, None)
    }
    fn issue_views_scoped_with_owner(&self, actor: &TrustedFileActor, entries: Vec<(BoundEntry, String, Vec<ServerFileAction>)>,
        cursor: Option<Cursor>, now: u64, scope: Option<&BrowseScope>, owner_install: Option<OwnerBrowseInstall>)
        -> Result<(Vec<LocalFileEntryView>, Option<String>), FileError> {
        if owner_install.as_ref().is_some_and(|install| !actor.is_local_owner() || scope != Some(&install.scope)) {
            return Err(FileError::Denied);
        }
        if entries.len() > usize::from(LOCAL_FILE_LIST_PAGE_MAX) {
            return Err(FileError::LimitExceeded);
        }
        let installs_bookmark = owner_install.as_ref().is_some_and(|install| install.bookmark.is_some());
        let binding = actor.binding();
        let expires = now.saturating_add(REF_TTL_MS);
        let mut views = Vec::with_capacity(entries.len());
        let mut leases = Vec::with_capacity(entries.len());
        let mutation_roots = self.store.roots()?;
        for (entry, name, allowed) in entries {
            let id = token()?;
            let action_root = mutation_roots.iter().find(|root| root.root_id == entry.root_id);
            // Grants remain authorization intent. A view promises only actions
            // executable by this source profile, for owners and members alike.
            let allowed = action_root.map(|root| available_actions(root.network, &allowed)).unwrap_or_default();
            let mutation_actions = action_root
                .map(|root| -> Result<Vec<ServerFileAction>, FileError> {
                    if self.root_is_quarantined(root)? { Ok(vec![]) }
                    else { Ok(mutation_support::actions(actor, root, &entry)) }
                }).transpose()?;
            views.push(LocalFileEntryView {
                entry_ref: id.clone(),
                display_name: name,
                kind: if entry.snapshot.directory {
                    LocalFileEntryKind::Directory
                } else {
                    LocalFileEntryKind::File
                },
                revision: object_revision(entry.snapshot),
                byte_length: if entry.snapshot.directory {
                    None
                } else {
                    Some(entry.snapshot.length)
                },
                allowed_actions: allowed,
                mutation_actions,
                display_selector: None,
            });
            leases.push((id, EntryLease { actor: binding.clone(), expires, entry, scope: scope.cloned() }));
        }
        let cursor = cursor.map(|cursor| token().map(|id| (id, cursor))).transpose()?;
        let next_cursor = cursor.as_ref().map(|(id, _)| id.clone());
        let old_directory = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            if let Some(scope) = scope { registry.check_browse_scope(&binding, scope, now)?; }
            if let Some(install) = &owner_install {
                registry.check_browse_bookmark(&binding, &install.scope, install.expected_bookmark.as_ref(), now)?;
            }
            registry.issue_batch(leases, cursor, now)?;
            owner_install.and_then(|install| registry.install_owner_directory(install))
        };
        drop(old_directory);
        if installs_bookmark {
            if let (Some(scope), Some(directory)) = (scope, views.last_mut()) {
                self.attach_display_directory(actor, &scope.lease(), directory, now)?;
            }
        }
        Ok((views, next_cursor))
    }
    fn resolve(
        &self,
        actor: &TrustedFileActor,
        id: &str,
        now: u64,
    ) -> Result<BoundEntry, FileError> {
        self.check_actor(actor)?;
        let entry = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            let lease = registry.entries.get(id).ok_or(FileError::Denied)?;
            if lease.actor != actor.binding() { return Err(FileError::Denied); }
            if lease.expires <= now { return Err(FileError::StaleReference); }
            lease.entry.clone()
        };
        self.check_directory_bindings(actor, &entry)?;
        Ok(entry)
    }
}

struct KnownFileActionQualification {
    snapshot: Option<Arc<dyn LocalFileActionSnapshot>>,
    target: FileAuthorizationTarget,
    action: ServerFileAction,
    stamp: FileAuthorizationStamp,
}

impl KnownFileActionQualification {
    fn recheck(&self, authorization: &dyn LocalFileAuthorizationPort, actor: &TrustedFileActor,
        actual_target: &FileAuthorizationTarget) -> Result<(), FileError> {
        if actual_target != &self.target { return Err(FileError::StaleReference); }
        recheck_file_action_snapshot(authorization, self.snapshot.as_deref(), actor,
            actual_target, self.action, self.stamp)
    }
}

fn authorize_file_action_snapshot(authorization: &dyn LocalFileAuthorizationPort,
    snapshot: Option<&dyn LocalFileActionSnapshot>, actor: &TrustedFileActor,
    target: &FileAuthorizationTarget, action: ServerFileAction) -> Result<FileAuthorizationStamp, FileError> {
    match snapshot {
        Some(snapshot) => snapshot.authorize(target, action),
        None => authorization.authorize(actor, target, action),
    }
}

fn recheck_file_action_snapshot(authorization: &dyn LocalFileAuthorizationPort,
    snapshot: Option<&dyn LocalFileActionSnapshot>, actor: &TrustedFileActor,
    target: &FileAuthorizationTarget, action: ServerFileAction, stamp: FileAuthorizationStamp)
    -> Result<(), FileError> {
    let current = authorization.action_snapshot(actor)?;
    match (snapshot, current.as_deref()) {
        (Some(previous), Some(current)) if previous.revision_key() == current.revision_key() => {
            if current.authorize(target, action)? == stamp { Ok(()) } else { Err(FileError::Conflict) }
        }
        (None, None) if authorization.authorize(actor, target, action)? == stamp => Ok(()),
        _ => Err(FileError::Conflict),
    }
}

// The target is already trusted DB/ref metadata. This gate grants only the
// requested action before native qualification, then checks its real target.
fn qualify_known_file_action<T>(authorization: &dyn LocalFileAuthorizationPort,
    actor: &TrustedFileActor, target: FileAuthorizationTarget, action: ServerFileAction,
    qualify: impl FnOnce(&KnownFileActionQualification) -> Result<(T, FileAuthorizationTarget), FileError>)
    -> Result<(T, KnownFileActionQualification), FileError> {
    let snapshot = authorization.action_snapshot(actor)?;
    let stamp = authorize_file_action_snapshot(authorization, snapshot.as_deref(), actor, &target, action)?;
    let qualified = KnownFileActionQualification { snapshot, target, action, stamp };
    let (result, actual_target) = qualify(&qualified)?;
    qualified.recheck(authorization, actor, &actual_target)?;
    Ok((result, qualified))
}

#[cfg(test)]
#[path = "domain/authorization_order_tests.rs"]
mod authorization_order_tests;

fn elapsed_now(now: u64, started: std::time::Instant) -> u64 {
    now.saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX))
}
fn root_matches_source(root: &RootBinding, source: &ConnectedRoot) -> bool {
    root.host_path_utf16 == source.path.as_os_str().encode_wide().collect::<Vec<_>>()
        && root.trusted_source_utf16 == source.source.encode_wide().collect::<Vec<_>>()
        && root.network == source.network
}
struct PreparedMutation {
    intent: StoredIntent,
    root: RootBinding,
    source: Option<BoundEntry>,
    parent: BoundEntry,
    name: Option<String>,
    action: ServerFileAction,
    checks: Vec<(
        FileAuthorizationTarget,
        ServerFileAction,
        FileAuthorizationStamp,
    )>,
}
fn root_capabilities(network: bool) -> Vec<ServerFileAction> {
    let mut actions = vec![
        ServerFileAction::List,
        ServerFileAction::ReadPreview,
        ServerFileAction::Download,
        ServerFileAction::CreateFile,
        ServerFileAction::Mkdir,
        ServerFileAction::Delete,
        ServerFileAction::MoveRename,
    ];
    if network { actions.push(ServerFileAction::ModifyExisting); }
    actions
}

fn available_actions(network: bool, grants: &[ServerFileAction]) -> Vec<ServerFileAction> {
    if !network { return grants.to_vec(); }
    let supported = root_capabilities(network);
    grants.iter().copied().filter(|action| supported.contains(action)).collect()
}

pub(crate) fn validate_operation(id: &str) -> Result<(), FileError> {
    if id.is_empty() || id.len() > 128 || !id.is_ascii() || id.chars().any(char::is_whitespace) {
        Err(FileError::InvalidRequest)
    } else {
        Ok(())
    }
}

use yichen_transfer::core::{
    AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, SourceSnapshot, TransferSink,
    TransferSource,
};

#[derive(Debug, Clone, Copy)]
pub struct FileTransferLimits {
    pub max_object_bytes: u64,
    pub max_chunk_bytes: u32,
}
pub const LOCAL_FILE_STAGING_CHUNK_LIMIT: u64 = 65_536;
pub const LOCAL_FILE_STAGING_CHUNK_PAGE_LIMIT: u32 = 256;

pub struct VerifiedStagingChunkPage {
    pub chunks: Vec<VerifiedTransferChunk>,
    pub next_after_offset: Option<u64>,
}

fn check_download_chunk_budget(descriptor: &UnifiedTransferDescriptor) -> Result<(), FileError> {
    if descriptor.chunk_bytes == 0
        || descriptor
            .total_bytes
            .div_ceil(u64::from(descriptor.chunk_bytes))
            > LOCAL_FILE_STAGING_CHUNK_LIMIT
    {
        return Err(FileError::LimitExceeded);
    }
    Ok(())
}
impl Default for FileTransferLimits {
    fn default() -> Self {
        Self {
            max_object_bytes: 64 * 1024 * 1024 * 1024,
            max_chunk_bytes: 1_048_576,
        }
    }
}

pub struct LocalFileTransferSource {
    manager: Arc<LocalFileManager>,
    actor: TrustedFileActor,
    location: SourceLocation,
    file: NativeFile,
    object: TransferObjectRef,
    max_chunk_bytes: u32,
    selection_operation: Option<String>,
    selection_ancestors: Option<SelectedSourceAncestors>,
}
impl LocalFileTransferSource {
    /// A native selection's durable operation, not a renderer reference or task.
    /// After current IO has returned, dropping the source releases its held file;
    /// this immutable proof remains available for the original-operation reopen.
    pub fn selected_source_operation(&self) -> Option<&str> {
        self.selection_operation.as_deref()
    }
    /// Validates this immutable source while a trusted host records acceptance
    /// of an already-bound local save intent. This does not commit a file, grant
    /// a sink, or take a file-effect turn. The callback is local canonical CAS
    /// only; the receiver's later native commit has its own effect FIFO/receipt.
    pub fn with_download_acceptance<T>(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        expected_device_public_key: Option<&str>,
        accept: impl FnOnce() -> Result<T, FileError>,
    ) -> Result<T, FileError> {
        let (bound_root, entry) = self.location.bound()?;
        context.validate().map_err(|_| FileError::InvalidRequest)?;
        descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        self.manager.check_transfer_context(&self.actor, context)?;
        match (&self.actor, expected_device_public_key) {
            (TrustedFileActor::LocalOwner { .. }, None) => {}
            (TrustedFileActor::ServerMember { .. }, Some(key))
                if key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()) => {}
            _ => return Err(FileError::Denied),
        }
        if descriptor.direction != TransferDirection::Download
            || descriptor.identity.source_id != context.source_id
            || descriptor.source != self.object
            || descriptor.total_bytes != entry.snapshot.length
            || descriptor.chunk_bytes > self.max_chunk_bytes
        {
            return Err(FileError::Conflict);
        }
        let authorized_root = self.manager.root(&bound_root.root_id)?;
        self.manager.check_published(&self.actor, &authorized_root)?;
        if authorized_root.security_generation != bound_root.security_generation
            || authorized_root.identity != bound_root.identity
        {
            return Err(FileError::StaleReference);
        }
        let target = self.manager.target(&authorized_root, entry);
        let stamp = self.manager.authorization.authorize(
            &self.actor,
            &target,
            ServerFileAction::Download,
        )?;
        let mut accept = Some(accept);
        let mut result = None;
        let accepted = self.manager.with_permission_observation_fence(|| self.manager.authorization.fenced_download_acceptance(
            &self.actor,
            &target,
            stamp,
            expected_device_public_key,
            &mut || {
                self.manager.store.with_effect_transaction(|tx| {
                    root_lock(tx, &bound_root.root_id)?;
                    let _effect = self.manager.effect.lock().map_err(|_| FileError::Unavailable)?;
                    let root = PostgresLocalFileStore::load_root(tx, &bound_root.root_id)?;
                    self.manager.check_published(&self.actor, &root)?;
                    if root.security_generation != authorized_root.security_generation
                        || root.definition_version != authorized_root.definition_version
                        || root.identity != authorized_root.identity
                    {
                        return Err(FileError::StaleReference);
                    }
                    let mut parent = entry.clone();
                    parent.path.pop().ok_or(FileError::StorageIntegrity)?;
                    self.manager.open_directory(&self.actor, &root, &parent)?;
                    if StoredSnapshot::from(self.file.snapshot()?) != entry.snapshot {
                        return Err(FileError::StaleReference);
                    }
                    self.manager.check_public_held_entity(&self.actor, &root, entry, self.file.snapshot()?.into())?;
                    let value = accept.take().ok_or(FileError::StorageIntegrity)?()?;
                    // The canonical CAS may already be committed. A lost or
                    // changed postcondition is uncertainty, not retry authority.
                    self.manager.open_directory(&self.actor, &root, &parent)
                        .map_err(|_| FileError::EffectUncertain)?;
                    if StoredSnapshot::from(self.file.snapshot()
                        .map_err(|_| FileError::EffectUncertain)?) != entry.snapshot
                    {
                        return Err(FileError::EffectUncertain);
                    }
                    self.manager.check_public_held_entity(&self.actor, &root, entry, self.file.snapshot().map_err(|_| FileError::EffectUncertain)?.into())
                        .map_err(|_| FileError::EffectUncertain)?;
                    result = Some(value);
                    Ok(())
                })
            },
        ));
        self.manager.finish_permission_observations(&self.actor);
        accepted?;
        result.ok_or(FileError::StorageIntegrity)
    }
    /// Queue visibility is not file metadata permission. This never changes the
    /// immutable source actor or hands its opaque view reference to the viewer.
    pub fn authorize_view_for(&self, viewer: &TrustedFileActor) -> Result<(), FileError> {
        if let SourceLocation::NativeOwnerSelection(proof) = &self.location {
            if viewer != &self.actor { return Err(FileError::Denied); }
            return self.manager.check_selected_source_held(viewer, proof, &self.file,
                self.selection_ancestors.as_ref().ok_or(FileError::StorageIntegrity)?);
        }
        let (root, entry) = self.location.bound()?;
        self.manager
            .authorize_bound_metadata(viewer, root, entry, || {
                Ok(self.file.snapshot()?.into())
            })
    }
    /// A safe label is released only after the same current viewer/entity checks.
    /// The captured name is one component, not a host path or an opaque ID label.
    pub fn visible_display_name_for(&self, viewer: &TrustedFileActor) -> Result<String, FileError> {
        self.authorize_view_for(viewer)?;
        let name = self.location.name()?;
        Ok(display_name(&OsString::from_wide(name)))
    }
    /// Renew source-session qualification, not its object or transfer version.
    pub fn reauthenticate_source(
        &mut self,
        actual_actor: &TrustedFileActor,
    ) -> Result<(), FileError> {
        let (bound_root, entry) = self.location.bound()?;
        if !matches!(
            (&self.actor, actual_actor),
            (
                TrustedFileActor::ServerMember { .. },
                TrustedFileActor::ServerMember { .. }
            )
        ) || self.actor.task_owner() != actual_actor.task_owner()
        {
            return Err(FileError::Denied);
        }
        self.manager.check_actor(actual_actor)?;
        let root = self.manager.root(&bound_root.root_id)?;
        self.manager.check_published(actual_actor, &root)?;
        if root.security_generation != bound_root.security_generation
            || root.identity != bound_root.identity
        {
            return Err(FileError::StaleReference);
        }
        let target = self.manager.target(&root, entry);
        let stamp = self.manager.authorization.authorize(
            actual_actor,
            &target,
            ServerFileAction::Download,
        )?;
        let mut parent = entry.clone();
        parent.path.pop().ok_or(FileError::Denied)?;
        self.manager.open_directory(actual_actor, &root, &parent)?;
        self.manager.check_public_held_entity(actual_actor, &root, entry, self.file.snapshot()?.into())?;
        if StoredSnapshot::from(self.file.snapshot()?) != entry.snapshot {
            return Err(FileError::StaleReference);
        }
        if self.manager.authorization.authorize(
            actual_actor,
            &target,
            ServerFileAction::Download,
        )? != stamp
        {
            return Err(FileError::Conflict);
        }
        self.actor = actual_actor.clone();
        Ok(())
    }
}
impl TransferSource for LocalFileTransferSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.object.clone(),
            total_bytes: self.location.snapshot().length,
        })
    }
    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.object {
            return Err(CoreError::Conflict);
        }
        if length > self.max_chunk_bytes {
            return Err(CoreError::LimitExceeded);
        }
        if let SourceLocation::NativeOwnerSelection(proof) = &self.location {
            let ancestors = self.selection_ancestors.as_ref().ok_or(CoreError::SourceUnavailable)?;
            self.manager.check_selected_source_held(&self.actor, proof, &self.file, ancestors).map_err(core_error)?;
            let bytes = self.file.read_range(proof.snapshot.into(), offset, length)
                .map_err(|error| core_error(error.into()))?;
            self.manager.check_selected_source_held(&self.actor, proof, &self.file, ancestors).map_err(core_error)?;
            return Ok(bytes);
        }
        let (bound_root, entry) = self.location.bound().map_err(core_error)?;
        let target = self.manager.target(bound_root, entry);
        self.manager
            .authorization
            .authorize(&self.actor, &target, ServerFileAction::Download)
            .map_err(core_error)?;
        let root = self.manager.root(&bound_root.root_id).map_err(core_error)?;
        if root.security_generation != bound_root.security_generation
            || root.identity != bound_root.identity
        {
            return Err(CoreError::Conflict);
        }
        self.manager
            .check_published(&self.actor, &root)
            .map_err(core_error)?;
        self.manager.check_public_held_entity(&self.actor, &root, entry, self.file.snapshot().map_err(|error| core_error(error.into()))?.into()).map_err(core_error)?;
        let bytes = self
            .file
            .read_range(entry.snapshot.into(), offset, length)
            .map_err(|error| core_error(error.into()))?;
        self.manager
            .authorization
            .authorize(&self.actor, &target, ServerFileAction::Download)
            .map_err(core_error)?;
        self.manager.check_public_held_entity(&self.actor, &root, entry, self.file.snapshot().map_err(|error| core_error(error.into()))?.into()).map_err(core_error)?;
        Ok(bytes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StagingBinding {
    owner_binding: String,
    #[serde(flatten)]
    destination: SinkDestination,
    name: String,
    stage_name: String,
    stage_identity: StoredIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage_creation_time: Option<i64>,
    sink_object: TransferObjectRef,
    operation_id: String,
    total_bytes: u64,
    max_chunk_bytes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    download_receiver: Option<DownloadReceiverBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preparation_source: Option<DownloadPreparationSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upload_preparation: Option<UploadPreparationSource>,
}
impl StagingBinding {
    fn bound(&self) -> Result<&BoundSinkDestination, FileError> { self.destination.bound() }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DownloadReceiverBinding {
    source_id: String,
    actor: TransferActor,
}
impl DownloadReceiverBinding {
    fn check(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), FileError> {
        descriptor
            .validate()
            .map_err(|_| FileError::InvalidRequest)?;
        context.validate().map_err(|_| FileError::InvalidRequest)?;
        if descriptor.direction != TransferDirection::Download
            || descriptor.identity.source_id != self.source_id
            || context.source_id != self.source_id
            || context.actor != self.actor
            || !matches!(self.actor, TransferActor::ServerMember { .. } | TransferActor::LocalCaller { .. })
        {
            return Err(FileError::Denied);
        }
        Ok(())
    }
    fn check_device(&self, local_actor: &TrustedFileActor) -> Result<(), FileError> {
        match (local_actor, &self.actor) {
            (
                TrustedFileActor::LocalOwner { owner_id, personal_workspace_id, device_id },
                TransferActor::LocalCaller { caller_id, device_id: source_device },
            ) if owner_id == caller_id && device_id == source_device
                && personal_workspace_id == &self.source_id => Ok(()),
            (
                TrustedFileActor::LocalOwner { device_id, .. },
                TransferActor::ServerMember {
                    device_id: source_device,
                    ..
                },
            ) if device_id == source_device => Ok(()),
            _ => Err(FileError::Denied),
        }
    }
}

struct DownloadSourceAuthority {
    context: AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
}

/// Staging is a T0 sink, never a JSON byte API. Exact descriptor and same-device
/// task ownership survive reconnection; every invocation reauthorizes A1.
pub struct LocalFileTransferSink {
    manager: Arc<LocalFileManager>,
    actor: TrustedFileActor,
    staging_id: String,
    binding: StagingBinding,
    descriptor: Option<UnifiedTransferDescriptor>,
    download_source: Option<DownloadSourceAuthority>,
    receiving_download: bool,
    published_entry: Option<BoundEntry>,
    file: NativeFile,
    selected_destination: Option<selected_destination::HeldSelectedDestination>,
}

impl LocalFileManager {
    fn authorize_bound_metadata(
        &self,
        viewer: &TrustedFileActor,
        bound_root: &RootBinding,
        entry: &BoundEntry,
        current_entity: impl FnOnce() -> Result<StoredSnapshot, FileError>,
    ) -> Result<(), FileError> {
        self.check_actor(viewer)?;
        let root = self.root(&bound_root.root_id)?;
        self.check_published(viewer, &root)?;
        if root.security_generation != bound_root.security_generation
            || root.identity != bound_root.identity
        {
            return Err(FileError::StaleReference);
        }
        let mut parent = entry.clone();
        parent.path.pop();
        let parent_target = self.target(&root, &parent);
        let policy = self.authorization.action_snapshot(viewer)?;
        let stamp = self.authorize_in_snapshot(
            policy.as_deref(),
            viewer,
            &parent_target,
            ServerFileAction::List,
        )?;
        let target = self.target(&root, entry);
        if self
            .allowed_actions(policy.as_deref(), viewer, &target, Some(stamp))?
            .is_empty()
        {
            return Err(FileError::Denied);
        }
        self.open_directory(viewer, &root, &parent)?;
        let actual = current_entity()?;
        self.check_public_held_entity(viewer, &root, entry, actual)?;
        if actual != entry.snapshot {
            return Err(FileError::StaleReference);
        }
        self.recheck_snapshot(
            policy.as_deref(),
            viewer,
            &parent_target,
            ServerFileAction::List,
            stamp,
        )?;
        Ok(())
    }

    pub fn transfer_source(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        entry_ref: &str,
        expected_revision: &str,
        limits: FileTransferLimits,
        now: u64,
    ) -> Result<LocalFileTransferSource, FileError> {
        if limits.max_chunk_bytes == 0 || limits.max_chunk_bytes > TRANSFER_CHUNK_BYTES {
            return Err(FileError::LimitExceeded);
        }
        let entry = self.resolve(actor, entry_ref, now)?;
        if entry.snapshot.directory || entry.snapshot.length > limits.max_object_bytes {
            return Err(FileError::LimitExceeded);
        }
        if object_revision(entry.snapshot) != expected_revision {
            return Err(FileError::Conflict);
        }
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        self.authorization.authorize(
            actor,
            &self.target(&root, &entry),
            ServerFileAction::Download,
        )?;
        let file = self.open_file(actor, &root, &entry, false)?;
        let object = TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: entry_ref.into(),
            version: expected_revision.into(),
            binding_generation: root.security_generation,
        };
        Ok(LocalFileTransferSource {
            manager: self.clone(),
            actor: actor.clone(),
            location: SourceLocation::BoundRoot { root, entry },
            file,
            object,
            max_chunk_bytes: limits.max_chunk_bytes,
            selection_operation: None,
            selection_ancestors: None,
        })
    }
    /// The name and overwrite choice are explicit, distinct intents. Creating
    /// never truncates an existing target. The returned opaque sink is then bound
    /// to exactly one validated T0 descriptor.
    pub fn prepare_transfer_sink(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        parent_ref: &str,
        name: &str,
        overwrite: Option<(&str, &str)>,
        operation_id: &str,
        total_bytes: u64,
        limits: FileTransferLimits,
        now: u64,
    ) -> Result<LocalFileTransferSink, FileError> {
        self.prepare_sink(actor, parent_ref, name, overwrite, operation_id, total_bytes,
            limits, now, None, None)
    }

    fn prepare_sink(
        self: &Arc<Self>, actor: &TrustedFileActor, parent_ref: &str, name: &str,
        overwrite: Option<(&str, &str)>, operation_id: &str, total_bytes: u64,
        limits: FileTransferLimits, now: u64,
        preparation_source: Option<DownloadPreparationSource>,
        upload_preparation: Option<UploadPreparationSource>,
    ) -> Result<LocalFileTransferSink, FileError> {
        let started = std::time::Instant::now();
        validate_operation(operation_id)?;
        if preparation_source.is_some() && upload_preparation.is_some() {
            return Err(FileError::Conflict);
        }
        let upload_preparation::UploadDestination { root, parent, target, _held_parent,
            mut held_target } = self.resolve_upload_destination(actor, parent_ref, name,
                overwrite, total_bytes, limits, now)?;
        let expected_target_sha256 = if let Some(file) = &mut held_target {
            let length = file.snapshot()?.length;
            Some(hash_file(file, length)?)
        } else {
            None
        };
        let private = self.open_private(&root)?;
        let id = token()?;
        let stage_name = format!("stage-{id}");
        if let Some(source) = &preparation_source {
            source.check_owner(actor)?;
            if source.total_bytes != total_bytes {
                return Err(FileError::Conflict);
            }
            let plan = download_preparation::PreparationPlan {
                source: source.clone(), destination: SinkDestination::BoundRoot(BoundSinkDestination {
                    root: root.clone(), parent: parent.clone(), target: target.clone(),
                    expected_target_sha256: expected_target_sha256.clone() }),
                name: name.into(), stage_name: stage_name.clone(),
                max_chunk_bytes: limits.max_chunk_bytes,
            };
            self.store.reserve_download_preparation(&id, &actor.task_owner(), &root.root_id,
                operation_id, &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?,
                elapsed_now(now, started))?;
        } else if let Some(source) = &upload_preparation {
            source.check_actor(self, actor)?;
            if source.total_bytes != total_bytes || source.identity.idempotency_key != operation_id {
                return Err(FileError::Conflict);
            }
            let plan = upload_preparation::PreparationPlan {
                kind: "upload".into(), source: source.clone(), root: root.clone(), parent: parent.clone(),
                target: target.clone(), expected_target_sha256: expected_target_sha256.clone(),
                name: name.into(), stage_name: stage_name.clone(), max_chunk_bytes: limits.max_chunk_bytes,
            };
            self.store.reserve_download_preparation(&id, &actor.task_owner(), &root.root_id,
                operation_id, &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?,
                elapsed_now(now, started))?;
        }
        let durable_preparation = preparation_source.is_some() || upload_preparation.is_some();
        let created = (|| {
            let file = private.create_staging(&stage_name)?;
            if durable_preparation { file.sync()?; }
            let snapshot = file.snapshot()?;
            if snapshot.directory || snapshot.length != 0
                || (durable_preparation && snapshot.creation_time <= 0) {
                return Err(FileError::StorageIntegrity);
            }
            Ok((file, snapshot))
        })();
        let (file, stage_snapshot) = match created {
            Ok(value) => value,
            Err(error) => {
                if durable_preparation {
                    self.store.uncertain_download_preparation(&id, &actor.task_owner());
                    return Err(FileError::EffectUncertain);
                }
                return Err(error);
            }
        };
        let sink_object = TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: id.clone(),
            version: target.as_ref().map_or_else(
                || object_revision(parent.snapshot),
                |target| object_revision(target.snapshot),
            ),
            binding_generation: root.security_generation,
        };
        let binding = StagingBinding {
            owner_binding: actor.task_owner(),
            destination: SinkDestination::BoundRoot(BoundSinkDestination {
                root, parent, target, expected_target_sha256 }),
            name: name.into(),
            stage_name,
            stage_identity: stage_snapshot.identity.into(),
            stage_creation_time: (stage_snapshot.creation_time > 0).then_some(stage_snapshot.creation_time),
            sink_object,
            operation_id: operation_id.into(),
            total_bytes,
            max_chunk_bytes: limits.max_chunk_bytes,
            download_receiver: None,
            preparation_source,
            upload_preparation,
        };
        if durable_preparation {
            self.check_actor(actor)?;
            let bound = binding.bound()?;
            let current = self.root(&bound.root.root_id)?;
            if current.identity != bound.root.identity
                || current.security_generation != bound.root.security_generation {
                self.store.uncertain_download_preparation(&id, &actor.task_owner());
                return Err(FileError::EffectUncertain);
            }
            self.open_directory(actor, &current, &bound.parent)?;
            self.store.complete_download_preparation(&id, &actor.task_owner(), &binding,
                elapsed_now(now, started))?;
        }
        let receiving_download = binding.preparation_source.is_some();
        Ok(LocalFileTransferSink {
            manager: self.clone(),
            actor: actor.clone(),
            staging_id: id,
            binding,
            descriptor: None,
            download_source: None,
            receiving_download,
            published_entry: None,
            file,
            selected_destination: None,
        })
    }

    /// The destination is chosen and authorized locally before the source host
    /// freezes its one canonical descriptor using this opaque sink object.
    pub fn prepare_download_receiver(
        self: &Arc<Self>,
        local_actor: &TrustedFileActor,
        parent_ref: &str,
        name: &str,
        overwrite: Option<(&str, &str)>,
        operation_id: &str,
        total_bytes: u64,
        limits: FileTransferLimits,
        now: u64,
    ) -> Result<LocalFileTransferSink, FileError> {
        if !local_actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        if limits.max_chunk_bytes == 0
            || total_bytes.div_ceil(u64::from(limits.max_chunk_bytes))
                > LOCAL_FILE_STAGING_CHUNK_LIMIT
        {
            return Err(FileError::LimitExceeded);
        }
        let mut sink = self.prepare_transfer_sink(
            local_actor,
            parent_ref,
            name,
            overwrite,
            operation_id,
            total_bytes,
            limits,
            now,
        )?;
        sink.receiving_download = true;
        Ok(sink)
    }
    pub fn resume_transfer_sink(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        staging_id: &str,
        descriptor: &UnifiedTransferDescriptor,
    ) -> Result<LocalFileTransferSink, FileError> {
        self.resume_sink(actor, staging_id, descriptor, None)
    }

    pub fn resume_download_receiver(
        self: &Arc<Self>,
        local_actor: &TrustedFileActor,
        staging_id: &str,
        descriptor: &UnifiedTransferDescriptor,
        source_context: &AuthenticatedTransferContext,
        source_guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    ) -> Result<LocalFileTransferSink, FileError> {
        if !local_actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        check_download_chunk_budget(descriptor)?;
        source_guard
            .authorize(source_context, descriptor, AuthorizationPoint::Resume)
            .map_err(file_error_from_core)?;
        self.resume_sink(
            local_actor,
            staging_id,
            descriptor,
            Some(DownloadSourceAuthority {
                context: source_context.clone(),
                guard: source_guard,
            }),
        )
    }

    fn resume_sink(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        staging_id: &str,
        descriptor: &UnifiedTransferDescriptor,
        download_source: Option<DownloadSourceAuthority>,
    ) -> Result<LocalFileTransferSink, FileError> {
        self.check_actor(actor)?;
        let (stored, binding): (serde_json::Value, StagingBinding) =
            self.store.load_staging(staging_id, &actor.task_owner())?;
        if serde_json::from_value::<UnifiedTransferDescriptor>(stored)
            .map_err(|_| FileError::StorageIntegrity)?
            != *descriptor
        {
            return Err(FileError::Conflict);
        }
        match (&binding.download_receiver, &download_source) {
            (None, None) if descriptor.direction == TransferDirection::Upload => {}
            (Some(receiver), Some(source)) if actor.is_local_owner() => {
                receiver.check(descriptor, &source.context)?;
                receiver.check_device(actor)?;
            }
            _ => return Err(FileError::Denied),
        }
        if binding.destination.selected().is_some() {
            if download_source.is_none() || !actor.is_local_owner() { return Err(FileError::Denied); }
            return self.reopen_selected_receiver(actor, staging_id, binding, download_source);
        }
        let bound = binding.bound()?;
        let root = self.root(&bound.root.root_id)?;
        qualify_writable_root(&root)?;
        if root.security_generation != bound.root.security_generation
            || root.identity != bound.root.identity
        {
            return Err(FileError::Conflict);
        }
        self.check_published(actor, &root)?;
        self.recheck_entry_batch(actor, &[&bound.parent, bound.target.as_ref().unwrap_or(&bound.parent)])?;
        let target = self.target(&root, bound.target.as_ref().unwrap_or(&bound.parent));
        let action = if bound.target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile };
        let (file, _) = qualify_known_file_action(self.authorization.as_ref(), actor, target, action, |_| {
            self.open_directory(actor, &root, &bound.parent)?;
            let file = self.open_private(&root)?.open_staging(OsStr::new(&binding.stage_name))?;
            check_staging_entity(&binding, file.snapshot()?.into())?;
            self.recheck_entry_batch(actor, &[&bound.parent, bound.target.as_ref().unwrap_or(&bound.parent)])?;
            Ok((file, self.target(&root, bound.target.as_ref().unwrap_or(&bound.parent))))
        })?;
        Ok(LocalFileTransferSink {
            manager: self.clone(),
            actor: actor.clone(),
            staging_id: staging_id.into(),
            binding,
            descriptor: Some(descriptor.clone()),
            receiving_download: download_source.is_some(),
            published_entry: None,
            download_source,
            file,
            selected_destination: None,
        })
    }
}

impl LocalFileTransferSink {
    /// Only the intended public destination metadata is eligible for projection;
    /// this is never an authorization to inspect the internal staging object.
    pub fn authorize_view_for(&self, viewer: &TrustedFileActor) -> Result<(), FileError> {
        if self.binding.destination.selected().is_some() {
            if viewer != &self.actor || !viewer.is_local_owner() { return Err(FileError::Denied); }
            return self.check_destination();
        }
        let bound = self.binding.bound()?;
        let entry = self
            .published_entry
            .as_ref()
            .or(bound.target.as_ref())
            .ok_or(FileError::Unavailable)?;
        self.manager
            .authorize_bound_metadata(viewer, &bound.root, entry, || {
                Ok(self.file.snapshot()?.into())
            })
    }
    pub fn visible_display_name_for(&self, viewer: &TrustedFileActor) -> Result<String, FileError> {
        self.authorize_view_for(viewer)?;
        if self.binding.destination.selected().is_some() { return Ok(self.binding.name.clone()); }
        let bound = self.binding.bound()?;
        let entry = self
            .published_entry
            .as_ref()
            .or(bound.target.as_ref())
            .ok_or(FileError::Unavailable)?;
        let component = entry.path.last().ok_or(FileError::StorageIntegrity)?;
        Ok(display_name(&OsString::from_wide(&component.name)))
    }
    pub fn staging_id(&self) -> &str {
        &self.staging_id
    }
    pub fn sink_object(&self) -> &TransferObjectRef {
        &self.binding.sink_object
    }
    pub fn bind_descriptor(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
    ) -> Result<(), FileError> {
        if self.receiving_download {
            return Err(FileError::Denied);
        }
        self.binding.bound()?;
        descriptor
            .validate()
            .map_err(|_| FileError::InvalidRequest)?;
        let source_id = match &self.actor {
            TrustedFileActor::LocalOwner { .. } => &self.manager.host.personal_workspace_id,
            TrustedFileActor::ServerMember { workspace_id, .. } => workspace_id,
        };
        if descriptor.identity.source_id != *source_id {
            return Err(FileError::Denied);
        }
        if descriptor.chunk_bytes > self.binding.max_chunk_bytes {
            return Err(FileError::LimitExceeded);
        }
        if self.descriptor.is_some()
            || descriptor.sink != self.binding.sink_object
            || descriptor.total_bytes != self.binding.total_bytes
            || descriptor.identity.idempotency_key != self.binding.operation_id
            || descriptor.direction != TransferDirection::Upload
        {
            return Err(FileError::Conflict);
        }
        let value = serde_json::to_value(descriptor).map_err(|_| FileError::InvalidRequest)?;
        self.check_destination()?;
        self.check_unpublished_stage()?;
        if let Some(source) = &self.binding.upload_preparation {
            source.check_actor(&self.manager, &self.actor)?;
            source.check_descriptor(descriptor)?;
            self.manager.store.bind_download_preparation(&self.staging_id,
                &self.actor.task_owner(), &value, &self.binding)?;
        } else {
            self.manager.store.save_staging(
                &self.staging_id, &self.actor.task_owner(), &self.binding.bound()?.root.root_id,
                &value, &self.binding,
            )?;
        }
        self.descriptor = Some(descriptor.clone());
        Ok(())
    }

    /// Only trusted composition supplies the source guard. Wire fields alone
    /// cannot turn a server member into the receiver's local file authority.
    pub fn bind_download_descriptor(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        source_context: &AuthenticatedTransferContext,
        source_guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    ) -> Result<(), FileError> {
        self.manager.check_actor(&self.actor)?;
        if !self.receiving_download || !self.actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        descriptor
            .validate()
            .map_err(|_| FileError::InvalidRequest)?;
        check_download_chunk_budget(descriptor)?;
        let receiver = DownloadReceiverBinding {
            source_id: source_context.source_id.clone(),
            actor: source_context.actor.clone(),
        };
        receiver.check(descriptor, source_context)?;
        receiver.check_device(&self.actor)?;
        if let Some(preparation) = &self.binding.preparation_source {
            preparation.check_descriptor(descriptor, source_context)?;
        }
        if descriptor.chunk_bytes > self.binding.max_chunk_bytes {
            return Err(FileError::LimitExceeded);
        }
        if self.descriptor.is_some()
            || descriptor.sink != self.binding.sink_object
            || descriptor.total_bytes != self.binding.total_bytes
            || descriptor.identity.idempotency_key != self.binding.operation_id
        {
            return Err(FileError::Conflict);
        }
        self.check_destination()?;
        self.check_unpublished_stage()?;
        source_guard
            .authorize(source_context, descriptor, AuthorizationPoint::Enqueue)
            .map_err(file_error_from_core)?;
        self.check_destination()?;
        self.check_unpublished_stage()?;
        let mut binding = self.binding.clone();
        binding.download_receiver = Some(receiver);
        let value = serde_json::to_value(descriptor).map_err(|_| FileError::InvalidRequest)?;
        if binding.preparation_source.is_some() {
            self.manager.store.bind_download_preparation(&self.staging_id,
                &self.actor.task_owner(), &value, &binding)?;
        } else {
            self.manager.store.save_staging(&self.staging_id, &self.actor.task_owner(),
                &binding.bound()?.root.root_id, &value, &binding)?;
        }
        self.binding = binding;
        self.descriptor = Some(descriptor.clone());
        self.download_source = Some(DownloadSourceAuthority {
            context: source_context.clone(),
            guard: source_guard,
        });
        Ok(())
    }

    fn check_source(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint,
    ) -> Result<(), FileError> {
        match (&self.binding.download_receiver, &self.download_source) {
            (None, None) if !self.receiving_download => Ok(()),
            (Some(receiver), Some(source)) if self.actor.is_local_owner() => {
                receiver.check(descriptor, &source.context)?;
                receiver.check_device(&self.actor)?;
                source
                    .guard
                    .authorize(&source.context, descriptor, point)
                    .map_err(file_error_from_core)
            }
            _ => Err(FileError::Denied),
        }
    }
    fn read_chunk_at(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
        point: AuthorizationPoint,
    ) -> Result<Vec<u8>, CoreError> {
        self.check(descriptor, staging_id).map_err(core_error)?;
        self.check_unpublished_stage().map_err(core_error)?;
        self.check_source(descriptor, point).map_err(core_error)?;
        if length > self.binding.max_chunk_bytes {
            return Err(CoreError::LimitExceeded);
        }
        if offset
            .checked_add(u64::from(length))
            .is_none_or(|end| end > descriptor.total_bytes)
        {
            return Err(CoreError::InvalidContract);
        }
        let snapshot = self
            .file
            .snapshot()
            .map_err(|error| core_error(error.into()))?;
        let bytes = self
            .file
            .read_range(snapshot, offset, length)
            .map_err(|error| core_error(error.into()))?;
        self.check_source(descriptor, point).map_err(core_error)?;
        Ok(bytes)
    }
    fn check(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
    ) -> Result<(), FileError> {
        if let Ok(bound) = self.binding.destination.bound() { qualify_writable_root(&bound.root)?; }
        if self.binding.max_chunk_bytes == 0
            || self.binding.max_chunk_bytes > TRANSFER_CHUNK_BYTES
            || descriptor.chunk_bytes > self.binding.max_chunk_bytes
        {
            return Err(FileError::LimitExceeded);
        }
        if self.descriptor.as_ref() != Some(descriptor) || staging_id != self.staging_id {
            return Err(FileError::Conflict);
        }
        self.check_destination()
    }
    fn check_destination(&self) -> Result<(), FileError> {
        self.manager.check_actor(&self.actor)?;
        if let Some(destination) = self.binding.destination.selected() {
            if !self.receiving_download || !self.actor.is_local_owner()
                || self.binding.preparation_source.is_none() || self.binding.upload_preparation.is_some() {
                return Err(FileError::Denied);
            }
            self.manager.check_selected_destination_held(&self.actor, destination,
                self.selected_destination.as_ref().ok_or(FileError::StorageIntegrity)?, Some(&self.binding.name))?;
            return check_staging_entity(&self.binding, self.file.snapshot()?.into());
        }
        let bound = self.binding.bound()?;
        let root = self.manager.root(&bound.root.root_id)?;
        qualify_writable_root(&root)?;
        if root.security_generation != bound.root.security_generation
            || root.identity != bound.root.identity
        {
            return Err(FileError::Conflict);
        }
        self.manager.check_published(&self.actor, &root)?;
        self.manager.recheck_entry_batch(&self.actor, &[&bound.parent, bound.target.as_ref().unwrap_or(&bound.parent)])?;
        let target = self.manager.target(
            &root,
            bound.target.as_ref().unwrap_or(&bound.parent),
        );
        let action = if bound.target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile };
        qualify_known_file_action(self.manager.authorization.as_ref(), &self.actor, target, action, |_| {
            let public_parent = self.manager.open_directory(&self.actor, &root, &bound.parent)?;
            LocalFileManager::assert_public_name(&self.manager.private_exclusions()?, public_parent.snapshot()?.into(),
                &self.binding.name.encode_utf16().collect::<Vec<_>>())?;
            check_staging_entity(&self.binding, self.file.snapshot()?.into())?;
            self.manager.recheck_entry_batch(&self.actor, &[&bound.parent, bound.target.as_ref().unwrap_or(&bound.parent)])?;
            Ok(((), self.manager.target(&root, bound.target.as_ref().unwrap_or(&bound.parent))))
        })?;
        Ok(())
    }
    fn check_context(&self, context: &AuthenticatedTransferContext) -> Result<(), FileError> {
        if let Some(source) = &self.download_source {
            self.manager.check_actor(&self.actor)?;
            if *context != source.context {
                return Err(FileError::Denied);
            }
            self.binding
                .download_receiver
                .as_ref()
                .ok_or(FileError::StorageIntegrity)?
                .check(
                    self.descriptor.as_ref().ok_or(FileError::Conflict)?,
                    context,
                )
        } else {
            self.manager.check_transfer_context(&self.actor, context)
        }
    }
    fn check_unpublished_stage(&self) -> Result<(), FileError> {
        if self.binding.preparation_source.is_some() || self.binding.upload_preparation.is_some() {
            self.manager.store.require_live_receiver(&self.staging_id, &self.binding.owner_binding)?;
        }
        if let Some(intent) = self
            .manager
            .store
            .load(&self.actor.task_owner(), &self.binding.operation_id)?
        {
            match intent.state {
                LocalFileEffectState::Prepared if intent.receipt.is_none() => {}
                LocalFileEffectState::Applied | LocalFileEffectState::Partial | LocalFileEffectState::Rejected | LocalFileEffectState::Restored => {
                    return Err(FileError::Conflict);
                }
                _ => return Err(FileError::EffectUncertain),
            }
        }
        Ok(())
    }
    /// This is a trusted-native H2 adapter port, not a wire/control command.
    /// Expected digest provenance is verified by that adapter; the domain proves
    /// the exact synced destination bytes again before persisting the evidence.
    pub fn record_verified_download_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        chunk: &VerifiedTransferChunk,
    ) -> Result<(), FileError> {
        if !self.receiving_download {
            return Err(FileError::Denied);
        }
        self.check(descriptor, staging_id)?;
        self.check_unpublished_stage()?;
        self.check_source(descriptor, AuthorizationPoint::Verify)?;
        check_download_chunk_budget(descriptor)?;
        validate_transfer_sha256(&chunk.sha256).map_err(|_| FileError::InvalidRequest)?;
        if descriptor
            .chunk_length(chunk.offset)
            .map_err(|_| FileError::InvalidRequest)?
            != chunk.length
        {
            return Err(FileError::Conflict);
        }
        let bytes = self
            .file
            .read_range(self.file.snapshot()?, chunk.offset, chunk.length)?;
        if hex(&Sha256::digest(&bytes)) != chunk.sha256 {
            return Err(FileError::Conflict);
        }
        self.check(descriptor, staging_id)?;
        self.check_source(descriptor, AuthorizationPoint::Verify)?;
        self.manager.store.record_staging_chunk(
            staging_id,
            &self.actor.task_owner(),
            &serde_json::to_value(descriptor).map_err(|_| FileError::InvalidRequest)?,
            chunk,
        )
    }
    /// Bounded physical evidence only, not canonical task state or a wire list.
    /// Resume must re-read and hash every returned range before using it.
    pub fn verified_staging_chunks(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        after_offset: Option<u64>,
        page_size: u32,
    ) -> Result<VerifiedStagingChunkPage, FileError> {
        if !self.receiving_download {
            return Err(FileError::Denied);
        }
        if page_size == 0 || page_size > LOCAL_FILE_STAGING_CHUNK_PAGE_LIMIT {
            return Err(FileError::LimitExceeded);
        }
        self.check(descriptor, staging_id)?;
        self.check_unpublished_stage()?;
        self.check_source(descriptor, AuthorizationPoint::Resume)?;
        let mut chunks = self.manager.store.staging_chunk_page(
            staging_id,
            &self.actor.task_owner(),
            &serde_json::to_value(descriptor).map_err(|_| FileError::InvalidRequest)?,
            after_offset,
            page_size + 1,
        )?;
        let has_more = chunks.len() > page_size as usize;
        chunks.truncate(page_size as usize);
        for chunk in &chunks {
            validate_transfer_sha256(&chunk.sha256).map_err(|_| FileError::StorageIntegrity)?;
            if descriptor
                .chunk_length(chunk.offset)
                .map_err(|_| FileError::StorageIntegrity)?
                != chunk.length
            {
                return Err(FileError::StorageIntegrity);
            }
        }
        self.check(descriptor, staging_id)?;
        self.check_source(descriptor, AuthorizationPoint::Resume)?;
        let next_after_offset =
            has_more.then(|| chunks.last().expect("nonempty bounded page").offset);
        Ok(VerifiedStagingChunkPage {
            chunks,
            next_after_offset,
        })
    }
    fn commit_file(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        sha256: &str,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, FileError> {
        self.check(descriptor, &self.staging_id)?;
        self.check_context(context)?;
        self.check_source(descriptor, AuthorizationPoint::Commit)?;
        let owner = self.actor.task_owner();
        if let Some(intent) = self
            .manager
            .store
            .load(&owner, &self.binding.operation_id)?
        {
            match intent.state {
                LocalFileEffectState::Applied => {
                    return self.transfer_receipt(descriptor, context, sha256, &intent);
                }
                LocalFileEffectState::Prepared if intent.receipt.is_none() => {}
                LocalFileEffectState::Partial | LocalFileEffectState::Rejected | LocalFileEffectState::Restored => return Err(FileError::Conflict),
                _ => return Err(FileError::EffectUncertain),
            }
        }
        // Byte transfer and whole-file validation never hold an effect turn.
        if self.file.snapshot()?.length != descriptor.total_bytes
            || hash_file(&mut self.file, descriptor.total_bytes)? != sha256
        {
            return Err(FileError::Conflict);
        }
        let intent = self.manager.store.prepare(&self.commit_intent(descriptor, sha256, context)?)?;
        if intent.receipt.is_some() {
            return self.transfer_receipt(descriptor, context, sha256, &intent);
        }
        if intent.state != LocalFileEffectState::Prepared {
            return Err(FileError::EffectUncertain);
        }
        if let Some(destination) = self.binding.destination.selected() {
            if destination.target.is_some() {
                return self.commit_overwrite(descriptor, sha256, context, guard, &intent);
            }
            return self.commit_selected_destination(descriptor, sha256, context, &intent);
        }
        let bound = self.binding.bound()?.clone();
        if bound.target.is_some() {
            return self.commit_overwrite(descriptor, sha256, context, guard, &intent);
        }
        let action = if bound.target.is_some() {
            ServerFileAction::ModifyExisting
        } else {
            ServerFileAction::CreateFile
        };
        let target = self.manager.target(
            &bound.root,
            bound.target.as_ref().unwrap_or(&bound.parent),
        );
        let stamp = self
            .manager
            .authorization
            .authorize(&self.actor, &target, action)?;
        let manager = self.manager.clone();
        let actor = self.actor.clone();
        let binding = self.binding.clone();
        // Perform bulk CAS/content work before the short A1 authorization lease.
        // Retaining these strict native handles prevents data or target replacement
        // between verification and the final generation/identity checks.
        let mut existing = bound
            .target
            .as_ref()
            .map(|entry| manager.open_file(&actor, &bound.root, entry, true))
            .transpose()?;
        if let Some(existing) = &mut existing {
            let length = existing.snapshot()?.length;
            if hash_file(existing, length)?
                != bound
                    .expected_target_sha256
                    .clone()
                    .ok_or(FileError::Conflict)?
            {
                return Err(FileError::Conflict);
            }
            self.file.preserve_replacement_security(existing)?;
        }
        let verified_staging = self.file.snapshot()?;
        let result=manager.with_ordered_file_effect(&actor, &intent, |intent| manager.authorization.fenced_effect(&actor,&[(target,action,stamp)],&mut ||{
            manager.store.with_effect_transaction(|tx|{
                root_lock(tx,&bound.root.root_id)?;let _effect=manager.effect.lock().map_err(|_|FileError::Unavailable)?;
                let root=PostgresLocalFileStore::load_root(tx,&bound.root.root_id)?;
                if root.security_generation!=bound.root.security_generation||root.identity!=bound.root.identity{return Err(FileError::Conflict)}
                manager.check_published(&actor,&root)?;
                let stored=manager.store.load(&intent.actor_binding,&intent.operation_id)?.ok_or(FileError::StorageIntegrity)?;
                if let Some(receipt)=stored.receipt{return Ok(receipt)}
                if stored.state!=LocalFileEffectState::Prepared{return Err(FileError::EffectUncertain)}
                let parent=manager.open_directory(&actor,&root,&bound.parent)?;
                LocalFileManager::assert_public_name(&manager.private_exclusions()?, parent.snapshot()?.into(), &binding.name.encode_utf16().collect::<Vec<_>>())?;
                let private=manager.open_private(&root)?;
                if self.file.snapshot()!=Ok(verified_staging){return Err(FileError::Conflict)}
                self.check_source(descriptor, AuthorizationPoint::Commit)?;
                if let (Some(existing),Some(target))=(&existing,&bound.target){if StoredSnapshot::from(existing.snapshot()?)!=target.snapshot{return Err(FileError::Conflict)}}
                let backup_name=format!("backup-{}",token()?);
                let evidence=serde_json::json!({"stage_identity":binding.stage_identity,"target":bound.target,"backup_name":backup_name,"root_generation":root.security_generation,"sha256":sha256,"total_bytes":descriptor.total_bytes});
                manager.store.start_effect(&intent,&evidence)?;
                if let Some(existing)=&existing {
                    let moved=private.receive(existing,&backup_name).map_err(|_|FileError::EffectUncertain)?;
                    manager.store.backup_moved(&intent,&serde_json::json!({"intent":evidence,"backup_actual":StoredSnapshot::from(moved)}))?;
                }
                // Never replace a third-party file that appeared after backup.
                let publication=match self.file.publish_new_file(&parent,&binding.name,verified_staging) {
                    Ok(publication)=>publication,
                    Err(error)=>{
                        if bound.target.is_none() {
                            if let Some(refused)=native_refusal(error){manager.store.reject_native_refusal(intent,refused)?;return Err(refused)}
                        }
                        return Err(FileError::EffectUncertain)
                    }
                };
                let actual:StoredSnapshot=publication.snapshot.into();
                let receipt=LocalFileEffectReceipt{operation_id:intent.operation_id.clone(),state:LocalFileEffectState::Applied,accepted_sequence:intent.accepted_sequence,failure:None,entry:None,recycle_id:None};
                PostgresLocalFileStore::finish(tx,&intent,&receipt,&serde_json::json!({"intent":evidence,"actual":actual,
                    "publication_security":{"dacl_sha256":publication.dacl_sha256,"parent_dacl_sha256":publication.parent_dacl_sha256}}))?;
                Ok(receipt)
            })
        }))?;
        if result.state != LocalFileEffectState::Applied {
            return Err(FileError::EffectUncertain);
        }
        let stored = manager
            .store
            .load(&owner, &intent.operation_id)?
            .ok_or(FileError::EffectUncertain)?;
        let receipt = self.transfer_receipt(descriptor, context, sha256, &stored)?;
        let evidence = manager.store.evidence(&owner, &intent.operation_id)?;
        let snapshot: StoredSnapshot = serde_json::from_value(
            evidence
                .get("actual")
                .cloned()
                .ok_or(FileError::StorageIntegrity)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        let mut published = bound.parent.clone();
        published.path.push(BoundComponent {
            name: binding.name.encode_utf16().collect(),
            identity: snapshot.identity,
            creation_time: (snapshot.creation_time > 0).then_some(snapshot.creation_time),
        });
        published.snapshot = snapshot;
        self.published_entry = Some(published);
        Ok(receipt)
    }
    fn transfer_receipt(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
        sha256: &str,
        intent: &StoredIntent,
    ) -> Result<TransferCommitReceipt, FileError> {
        stored_transfer_receipt(
            &self.manager.store,
            &self.manager.host,
            descriptor,
            context,
            sha256,
            intent,
        )
    }
}

impl LocalFileManager {
    /// Recovery may reverify a stage only when its original operation has no
    /// domain intent at all. Prepared/queued is not equivalent to never admitted.
    pub fn transfer_has_effect_intent(
        &self,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<bool, FileError> {
        self.check_transfer_context(actor, context)?;
        descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        Ok(self.store.load(&actor.task_owner(), &descriptor.identity.idempotency_key)?.is_some())
    }

    /// Queries the durable result without reopening a stage that may already
    /// have been published. Same-device ownership survives process/session renewal.
    pub fn lookup_transfer_receipt(
        &self,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, FileError> {
        self.check_transfer_context(actor, context)?;
        descriptor
            .validate()
            .map_err(|_| FileError::InvalidRequest)?;
        let Some(intent) = self
            .store
            .load(&actor.task_owner(), &descriptor.identity.idempotency_key)?
        else {
            return Ok(None);
        };
        if intent.state == LocalFileEffectState::Prepared {
            return Ok(None);
        }
        let sha256 = intent
            .payload
            .get("sha256")
            .and_then(|v| v.as_str())
            .ok_or(FileError::StorageIntegrity)?;
        stored_transfer_receipt(
            &self.store,
            &self.host,
            descriptor,
            context,
            sha256,
            &intent,
        )
        .map(Some)
    }

    /// A published receiver stage need not be reopened to recover its receipt.
    /// The destination owner and authenticated source remain separate authorities.
    pub fn lookup_download_receipt(
        &self,
        local_actor: &TrustedFileActor,
        staging_id: &str,
        descriptor: &UnifiedTransferDescriptor,
        source_context: &AuthenticatedTransferContext,
        source_guard: &dyn AuthorizationGuard,
    ) -> Result<Option<TransferCommitReceipt>, FileError> {
        self.check_actor(local_actor)?;
        if !local_actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        let (stored, binding): (serde_json::Value, StagingBinding) = self
            .store
            .load_staging(staging_id, &local_actor.task_owner())?;
        if serde_json::from_value::<UnifiedTransferDescriptor>(stored)
            .map_err(|_| FileError::StorageIntegrity)?
            != *descriptor
        {
            return Err(FileError::Conflict);
        }
        let receiver = binding
            .download_receiver
            .as_ref()
            .ok_or(FileError::Denied)?;
        receiver.check(descriptor, source_context)?;
        receiver.check_device(local_actor)?;
        source_guard
            .authorize(
                source_context,
                descriptor,
                AuthorizationPoint::RecoverReceipt,
            )
            .map_err(file_error_from_core)?;
        if let Some(destination) = binding.destination.selected() {
            self.qualify_selected_source_owner(local_actor)?;
            if binding.owner_binding != local_actor.task_owner() || binding.preparation_source.is_none()
                || binding.upload_preparation.is_some() { return Err(FileError::Denied); }
            self.selected_slot_preparation(local_actor, destination)?;
        } else {
            let bound = binding.bound()?;
            let root = self.root(&bound.root.root_id)?;
            if root.security_generation != bound.root.security_generation || root.identity != bound.root.identity {
                return Err(FileError::StaleReference);
            }
            self.check_published(local_actor, &root)?;
            self.authorization.authorize(local_actor,
                &self.target(&root, bound.target.as_ref().unwrap_or(&bound.parent)),
                if bound.target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile })?;
        }
        let Some(intent) = self.store.load(
            &local_actor.task_owner(),
            &descriptor.identity.idempotency_key,
        )?
        else {
            return Ok(None);
        };
        if intent.state == LocalFileEffectState::Prepared {
            return Ok(None);
        }
        let sha256 = intent
            .payload
            .get("sha256")
            .and_then(|v| v.as_str())
            .ok_or(FileError::StorageIntegrity)?;
        stored_transfer_receipt(
            &self.store,
            &self.host,
            descriptor,
            source_context,
            sha256,
            &intent,
        )
        .map(Some)
    }
}

fn stored_transfer_receipt(
    store: &PostgresLocalFileStore,
    host: &LocalFileHostBinding,
    descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext,
    sha256: &str,
    intent: &StoredIntent,
) -> Result<TransferCommitReceipt, FileError> {
    if let Some(receipt) = &intent.receipt {
        if matches!(receipt.state, LocalFileEffectState::Partial | LocalFileEffectState::Rejected | LocalFileEffectState::Restored) {
            return Err(crate::storage::failure_error(
                receipt.failure.ok_or(FileError::StorageIntegrity)?,
            ));
        }
    }
    if intent.state != LocalFileEffectState::Applied || intent.receipt.is_none() {
        return Err(FileError::EffectUncertain);
    }
    let stored: UnifiedTransferDescriptor = serde_json::from_value(
        intent
            .payload
            .get("descriptor")
            .cloned()
            .ok_or(FileError::StorageIntegrity)?,
    )
    .map_err(|_| FileError::StorageIntegrity)?;
    if stored != *descriptor
        || intent.payload.get("sha256").and_then(|v| v.as_str()) != Some(sha256)
        || intent.payload.get("storage_owner").and_then(|v| v.as_str())
            != Some(host.owner_person_id.as_str())
        || descriptor.identity.source_id != context.source_id
    {
        return Err(FileError::Conflict);
    }
    if let Some(actor) = intent.payload.get("transfer_actor") {
        if serde_json::from_value::<TransferActor>(actor.clone())
            .map_err(|_| FileError::StorageIntegrity)?
            != context.actor
        {
            return Err(FileError::Denied);
        }
    } else if intent
        .payload
        .get("binding")
        .and_then(|binding| binding.get("download_receiver"))
        .is_some_and(|receiver| !receiver.is_null())
    {
        return Err(FileError::StorageIntegrity);
    }
    let evidence = store.evidence(&intent.actor_binding, &intent.operation_id)?;
    let actual: StoredSnapshot = serde_json::from_value(
        evidence
            .get("actual")
            .cloned()
            .ok_or(FileError::StorageIntegrity)?,
    )
    .map_err(|_| FileError::StorageIntegrity)?;
    let mut object = descriptor.sink.clone();
    object.version = object_revision(actual);
    Ok(TransferCommitReceipt {
        identity: descriptor.identity.clone(),
        status: TransferCommitStatus::Committed,
        object,
        storage_owner: host.owner_person_id.clone(),
        actor: context.actor.clone(),
        size_bytes: descriptor.total_bytes,
        sha256: sha256.into(),
        receipt_id: intent.operation_id.clone(),
    })
}

impl TransferSink for LocalFileTransferSink {
    fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging_id: &str,
        context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        LocalFileTransferSink::qualify_current_write(self, descriptor, staging_id, context).map_err(core_error)
    }
    fn qualify_resume(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.check_context(context).map_err(core_error)?;
        self.check(descriptor, staging_id).map_err(core_error)?;
        self.check_unpublished_stage().map_err(core_error)?;
        self.check_source(descriptor, AuthorizationPoint::Resume).map_err(core_error)?;
        self.check_context(context).map_err(core_error)?;
        self.check(descriptor, staging_id).map_err(core_error)?;
        self.check_unpublished_stage().map_err(core_error)?;
        self.check_source(descriptor, AuthorizationPoint::Resume).map_err(core_error)
    }
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        self.check_context(context).map_err(core_error)?;
        if self.descriptor.as_ref() != Some(descriptor) {
            return Err(CoreError::Conflict);
        }
        self.check_source(descriptor, AuthorizationPoint::Verify)
            .map_err(core_error)?;
        Ok(self.manager.host.owner_person_id.clone())
    }
    fn write_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.check(descriptor, staging_id).map_err(core_error)?;
        self.check_unpublished_stage().map_err(core_error)?;
        self.check_source(descriptor, AuthorizationPoint::WriteStaging)
            .map_err(core_error)?;
        if descriptor
            .chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)? as usize
            != bytes.len()
        {
            return Err(CoreError::InvalidContract);
        }
        if self.receiving_download {
            let evidence = self
                .manager
                .store
                .staging_chunk_page(
                    staging_id,
                    &self.actor.task_owner(),
                    &serde_json::to_value(descriptor).map_err(|_| CoreError::InvalidContract)?,
                    offset.checked_sub(1),
                    1,
                )
                .map_err(core_error)?;
            if let Some(existing) = evidence.first().filter(|chunk| chunk.offset == offset) {
                if existing.length as usize != bytes.len()
                    || existing.sha256 != hex(&Sha256::digest(bytes))
                {
                    return Err(CoreError::Conflict);
                }
            }
        }
        self.file
            .write_range(offset, bytes)
            .map_err(|error| core_error(error.into()))
    }
    fn read_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_chunk_at(descriptor, staging_id, offset, length, AuthorizationPoint::Verify)
    }
    fn read_resume_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_chunk_at(descriptor, staging_id, offset, length, AuthorizationPoint::Resume)
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        if request.staging_id != self.staging_id {
            return Err(CoreError::Conflict);
        }
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        self.commit_file(request.descriptor, request.sha256, context, guard)
            .map_err(core_error)
    }
    fn lookup_receipt(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.check_context(context).map_err(core_error)?;
        if self.receiving_download {
            self.check(descriptor, &self.staging_id)
                .map_err(core_error)?;
            self.check_source(descriptor, AuthorizationPoint::RecoverReceipt)
                .map_err(core_error)?;
        }
        let intent = self
            .manager
            .store
            .load(&self.actor.task_owner(), &self.binding.operation_id)
            .map_err(core_error)?;
        let Some(intent) = intent else {
            return Ok(None);
        };
        if intent.state == LocalFileEffectState::Prepared {
            return Ok(None);
        }
        let digest = intent
            .payload
            .get("sha256")
            .and_then(|v| v.as_str())
            .ok_or(CoreError::Integrity)?;
        self.transfer_receipt(descriptor, context, digest, &intent)
            .map(Some)
            .map_err(core_error)
    }
}

fn hash_file(file: &mut NativeFile, length: u64) -> Result<String, FileError> {
    let snapshot = file.snapshot()?;
    if snapshot.length != length {
        return Err(FileError::Conflict);
    }
    let mut digest = Sha256::new();
    let mut offset = 0;
    while offset < length {
        let count = (length - offset).min(1_048_576) as u32;
        digest.update(file.read_range(snapshot, offset, count)?);
        offset += u64::from(count);
    }
    Ok(hex(&digest.finalize()))
}
fn file_actions() -> [ServerFileAction; 8] {
    [
        ServerFileAction::List,
        ServerFileAction::ReadPreview,
        ServerFileAction::Download,
        ServerFileAction::CreateFile,
        ServerFileAction::ModifyExisting,
        ServerFileAction::Mkdir,
        ServerFileAction::Delete,
        ServerFileAction::MoveRename,
    ]
}
fn core_error(error: FileError) -> CoreError {
    match error {
        FileError::InvalidRequest => CoreError::InvalidContract,
        FileError::Denied => CoreError::AuthorizationDenied,
        FileError::Conflict | FileError::NotFound | FileError::StaleReference | FileError::BrowseLocationChanged => {
            CoreError::Conflict
        }
        FileError::Unavailable | FileError::SourceUnavailable | FileError::SourceUnsupported => CoreError::SourceUnavailable,
        FileError::StorageUnavailable => CoreError::StorageUnavailable,
        FileError::StorageIntegrity => CoreError::Integrity,
        FileError::EffectUncertain | FileError::IntakeUncertain => CoreError::EffectUncertain,
        FileError::LimitExceeded => CoreError::LimitExceeded,
    }
}

fn file_error_from_core(error: CoreError) -> FileError {
    match error {
        CoreError::InvalidContract | CoreError::UnsupportedVersion => FileError::InvalidRequest,
        CoreError::AuthorizationDenied | CoreError::Revoked | CoreError::Expired => {
            FileError::Denied
        }
        CoreError::InvalidState | CoreError::Conflict => FileError::Conflict,
        CoreError::LimitExceeded => FileError::LimitExceeded,
        CoreError::SourceUnavailable => FileError::Unavailable,
        CoreError::StorageUnavailable => FileError::StorageUnavailable,
        CoreError::EffectUncertain => FileError::EffectUncertain,
        CoreError::Integrity | CoreError::ReceiptMismatch => FileError::StorageIntegrity,
    }
}

#[cfg(test)]
#[path = "entry_registry_tests.rs"]
mod entry_registry_tests;

#[cfg(test)]
mod ordered_effect_tests {
    use super::*;
    #[test]
    fn uncertain_intake_remains_a_pending_transfer_outcome() {
        assert_eq!(
            core_error(FileError::IntakeUncertain),
            CoreError::EffectUncertain
        );
        assert_eq!(
            core_error(FileError::StorageUnavailable),
            CoreError::StorageUnavailable
        );
    }

    fn continuity(identity: StoredIdentity, serial: u32) -> RootContinuityEvidence {
        RootContinuityEvidence {
            version: 1,
            scheme: identity.scheme_name().into(),
            provider: RootWindowsProvider::WindowsLanmanRedirector { remote_source_utf16: vec![7] },
            filesystem_name_utf16: "NTFS".encode_utf16().collect(),
            volume_serial: serial,
            volume_observation: None,
            directories: vec![StoredDirectoryIdentityProof { identity, creation_time: 100 }],
            remote_protocol: RootRemoteProtocolObservation::Unavailable { windows_error: 998 },
            session_encryption: None,
        }
    }

    fn root(identity: StoredIdentity, proof: Option<RootContinuityEvidence>) -> RootBinding {
        RootBinding {
            root_id: "old".into(), label: "fixture".into(), host_path_utf16: vec![8],
            trusted_source_utf16: vec![7], network: true, identity,
            security_generation: 1, definition_version: 1, published: true,
            shared_display_name: None, publication_epoch: 0, pending_publication: None,
            private_control: None, continuity: proof, identity_quarantine: None,
            source_kind: crate::RootSourceKind::LegacySubtree,
        }
    }

    #[test]
    fn mixed_identity_aliases_require_common_observed_volume_evidence() {
        let id128 = StoredIdentity::WindowsFileId128 { volume: 0x1_12345678, file_id: [1; 16] };
        let id64 = StoredIdentity::WindowsFileIndex64 { volume: 0x12345678, file_index: 9 };
        let modern = root(id128, Some(continuity(id128, 0x12345678)));
        let current = continuity(id64, 0x12345678);
        assert_eq!(root_registration_conflict(&modern, id64, Some(&current), &[9], true), Some(RootRegistrationConflict::AmbiguousVolumeNamespace));
        let other = continuity(StoredIdentity::WindowsFileIndex64 { volume: 12, file_index: 9 }, 12);
        assert_eq!(root_registration_conflict(&modern, other.directories[0].identity, Some(&other), &[9], true), None);
        assert_eq!(root_registration_conflict(&root(id128, None), id64, Some(&other), &[9], true), Some(RootRegistrationConflict::MissingCommonVolumeEvidence));
        assert_eq!(root_registration_conflict(&modern, other.directories[0].identity, Some(&other), &[7], true), Some(RootRegistrationConflict::SameSource));
    }
    #[test]
    fn directory_model_has_one_mapped_namespace_while_legacy_local_history_can_coexist() {
        let identity = StoredIdentity::WindowsFileId128 { volume: 10, file_id: [1; 16] };
        let current = StoredIdentity::WindowsFileId128 { volume: 10, file_id: [2; 16] };
        let mut legacy = root(identity, Some(continuity(identity, 10)));
        legacy.network = false;
        legacy.continuity.as_mut().unwrap().provider = RootWindowsProvider::LocalKernelVolume;
        assert_eq!(source_namespace_conflict(&legacy, crate::RootSourceKind::MappedDrive,
            current, None, &[9], false), None);
        legacy.source_kind = crate::RootSourceKind::MappedDrive;
        assert_eq!(source_namespace_conflict(&legacy, crate::RootSourceKind::MappedDrive,
            current, None, &[9], false), Some(RootRegistrationConflict::SameLocalVolume));
        legacy.source_kind = crate::RootSourceKind::LegacySubtree;
        legacy.network = true;
        assert_eq!(source_namespace_conflict(&legacy, crate::RootSourceKind::MappedDrive,
            current, None, &[7], true), Some(RootRegistrationConflict::SameSource));
        assert_eq!(source_namespace_conflict(&legacy, crate::RootSourceKind::MappedDrive,
            StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 4 }, None, &[9], false),
            Some(RootRegistrationConflict::MissingCommonVolumeEvidence));
    }

    #[test]
    fn continuity_binds_birth_and_ancestors_but_not_protocol_availability() {
        let identity = StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 20 };
        let mut proof = continuity(identity, 10);
        proof.directories.push(StoredDirectoryIdentityProof {
            identity: StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 21 }, creation_time: 99,
        });
        let binding = root(identity, Some(proof.clone()));
        assert_eq!(validate_root_continuity(&binding), Ok(()));
        let mut current = proof.clone();
        current.remote_protocol = RootRemoteProtocolObservation::Available {
            protocol: 1, major_version: 3, minor_version: 0, revision: 0, flags: 0,
        };
        assert_eq!(continuity_contradiction(&proof, &current), Ok(None));
        current.directories[1].creation_time += 1;
        assert_eq!(continuity_contradiction(&proof, &current), Ok(Some(RootIdentityContradiction::AncestorChanged)));
        current = proof.clone();
        current.directories[0].creation_time += 1;
        assert_eq!(continuity_contradiction(&proof, &current), Ok(Some(RootIdentityContradiction::EntityOrBirthChanged)));
        let mut corrupt = binding;
        corrupt.continuity.as_mut().unwrap().directories[1].creation_time = 0;
        assert_eq!(validate_root_continuity(&corrupt), Err(FileError::StorageIntegrity));
        corrupt.continuity.as_mut().unwrap().directories[1].creation_time = 99;
        corrupt.continuity.as_mut().unwrap().directories[1].identity = StoredIdentity::WindowsFileIndex64 { volume: 11, file_index: 21 };
        assert_eq!(validate_root_continuity(&corrupt), Err(FileError::StorageIntegrity));
        assert_eq!(validate_root_continuity(&root(StoredIdentity::WindowsFileId128 { volume: 10, file_id: [1; 16] }, None)), Ok(()));
        assert_eq!(validate_root_continuity(&root(identity, None)), Err(FileError::StorageIntegrity));
    }

    fn network_continuity(identity: StoredIdentity) -> RootContinuityEvidence {
        let mut proof = continuity(identity, 0);
        proof.version = 2;
        proof.filesystem_name_utf16.clear();
        proof.volume_observation = Some(crate::RootVolumeObservation::Unavailable { windows_error: 50 });
        proof
    }

    #[test]
    fn network_continuity_v2_optional_unknowns_do_not_weaken_identity_or_alias_guards() {
        let identity = StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 20 };
        let proof = network_continuity(identity);
        assert_eq!(validate_root_continuity(&root(identity, Some(proof.clone()))), Ok(()));
        let mut current = proof.clone();
        current.volume_observation = Some(crate::RootVolumeObservation::Unavailable { windows_error: 998 });
        current.remote_protocol = RootRemoteProtocolObservation::Unavailable { windows_error: 87 };
        assert_ne!(proof, current, "observations are not claimed equal");
        assert_eq!(observed_volume(&current), None);
        assert_eq!(continuity_contradiction(&proof, &current), Ok(None));
        current.directories[0].creation_time += 1;
        assert_eq!(continuity_contradiction(&proof, &current), Ok(Some(RootIdentityContradiction::EntityOrBirthChanged)));
        current = proof.clone();
        current.provider = RootWindowsProvider::WindowsLanmanRedirector { remote_source_utf16: vec![9] };
        assert_eq!(continuity_contradiction(&proof, &current), Ok(Some(RootIdentityContradiction::SourceProviderChanged)));
        let other = StoredIdentity::WindowsFileId128 { volume: 0x1_0000000b, file_id: [1; 16] };
        let binding = root(other, Some(network_continuity(other)));
        assert_eq!(root_registration_conflict(&binding, identity, Some(&proof), &[9], true),
            Some(RootRegistrationConflict::MissingCommonVolumeEvidence));
        assert_eq!(root_registration_conflict(&binding, identity, Some(&proof), &[7], true),
            Some(RootRegistrationConflict::SameSource));
    }

    #[test]
    fn network_continuity_v1_keeps_legacy_json_and_requires_observed_strict_volume() {
        let identity = StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 20 };
        let old = continuity(identity, 10);
        let value = serde_json::to_value(&old).unwrap();
        assert!(value.get("volume_observation").is_none());
        let decoded: RootContinuityEvidence = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(decoded, old);
        assert_eq!(serde_json::to_value(decoded).unwrap(), value);
        let mut current = network_continuity(identity);
        assert_eq!(continuity_contradiction(&old, &current), Err(FileError::Unavailable));
        assert_eq!(require_strict_continuity_v1(current.clone()), Err(FileError::Unavailable));
        current.filesystem_name_utf16 = old.filesystem_name_utf16.clone();
        current.volume_serial = old.volume_serial;
        current.volume_observation = Some(crate::RootVolumeObservation::Available {
            filesystem_name_utf16: current.filesystem_name_utf16.clone(), volume_serial: 10,
            flags: 0, maximum_component_length: 255,
        });
        assert_eq!(continuity_contradiction(&old, &current), Ok(None));
        assert_eq!(require_strict_continuity_v1(current.clone()), Ok(old.clone()));
        current.filesystem_name_utf16 = "ReFS".encode_utf16().collect();
        if let Some(crate::RootVolumeObservation::Available { filesystem_name_utf16, .. }) = &mut current.volume_observation {
            *filesystem_name_utf16 = current.filesystem_name_utf16.clone();
        }
        assert_eq!(validate_root_continuity(&root(identity, Some(current.clone()))), Ok(()));
        assert_eq!(continuity_contradiction(&old, &current), Ok(Some(RootIdentityContradiction::ProfileChanged)));
        assert_eq!(require_strict_continuity_v1(current), Err(FileError::SourceUnsupported));
    }

    #[test]
    fn network_continuity_v2_rejects_inconsistent_or_unqualified_persisted_proofs() {
        let identity = StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 20 };
        let binding = root(identity, Some(network_continuity(identity)));
        let mut invalid = binding.clone();
        invalid.network = false;
        invalid.continuity.as_mut().unwrap().provider = RootWindowsProvider::LocalKernelVolume;
        assert_eq!(validate_root_continuity(&invalid), Err(FileError::StorageIntegrity));
        for proof in [
            StoredDirectoryIdentityProof { identity, creation_time: 0 },
            StoredDirectoryIdentityProof { identity: StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 0 }, creation_time: 1 },
            StoredDirectoryIdentityProof { identity: StoredIdentity::WindowsFileIndex64 { volume: 11, file_index: 30 }, creation_time: 1 },
            StoredDirectoryIdentityProof { identity: StoredIdentity::WindowsFileId128 { volume: 10, file_id: [1; 16] }, creation_time: 1 },
        ] {
            let mut invalid = binding.clone();
            invalid.continuity.as_mut().unwrap().directories.push(proof);
            assert_eq!(validate_root_continuity(&invalid), Err(FileError::StorageIntegrity));
        }
        invalid = binding.clone();
        invalid.continuity.as_mut().unwrap().directories = vec![StoredDirectoryIdentityProof { identity, creation_time: 1 }; 513];
        assert_eq!(validate_root_continuity(&invalid), Err(FileError::StorageIntegrity));
        invalid = binding.clone();
        invalid.continuity.as_mut().unwrap().volume_serial = 10;
        assert_eq!(validate_root_continuity(&invalid), Err(FileError::StorageIntegrity));
        invalid = binding;
        invalid.continuity.as_mut().unwrap().volume_observation = None;
        assert_eq!(validate_root_continuity(&invalid), Err(FileError::StorageIntegrity));
    }

    #[test]
    fn qualified_network_actions_preserve_grants_and_do_not_borrow_mutation_authority() {
        let supported = root_capabilities(true);
        for action in file_actions() { assert!(supported.contains(&action)); }
        assert!(root_capabilities(false).contains(&ServerFileAction::CreateFile));
        let grants = file_actions();
        let original_grants = grants;
        assert_eq!(available_actions(true, &grants), grants);
        assert_eq!(available_actions(true, &[ServerFileAction::List, ServerFileAction::CreateFile]),
            vec![ServerFileAction::List, ServerFileAction::CreateFile], "capability support does not grant Download");
        assert_eq!(available_actions(false, &grants), original_grants,
            "the network ceiling does not remove existing local actions, including ModifyExisting");
        assert_eq!(grants, original_grants,
            "projection borrows grants and cannot rewrite authorization intent");
        assert!(available_actions(true, &[]).is_empty(), "members still default to no authority");
        let id64 = StoredIdentity::WindowsFileIndex64 { volume: 10, file_index: 20 };
        let binding = root(id64, Some(network_continuity(id64)));
        assert_eq!(qualify_writable_root(&binding), Ok(()));
        let mut wrong_provider = binding.clone();
        wrong_provider.trusted_source_utf16 = vec![9];
        assert_eq!(qualify_writable_root(&wrong_provider), Err(FileError::StorageIntegrity));
        let id128 = StoredIdentity::WindowsFileId128 { volume: 10, file_id: [1; 16] };
        assert_eq!(qualify_writable_root(&root(id128, None)), Err(FileError::SourceUnsupported));
        assert_eq!(FileError::from(yichen_file_native::NativeError::UnsupportedIdentityProfile), FileError::SourceUnsupported);
        assert_eq!(FileError::from(yichen_file_native::NativeError::SourceUnsupported), FileError::SourceUnsupported);
        assert_eq!(FileError::from(yichen_file_native::NativeError::SourceUnavailable), FileError::SourceUnavailable);
        assert_eq!(FileError::from(yichen_file_native::NativeError::Unavailable), FileError::Unavailable);
        assert_eq!(FileError::from(yichen_file_native::NativeError::VersionConflict), FileError::Conflict);
        for error in [yichen_file_native::NativeError::SourceUnsupported, yichen_file_native::NativeError::SourceUnavailable,
            yichen_file_native::NativeError::Unavailable, yichen_file_native::NativeError::VersionConflict] {
            assert_eq!(observed_root_native_contradiction(error, true), None,
                "unavailable fixed-width evidence never authorizes quarantine");
        }
        assert_eq!(observed_root_native_contradiction(yichen_file_native::NativeError::UnsupportedIdentityProfile, true),
            Some(RootIdentityContradiction::ProfileChanged));
        assert_eq!(observed_root_native_contradiction(yichen_file_native::NativeError::UnsafeObject, true),
            Some(RootIdentityContradiction::UnsafeCurrentObject));
    }

    #[test]
    fn private_slot_comparison_uses_windows_case_rules_and_entity_exclusion() {
        let identity = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] };
        let private = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [2; 16] };
        let parent = StoredSnapshot { identity, directory: true, length: 0, creation_time: 1, last_write_time: 1, change_time: 1, attributes: 0x10 };
        for name in [".yichen-private-abcd".to_owned(), new_private_directory_name().unwrap()] {
            let exclusions = vec![PrivateControlExclusion { parent: identity, parent_birth: Some(1), name_utf16: name.encode_utf16().collect(), identity: Some(private), entity_birth: None }];
            let reserved = name.to_ascii_uppercase().encode_utf16().collect::<Vec<_>>();
            assert_eq!(LocalFileManager::assert_public_name(&exclusions, parent, &reserved), Err(FileError::Denied));
            assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &reserved), Err(FileError::Denied));
            assert_eq!(LocalFileManager::assert_public_name(&exclusions, parent, &"ordinary".encode_utf16().collect::<Vec<_>>()), Ok(()));
            let mut entity = parent;
            entity.identity = private;
            entity.creation_time = 99;
            assert_eq!(LocalFileManager::assert_public_entity(&exclusions, &entity), Err(FileError::Denied));
        }
    }

    #[test]
    fn owner_browse_unknown_parent_keeps_reserved_private_names_excluded() {
        let identity = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] };
        let mut parent = StoredSnapshot { identity, directory: true, length: 0, creation_time: 1, last_write_time: 1, change_time: 1, attributes: 0x10 };
        let reserved = ".YICHEN-PRIVATE-ABCD".encode_utf16().collect::<Vec<_>>();
        let ordinary = "ordinary".encode_utf16().collect::<Vec<_>>();
        let exclusions = vec![PrivateControlExclusion { parent: identity, parent_birth: Some(1), name_utf16: ".yichen-private-abcd".encode_utf16().collect(), identity: None, entity_birth: None }];
        assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &reserved), Err(FileError::Denied));
        for birth in [0, -1] {
            parent.creation_time = birth;
            assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &reserved), Err(FileError::Denied));
            assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &ordinary), Ok(()));
            assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &[]), Err(FileError::InvalidRequest));
            assert_eq!(LocalFileManager::assert_public_name(&exclusions, parent, &reserved), Ok(()), "the strict effect/remote predicate is unchanged");
        }
        parent.creation_time = 2;
        assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &reserved), Ok(()));
        parent.creation_time = 0;
        parent.identity = StoredIdentity::WindowsFileId128 { volume: 2, file_id: [1; 16] };
        assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &reserved), Ok(()), "full parent identity, not a partial file ID, selects the exclusion");
        parent.identity = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [2; 16] };
        assert_eq!(LocalFileManager::assert_owner_browse_public_name(&exclusions, parent, &reserved), Ok(()));
    }
}

fn qualify_list_metadata(
    metadata: Vec<Result<yichen_file_native::ObjectSnapshot, yichen_file_native::NativeError>>,
) -> Result<Vec<Option<StoredSnapshot>>, FileError> {
    use yichen_file_native::NativeError;
    metadata.into_iter().map(|item| match item {
        Ok(snapshot) => Ok(Some(snapshot.into())),
        // OS access refusal means there is no safe object proof to expose. It
        // is not an A1 permission decision. Busy/unknown proofs fail the page.
        Err(NativeError::NotFound | NativeError::UnsafeObject | NativeError::AccessDenied) => Ok(None),
        Err(error) => Err(error.into()),
    }).collect()
}

#[cfg(test)]
mod list_metadata_tests {
    use super::*;
    use yichen_file_native::{NativeError, ObjectIdentity, ObjectSnapshot};

    fn snapshot() -> ObjectSnapshot {
        ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
            directory: false, length: 8, creation_time: 1, last_write_time: 2,
            change_time: 2, attributes: 0,
        }
    }

    #[test]
    fn unsafe_children_filter_but_busy_pages_have_no_issuable_prefix() {
        for error in [NativeError::NotFound, NativeError::UnsafeObject, NativeError::AccessDenied] {
            let page = qualify_list_metadata(vec![Ok(snapshot()), Err(error)]).unwrap();
            assert_eq!(page, vec![Some(snapshot().into()), None]);
        }
        for error in [NativeError::Conflict, NativeError::VersionConflict, NativeError::Unavailable,
            NativeError::SourceUnsupported, NativeError::SourceUnavailable,
            NativeError::UnsupportedIdentityProfile, NativeError::EffectUncertain,
            NativeError::LimitExceeded, NativeError::InvalidName] {
            let mut issued = 0;
            // The production page issues refs/cursors only after this Result
            // and the final authorization/entity checks have succeeded.
            let page = qualify_list_metadata(vec![Ok(snapshot()), Err(error)]).map(|items| {
                issued += items.len();
                items
            });
            assert_eq!(page, Err(FileError::from(error)));
            assert_eq!(issued, 0);
        }
    }
}

fn native_refusal(error: yichen_file_native::NativeError) -> Option<FileError> {
    use yichen_file_native::NativeError;
    let refusal = match error {
        NativeError::Conflict | NativeError::VersionConflict => Some(FileError::Conflict),
        NativeError::NotFound => Some(FileError::NotFound),
        NativeError::AccessDenied => Some(FileError::Denied),
        NativeError::InvalidName => Some(FileError::InvalidRequest),
        NativeError::LimitExceeded => Some(FileError::LimitExceeded),
        NativeError::UnsafeObject => Some(FileError::Unavailable),
        _ => None,
    };
    #[cfg(feature = "read-diagnostics")]
    eprintln!("LOCAL_FILE_NATIVE_REFUSAL native={error:?} refusal={refusal:?}");
    refusal
}
