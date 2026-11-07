use super::*;
use crate::private_control::PrivateControlExclusion;
use serde_json::{Value, json};

mod storage;

#[derive(Clone, Serialize, Deserialize)]
struct DirectoryMovePlan {
    version: u16,
    kind: String,
    source: BoundEntry,
    source_parent: BoundEntry,
    parent: BoundEntry,
    new_name: String,
    source_anchor: String,
    item_count: i64,
    catalog_pending: bool,
}

pub(super) fn validate_destination(source: &BoundEntry, parent: &BoundEntry) -> Result<(), FileError> {
    if !source.snapshot.directory || !parent.snapshot.directory || source.path.is_empty() {
        return Err(FileError::Denied);
    }
    if source.root_id != parent.root_id || source.generation != parent.generation
        || source.snapshot.identity.volume() != parent.snapshot.identity.volume()
        || source.snapshot.identity.scheme() != parent.snapshot.identity.scheme()
    {
        return Err(FileError::Unavailable);
    }
    if parent.path.iter().any(|part| part.identity == source.snapshot.identity
        && part.creation_time == Some(source.snapshot.creation_time)) {
        return Err(FileError::Conflict);
    }
    Ok(())
}

fn moved_entry(plan: &DirectoryMovePlan, snapshot: StoredSnapshot) -> BoundEntry {
    let mut entry = plan.parent.clone();
    entry.path.push(BoundComponent { name: plan.new_name.encode_utf16().collect(),
        identity: snapshot.identity, creation_time: Some(snapshot.creation_time) });
    entry.snapshot = snapshot;
    entry.directory_bindings.clear();
    entry.root_publication = None;
    entry
}

impl LocalFileManager {
    pub(super) fn effect_directory_move(&self, actor: &TrustedFileActor, tx: &mut Transaction<'_>,
        prepared: &PreparedMutation, root: &RootBinding, parent: &NativeDirectory, now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        let source = prepared.source.as_ref().ok_or(FileError::StorageIntegrity)?;
        if !actor.is_local_owner() || prepared.action != ServerFileAction::MoveRename {
            return Err(FileError::Unavailable);
        }
        validate_destination(source, &prepared.parent)?;
        self.refuse_private_directory_ancestor(source)?;
        let original_name = source.path.last().ok_or(FileError::Denied)?;
        let mut source_parent_entry = source.clone();
        source_parent_entry.path.pop();
        source_parent_entry.snapshot.directory = true;
        let source_parent = self.open_directory(actor, root, &source_parent_entry)?;
        source_parent_entry.snapshot = source_parent.snapshot()?.into();
        let mut parent_entry = prepared.parent.clone();
        parent_entry.snapshot = parent.snapshot()?.into();
        let exclusions = self.private_exclusions()?;
        Self::assert_public_name(&exclusions, source_parent_entry.snapshot, &original_name.name)?;
        Self::assert_public_entity(&exclusions, &source.snapshot)?;
        let native_name = OsString::from_wide(&original_name.name);
        let current = source_parent.metadata_batch(&[native_name.clone()])?.pop()
            .ok_or(FileError::StorageIntegrity)??;
        if StoredSnapshot::from(current) != source.snapshot { return Err(FileError::StaleReference); }
        let new_name = prepared.name.as_deref().ok_or(FileError::StorageIntegrity)?;
        let plan = self.store.start_directory_move_set(&prepared.intent, root, source,
            &source_parent_entry, &parent_entry, new_name)?;
        let actual = if source_parent_entry.path == parent_entry.path {
            parent.rename_child_directory(&native_name, source.snapshot.into(), new_name)
        } else {
            source_parent.move_child_directory(&native_name, source.snapshot.into(), parent, new_name)
        };
        let snapshot = match actual {
            Ok(snapshot) => StoredSnapshot::from(snapshot),
            Err(error) => {
                let Some(refusal) = native_refusal(error) else { return Err(FileError::EffectUncertain); };
                PostgresLocalFileStore::finish_directory_move_set(tx, &prepared.intent, &plan, None, now)?;
                let receipt = LocalFileEffectReceipt { operation_id: prepared.intent.operation_id.clone(),
                    state: LocalFileEffectState::Rejected, accepted_sequence: prepared.intent.accepted_sequence,
                    failure: Some(crate::storage::error_failure(refusal)), entry: None, recycle_id: None };
                PostgresLocalFileStore::finish(tx, &prepared.intent, &receipt,
                    &json!({"directory_move":plan,"native_refusal":format!("{error:?}")}))?;
                return Ok(receipt);
            }
        };
        PostgresLocalFileStore::finish_directory_move_set(tx, &prepared.intent, &plan, Some(snapshot), now)?;
        let entry = self.issue_view(actor, moved_entry(&plan, snapshot), new_name.into(), vec![], now)?;
        let receipt = LocalFileEffectReceipt { operation_id: prepared.intent.operation_id.clone(),
            state: LocalFileEffectState::Applied, accepted_sequence: prepared.intent.accepted_sequence,
            failure: None, entry: Some(entry), recycle_id: None };
        PostgresLocalFileStore::finish(tx, &prepared.intent, &receipt,
            &json!({"directory_move":plan,"actual":snapshot}))?;
        Ok(receipt)
    }

    pub(super) fn reconcile_directory_move_catalog(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<(), FileError> {
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let Some((plan, phase)) = self.store.directory_move_plan(&actor.task_owner(), operation)? else { return Ok(()); };
        if !plan.catalog_pending || phase != "partial" { return Ok(()); }
        let original = self.store.load(&actor.task_owner(), operation)?.ok_or(FileError::StorageIntegrity)?;
        if original.state != LocalFileEffectState::Applied { return Err(FileError::EffectUncertain); }
        let receipt = original.receipt.clone().ok_or(FileError::StorageIntegrity)?;
        self.authorization.fenced_directory_binding_reconciliation(actor, &mut || {
            let current = self.store.load(&original.actor_binding, &original.operation_id)?.ok_or(FileError::StorageIntegrity)?;
            if current.state != LocalFileEffectState::Applied || current.receipt != original.receipt
                || current.accepted_sequence != original.accepted_sequence || current.request_digest != original.request_digest
                || current.payload != original.payload { return Err(FileError::Conflict); }
            Ok(receipt.clone())
        })?;
        self.store.ack_directory_move_catalog(&original, &plan)
    }
}

impl PostgresLocalFileStore {
    pub(super) fn directory_move_exclusions(&self) -> Result<Vec<PrivateControlExclusion>, FileError> {
        self.pending_directory_move_exclusions()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component(name: &str, id: u8) -> BoundComponent {
        BoundComponent { name: name.encode_utf16().collect(), creation_time: Some(i64::from(id)),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] } }
    }
    fn entry(path: Vec<BoundComponent>) -> BoundEntry {
        let leaf = path.last().unwrap();
        BoundEntry { root_id: "root".into(), generation: 1,
            snapshot: StoredSnapshot { identity: leaf.identity, directory: true, creation_time: leaf.creation_time.unwrap(),
                length: 0, last_write_time: 1, change_time: 1, attributes: 0x10 },
            path, directory_bindings: BTreeMap::new(), root_publication: None }
    }
    #[test]
    fn constant_move_manifest_has_exact_parents_and_never_serializes_descendant_rows() {
        let source = entry(vec![component("origin", 2)]);
        let parent = entry(vec![component("destination", 5), component("inside", 6)]);
        let mut source_parent = entry(vec![component("root-parent", 1)]);
        source_parent.path.clear();
        let plan = DirectoryMovePlan { version: 2, kind: "directory_move_set".into(), source: source.clone(),
            source_parent, parent: parent.clone(), new_name: "moved".into(),
            source_anchor: "a".repeat(64), item_count: 4097, catalog_pending: true };
        let next = moved_entry(&plan, source.snapshot);
        assert_eq!(next.path, vec![component("destination", 5), component("inside", 6), component("moved", 2)]);
        assert_eq!(next.snapshot, source.snapshot);
        let bytes = serde_json::to_vec(&plan).unwrap();
        let mut larger = plan; larger.item_count = 100_000;
        assert!(serde_json::to_vec(&larger).unwrap().len() <= bytes.len() + 2);
        assert!(bytes.len() < 16 * 1024);
        assert!(next.directory_bindings.is_empty() && next.root_publication.is_none());
        let value = serde_json::to_value(&larger).unwrap();
        let digest = hex(&Sha256::digest(serde_json::to_vec(&value).unwrap()));
        assert!(storage::decode_plan(value.clone(), &digest).is_ok());
        let mut changed = value; changed["source_parent"]["snapshot"]["creation_time"] = json!(0);
        let digest = hex(&Sha256::digest(serde_json::to_vec(&changed).unwrap()));
        assert!(matches!(storage::decode_plan(changed, &digest), Err(FileError::StorageIntegrity)));
    }
    #[test]
    fn directory_move_refuses_self_descendant_and_namespace_changes_before_effect() {
        let source = entry(vec![component("origin", 2)]);
        assert_eq!(validate_destination(&source, &source), Err(FileError::Conflict));
        let descendant = entry(vec![component("origin", 2), component("child", 3)]);
        assert_eq!(validate_destination(&source, &descendant), Err(FileError::Conflict));
        let mut renamed_alias = descendant;
        renamed_alias.path[0].name = "other-name".encode_utf16().collect();
        assert_eq!(validate_destination(&source, &renamed_alias), Err(FileError::Conflict));
        let mut other = entry(vec![component("destination", 5)]);
        other.root_id = "other-root".into();
        assert_eq!(validate_destination(&source, &other), Err(FileError::Unavailable));
        other.root_id = source.root_id.clone(); other.generation += 1;
        assert_eq!(validate_destination(&source, &other), Err(FileError::Unavailable));
    }
}
