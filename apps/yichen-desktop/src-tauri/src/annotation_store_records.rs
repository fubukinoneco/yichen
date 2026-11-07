use super::*;
use std::collections::BTreeSet;

pub(super) struct UpsertFields<'a> {
    pub(super) mutation_id: &'a str,
    pub(super) expected_revision: u64,
    pub(super) record_id: &'a str,
    pub(super) record_type: &'a str,
    pub(super) anchor: &'a Value,
    pub(super) body: &'a str,
}

pub(super) struct DeleteFields<'a> {
    pub(super) mutation_id: &'a str,
    pub(super) expected_revision: u64,
    pub(super) record_id: &'a str,
}

pub(super) struct MutationOutcome {
    pub(super) record: AnnotationRecord,
    pub(super) changed: bool,
}

pub(super) fn validate_upsert(input: &UpsertFields<'_>) -> Result<(), &'static str> {
    validate_id("mutation_id", input.mutation_id)?;
    validate_id("record_id", input.record_id)?;
    validate_expected_revision(input.expected_revision, 0)?;
    if !matches!(input.record_type, "note" | "bookmark") {
        return Err("annotation_store.record_type_invalid");
    }
    if input.body.chars().count() > MAX_BODY_CHARS || input.body.contains('\0') {
        return Err("annotation_store.body_invalid");
    }
    validate_anchor(input.anchor)
}

pub(super) fn validate_delete(input: &DeleteFields<'_>) -> Result<(), &'static str> {
    validate_id("mutation_id", input.mutation_id)?;
    validate_id("record_id", input.record_id)?;
    validate_expected_revision(input.expected_revision, 1)
}

pub(super) fn page(
    records: &[AnnotationRecord],
    cursor: Option<&str>,
    limit: u16,
    include_deleted: bool,
) -> Result<AnnotationPage, &'static str> {
    let offset = validate_page_arguments(cursor, limit)?;
    let limit = usize::from(limit);
    let filtered = records
        .iter()
        .filter(|record| include_deleted || record.deleted_at_unix_ms.is_none())
        .collect::<Vec<_>>();
    if offset > filtered.len() {
        return Err("annotation_store.cursor_invalid");
    }
    let requested_end = offset.saturating_add(limit).min(filtered.len());
    let mut records = Vec::with_capacity(requested_end.saturating_sub(offset));
    let mut serialized_bytes = 32usize;
    for record in &filtered[offset..requested_end] {
        let record_bytes = serde_json::to_vec(record)
            .map_err(|_| "annotation_store.response_invalid")?
            .len();
        let separator_bytes = usize::from(!records.is_empty());
        if serialized_bytes
            .saturating_add(separator_bytes)
            .saturating_add(record_bytes)
            > MAX_PAGE_DATA_BYTES
        {
            if records.is_empty() {
                return Err("annotation_store.response_invalid");
            }
            break;
        }
        serialized_bytes = serialized_bytes
            .saturating_add(separator_bytes)
            .saturating_add(record_bytes);
        records.push((*record).clone());
    }
    let end = offset.saturating_add(records.len());
    Ok(AnnotationPage {
        records,
        next_cursor: (end < filtered.len()).then(|| end.to_string()),
    })
}

pub(super) fn validate_page_arguments(
    cursor: Option<&str>,
    limit: u16,
) -> Result<usize, &'static str> {
    if limit == 0 || usize::from(limit) > MAX_PAGE_SIZE {
        return Err("annotation_store.page_invalid");
    }
    cursor
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| "annotation_store.cursor_invalid")
        .map(|offset| offset.unwrap_or(0))
}

pub(super) fn upsert(
    records: &mut Vec<AnnotationRecord>,
    mutations: &mut Vec<StoredMutation>,
    input: &UpsertFields<'_>,
    fingerprint: String,
) -> Result<MutationOutcome, &'static str> {
    if let Some(record) = replay(mutations, input.mutation_id, &fingerprint)? {
        return Ok(MutationOutcome {
            record,
            changed: false,
        });
    }
    let now = current_time_ms()?;
    let position = records
        .iter()
        .position(|record| record.record_id == input.record_id);
    let record = match position {
        Some(index) => {
            let current = records.get(index).ok_or("annotation_store.state_invalid")?;
            if current.revision != input.expected_revision {
                return Err("annotation_store.revision_conflict");
            }
            let next = AnnotationRecord {
                record_id: current.record_id.clone(),
                record_type: input.record_type.to_owned(),
                anchor: input.anchor.clone(),
                body: input.body.to_owned(),
                created_at_unix_ms: current.created_at_unix_ms,
                updated_at_unix_ms: now.max(current.updated_at_unix_ms),
                revision: next_revision(current.revision)?,
                deleted_at_unix_ms: None,
            };
            records[index] = next.clone();
            next
        }
        None => {
            if input.expected_revision != 0
                || mutations.iter().any(|mutation| {
                    mutation.result.record_id == input.record_id
                        && mutation.result.deleted_at_unix_ms.is_some()
                })
            {
                return Err("annotation_store.revision_conflict");
            }
            if records.len() >= MAX_RECORDS {
                records.retain(|record| record.deleted_at_unix_ms.is_none());
            }
            if records.len() >= MAX_RECORDS {
                return Err("annotation_store.capacity_reached");
            }
            let created = AnnotationRecord {
                record_id: input.record_id.to_owned(),
                record_type: input.record_type.to_owned(),
                anchor: input.anchor.clone(),
                body: input.body.to_owned(),
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
                revision: 1,
                deleted_at_unix_ms: None,
            };
            records.push(created.clone());
            created
        }
    };
    remember_entries(mutations, input.mutation_id, fingerprint, record.clone());
    Ok(MutationOutcome {
        record,
        changed: true,
    })
}

pub(super) fn delete(
    records: &mut [AnnotationRecord],
    mutations: &mut Vec<StoredMutation>,
    input: &DeleteFields<'_>,
    fingerprint: String,
) -> Result<MutationOutcome, &'static str> {
    if let Some(record) = replay(mutations, input.mutation_id, &fingerprint)? {
        return Ok(MutationOutcome {
            record,
            changed: false,
        });
    }
    let index = records
        .iter()
        .position(|record| record.record_id == input.record_id)
        .ok_or("annotation_store.record_missing")?;
    let current = records.get(index).ok_or("annotation_store.state_invalid")?;
    if current.revision != input.expected_revision {
        return Err("annotation_store.revision_conflict");
    }
    let updated_at_unix_ms = current_time_ms()?.max(current.updated_at_unix_ms);
    let record = AnnotationRecord {
        record_id: current.record_id.clone(),
        record_type: current.record_type.clone(),
        anchor: current.anchor.clone(),
        body: current.body.clone(),
        created_at_unix_ms: current.created_at_unix_ms,
        updated_at_unix_ms,
        revision: next_revision(current.revision)?,
        deleted_at_unix_ms: Some(updated_at_unix_ms),
    };
    records[index] = record.clone();
    remember_entries(mutations, input.mutation_id, fingerprint, record.clone());
    Ok(MutationOutcome {
        record,
        changed: true,
    })
}

fn next_revision(revision: u64) -> Result<u64, &'static str> {
    revision
        .checked_add(1)
        .filter(|revision| *revision <= JSON_SAFE_INTEGER_MAX)
        .ok_or("annotation_store.revision_exhausted")
}

fn replay(
    mutations: &[StoredMutation],
    mutation_id: &str,
    fingerprint: &str,
) -> Result<Option<AnnotationRecord>, &'static str> {
    let Some(existing) = mutations
        .iter()
        .find(|mutation| mutation.mutation_id == mutation_id)
    else {
        return Ok(None);
    };
    if existing.fingerprint != fingerprint {
        return Err("annotation_store.mutation_conflict");
    }
    Ok(Some(existing.result.clone()))
}

pub(super) fn remember_entries(
    mutations: &mut Vec<StoredMutation>,
    mutation_id: &str,
    fingerprint: String,
    result: AnnotationRecord,
) {
    mutations.push(StoredMutation {
        mutation_id: mutation_id.to_owned(),
        fingerprint,
        result,
    });
    if mutations.len() > MAX_MUTATIONS {
        let overflow = mutations.len() - MAX_MUTATIONS;
        mutations.drain(0..overflow);
    }
}

pub(super) fn validate_collections(
    records: &[AnnotationRecord],
    mutations: &[StoredMutation],
) -> Result<(), &'static str> {
    if records.len() > MAX_RECORDS || mutations.len() > MAX_MUTATIONS {
        return Err("annotation_store.state_invalid");
    }
    let mut record_ids = BTreeSet::new();
    for record in records {
        if !record_ids.insert(record.record_id.as_str()) {
            return Err("annotation_store.state_invalid");
        }
        validate_stored_record(record)?;
    }
    let mut mutation_ids = BTreeSet::new();
    for mutation in mutations {
        validate_id("mutation_id", &mutation.mutation_id)?;
        if !mutation_ids.insert(mutation.mutation_id.as_str())
            || mutation.fingerprint.len() > MAX_MUTATION_FINGERPRINT_BYTES
        {
            return Err("annotation_store.state_invalid");
        }
        validate_stored_record(&mutation.result)?;
    }
    Ok(())
}

pub(super) trait SnapshotMutations: Serialize {
    fn mutations(&self) -> &[StoredMutation];
    fn mutations_mut(&mut self) -> &mut Vec<StoredMutation>;
}

impl SnapshotMutations for AnnotationSnapshot {
    fn mutations(&self) -> &[StoredMutation] {
        &self.mutations
    }

    fn mutations_mut(&mut self) -> &mut Vec<StoredMutation> {
        &mut self.mutations
    }
}

pub(super) fn trim_oldest_mutations_to_store_budget(
    snapshot: &mut impl SnapshotMutations,
) -> Result<(), &'static str> {
    let serialized = serde_json::to_vec(snapshot).map_err(|_| "annotation_store.state_invalid")?;
    if serialized.len() <= MAX_STORE_BYTES {
        return Ok(());
    }
    // Keep the mutation currently being committed, even at the replay byte limit.
    let removable = snapshot.mutations().len().saturating_sub(1);
    let mut projected_len = serialized.len();
    let mut remove_count = 0usize;
    for mutation in snapshot.mutations().iter().take(removable) {
        let mutation_len = serde_json::to_vec(mutation)
            .map_err(|_| "annotation_store.state_invalid")?
            .len();
        projected_len = projected_len
            .checked_sub(mutation_len.saturating_add(1))
            .ok_or("annotation_store.state_invalid")?;
        remove_count += 1;
        if projected_len <= MAX_STORE_BYTES {
            break;
        }
    }
    if projected_len > MAX_STORE_BYTES || remove_count == 0 {
        return Err("annotation_store.capacity_reached");
    }
    snapshot.mutations_mut().drain(0..remove_count);
    if serde_json::to_vec(snapshot)
        .map_err(|_| "annotation_store.state_invalid")?
        .len()
        > MAX_STORE_BYTES
    {
        return Err("annotation_store.capacity_reached");
    }
    Ok(())
}

pub(super) fn atomic_write_snapshot(
    target: &Path,
    bytes: &[u8],
    target_is_valid: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    let directory = target.parent().ok_or("annotation_store.path_invalid")?;
    fs::create_dir_all(directory)
        .map_err(|error| atomic_write_failed("create_directory", directory, error))?;
    let next = target.with_extension("json.next");
    let backup = target.with_extension("json.backup");
    let corrupt = target.with_extension("json.corrupt");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&next)
        .map_err(|error| atomic_write_failed("open_next", &next, error))?;
    file.write_all(bytes)
        .map_err(|error| atomic_write_failed("write_next", &next, error))?;
    file.sync_all()
        .map_err(|error| atomic_write_failed("sync_next", &next, error))?;
    drop(file);
    if target.exists() {
        if target_is_valid() {
            if backup.exists() {
                fs::remove_file(&backup)
                    .map_err(|error| atomic_write_failed("remove_backup", &backup, error))?;
            }
            fs::rename(target, &backup)
                .map_err(|error| atomic_write_failed("backup_primary", target, error))?;
        } else {
            if corrupt.exists() {
                fs::remove_file(&corrupt)
                    .map_err(|error| atomic_write_failed("remove_corrupt", &corrupt, error))?;
            }
            fs::rename(target, &corrupt)
                .map_err(|error| atomic_write_failed("quarantine_primary", target, error))?;
        }
    }
    if let Err(error) = fs::rename(&next, target) {
        if !target.exists() && backup.exists() {
            let _ = fs::rename(&backup, target);
        }
        return Err(atomic_write_failed("commit_next", &next, error));
    }
    Ok(())
}

fn atomic_write_failed(_stage: &str, _path: &Path, _error: std::io::Error) -> &'static str {
    #[cfg(test)]
    eprintln!(
        "annotation.atomic_write stage={_stage} path={_path:?} kind={:?} raw_os_error={:?} error={_error}",
        _error.kind(), _error.raw_os_error(),
    );
    "annotation_store.write_failed"
}
