use super::*;
use serde_json::{Value, json};

mod storage;
mod current_probe;
mod purge;
pub use purge::{LocalFileRecyclePurgeControl, LocalFileRecyclePurgeOutcome, LocalFileRecyclePurgeProgress,
    LocalFileRecyclePurgeReason, LocalFileRecyclePurgeReceipt, LocalFileRecyclePurgeRequest};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalFileRecycleEntry {
    pub recycle_id: String,
    pub operation_id: String,
    pub root_id: String,
    pub name: String,
    pub revision: String,
    pub kind: LocalFileEntryKind,
    pub original_location: String,
    pub availability: LocalFileRecycleAvailability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalFileRecycleAvailability { Available, Unavailable, UnsupportedEvidence }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalFileRecyclePage {
    pub entries: Vec<LocalFileRecycleEntry>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileRecycleRestoreRequest {
    pub operation_id: String,
    pub recycle_id: String,
    pub expected_revision: String,
    pub parent_ref: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileRecycleRestoreOriginalRequest {
    pub operation_id: String,
    pub recycle_id: String,
    pub expected_revision: String,
}

fn validate_restore_destination(source: &BoundEntry, parent: &BoundEntry) -> Result<(), FileError> {
    if source.snapshot.directory { return directory_move::validate_destination(source, parent); }
    if !parent.snapshot.directory || source.path.is_empty() { return Err(FileError::Denied); }
    if source.root_id != parent.root_id || source.generation != parent.generation
        || source.snapshot.identity.volume() != parent.snapshot.identity.volume()
        || source.snapshot.identity.scheme() != parent.snapshot.identity.scheme() { return Err(FileError::Unavailable); }
    Ok(())
}

fn original_location(root: &RootBinding, source: &BoundEntry) -> String {
    let mut path = PathBuf::from(OsString::from_wide(&root.host_path_utf16));
    for part in &source.path { path.push(OsString::from_wide(&part.name)); }
    path.to_string_lossy().into_owned()
}

#[derive(Clone, Serialize, Deserialize)]
struct DirectoryRecyclePlan {
    version: u16,
    kind: String,
    source: BoundEntry,
    source_parent: BoundEntry,
    private: PrivateControlReservation,
    recycle_id: String,
    source_anchor: String,
    item_count: i64,
    catalog_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delete_scope: Option<remote_directory_delete::DirectoryDeleteScopeProof>,
}

pub(super) struct OwnedMoveRecycle(DirectoryRecyclePlan);
pub(super) struct OwnedMoveRestore(DirectoryRestorePlan);

impl OwnedMoveRecycle {
    pub(super) fn evidence(&self) -> Result<Value, FileError> {
        serde_json::to_value(&self.0).map_err(|_| FileError::StorageIntegrity)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct DirectoryRestorePlan {
    version: u16,
    kind: String,
    recycled_actor: String,
    recycled_operation: String,
    recycled_manifest_digest: String,
    source: BoundEntry,
    private: PrivateControlReservation,
    recycle_id: String,
    parent: BoundEntry,
    new_name: String,
    source_anchor: String,
    item_count: i64,
}

struct RecycledDirectory {
    original: StoredIntent,
    plan: DirectoryRecyclePlan,
    manifest_digest: String,
    source: BoundEntry,
    source_row: Value,
}

struct PreparedDirectoryRestore {
    intent: StoredIntent,
    root: RootBinding,
    recycled: RecycledDirectory,
    parent: BoundEntry,
    name: String,
    checks: Vec<(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)>,
}

fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn private_proofs(reservation: &PrivateControlReservation, source: &BoundEntry)
    -> Result<StoredDirectoryIdentityProof, FileError> {
    let PrivateControlLocation::BoundRoot { root_id, root_generation } = &reservation.location else {
        return Err(FileError::StorageIntegrity);
    };
    let created = reservation.created.as_ref().ok_or(FileError::StorageIntegrity)?;
    let name = String::from_utf16(&reservation.name_utf16).map_err(|_| FileError::StorageIntegrity)?;
    if root_id != &source.root_id || *root_generation != source.generation
        || reservation.parent.creation_time <= 0 || created.creation_time <= 0
        || reservation.parent.identity.scheme() != source.snapshot.identity.scheme()
        || reservation.parent.identity.volume() != source.snapshot.identity.volume()
        || created.identity.scheme() != source.snapshot.identity.scheme()
        || created.identity.volume() != source.snapshot.identity.volume()
        || created.identity == source.snapshot.identity
        || validate_new_name(&name).is_err() {
        return Err(FileError::StorageIntegrity);
    }
    Ok(created.clone())
}

fn recycled_entry(plan: &DirectoryRecyclePlan, snapshot: StoredSnapshot) -> Result<BoundEntry, FileError> {
    let created = private_proofs(&plan.private, &plan.source)?;
    let mut source = plan.source.clone();
    source.path = vec![
        BoundComponent { name: plan.private.name_utf16.clone(), identity: created.identity,
            creation_time: Some(created.creation_time) },
        BoundComponent { name: plan.recycle_id.encode_utf16().collect(), identity: snapshot.identity,
            creation_time: Some(snapshot.creation_time) },
    ];
    source.snapshot = snapshot;
    source.directory_bindings.clear();
    source.root_publication = None;
    Ok(source)
}

fn restored_entry(plan: &DirectoryRestorePlan, snapshot: StoredSnapshot) -> BoundEntry {
    let mut source = plan.parent.clone();
    source.path.push(BoundComponent { name: plan.new_name.encode_utf16().collect(), identity: snapshot.identity,
        creation_time: Some(snapshot.creation_time) });
    source.snapshot = snapshot;
    source.directory_bindings.clear();
    source.root_publication = None;
    source
}

impl LocalFileManager {
    pub(super) fn move_restore_payload(&self, recycle_id:&str,parent:&BoundEntry,name:&str)->Result<Value,FileError>{
        let recycled=self.store.recycled_directory(recycle_id)?.ok_or(FileError::EffectUncertain)?;
        Ok(json!({"kind":"directory_recycle_restore","source":recycled.source,"parent":parent,"name":name,
            "recycle_id":recycle_id,"recycled_actor":recycled.original.actor_binding,"recycled_operation":recycled.original.operation_id,
            "recycled_manifest_digest":recycled.manifest_digest}))
    }
    pub(super) fn begin_move_restore(&self,intent:&StoredIntent,recycle_id:&str,parent:&BoundEntry,name:&str)
        ->Result<(NativePrivateDirectory,OwnedMoveRestore),FileError>{
        let recycled=self.store.recycled_directory(recycle_id)?.ok_or(FileError::EffectUncertain)?;
        let expected=self.move_restore_payload(recycle_id,parent,name)?;
        for(key,value)in expected.as_object().ok_or(FileError::StorageIntegrity)?{if intent.payload.get(key)!=Some(value){return Err(FileError::StorageIntegrity)}}
        let root=self.root(&parent.root_id)?;
        let(private,_)=self.recycle_private(&root,Some(&recycled.plan.private))?;
        let plan=self.store.start_directory_restore_set(intent,&recycled,parent,name)?;
        Ok((private,OwnedMoveRestore(plan)))
    }
    pub(super) fn begin_move_recycle(&self, intent: &StoredIntent, root: &RootBinding,
        source: &BoundEntry, source_parent: &BoundEntry, recycle_id: &str)
        -> Result<(NativePrivateDirectory, OwnedMoveRecycle), FileError> {
        if intent.payload["action"] != json!(ServerFileAction::MoveRename)
            || intent.payload["source"] != serde_json::to_value(source).map_err(|_| FileError::StorageIntegrity)? {
            return Err(FileError::StorageIntegrity);
        }
        if source.snapshot.directory { self.refuse_private_directory_ancestor(source)?; }
        let (private, reservation) = self.recycle_private(root, None)?;
        let plan = self.store.start_directory_recycle_set(intent, root, source, source_parent,
            &reservation, recycle_id, None)?;
        Ok((private, OwnedMoveRecycle(plan)))
    }

    pub fn list_recycle(&self, actor: &TrustedFileActor, after: Option<&str>, limit: u16)
        -> Result<LocalFileRecyclePage, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        if limit == 0 || limit > LOCAL_FILE_LIST_PAGE_MAX || after.is_some_and(|key| !valid_key(key)) {
            return Err(FileError::InvalidRequest);
        }
        let mut records = self.store.recycled_directory_page(after.unwrap_or(""), limit)?;
        // Each source returns one bounded keyset page; merged truncation happens
        // before any native current-version probe.
        let mut entries = self.store.unsupported_file_recycle_page(after.unwrap_or(""), limit)?;
        let mut returned_keys: Vec<_> = records.iter().map(|record| record.plan.recycle_id.clone())
            .chain(entries.iter().map(|entry| entry.recycle_id.clone())).collect();
        returned_keys.sort();
        let more = returned_keys.len() > usize::from(limit);
        returned_keys.truncate(usize::from(limit));
        records.retain(|record| returned_keys.binary_search(&record.plan.recycle_id).is_ok());
        entries.retain(|entry| returned_keys.binary_search(&entry.recycle_id).is_ok());
        let current_entries = records.into_iter().map(|mut record| {
            let _ = self.reconcile_directory_recycle_catalog_for(actor, &record.original.actor_binding,
                &record.original.operation_id);
            let availability = match self.refresh_recycled_source(actor, &mut record) {
                Ok(()) => LocalFileRecycleAvailability::Available,
                Err(FileError::Denied | FileError::StorageIntegrity) => return Err(FileError::StorageIntegrity),
                Err(_) => LocalFileRecycleAvailability::Unavailable,
            };
            let name = &record.plan.source.path.last().ok_or(FileError::StorageIntegrity)?.name;
            Ok(LocalFileRecycleEntry { recycle_id: record.plan.recycle_id, operation_id: record.original.operation_id,
                root_id: record.source.root_id, name: display_name(&OsString::from_wide(name)),
                revision: object_revision(record.source.snapshot),
                kind: if record.source.snapshot.directory { LocalFileEntryKind::Directory } else { LocalFileEntryKind::File },
                original_location: original_location(&self.root(&record.plan.source.root_id)?, &record.plan.source), availability })
        }).collect::<Result<Vec<_>, FileError>>()?;
        entries.extend(current_entries);
        entries.sort_by(|a, b| a.recycle_id.cmp(&b.recycle_id));
        let next_cursor = more.then(|| entries.last().unwrap().recycle_id.clone());
        Ok(LocalFileRecyclePage { entries, next_cursor })
    }

    pub fn restore_recycle(&self, actor: &TrustedFileActor, request: &LocalFileRecycleRestoreRequest, now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(&request.operation_id)?;
        if !valid_key(&request.recycle_id) || !valid_key(&request.expected_revision) { return Err(FileError::InvalidRequest); }
        validate_new_name(&request.name)?;
        let digest = hex(&Sha256::digest(serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?));
        if let Some(original) = self.store.load(&actor.task_owner(), &request.operation_id)? {
            if original.request_digest != digest { return Err(FileError::Conflict); }
            if let Some(receipt) = original.receipt { return Self::replay_outcome(actor, receipt); }
            if original.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        }
        let mut recycled = self.store.recycled_directory(&request.recycle_id)?
            .ok_or(FileError::StaleReference)?;
        self.refresh_recycled_source(actor, &mut recycled)?;
        if object_revision(recycled.source.snapshot) != request.expected_revision { return Err(FileError::Conflict); }
        let parent = self.resolve(actor, &request.parent_ref, now)?;
        self.restore_recycle_into(actor, &request.operation_id, digest, recycled, parent, &request.name, now)
    }

    pub fn restore_recycle_original(&self, actor: &TrustedFileActor, request: &LocalFileRecycleRestoreOriginalRequest,
        now: u64) -> Result<LocalFileEffectReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(&request.operation_id)?;
        if !valid_key(&request.recycle_id) || !valid_key(&request.expected_revision) { return Err(FileError::InvalidRequest); }
        let digest = hex(&Sha256::digest(serde_json::to_vec(&("original", request)).map_err(|_| FileError::InvalidRequest)?));
        if let Some(original) = self.store.load(&actor.task_owner(), &request.operation_id)? {
            if original.request_digest != digest { return Err(FileError::Conflict); }
            if let Some(receipt) = original.receipt { return Self::replay_outcome(actor, receipt); }
            if original.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        }
        let mut recycled = self.store.recycled_directory(&request.recycle_id)?.ok_or(FileError::StaleReference)?;
        self.refresh_recycled_source(actor, &mut recycled)?;
        if object_revision(recycled.source.snapshot) != request.expected_revision { return Err(FileError::Conflict); }
        let mut parent = recycled.plan.source_parent.clone();
        parent.directory_bindings.clear(); parent.root_publication = None;
        let root = self.root(&parent.root_id)?;
        let native = self.open_directory(actor, &root, &parent)?;
        let snapshot: StoredSnapshot = native.snapshot()?.into();
        if snapshot.identity != parent.snapshot.identity || snapshot.creation_time != parent.snapshot.creation_time {
            return Err(FileError::StaleReference);
        }
        parent.snapshot = snapshot;
        drop(native);
        let name = String::from_utf16(&recycled.plan.source.path.last().ok_or(FileError::StorageIntegrity)?.name)
            .map_err(|_| FileError::InvalidRequest)?;
        validate_new_name(&name)?;
        self.restore_recycle_into(actor, &request.operation_id, digest, recycled, parent, &name, now)
    }

    fn restore_recycle_into(&self, actor: &TrustedFileActor, operation: &str, digest: String,
        recycled: RecycledDirectory, parent: BoundEntry, name: &str, now: u64) -> Result<LocalFileEffectReceipt, FileError> {
        validate_restore_destination(&recycled.source, &parent)?;
        let root = self.root(&parent.root_id)?;
        self.check_published(actor, &root)?;
        qualify_writable_root(&root)?;
        if root.security_generation != recycled.source.generation { return Err(FileError::StaleReference); }
        let target = self.target(&root, &parent);
        let stamp = self.authorization.authorize(actor, &target, ServerFileAction::MoveRename)?;
        let intent = self.store.prepare(&StoredIntent { actor_binding: actor.task_owner(),
            operation_id: operation.into(), request_digest: digest,
            payload: json!({"kind":"directory_recycle_restore","source":recycled.source,"parent":parent,
                "name":name,"recycle_id":recycled.plan.recycle_id,"recycled_actor":recycled.original.actor_binding,
                "recycled_operation":recycled.original.operation_id,"recycled_manifest_digest":recycled.manifest_digest}),
            state: LocalFileEffectState::Prepared, receipt: None, accepted_sequence: None })?;
        if let Some(receipt) = intent.receipt.clone() { return Self::replay_outcome(actor, receipt); }
        if intent.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        let mut prepared = PreparedDirectoryRestore { intent: intent.clone(), root, recycled, parent,
            name: name.into(), checks: vec![(target, ServerFileAction::MoveRename, stamp)] };
        self.with_ordered_file_effect(actor, &intent, |admitted| {
            prepared.intent = admitted.clone();
            self.authorization.fenced_effect(actor, &prepared.checks, &mut || {
                self.store.with_effect_transaction(|tx| self.effect_directory_restore(actor, tx, &prepared, now))
            })
        })
    }

    fn recycle_private(&self, root: &RootBinding, expected: Option<&PrivateControlReservation>)
        -> Result<(NativePrivateDirectory, PrivateControlReservation), FileError> {
        let binding = root.private_control.as_ref().ok_or(FileError::Unavailable)?;
        let parent = self.open_root(root)?;
        let actual: StoredSnapshot = parent.snapshot()?.into();
        let reservation = self.store.private_control_reservations()?.into_iter().find(|reservation|
            matches!(&reservation.location, PrivateControlLocation::BoundRoot { root_id, root_generation }
                if root_id == &root.root_id && *root_generation == root.security_generation)
                && reservation.parent.identity == actual.identity && reservation.parent.creation_time == actual.creation_time
                && reservation.name_utf16 == binding.name_utf16
                && reservation.created.as_ref().is_some_and(|proof| proof.identity == binding.identity))
            .ok_or(FileError::StorageIntegrity)?;
        if expected.is_some_and(|expected| expected != &reservation) { return Err(FileError::StaleReference); }
        let private = parent.open_private_directory(&OsString::from_wide(&binding.name_utf16), binding.identity.into())?;
        let current: StoredSnapshot = private.snapshot()?.into();
        let created = reservation.created.as_ref().ok_or(FileError::StorageIntegrity)?;
        if !current.directory || current.identity != created.identity || current.creation_time != created.creation_time {
            return Err(FileError::StaleReference);
        }
        Ok((private, reservation))
    }

    pub(super) fn effect_directory_recycle(&self, actor: &TrustedFileActor, tx: &mut Transaction<'_>,
        prepared: &PreparedMutation, root: &RootBinding, parent: &NativeDirectory,
        directory_delete_snapshot: Option<&dyn LocalFileActionSnapshot>, now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        let source = prepared.source.as_ref().ok_or(FileError::StorageIntegrity)?;
        if prepared.action != ServerFileAction::Delete {
            return Err(FileError::Denied);
        }
        if source.snapshot.directory { self.refuse_private_directory_ancestor(source)?; }
        let name = &source.path.last().ok_or(FileError::Denied)?.name;
        let native_name = OsString::from_wide(name);
        let exclusions = self.private_exclusions()?;
        let mut source_parent = prepared.parent.clone();
        source_parent.snapshot = parent.snapshot()?.into();
        Self::assert_public_name(&exclusions, source_parent.snapshot, name)?;
        Self::assert_public_entity(&exclusions, &source.snapshot)?;
        let current = parent.metadata_batch(&[native_name.clone()])?.pop().ok_or(FileError::StorageIntegrity)??;
        if StoredSnapshot::from(current) != source.snapshot { return Err(FileError::StaleReference); }
        let delete_scope = if actor.is_local_owner() || !source.snapshot.directory { None } else {
            Some(self.prove_directory_delete_scope(actor, root, source,
                directory_delete_snapshot.ok_or(FileError::Unavailable)?)?)
        };
        let (private, reservation) = self.recycle_private(root, None)?;
        let source_file = if !source.snapshot.directory {
            let file = parent.open_file(&native_name, true)?;
            if StoredSnapshot::from(file.snapshot()?) != source.snapshot { return Err(FileError::StaleReference); }
            Some(file)
        } else { None };
        let plan = self.store.start_directory_recycle_set(&prepared.intent, root, source, &source_parent,
            &reservation, &token()?, delete_scope.as_ref())?;
        let actual = if source.snapshot.directory {
            private.receive_directory(parent, &native_name, source.snapshot.into(), &plan.recycle_id)
        } else {
            private.receive(source_file.as_ref().ok_or(FileError::StorageIntegrity)?, &plan.recycle_id)
        };
        let snapshot = match actual {
            Ok(snapshot) => StoredSnapshot::from(snapshot),
            Err(error) => {
                let Some(refusal) = native_refusal(error) else { return Err(FileError::EffectUncertain); };
                PostgresLocalFileStore::finish_directory_recycle_set(tx, &prepared.intent, &plan, None, now)?;
                return finish_refusal(tx, &prepared.intent, refusal, json!({"directory_recycle":plan,
                    "native_refusal":format!("{error:?}")}));
            }
        };
        PostgresLocalFileStore::finish_directory_recycle_set(tx, &prepared.intent, &plan, Some(snapshot), now)?;
        let receipt = LocalFileEffectReceipt { operation_id: prepared.intent.operation_id.clone(),
            state: LocalFileEffectState::Applied, accepted_sequence: prepared.intent.accepted_sequence,
            failure: None, entry: None, recycle_id: Some(plan.recycle_id.clone()) };
        PostgresLocalFileStore::finish(tx, &prepared.intent, &receipt, &json!({"directory_recycle":plan,"actual":snapshot}))?;
        Ok(receipt)
    }

    fn effect_directory_restore(&self, actor: &TrustedFileActor, tx: &mut Transaction<'_>,
        prepared: &PreparedDirectoryRestore, now: u64) -> Result<LocalFileEffectReceipt, FileError> {
        root_lock(tx, &prepared.root.root_id)?;
        let _effect = self.effect.lock().map_err(|_| FileError::Unavailable)?;
        let root = PostgresLocalFileStore::load_root(tx, &prepared.root.root_id)?;
        qualify_writable_root(&root)?;
        if root.security_generation != prepared.root.security_generation || root.identity != prepared.root.identity {
            return Err(FileError::StaleReference);
        }
        self.check_published(actor, &root)?;
        let current = self.store.load(&prepared.intent.actor_binding, &prepared.intent.operation_id)?
            .ok_or(FileError::StorageIntegrity)?;
        if let Some(receipt) = current.receipt { return Ok(receipt); }
        if current.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        if prepared.recycled.source.snapshot.directory { self.refuse_private_directory_ancestor(&prepared.recycled.source)?; }
        let parent = self.open_directory(actor, &root, &prepared.parent)?;
        let mut actual_parent = prepared.parent.clone();
        actual_parent.snapshot = parent.snapshot()?.into();
        validate_restore_destination(&prepared.recycled.source, &actual_parent)?;
        Self::assert_public_name(&self.private_exclusions()?, actual_parent.snapshot,
            &prepared.name.encode_utf16().collect::<Vec<_>>())?;
        let (private, _) = self.recycle_private(&root, Some(&prepared.recycled.plan.private))?;
        let plan = self.store.start_directory_restore_set(&prepared.intent, &prepared.recycled, &actual_parent, &prepared.name)?;
        let private_name = OsString::from_wide(&plan.recycle_id.encode_utf16().collect::<Vec<_>>());
        let actual = if plan.source.snapshot.directory {
            private.restore_directory(&private_name, plan.source.snapshot.into(), &parent, &plan.new_name)
        } else {
            private.restore_file(&private_name, plan.source.snapshot.into(), &parent, &plan.new_name)
        };
        let snapshot = match actual {
            Ok(snapshot) => StoredSnapshot::from(snapshot),
            Err(error) => {
                let Some(refusal) = native_refusal(error) else { return Err(FileError::EffectUncertain); };
                PostgresLocalFileStore::finish_directory_restore_set(tx, &prepared.intent, &plan, None, now)?;
                return finish_refusal(tx, &prepared.intent, refusal, json!({"directory_restore":plan,
                    "native_refusal":format!("{error:?}")}));
            }
        };
        PostgresLocalFileStore::finish_directory_restore_set(tx, &prepared.intent, &plan, Some(snapshot), now)?;
        let entry = self.issue_view(actor, restored_entry(&plan, snapshot), plan.new_name.clone(), vec![], now)?;
        let receipt = LocalFileEffectReceipt { operation_id: prepared.intent.operation_id.clone(),
            state: LocalFileEffectState::Applied, accepted_sequence: prepared.intent.accepted_sequence,
            failure: None, entry: Some(entry), recycle_id: None };
        PostgresLocalFileStore::finish(tx, &prepared.intent, &receipt, &json!({"directory_restore":plan,"actual":snapshot}))?;
        Ok(receipt)
    }

    pub(super) fn reconcile_directory_recycle_catalog(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<(), FileError> {
        self.reconcile_directory_recycle_catalog_for(actor, &actor.task_owner(), operation)
    }

    fn reconcile_directory_recycle_catalog_for(&self, actor: &TrustedFileActor, original_actor: &str, operation: &str)
        -> Result<(), FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() && actor.task_owner() != original_actor { return Err(FileError::Denied); }
        let Some((plan, phase)) = self.store.directory_recycle_plan(original_actor, operation)? else { return Ok(()); };
        if !plan.catalog_pending || phase != "partial" { return Ok(()); }
        let original = self.store.load(original_actor, operation)?.ok_or(FileError::StorageIntegrity)?;
        if original.state != LocalFileEffectState::Applied { return Err(FileError::EffectUncertain); }
        let receipt = original.receipt.clone().ok_or(FileError::StorageIntegrity)?;
        self.authorization.fenced_directory_binding_reconciliation(actor, &mut || {
            let current = self.store.load(&original.actor_binding, &original.operation_id)?.ok_or(FileError::StorageIntegrity)?;
            if current.state != LocalFileEffectState::Applied || current.receipt != original.receipt
                || current.accepted_sequence != original.accepted_sequence || current.request_digest != original.request_digest
                || current.payload != original.payload { return Err(FileError::Conflict); }
            Ok(receipt.clone())
        })?;
        self.store.ack_directory_recycle_catalog(&original, &plan)
    }
}

impl PostgresLocalFileStore {
    pub(super) fn finish_move_restore(tx:&mut Transaction<'_>,intent:&StoredIntent,plan:&OwnedMoveRestore,
        actual:Option<StoredSnapshot>,now:u64)->Result<(),FileError>{Self::finish_directory_restore_set(tx,intent,&plan.0,actual,now)}
    pub(super) fn finish_move_recycle(tx: &mut Transaction<'_>, intent: &StoredIntent,
        plan: &OwnedMoveRecycle, actual: Option<StoredSnapshot>, now: u64) -> Result<(), FileError> {
        Self::finish_directory_recycle_set(tx, intent, &plan.0, actual, now)
    }
}

fn finish_refusal(tx: &mut Transaction<'_>, intent: &StoredIntent, refusal: FileError, evidence: Value)
    -> Result<LocalFileEffectReceipt, FileError> {
    let receipt = LocalFileEffectReceipt { operation_id: intent.operation_id.clone(), state: LocalFileEffectState::Rejected,
        accepted_sequence: intent.accepted_sequence, failure: Some(crate::storage::error_failure(refusal)),
        entry: None, recycle_id: None };
    PostgresLocalFileStore::finish(tx, intent, &receipt, &evidence)?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component(name: &str, id: u8) -> BoundComponent {
        BoundComponent { name: name.encode_utf16().collect(), creation_time: Some(i64::from(id)),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] } }
    }
    fn entry(path: Vec<BoundComponent>, id: u8) -> BoundEntry {
        BoundEntry { root_id: "root".into(), generation: 1, path,
            snapshot: StoredSnapshot { identity: component("", id).identity, directory: true,
                creation_time: i64::from(id), length: 0, last_write_time: 1, change_time: 1, attributes: 0x10 },
            directory_bindings: BTreeMap::new(), root_publication: None }
    }
    fn plan() -> DirectoryRecyclePlan {
        DirectoryRecyclePlan { version: 1, kind: "directory_recycle_set".into(),
            source: entry(vec![component("source", 2)], 2), source_parent: entry(vec![], 1),
            private: PrivateControlReservation { location: PrivateControlLocation::BoundRoot {
                root_id: "root".into(), root_generation: 1 },
                parent: StoredDirectoryIdentityProof { identity: component("root", 1).identity, creation_time: 1 },
                name_utf16: ".yichen-private-test".encode_utf16().collect(),
                created: Some(StoredDirectoryIdentityProof { identity: component("private", 9).identity, creation_time: 9 }) },
            recycle_id: "c".repeat(64), source_anchor: "a".repeat(64), item_count: 4097, catalog_pending: true,
            delete_scope: None }
    }
    fn value_and_digest<T: Serialize>(plan: &T) -> (Value, String) {
        let value = serde_json::to_value(plan).unwrap();
        let digest = hex(&Sha256::digest(serde_json::to_vec(&value).unwrap()));
        (value, digest)
    }

    #[test]
    fn directory_recycle_manifest_binds_private_birth_and_constant_metadata_count() {
        let original = plan();
        let (value, digest) = value_and_digest(&original);
        assert!(storage::decode_recycle(value.clone(), &digest).is_ok());
        let bytes = serde_json::to_vec(&value).unwrap().len();
        let mut larger = original.clone(); larger.item_count = 100_000;
        assert!(serde_json::to_vec(&larger).unwrap().len() <= bytes + 2);
        assert!(bytes < 16 * 1024);
        let mut wrong = value.clone(); wrong["private"]["created"]["creation_time"] = json!(0);
        let digest = hex(&Sha256::digest(serde_json::to_vec(&wrong).unwrap()));
        assert!(matches!(storage::decode_recycle(wrong, &digest), Err(FileError::StorageIntegrity)));
        let mut missing = value.clone(); missing["private"]["created"] = Value::Null;
        let digest = hex(&Sha256::digest(serde_json::to_vec(&missing).unwrap()));
        assert!(matches!(storage::decode_recycle(missing, &digest), Err(FileError::StorageIntegrity)));
        let mut wrong_root = value; wrong_root["private"]["root_generation"] = json!(2);
        let digest = hex(&Sha256::digest(serde_json::to_vec(&wrong_root).unwrap()));
        assert!(matches!(storage::decode_recycle(wrong_root, &digest), Err(FileError::StorageIntegrity)));
        let recycled = recycled_entry(&original, original.source.snapshot).unwrap();
        assert_eq!(recycled.path.len(), 2);
        assert_eq!(recycled.path[0].identity, original.private.created.as_ref().unwrap().identity);
        assert_eq!(recycled.snapshot, original.source.snapshot);
        assert!(recycled.directory_bindings.is_empty() && recycled.root_publication.is_none());
    }

    #[test]
    fn directory_restore_provenance_never_substitutes_an_old_public_path() {
        let recycled = plan();
        let source = recycled_entry(&recycled, recycled.source.snapshot).unwrap();
        let restore = DirectoryRestorePlan { version: 1, kind: "directory_restore_set".into(),
            recycled_actor: "b".repeat(64), recycled_operation: "delete.original".into(),
            recycled_manifest_digest: value_and_digest(&recycled).1, source: source.clone(),
            private: recycled.private, recycle_id: recycled.recycle_id, parent: entry(vec![component("destination", 5)], 5),
            new_name: "restored".into(), source_anchor: recycled.source_anchor, item_count: 4097 };
        let (value, digest) = value_and_digest(&restore);
        assert!(storage::decode_restore(value.clone(), &digest).is_ok());
        let next = restored_entry(&restore, source.snapshot);
        assert_eq!(next.path, vec![component("destination", 5), component("restored", 2)]);
        assert!(next.directory_bindings.is_empty() && next.root_publication.is_none());
        let mut wrong = value.clone(); wrong["source"]["path"][0]["name"] = json!("public".encode_utf16().collect::<Vec<_>>());
        let digest = hex(&Sha256::digest(serde_json::to_vec(&wrong).unwrap()));
        assert!(matches!(storage::decode_restore(wrong, &digest), Err(FileError::StorageIntegrity)));
        let mut wrong = value; wrong["recycled_actor"] = json!("not-an-authority");
        let digest = hex(&Sha256::digest(serde_json::to_vec(&wrong).unwrap()));
        assert!(matches!(storage::decode_restore(wrong, &digest), Err(FileError::StorageIntegrity)));
        let public = LocalFileRecycleEntry { recycle_id: restore.recycle_id, operation_id: restore.recycled_operation,
            root_id: "root".into(), name: "source".into(), revision: object_revision(source.snapshot),
            kind: LocalFileEntryKind::Directory, original_location: "I:\\source".into(), availability: LocalFileRecycleAvailability::Available };
        let public = serde_json::to_value(public).unwrap();
        assert!(public.get("private").is_none() && public.get("path").is_none() && public.get("source").is_none());
    }

    #[test]
    fn new_file_recycle_and_restore_require_one_full_manifest_and_private_birth() {
        let mut original = plan();
        original.kind = "file_recycle_set".into(); original.source.snapshot.directory = false;
        original.source.snapshot.attributes = 0x20; original.source.snapshot.length = 8;
        original.item_count = 1; original.catalog_pending = false;
        let (value, digest) = value_and_digest(&original);
        assert!(storage::decode_recycle(value.clone(), &digest).is_ok());
        for field in ["private", "source_anchor", "source_parent"] {
            let mut missing = value.clone(); missing.as_object_mut().unwrap().remove(field);
            let digest = hex(&Sha256::digest(serde_json::to_vec(&missing).unwrap()));
            assert!(matches!(storage::decode_recycle(missing, &digest), Err(FileError::StorageIntegrity)));
        }
        let mut extra = original.clone(); extra.item_count = 2;
        let (value, digest) = value_and_digest(&extra);
        assert!(matches!(storage::decode_recycle(value, &digest), Err(FileError::StorageIntegrity)));
        let source = recycled_entry(&original, original.source.snapshot).unwrap();
        let restore = DirectoryRestorePlan { version: 1, kind: "file_restore_set".into(), recycled_actor: "b".repeat(64),
            recycled_operation: "file.delete.original".into(), recycled_manifest_digest: value_and_digest(&original).1,
            source, private: original.private, recycle_id: original.recycle_id, parent: entry(vec![], 1),
            new_name: "returned.bin".into(), source_anchor: original.source_anchor, item_count: 1 };
        let (value, digest) = value_and_digest(&restore);
        assert!(storage::decode_restore(value, &digest).is_ok());
        let restored = restored_entry(&restore, restore.source.snapshot);
        assert!(!restored.snapshot.directory); assert_eq!(restored.path, vec![component("returned.bin", 2)]);
        let mut extra = restore; extra.item_count = 2;
        let (value, digest) = value_and_digest(&extra);
        assert!(matches!(storage::decode_restore(value, &digest), Err(FileError::StorageIntegrity)));
    }
}
