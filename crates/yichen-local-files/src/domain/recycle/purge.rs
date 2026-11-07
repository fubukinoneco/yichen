use super::*;
use yichen_file_native::{NativePurgeEntry, NativePurgeRefusal, NativePurgeRemoval, WindowsIdentityScheme};

mod storage;
mod catalog;
mod exclusions;
#[cfg(test)]
#[path = "purge/projection_tests.rs"]
mod projection_tests;
pub(in crate::domain::recycle) use catalog::{PARTIAL_PROOF_JOIN, CURRENT_PRIVATE_TOKEN, current_recycled_source};

pub(in crate::domain::recycle) fn validate_known_purged_metadata<C: postgres::GenericClient>(client: &mut C,
    recycled: &RecycledDirectory) -> Result<(), FileError> {
    storage::known_purged_metadata(client, recycled)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileRecyclePurgeRequest {
    pub operation_id: String,
    pub recycle_id: String,
    pub expected_revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalFileRecyclePurgeControl { Continue, Cancel }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalFileRecyclePurgeReason {
    NotEmpty, NotFound, VersionChanged, ReadOnly, Denied, Busy, Unsupported, Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileRecyclePurgeProgress {
    pub manifested: u64,
    pub removed: u64,
    pub inventory_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalFileRecyclePurgeOutcome {
    Completed { removed: u64, quarantined_metadata: u64 },
    Partial { removed: u64, manifested: u64, reason: LocalFileRecyclePurgeReason, remaining_revision: String },
    Cancelled { removed: u64, manifested: u64, remaining_revision: String },
    Rejected { reason: LocalFileRecyclePurgeReason },
    ReconcileRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalFileRecyclePurgeReceipt {
    pub effect: LocalFileEffectReceipt,
    pub progress: LocalFileRecyclePurgeProgress,
    pub outcome: Option<LocalFileRecyclePurgeOutcome>,
    pub cancellation_requested: bool,
}

impl LocalFileRecyclePurgeReceipt {
    pub fn revision(&self) -> Result<String, FileError> {
        Ok(hex(&Sha256::digest(serde_json::to_vec(self).map_err(|_| FileError::StorageIntegrity)?)))
    }
}

fn cancellation_requested(evidence: Option<&Value>) -> Result<bool, FileError> {
    match evidence.and_then(|value| value.get("purge_cancel_requested")) {
        None => Ok(false),
        Some(value) => value.as_bool().ok_or(FileError::StorageIntegrity),
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeEntry {
    name: Vec<u16>,
    snapshot: StoredSnapshot,
    reparse_tag: u32,
}
impl PurgeEntry {
    fn native(&self) -> NativePurgeEntry {
        NativePurgeEntry { name: OsString::from_wide(&self.name), snapshot: self.snapshot.into(), reparse_tag: self.reparse_tag }
    }
}
impl From<NativePurgeEntry> for PurgeEntry {
    fn from(value: NativePurgeEntry) -> Self {
        Self { name: value.name.encode_wide().collect(), snapshot: value.snapshot.into(), reparse_tag: value.reparse_tag }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryPurgePlan {
    version: u16,
    kind: String,
    recycled_actor: String,
    recycled_operation: String,
    recycled_manifest_digest: String,
    source: BoundEntry,
    private: PrivateControlReservation,
    recycle_id: String,
    source_anchor: String,
    metadata_count: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeInventoryItem {
    version: u16,
    kind: String,
    relative: Vec<PurgeEntry>,
    snapshot: StoredSnapshot,
}

fn native_relative(item: &PurgeInventoryItem) -> Vec<NativePurgeEntry> {
    item.relative.iter().map(PurgeEntry::native).collect()
}

impl LocalFileManager {
    pub fn purge_recycle(&self, actor: &TrustedFileActor, request: &LocalFileRecyclePurgeRequest,
        control: &mut dyn FnMut(&LocalFileRecyclePurgeProgress) -> LocalFileRecyclePurgeControl, now: u64)
        -> Result<LocalFileRecyclePurgeReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(&request.operation_id)?;
        if !valid_key(&request.recycle_id) || !valid_key(&request.expected_revision) { return Err(FileError::InvalidRequest); }
        let digest = hex(&Sha256::digest(serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?));
        if let Some(original) = self.store.load(&actor.task_owner(), &request.operation_id)? {
            if original.request_digest != digest { return Err(FileError::Conflict); }
            if original.receipt.is_some() { return self.lookup_recycle_purge(actor, &request.operation_id)?.ok_or(FileError::StorageIntegrity); }
            if original.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        }
        let mut recycled = self.store.recycled_directory(&request.recycle_id)?.ok_or(FileError::StaleReference)?;
        self.refresh_recycled_source(actor, &mut recycled)?;
        let root = self.root(&recycled.source.root_id)?;
        self.check_published(actor, &root)?;
        qualify_writable_root(&root)?;
        if root.security_generation != recycled.source.generation { return Err(FileError::StaleReference); }
        if object_revision(recycled.source.snapshot) != request.expected_revision { return Err(FileError::Conflict); }
        let intent = self.store.prepare(&StoredIntent { actor_binding: actor.task_owner(), operation_id: request.operation_id.clone(),
            request_digest: digest, payload: json!({"kind":"directory_recycle_purge","source":recycled.source,
                "recycle_id":request.recycle_id,"recycled_actor":recycled.original.actor_binding,
                "recycled_operation":recycled.original.operation_id,"recycled_manifest_digest":recycled.manifest_digest}),
            state: LocalFileEffectState::Prepared, receipt: None, accepted_sequence: None })?;
        if intent.receipt.is_none() {
            let mut controlled = |progress: &LocalFileRecyclePurgeProgress| {
                let decision = control(progress);
                if decision == LocalFileRecyclePurgeControl::Cancel || self.store.purge_cancel_requested(&intent).unwrap_or(true) {
                    LocalFileRecyclePurgeControl::Cancel
                } else { LocalFileRecyclePurgeControl::Continue }
            };
            self.with_ordered_file_effect(actor, &intent, |admitted| {
                self.authorization.fenced_effect(actor, &[], &mut || {
                    self.run_directory_purge(actor, admitted, &root, &recycled, &mut controlled, now)
                })
            })?;
        }
        self.lookup_recycle_purge(actor, &request.operation_id)?.ok_or(FileError::StorageIntegrity)
    }

    /// A receipt/progress projection from the same original effect and items.
    /// This path never reopens a native entity or dispatches an old step.
    pub fn lookup_recycle_purge(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<Option<LocalFileRecyclePurgeReceipt>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        let Some((intent, evidence)) = self.store.purge_projection(&actor.task_owner(), operation)? else { return Ok(None); };
        if intent.payload["kind"] != "directory_recycle_purge" { return Err(FileError::Conflict); }
        let progress = evidence.as_ref().and_then(|value| value.get("purge_progress")).cloned()
            .map(|value| serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)).transpose()?
            .unwrap_or(LocalFileRecyclePurgeProgress { manifested: 0, removed: 0, inventory_complete: false });
        let mut outcome = if intent.state == LocalFileEffectState::ReconcileRequired {
            Some(LocalFileRecyclePurgeOutcome::ReconcileRequired)
        } else { evidence.as_ref().and_then(|value| value.get("purge_outcome").cloned())
            .map(|value| serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)).transpose()? };
        if outcome.is_none() && intent.state == LocalFileEffectState::Rejected {
            let reason = match intent.receipt.as_ref().and_then(|receipt| receipt.failure) {
                Some(LocalFileEffectFailure::NotFound) => LocalFileRecyclePurgeReason::NotFound,
                Some(LocalFileEffectFailure::StaleReference | LocalFileEffectFailure::Conflict) => LocalFileRecyclePurgeReason::VersionChanged,
                Some(LocalFileEffectFailure::Denied) => LocalFileRecyclePurgeReason::Denied,
                _ => LocalFileRecyclePurgeReason::Unavailable,
            };
            outcome = Some(LocalFileRecyclePurgeOutcome::Rejected { reason });
        }
        validate_projection(&intent, &progress, outcome.as_ref(), evidence.as_ref())?;
        let cancellation_requested = cancellation_requested(evidence.as_ref())?;
        let effect = intent.receipt.unwrap_or(LocalFileEffectReceipt { operation_id: operation.into(), state: intent.state,
            accepted_sequence: intent.accepted_sequence, failure: None, entry: None, recycle_id: None });
        Ok(Some(LocalFileRecyclePurgeReceipt { effect, progress, outcome, cancellation_requested }))
    }

    pub fn list_recycle_purges(&self, actor: &TrustedFileActor, limit: u16)
        -> Result<Vec<LocalFileRecyclePurgeReceipt>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        if limit == 0 || limit > 201 { return Err(FileError::InvalidRequest); }
        self.store.purge_operations(&actor.task_owner(), limit)?.into_iter().map(|operation|
            self.lookup_recycle_purge(actor, &operation)?.ok_or(FileError::StorageIntegrity)).collect()
    }

    pub fn cancel_recycle_purge(&self, actor: &TrustedFileActor, operation: &str, expected_revision: &str)
        -> Result<LocalFileRecyclePurgeReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        if !valid_key(expected_revision) { return Err(FileError::InvalidRequest); }
        let projection = self.lookup_recycle_purge(actor, operation)?.ok_or(FileError::NotFound)?;
        if projection.revision()? != expected_revision { return Err(FileError::Conflict); }
        if projection.cancellation_requested { return Ok(projection); }
        if !matches!(projection.effect.state, LocalFileEffectState::Prepared | LocalFileEffectState::EffectStarted) {
            return Err(FileError::Conflict);
        }
        self.store.request_purge_cancel(&actor.task_owner(), operation, &projection)?;
        self.lookup_recycle_purge(actor, operation)?.ok_or(FileError::StorageIntegrity)
    }

    fn run_directory_purge(&self, actor: &TrustedFileActor, intent: &StoredIntent, expected_root: &RootBinding,
        recycled: &RecycledDirectory,
        control: &mut dyn FnMut(&LocalFileRecyclePurgeProgress) -> LocalFileRecyclePurgeControl, now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        let _effect = self.effect.lock().map_err(|_| FileError::Unavailable)?;
        let root = self.root(&expected_root.root_id)?;
        self.check_published(actor, &root)?;
        qualify_writable_root(&root)?;
        if root.network != expected_root.network || root.trusted_source_utf16 != expected_root.trusted_source_utf16
            || root.identity != expected_root.identity || root.security_generation != expected_root.security_generation {
            return Err(FileError::StaleReference);
        }
        let current = self.store.load(&intent.actor_binding, &intent.operation_id)?.ok_or(FileError::StorageIntegrity)?;
        if let Some(receipt) = current.receipt { return Ok(receipt); }
        if current.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        let (private, _) = self.recycle_private(&root, Some(&recycled.plan.private))?;
        let plan = self.store.start_directory_purge(intent, &root, recycled)?;
        let name = OsString::from_wide(&plan.recycle_id.encode_utf16().collect::<Vec<_>>());
        let inventory = self.build_purge_inventory(intent, &plan, &private, &name, control);
        if let Err(failure) = inventory {
            let remaining = if failure.cancelled { Some(StoredSnapshot::from(private.recycle_purge_snapshot(&name,
                plan.source.snapshot.into()).map_err(|_| FileError::EffectUncertain)?)) } else { None };
            return self.store.reject_directory_purge(intent, &plan, failure.reason, failure.cancelled, remaining, now);
        }
        self.store.seal_directory_purge_inventory(intent, &plan)?;
        loop {
            self.check_actor(actor).map_err(|_| FileError::EffectUncertain)?;
            let progress = self.store.purge_progress(intent)?;
            if control(&progress) == LocalFileRecyclePurgeControl::Cancel {
                let snapshot: StoredSnapshot = private.recycle_purge_snapshot(&name, plan.source.snapshot.into())
                    .map_err(|_| FileError::EffectUncertain)?.into();
                return self.store.finish_directory_purge(intent, &plan, Some(snapshot),
                    LocalFileRecyclePurgeOutcome::Cancelled { removed: progress.removed, manifested: progress.manifested,
                        remaining_revision: object_revision(snapshot) }, now);
            }
            let Some((ordinal, item)) = self.store.next_directory_purge_entry(intent)? else { return Err(FileError::StorageIntegrity); };
            self.store.start_directory_purge_entry(intent, ordinal, &item)?;
            let relative = native_relative(&item);
            let result = private.purge_recycle_entry(&name, plan.source.snapshot.into(), &relative);
            match result {
                Ok(NativePurgeRemoval::Removed { remaining_root }) => {
                    self.store.record_directory_purge_removal(intent, ordinal, &item, remaining_root.map(StoredSnapshot::from))?;
                    if remaining_root.is_none() {
                        let progress = self.store.purge_progress(intent)?;
                        return self.store.finish_directory_purge(intent, &plan, None,
                            LocalFileRecyclePurgeOutcome::Completed { removed: progress.removed, quarantined_metadata: 0 }, now);
                    }
                }
                Ok(NativePurgeRemoval::Refused { reason, remaining_root }) => {
                    let snapshot = StoredSnapshot::from(remaining_root);
                    self.store.record_directory_purge_refusal(intent, ordinal, &item, reason.into(), snapshot)?;
                    let progress = self.store.purge_progress(intent)?;
                    return self.store.finish_directory_purge(intent, &plan, Some(snapshot),
                        LocalFileRecyclePurgeOutcome::Partial { removed: progress.removed, manifested: progress.manifested,
                            reason: reason.into(), remaining_revision: object_revision(snapshot) }, now);
                }
                Err(error) => {
                    let Some(refusal) = native_refusal(error) else { return Err(FileError::EffectUncertain); };
                    let snapshot: StoredSnapshot = private.recycle_purge_snapshot(&name, plan.source.snapshot.into())
                        .map_err(|_| FileError::EffectUncertain)?.into();
                    let reason = reason(refusal);
                    self.store.record_directory_purge_refusal(intent, ordinal, &item, reason, snapshot)?;
                    let progress = self.store.purge_progress(intent)?;
                    return self.store.finish_directory_purge(intent, &plan, Some(snapshot),
                        LocalFileRecyclePurgeOutcome::Partial { removed: progress.removed, manifested: progress.manifested,
                            reason, remaining_revision: object_revision(snapshot) }, now);
                }
            }
        }
    }

    fn build_purge_inventory(&self, intent: &StoredIntent, plan: &DirectoryPurgePlan, private: &NativePrivateDirectory,
        name: &OsStr, control: &mut dyn FnMut(&LocalFileRecyclePurgeProgress) -> LocalFileRecyclePurgeControl)
        -> Result<(), InventoryFailure> {
        while let Some((ordinal, item)) = self.store.next_purge_inventory_directory(intent).map_err(InventoryFailure::from)? {
            let relative = native_relative(&item);
            if control(&self.store.purge_progress(intent).map_err(InventoryFailure::from)?) == LocalFileRecyclePurgeControl::Cancel {
                return Err(InventoryFailure { reason: LocalFileRecyclePurgeReason::Unavailable, cancelled: true });
            }
            let cursor = private.open_recycle_purge_cursor(name, plan.source.snapshot.into(), &relative)
                .map_err(|error| InventoryFailure::from(FileError::from(error)))?;
            if item.relative.is_empty() && StoredSnapshot::from(cursor.root_snapshot()) != plan.source.snapshot {
                return Err(InventoryFailure::from(FileError::Conflict));
            }
            if StoredSnapshot::from(cursor.directory_snapshot()) != item.snapshot {
                return Err(InventoryFailure::from(FileError::Conflict));
            }
            loop {
                if control(&self.store.purge_progress(intent).map_err(InventoryFailure::from)?) == LocalFileRecyclePurgeControl::Cancel {
                    return Err(InventoryFailure { reason: LocalFileRecyclePurgeReason::Unavailable, cancelled: true });
                }
                let page = cursor.next_page(64).map_err(|error| InventoryFailure::from(FileError::from(error)))?;
                let entries: Vec<_> = page.entries.into_iter().map(PurgeEntry::from).collect();
                self.store.record_purge_inventory_page(intent, plan, ordinal, &item, &entries, page.complete)
                    .map_err(InventoryFailure::from)?;
                if page.complete { break; }
            }
        }
        Ok(())
    }
}

fn validate_projection(intent: &StoredIntent, progress: &LocalFileRecyclePurgeProgress,
    outcome: Option<&LocalFileRecyclePurgeOutcome>, evidence: Option<&Value>) -> Result<(), FileError> {
    if progress.removed > progress.manifested || progress.manifested > i32::MAX as u64
        || intent.receipt.as_ref().is_some_and(|receipt| receipt.operation_id != intent.operation_id
            || receipt.state != intent.state || receipt.accepted_sequence != intent.accepted_sequence
            || receipt.entry.is_some() || receipt.recycle_id.is_some()) { return Err(FileError::StorageIntegrity); }
    match intent.state {
        LocalFileEffectState::Applied => {
            if intent.receipt.as_ref().is_none_or(|receipt| receipt.failure.is_some())
                || !progress.inventory_complete || progress.manifested == 0 {
                return Err(FileError::StorageIntegrity);
            }
            let remaining = evidence.and_then(|value| value.get("remaining_root")).cloned()
                .map(|value| serde_json::from_value::<Option<StoredSnapshot>>(value).map_err(|_| FileError::StorageIntegrity))
                .transpose()?.ok_or(FileError::StorageIntegrity)?;
            storage::validate_terminal(progress, outcome.ok_or(FileError::StorageIntegrity)?, remaining)
                .map_err(|_| FileError::StorageIntegrity)?;
            if let Some(snapshot) = remaining { validate_projection_snapshot(intent, snapshot)?; }
        }
        LocalFileEffectState::Rejected => {
            if intent.receipt.as_ref().is_none_or(|receipt| receipt.failure.is_none()) || progress.removed != 0 {
                return Err(FileError::StorageIntegrity);
            }
            match outcome {
                Some(LocalFileRecyclePurgeOutcome::Rejected { .. }) => (),
                Some(LocalFileRecyclePurgeOutcome::Cancelled { removed, manifested, remaining_revision }) => {
                    let remaining: StoredSnapshot = serde_json::from_value(evidence.ok_or(FileError::StorageIntegrity)?["remaining_root"].clone())
                        .map_err(|_| FileError::StorageIntegrity)?;
                    if progress.inventory_complete || *removed != 0 || *manifested != progress.manifested
                        || *remaining_revision != object_revision(remaining) { return Err(FileError::StorageIntegrity); }
                    validate_projection_snapshot(intent, remaining)?;
                }
                _ => return Err(FileError::StorageIntegrity),
            }
        }
        LocalFileEffectState::ReconcileRequired => {
            if outcome != Some(&LocalFileRecyclePurgeOutcome::ReconcileRequired) { return Err(FileError::StorageIntegrity); }
        }
        LocalFileEffectState::Prepared | LocalFileEffectState::EffectStarted => {
            if outcome.is_some() || intent.receipt.is_some() { return Err(FileError::StorageIntegrity); }
        }
        _ => return Err(FileError::StorageIntegrity),
    }
    Ok(())
}

fn validate_projection_snapshot(intent: &StoredIntent, remaining: StoredSnapshot) -> Result<(), FileError> {
    let source: BoundEntry = serde_json::from_value(intent.payload["source"].clone()).map_err(|_| FileError::StorageIntegrity)?;
    if remaining.directory != source.snapshot.directory || remaining.creation_time <= 0 || remaining.attributes & 0x400 != 0
        || remaining.identity != source.snapshot.identity || remaining.creation_time != source.snapshot.creation_time {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}

struct InventoryFailure { reason: LocalFileRecyclePurgeReason, cancelled: bool }
impl From<FileError> for InventoryFailure {
    fn from(error: FileError) -> Self { Self { reason: reason(error), cancelled: false } }
}

fn reason(error: FileError) -> LocalFileRecyclePurgeReason {
    match error {
        FileError::NotFound => LocalFileRecyclePurgeReason::NotFound,
        FileError::StaleReference | FileError::Conflict => LocalFileRecyclePurgeReason::VersionChanged,
        FileError::Denied => LocalFileRecyclePurgeReason::Denied,
        FileError::SourceUnsupported => LocalFileRecyclePurgeReason::Unsupported,
        _ => LocalFileRecyclePurgeReason::Unavailable,
    }
}
impl From<NativePurgeRefusal> for LocalFileRecyclePurgeReason {
    fn from(reason: NativePurgeRefusal) -> Self {
        match reason {
            NativePurgeRefusal::NotEmpty => Self::NotEmpty, NativePurgeRefusal::NotFound => Self::NotFound,
            NativePurgeRefusal::VersionChanged => Self::VersionChanged, NativePurgeRefusal::ReadOnly => Self::ReadOnly,
            NativePurgeRefusal::AccessDenied => Self::Denied, NativePurgeRefusal::Busy => Self::Busy,
            NativePurgeRefusal::Unsupported => Self::Unsupported,
        }
    }
}
