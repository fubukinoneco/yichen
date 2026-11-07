use std::sync::TryLockError;

use super::*;
use crate::component_member_data::{
    MemberAnnotationDeleteInput, MemberAnnotationListInput, MemberAnnotationUpsertInput,
};
use crate::component_member_data_scope::{MemberAnnotationScope, MemberComponentDataScope};

pub(super) fn native_scope(
    host_person_id: &str,
    component_id: &str,
    selector: &NativeMemberComponentProjectionSelector,
) -> Result<MemberAnnotationScope, &'static str> {
    MemberAnnotationScope::new(
        MemberComponentDataScope::from_native_projection(host_person_id, selector, component_id)?,
        selector
            .object
            .clone()
            .ok_or("component.member_annotation_object_invalid")?,
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberAnnotationSnapshot {
    version: u16,
    scope: MemberAnnotationScope,
    records: Vec<AnnotationRecord>,
    mutations: Vec<StoredMutation>,
}

impl records::SnapshotMutations for MemberAnnotationSnapshot {
    fn mutations(&self) -> &[StoredMutation] {
        &self.mutations
    }

    fn mutations_mut(&mut self) -> &mut Vec<StoredMutation> {
        &mut self.mutations
    }
}

impl DesktopAnnotationStoreState {
    pub(crate) fn member_list(
        &self,
        scope: &MemberAnnotationScope,
        input: &MemberAnnotationListInput,
    ) -> Result<AnnotationPage, &'static str> {
        scope.validate()?;
        records::validate_page_arguments(input.cursor.as_deref(), input.limit)?;
        let _guard = self.write_lock.try_lock().map_err(member_lock_error)?;
        let snapshot = self.member_load_locked(scope)?;
        records::page(
            &snapshot.records,
            input.cursor.as_deref(),
            input.limit,
            input.include_deleted,
        )
    }

    pub(crate) fn member_upsert(
        &self,
        scope: &MemberAnnotationScope,
        input: &MemberAnnotationUpsertInput,
    ) -> Result<AnnotationRecord, &'static str> {
        scope.validate()?;
        let fields = records::UpsertFields {
            mutation_id: &input.mutation_id,
            expected_revision: input.expected_revision,
            record_id: &input.record_id,
            record_type: &input.record_type,
            anchor: &input.anchor,
            body: &input.body,
        };
        records::validate_upsert(&fields)?;
        // The stable object scope is the mutation namespace; leases/devices are not payload identity.
        let fingerprint =
            serde_json::to_string(input).map_err(|_| "annotation_store.request_invalid")?;
        let _guard = self.write_lock.try_lock().map_err(member_lock_error)?;
        let mut snapshot = self.member_load_locked(scope)?;
        let result = records::upsert(
            &mut snapshot.records,
            &mut snapshot.mutations,
            &fields,
            fingerprint,
        )?;
        if result.changed {
            self.member_save_locked(snapshot)?;
        }
        Ok(result.record)
    }

    pub(crate) fn member_delete(
        &self,
        scope: &MemberAnnotationScope,
        input: &MemberAnnotationDeleteInput,
    ) -> Result<AnnotationRecord, &'static str> {
        scope.validate()?;
        let fields = records::DeleteFields {
            mutation_id: &input.mutation_id,
            expected_revision: input.expected_revision,
            record_id: &input.record_id,
        };
        records::validate_delete(&fields)?;
        let fingerprint =
            serde_json::to_string(input).map_err(|_| "annotation_store.request_invalid")?;
        let _guard = self.write_lock.try_lock().map_err(member_lock_error)?;
        let mut snapshot = self.member_load_locked(scope)?;
        let result = records::delete(
            &mut snapshot.records,
            &mut snapshot.mutations,
            &fields,
            fingerprint,
        )?;
        if result.changed {
            self.member_save_locked(snapshot)?;
        }
        Ok(result.record)
    }

    fn member_load_locked(
        &self,
        scope: &MemberAnnotationScope,
    ) -> Result<MemberAnnotationSnapshot, &'static str> {
        let empty = || MemberAnnotationSnapshot {
            version: STORE_VERSION,
            scope: scope.clone(),
            records: Vec::new(),
            mutations: Vec::new(),
        };
        let Some(path) = scope.snapshot_path(&self.identities_root, false)? else {
            return Ok(empty());
        };
        validate_member_snapshot_files(&path)?;
        let backup = path.with_extension("json.backup");
        if path.exists() {
            if let Ok(snapshot) = read_member_snapshot(&path, scope) {
                return Ok(snapshot);
            }
            if backup.exists() {
                return read_member_snapshot(&backup, scope);
            }
            return Err("annotation_store.state_invalid");
        }
        if backup.exists() {
            return read_member_snapshot(&backup, scope);
        }
        Ok(empty())
    }

    fn member_save_locked(
        &self,
        mut snapshot: MemberAnnotationSnapshot,
    ) -> Result<(), &'static str> {
        validate_member_snapshot(&snapshot, &snapshot.scope)?;
        let mut bytes =
            serde_json::to_vec(&snapshot).map_err(|_| "annotation_store.state_invalid")?;
        if bytes.len() > MAX_STORE_BYTES {
            snapshot
                .records
                .retain(|record| record.deleted_at_unix_ms.is_none());
            records::trim_oldest_mutations_to_store_budget(&mut snapshot)?;
            bytes = serde_json::to_vec(&snapshot).map_err(|_| "annotation_store.state_invalid")?;
        }
        let target = snapshot
            .scope
            .snapshot_path(&self.identities_root, true)?
            .ok_or("annotation_store.write_failed")?;
        validate_member_snapshot_files(&target)?;
        records::atomic_write_snapshot(&target, &bytes, || {
            read_member_snapshot(&target, &snapshot.scope).is_ok()
        })
    }
}

fn member_lock_error<T>(error: TryLockError<T>) -> &'static str {
    match error {
        TryLockError::WouldBlock => "annotation_store.busy",
        TryLockError::Poisoned(_) => "annotation_store.state_unavailable",
    }
}

fn validate_member_snapshot(
    snapshot: &MemberAnnotationSnapshot,
    scope: &MemberAnnotationScope,
) -> Result<(), &'static str> {
    scope.validate()?;
    if snapshot.version != STORE_VERSION || snapshot.scope != *scope {
        return Err("annotation_store.state_invalid");
    }
    records::validate_collections(&snapshot.records, &snapshot.mutations)
}

fn read_member_snapshot(
    path: &Path,
    scope: &MemberAnnotationScope,
) -> Result<MemberAnnotationSnapshot, &'static str> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "annotation_store.read_failed")?;
    if unsafe_member_snapshot_file(&metadata) || metadata.len() > MAX_STORE_BYTES as u64 {
        return Err("annotation_store.state_invalid");
    }
    let bytes = fs::read(path).map_err(|_| "annotation_store.read_failed")?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err("annotation_store.state_invalid");
    }
    let snapshot = serde_json::from_slice(&bytes).map_err(|_| "annotation_store.state_invalid")?;
    validate_member_snapshot(&snapshot, scope)?;
    Ok(snapshot)
}

fn validate_member_snapshot_files(target: &Path) -> Result<(), &'static str> {
    for path in [
        target.to_path_buf(),
        target.with_extension("json.next"),
        target.with_extension("json.backup"),
        target.with_extension("json.corrupt"),
    ] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if unsafe_member_snapshot_file(&metadata) => {
                return Err("component.member_data_path_unsafe");
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("annotation_store.read_failed"),
        }
    }
    Ok(())
}

fn unsafe_member_snapshot_file(metadata: &fs::Metadata) -> bool {
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
#[path = "annotation_store_member_tests.rs"]
mod tests;
