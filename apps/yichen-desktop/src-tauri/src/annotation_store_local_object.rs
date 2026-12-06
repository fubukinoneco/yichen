use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalAnnotationScope {
    person_id: String,
    component_id: String,
    object: NativeMemberComponentProjectionObject,
}

impl LocalAnnotationScope {
    pub(super) fn new(
        person_id: &str,
        component_id: &str,
        object: NativeMemberComponentProjectionObject,
    ) -> Result<Self, &'static str> {
        let scope = Self {
            person_id: person_id.to_owned(),
            component_id: component_id.to_owned(),
            object,
        };
        scope.validate()?;
        Ok(scope)
    }

    fn validate(&self) -> Result<(), &'static str> {
        validate_id("person_id", &self.person_id)?;
        if matches!(self.person_id.as_str(), "." | "..") {
            return Err("annotation_store.identifier_invalid");
        }
        self.object
            .validate_for_component(&self.component_id)
            .map_err(|_| "annotation_store.object_invalid")
    }

    fn snapshot_path(
        &self,
        identities_root: &Path,
        create: bool,
    ) -> Result<Option<PathBuf>, &'static str> {
        self.validate()?;
        let metadata =
            fs::symlink_metadata(identities_root).map_err(|_| "annotation_store.read_failed")?;
        if !identities_root.is_absolute() || unsafe_path_metadata(&metadata, true) {
            return Err("annotation_store.path_invalid");
        }
        let root = identities_root
            .canonicalize()
            .map_err(|_| "annotation_store.read_failed")?;
        let mut path = root.clone();
        for segment in [
            self.person_id.clone(),
            "annotations".to_owned(),
            hex_identifier(&self.component_id),
            "objects".to_owned(),
        ] {
            path.push(segment);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if unsafe_path_metadata(&metadata, true) => {
                    return Err("annotation_store.path_invalid");
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => {
                    return Ok(None);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&path).map_err(|_| "annotation_store.write_failed")?;
                    let metadata =
                        fs::symlink_metadata(&path).map_err(|_| "annotation_store.write_failed")?;
                    if unsafe_path_metadata(&metadata, true) {
                        return Err("annotation_store.path_invalid");
                    }
                }
                Err(_) => return Err("annotation_store.read_failed"),
            }
            if !path
                .canonicalize()
                .map_err(|_| "annotation_store.read_failed")?
                .starts_with(&root)
            {
                return Err("annotation_store.path_invalid");
            }
        }
        path.push(format!("{}.v1.json", self.object.sha256()));
        Ok(Some(path))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalAnnotationSnapshot {
    version: u16,
    scope: LocalAnnotationScope,
    records: Vec<AnnotationRecord>,
    mutations: Vec<StoredMutation>,
}

impl records::SnapshotMutations for LocalAnnotationSnapshot {
    fn mutations(&self) -> &[StoredMutation] {
        &self.mutations
    }

    fn mutations_mut(&mut self) -> &mut Vec<StoredMutation> {
        &mut self.mutations
    }
}

impl DesktopAnnotationStoreState {
    pub(super) fn local_object_list(
        &self,
        scope: &LocalAnnotationScope,
        request: &AnnotationScopeRequest,
    ) -> Result<AnnotationPage, &'static str> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| "annotation_store.state_unavailable")?;
        let snapshot = self.local_object_load_locked(scope)?;
        records::page(
            &snapshot.records,
            request.cursor.as_deref(),
            request.limit,
            request.include_deleted,
        )
    }

    pub(super) fn local_object_upsert(
        &self,
        scope: &LocalAnnotationScope,
        request: &AnnotationMutationRequest,
    ) -> Result<AnnotationRecord, &'static str> {
        let fields = records::UpsertFields {
            mutation_id: &request.mutation_id,
            expected_revision: request.expected_revision,
            record_id: &request.record_id,
            record_type: &request.record_type,
            anchor: &request.anchor,
            body: &request.body,
        };
        // The object is the namespace. A new authorized instance can replay a saved mutation.
        let fingerprint = serde_json::to_string(&serde_json::json!({
            "mutation_id": request.mutation_id,
            "expected_revision": request.expected_revision,
            "record_id": request.record_id,
            "record_type": request.record_type,
            "anchor": request.anchor,
            "body": request.body,
        }))
        .map_err(|_| "annotation_store.request_invalid")?;
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| "annotation_store.state_unavailable")?;
        let mut snapshot = self.local_object_load_locked(scope)?;
        let result = records::upsert(
            &mut snapshot.records,
            &mut snapshot.mutations,
            &fields,
            fingerprint,
        )?;
        if result.changed {
            self.local_object_save_locked(snapshot)?;
        }
        Ok(result.record)
    }

    pub(super) fn local_object_delete(
        &self,
        scope: &LocalAnnotationScope,
        request: &AnnotationDeleteRequest,
    ) -> Result<AnnotationRecord, &'static str> {
        let fields = records::DeleteFields {
            mutation_id: &request.mutation_id,
            expected_revision: request.expected_revision,
            record_id: &request.record_id,
        };
        let fingerprint = serde_json::to_string(&serde_json::json!({
            "mutation_id": request.mutation_id,
            "expected_revision": request.expected_revision,
            "record_id": request.record_id,
        }))
        .map_err(|_| "annotation_store.request_invalid")?;
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| "annotation_store.state_unavailable")?;
        let mut snapshot = self.local_object_load_locked(scope)?;
        let result = records::delete(
            &mut snapshot.records,
            &mut snapshot.mutations,
            &fields,
            fingerprint,
        )?;
        if result.changed {
            self.local_object_save_locked(snapshot)?;
        }
        Ok(result.record)
    }

    fn local_object_load_locked(
        &self,
        scope: &LocalAnnotationScope,
    ) -> Result<LocalAnnotationSnapshot, &'static str> {
        let empty = || LocalAnnotationSnapshot {
            version: STORE_VERSION,
            scope: scope.clone(),
            records: Vec::new(),
            mutations: Vec::new(),
        };
        let Some(path) = scope.snapshot_path(&self.identities_root, false)? else {
            return Ok(empty());
        };
        validate_snapshot_files(&path)?;
        let backup = path.with_extension("json.backup");
        if path.exists() {
            if let Ok(snapshot) = read_local_snapshot(&path, scope) {
                return Ok(snapshot);
            }
            if backup.exists() {
                return read_local_snapshot(&backup, scope);
            }
            return Err("annotation_store.state_invalid");
        }
        if backup.exists() {
            return read_local_snapshot(&backup, scope);
        }
        Ok(empty())
    }

    fn local_object_save_locked(
        &self,
        mut snapshot: LocalAnnotationSnapshot,
    ) -> Result<(), &'static str> {
        validate_local_snapshot(&snapshot, &snapshot.scope)?;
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
        validate_snapshot_files(&target)?;
        records::atomic_write_snapshot(&target, &bytes, || {
            read_local_snapshot(&target, &snapshot.scope).is_ok()
        })
    }
}

fn validate_local_snapshot(
    snapshot: &LocalAnnotationSnapshot,
    scope: &LocalAnnotationScope,
) -> Result<(), &'static str> {
    scope.validate()?;
    if snapshot.version != STORE_VERSION || snapshot.scope != *scope {
        return Err("annotation_store.state_invalid");
    }
    records::validate_collections(&snapshot.records, &snapshot.mutations)
}

fn read_local_snapshot(
    path: &Path,
    scope: &LocalAnnotationScope,
) -> Result<LocalAnnotationSnapshot, &'static str> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "annotation_store.read_failed")?;
    if unsafe_path_metadata(&metadata, false) || metadata.len() > MAX_STORE_BYTES as u64 {
        return Err("annotation_store.state_invalid");
    }
    let bytes = fs::read(path).map_err(|_| "annotation_store.read_failed")?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err("annotation_store.state_invalid");
    }
    let snapshot = serde_json::from_slice(&bytes).map_err(|_| "annotation_store.state_invalid")?;
    validate_local_snapshot(&snapshot, scope)?;
    Ok(snapshot)
}

fn validate_snapshot_files(target: &Path) -> Result<(), &'static str> {
    for path in [
        target.to_path_buf(),
        target.with_extension("json.next"),
        target.with_extension("json.backup"),
        target.with_extension("json.corrupt"),
    ] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if unsafe_path_metadata(&metadata, false) => {
                return Err("annotation_store.path_invalid");
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("annotation_store.read_failed"),
        }
    }
    Ok(())
}

fn unsafe_path_metadata(metadata: &fs::Metadata, directory: bool) -> bool {
    if metadata.file_type().is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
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
#[path = "annotation_store_local_object_tests.rs"]
mod tests;
