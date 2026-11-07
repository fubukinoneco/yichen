use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, NativeMemberComponentProjectionObject,
    NativeMemberComponentProjectionSelector, TraceContext,
};
use yichen_standard_tools::JSON_SAFE_INTEGER_MAX;

use crate::component_member_data::{
    MemberAnnotationDeleteInput, MemberAnnotationListInput, MemberAnnotationUpsertInput,
};
use crate::ipc::random_hex;

#[path = "annotation_store_local_object.rs"]
mod local_object;
#[path = "annotation_store_member.rs"]
mod member;
#[path = "annotation_store_records.rs"]
mod records;

pub const ANNOTATION_LIST_COMMAND: &str = "annotation_store.list";
pub const ANNOTATION_UPSERT_COMMAND: &str = "annotation_store.upsert";
pub const ANNOTATION_DELETE_COMMAND: &str = "annotation_store.delete";
const STORE_VERSION: u16 = 1;
const MAX_RECORDS: usize = 2_000;
const MAX_BODY_CHARS: usize = 8_192;
const MAX_ANCHOR_BYTES: usize = 2_048;
const MAX_STORE_BYTES: usize = 8 * 1024 * 1024;
const MAX_PAGE_SIZE: usize = 50;
const MAX_PAGE_DATA_BYTES: usize = 1_000_000;
const MAX_CACHED_SCOPES: usize = 8;
const MAX_MUTATIONS: usize = 256;
// A valid 8,192-code-point body can expand to 49,152 bytes when JSON escapes
// control characters. Keep the replay fingerprint bounded without rejecting it.
const MAX_MUTATION_FINGERPRINT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AnnotationRecord {
    pub record_id: String,
    pub record_type: String,
    pub anchor: Value,
    pub body: String,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub revision: u64,
    pub deleted_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationScopeRequest {
    pub component_id: String,
    pub instance_id: String,
    #[serde(default)]
    pub object: Option<NativeMemberComponentProjectionObject>,
    pub cursor: Option<String>,
    pub limit: u16,
    pub include_deleted: bool,
    #[serde(default)]
    pub member_projection: Option<NativeMemberComponentProjectionSelector>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnnotationPage {
    pub records: Vec<AnnotationRecord>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AnnotationMutationRequest {
    pub component_id: String,
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<NativeMemberComponentProjectionObject>,
    pub mutation_id: String,
    pub expected_revision: u64,
    pub record_id: String,
    pub record_type: String,
    pub anchor: Value,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_projection: Option<NativeMemberComponentProjectionSelector>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AnnotationDeleteRequest {
    pub component_id: String,
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<NativeMemberComponentProjectionObject>,
    pub mutation_id: String,
    pub expected_revision: u64,
    pub record_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_projection: Option<NativeMemberComponentProjectionSelector>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMutation {
    mutation_id: String,
    fingerprint: String,
    result: AnnotationRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnnotationSnapshot {
    version: u16,
    person_id: String,
    component_id: String,
    instance_id: String,
    records: Vec<AnnotationRecord>,
    mutations: Vec<StoredMutation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotCacheKey {
    person_id: String,
    component_id: String,
    instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SnapshotFileStamp {
    Missing,
    Present {
        is_file: bool,
        len: u64,
        modified: Option<SystemTime>,
    },
    Unavailable,
}

struct CachedSnapshot {
    key: SnapshotCacheKey,
    primary_stamp: SnapshotFileStamp,
    backup_stamp: SnapshotFileStamp,
    snapshot: Arc<AnnotationSnapshot>,
}

pub struct DesktopAnnotationStoreState {
    identities_root: PathBuf,
    write_lock: Mutex<()>,
    read_cache: Mutex<VecDeque<CachedSnapshot>>,
}

impl DesktopAnnotationStoreState {
    pub fn new(identities_root: PathBuf) -> Result<Self, &'static str> {
        if !identities_root.is_absolute() {
            return Err("annotation_store.root_invalid");
        }
        Ok(Self {
            identities_root,
            write_lock: Mutex::new(()),
            read_cache: Mutex::new(VecDeque::new()),
        })
    }

    pub fn handle_list(
        &self,
        request: CommandEnvelope<AnnotationScopeRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<AnnotationPage>, &'static str> {
        let trace = validate_envelope(&request, ANNOTATION_LIST_COMMAND)?;
        let person_id = person_id.ok_or("identity.authentication_required")?;
        validate_scope(
            person_id,
            &request.payload.component_id,
            &request.payload.instance_id,
        )?;
        records::validate_page_arguments(request.payload.cursor.as_deref(), request.payload.limit)?;
        validate_scope_selection(
            request.payload.object.as_ref(),
            request.payload.member_projection.as_ref(),
        )?;
        if let Some(selector) = request.payload.member_projection.as_ref() {
            let scope = member::native_scope(person_id, &request.payload.component_id, selector)?;
            let page = self.member_list(
                &scope,
                &MemberAnnotationListInput {
                    cursor: request.payload.cursor,
                    limit: request.payload.limit,
                    include_deleted: request.payload.include_deleted,
                },
            )?;
            return CommandResponseEnvelope::succeeded(trace, request.command_id, page)
                .map_err(|_| "annotation_store.response_invalid");
        }
        if let Some(object) = request.payload.object.as_ref() {
            let scope = local_object::LocalAnnotationScope::new(
                person_id,
                &request.payload.component_id,
                object.clone(),
            )?;
            let page = self.local_object_list(&scope, &request.payload)?;
            return CommandResponseEnvelope::succeeded(trace, request.command_id, page)
                .map_err(|_| "annotation_store.response_invalid");
        }
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| "annotation_store.state_unavailable")?;
        let snapshot = self.load(
            person_id,
            &request.payload.component_id,
            &request.payload.instance_id,
        )?;
        let page = records::page(
            &snapshot.records,
            request.payload.cursor.as_deref(),
            request.payload.limit,
            request.payload.include_deleted,
        )?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, page)
            .map_err(|_| "annotation_store.response_invalid")
    }

    pub fn handle_upsert(
        &self,
        request: CommandEnvelope<AnnotationMutationRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<AnnotationRecord>, &'static str> {
        let trace = validate_envelope(&request, ANNOTATION_UPSERT_COMMAND)?;
        let person_id = person_id.ok_or("identity.authentication_required")?;
        validate_mutation(person_id, &request.payload)?;
        validate_scope_selection(
            request.payload.object.as_ref(),
            request.payload.member_projection.as_ref(),
        )?;
        if let Some(selector) = request.payload.member_projection.as_ref() {
            let scope = member::native_scope(person_id, &request.payload.component_id, selector)?;
            let record = self.member_upsert(
                &scope,
                &MemberAnnotationUpsertInput {
                    mutation_id: request.payload.mutation_id,
                    expected_revision: request.payload.expected_revision,
                    record_id: request.payload.record_id,
                    record_type: request.payload.record_type,
                    anchor: request.payload.anchor,
                    body: request.payload.body,
                },
            )?;
            return CommandResponseEnvelope::succeeded(trace, request.command_id, record)
                .map_err(|_| "annotation_store.response_invalid");
        }
        if let Some(object) = request.payload.object.as_ref() {
            let scope = local_object::LocalAnnotationScope::new(
                person_id,
                &request.payload.component_id,
                object.clone(),
            )?;
            let record = self.local_object_upsert(&scope, &request.payload)?;
            return CommandResponseEnvelope::succeeded(trace, request.command_id, record)
                .map_err(|_| "annotation_store.response_invalid");
        }
        let fingerprint = serde_json::to_string(&request.payload)
            .map_err(|_| "annotation_store.request_invalid")?;
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| "annotation_store.state_unavailable")?;
        let loaded = self.load(
            person_id,
            &request.payload.component_id,
            &request.payload.instance_id,
        )?;
        if let Some(existing) = loaded
            .mutations
            .iter()
            .find(|entry| entry.mutation_id == request.payload.mutation_id)
        {
            if existing.fingerprint != fingerprint {
                return Err("annotation_store.mutation_conflict");
            }
            return CommandResponseEnvelope::succeeded(
                trace,
                request.command_id,
                existing.result.clone(),
            )
            .map_err(|_| "annotation_store.response_invalid");
        }
        let mut snapshot = loaded.as_ref().clone();
        let fields = records::UpsertFields {
            mutation_id: &request.payload.mutation_id,
            expected_revision: request.payload.expected_revision,
            record_id: &request.payload.record_id,
            record_type: &request.payload.record_type,
            anchor: &request.payload.anchor,
            body: &request.payload.body,
        };
        let result = records::upsert(
            &mut snapshot.records,
            &mut snapshot.mutations,
            &fields,
            fingerprint,
        )?;
        if result.changed {
            self.save_with_tombstone_compaction(snapshot)?;
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, result.record)
            .map_err(|_| "annotation_store.response_invalid")
    }

    pub fn handle_delete(
        &self,
        request: CommandEnvelope<AnnotationDeleteRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<AnnotationRecord>, &'static str> {
        let trace = validate_envelope(&request, ANNOTATION_DELETE_COMMAND)?;
        let person_id = person_id.ok_or("identity.authentication_required")?;
        validate_scope(
            person_id,
            &request.payload.component_id,
            &request.payload.instance_id,
        )?;
        validate_id("mutation_id", &request.payload.mutation_id)?;
        validate_id("record_id", &request.payload.record_id)?;
        validate_expected_revision(request.payload.expected_revision, 1)?;
        validate_scope_selection(
            request.payload.object.as_ref(),
            request.payload.member_projection.as_ref(),
        )?;
        if let Some(selector) = request.payload.member_projection.as_ref() {
            let scope = member::native_scope(person_id, &request.payload.component_id, selector)?;
            let record = self.member_delete(
                &scope,
                &MemberAnnotationDeleteInput {
                    mutation_id: request.payload.mutation_id,
                    expected_revision: request.payload.expected_revision,
                    record_id: request.payload.record_id,
                },
            )?;
            return CommandResponseEnvelope::succeeded(trace, request.command_id, record)
                .map_err(|_| "annotation_store.response_invalid");
        }
        if let Some(object) = request.payload.object.as_ref() {
            let scope = local_object::LocalAnnotationScope::new(
                person_id,
                &request.payload.component_id,
                object.clone(),
            )?;
            let record = self.local_object_delete(&scope, &request.payload)?;
            return CommandResponseEnvelope::succeeded(trace, request.command_id, record)
                .map_err(|_| "annotation_store.response_invalid");
        }
        let fingerprint = serde_json::to_string(&request.payload)
            .map_err(|_| "annotation_store.request_invalid")?;
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| "annotation_store.state_unavailable")?;
        let loaded = self.load(
            person_id,
            &request.payload.component_id,
            &request.payload.instance_id,
        )?;
        if let Some(existing) = loaded
            .mutations
            .iter()
            .find(|entry| entry.mutation_id == request.payload.mutation_id)
        {
            if existing.fingerprint != fingerprint {
                return Err("annotation_store.mutation_conflict");
            }
            return CommandResponseEnvelope::succeeded(
                trace,
                request.command_id,
                existing.result.clone(),
            )
            .map_err(|_| "annotation_store.response_invalid");
        }
        let mut snapshot = loaded.as_ref().clone();
        let fields = records::DeleteFields {
            mutation_id: &request.payload.mutation_id,
            expected_revision: request.payload.expected_revision,
            record_id: &request.payload.record_id,
        };
        let result = records::delete(
            &mut snapshot.records,
            &mut snapshot.mutations,
            &fields,
            fingerprint,
        )?;
        if result.changed {
            self.save_with_tombstone_compaction(snapshot)?;
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, result.record)
            .map_err(|_| "annotation_store.response_invalid")
    }

    fn load(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
    ) -> Result<Arc<AnnotationSnapshot>, &'static str> {
        let path = self.snapshot_path(person_id, component_id, instance_id)?;
        let backup = path.with_extension("json.backup");
        let key = SnapshotCacheKey {
            person_id: person_id.to_owned(),
            component_id: component_id.to_owned(),
            instance_id: instance_id.to_owned(),
        };
        let primary_stamp = snapshot_file_stamp(&path);
        let backup_stamp = snapshot_file_stamp(&backup);
        if cacheable_stamps(&primary_stamp, &backup_stamp) {
            let mut cache = self
                .read_cache
                .lock()
                .map_err(|_| "annotation_store.state_unavailable")?;
            if let Some(position) = cache.iter().position(|cached| {
                cached.key == key
                    && cached.primary_stamp == primary_stamp
                    && cached.backup_stamp == backup_stamp
            }) {
                let cached = cache
                    .remove(position)
                    .ok_or("annotation_store.state_unavailable")?;
                let snapshot = Arc::clone(&cached.snapshot);
                cache.push_back(cached);
                return Ok(snapshot);
            }
        }
        let snapshot = if path.exists() {
            if let Ok(snapshot) = read_snapshot_file(&path, person_id, component_id, instance_id) {
                snapshot
            } else if backup.exists() {
                read_snapshot_file(&backup, person_id, component_id, instance_id)?
            } else {
                return Err("annotation_store.state_invalid");
            }
        } else if backup.exists() {
            read_snapshot_file(&backup, person_id, component_id, instance_id)?
        } else {
            AnnotationSnapshot {
                version: STORE_VERSION,
                person_id: person_id.to_owned(),
                component_id: component_id.to_owned(),
                instance_id: instance_id.to_owned(),
                records: Vec::new(),
                mutations: Vec::new(),
            }
        };
        let snapshot = Arc::new(snapshot);
        let primary_stamp = snapshot_file_stamp(&path);
        let backup_stamp = snapshot_file_stamp(&backup);
        if cacheable_stamps(&primary_stamp, &backup_stamp) {
            let mut cache = self
                .read_cache
                .lock()
                .map_err(|_| "annotation_store.state_unavailable")?;
            remember_cached_snapshot(
                &mut cache,
                CachedSnapshot {
                    key,
                    primary_stamp,
                    backup_stamp,
                    snapshot: Arc::clone(&snapshot),
                },
            );
        }
        Ok(snapshot)
    }

    fn save(&self, snapshot: AnnotationSnapshot) -> Result<(), &'static str> {
        validate_snapshot(
            &snapshot,
            &snapshot.person_id,
            &snapshot.component_id,
            &snapshot.instance_id,
        )?;
        let bytes = serde_json::to_vec(&snapshot).map_err(|_| "annotation_store.state_invalid")?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err("annotation_store.capacity_reached");
        }
        let target = self.snapshot_path(
            &snapshot.person_id,
            &snapshot.component_id,
            &snapshot.instance_id,
        )?;
        records::atomic_write_snapshot(&target, &bytes, || {
            read_snapshot_file(
                &target,
                &snapshot.person_id,
                &snapshot.component_id,
                &snapshot.instance_id,
            )
            .is_ok()
        })?;
        let mut cache = self
            .read_cache
            .lock()
            .map_err(|_| "annotation_store.state_unavailable")?;
        remember_cached_snapshot(
            &mut cache,
            CachedSnapshot {
                key: SnapshotCacheKey {
                    person_id: snapshot.person_id.clone(),
                    component_id: snapshot.component_id.clone(),
                    instance_id: snapshot.instance_id.clone(),
                },
                primary_stamp: snapshot_file_stamp(&target),
                backup_stamp: snapshot_file_stamp(&target.with_extension("json.backup")),
                snapshot: Arc::new(snapshot),
            },
        );
        Ok(())
    }

    fn save_with_tombstone_compaction(
        &self,
        mut snapshot: AnnotationSnapshot,
    ) -> Result<(), &'static str> {
        match self.save(snapshot.clone()) {
            Ok(()) => Ok(()),
            Err("annotation_store.capacity_reached") => {
                snapshot
                    .records
                    .retain(|record| record.deleted_at_unix_ms.is_none());
                trim_oldest_mutations_to_store_budget(&mut snapshot)?;
                self.save(snapshot)
            }
            Err(error) => Err(error),
        }
    }

    fn snapshot_path(
        &self,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
    ) -> Result<PathBuf, &'static str> {
        validate_scope(person_id, component_id, instance_id)?;
        Ok(self
            .identities_root
            .join(person_id)
            .join("annotations")
            .join(hex_identifier(component_id))
            .join(format!("{}.v1.json", hex_identifier(instance_id))))
    }
}

fn snapshot_file_stamp(path: &Path) -> SnapshotFileStamp {
    match fs::symlink_metadata(path) {
        Ok(metadata) => SnapshotFileStamp::Present {
            is_file: metadata.file_type().is_file(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => SnapshotFileStamp::Missing,
        Err(_) => SnapshotFileStamp::Unavailable,
    }
}

fn cacheable_stamps(primary: &SnapshotFileStamp, backup: &SnapshotFileStamp) -> bool {
    !matches!(primary, SnapshotFileStamp::Unavailable)
        && !matches!(backup, SnapshotFileStamp::Unavailable)
}

fn remember_cached_snapshot(cache: &mut VecDeque<CachedSnapshot>, snapshot: CachedSnapshot) {
    if let Some(position) = cache.iter().position(|cached| cached.key == snapshot.key) {
        cache.remove(position);
    }
    cache.push_back(snapshot);
    while cache.len() > MAX_CACHED_SCOPES {
        cache.pop_front();
    }
}

fn read_snapshot_file(
    path: &Path,
    person_id: &str,
    component_id: &str,
    instance_id: &str,
) -> Result<AnnotationSnapshot, &'static str> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "annotation_store.read_failed")?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_STORE_BYTES as u64 {
        return Err("annotation_store.state_invalid");
    }
    let bytes = fs::read(path).map_err(|_| "annotation_store.read_failed")?;
    let snapshot: AnnotationSnapshot =
        serde_json::from_slice(&bytes).map_err(|_| "annotation_store.state_invalid")?;
    validate_snapshot(&snapshot, person_id, component_id, instance_id)?;
    Ok(snapshot)
}

fn validate_mutation(
    person_id: &str,
    request: &AnnotationMutationRequest,
) -> Result<(), &'static str> {
    validate_scope(person_id, &request.component_id, &request.instance_id)?;
    validate_id("mutation_id", &request.mutation_id)?;
    validate_id("record_id", &request.record_id)?;
    validate_expected_revision(request.expected_revision, 0)?;
    if !matches!(request.record_type.as_str(), "note" | "bookmark") {
        return Err("annotation_store.record_type_invalid");
    }
    if request.body.chars().count() > MAX_BODY_CHARS || request.body.contains('\0') {
        return Err("annotation_store.body_invalid");
    }
    validate_anchor(&request.anchor)
}

fn validate_scope_selection(
    object: Option<&NativeMemberComponentProjectionObject>,
    member_projection: Option<&NativeMemberComponentProjectionSelector>,
) -> Result<(), &'static str> {
    if object.is_some() && member_projection.is_some() {
        return Err("annotation_store.scope_invalid");
    }
    Ok(())
}

fn validate_anchor(anchor: &Value) -> Result<(), &'static str> {
    let serialized = serde_json::to_vec(anchor).map_err(|_| "annotation_store.anchor_invalid")?;
    if serialized.len() > MAX_ANCHOR_BYTES {
        return Err("annotation_store.anchor_invalid");
    }
    let object = anchor
        .as_object()
        .ok_or("annotation_store.anchor_invalid")?;
    if object.len() != 3
        || object.get("version").and_then(Value::as_u64) != Some(1)
        || !matches!(
            object.get("kind").and_then(Value::as_str),
            Some("page" | "section" | "offset" | "time")
        )
        || object
            .get("index")
            .and_then(Value::as_u64)
            .is_none_or(|value| value > u32::MAX.into())
    {
        return Err("annotation_store.anchor_invalid");
    }
    Ok(())
}

fn validate_snapshot(
    snapshot: &AnnotationSnapshot,
    person_id: &str,
    component_id: &str,
    instance_id: &str,
) -> Result<(), &'static str> {
    if snapshot.version != STORE_VERSION
        || snapshot.person_id != person_id
        || snapshot.component_id != component_id
        || snapshot.instance_id != instance_id
        || snapshot.records.len() > MAX_RECORDS
        || snapshot.mutations.len() > MAX_MUTATIONS
    {
        return Err("annotation_store.state_invalid");
    }
    records::validate_collections(&snapshot.records, &snapshot.mutations)
}

fn validate_stored_record(record: &AnnotationRecord) -> Result<(), &'static str> {
    validate_id("record_id", &record.record_id)?;
    if !matches!(record.record_type.as_str(), "note" | "bookmark")
        || record.body.chars().count() > MAX_BODY_CHARS
        || record.body.contains('\0')
        || record.revision == 0
        || record.revision > JSON_SAFE_INTEGER_MAX
        || record.created_at_unix_ms > JSON_SAFE_INTEGER_MAX
        || record.updated_at_unix_ms > JSON_SAFE_INTEGER_MAX
        || record
            .deleted_at_unix_ms
            .is_some_and(|deleted_at| deleted_at > JSON_SAFE_INTEGER_MAX)
        || record.updated_at_unix_ms < record.created_at_unix_ms
        || record
            .deleted_at_unix_ms
            .is_some_and(|deleted_at| deleted_at < record.updated_at_unix_ms)
    {
        return Err("annotation_store.state_invalid");
    }
    validate_anchor(&record.anchor)
}

fn validate_expected_revision(value: u64, minimum: u64) -> Result<(), &'static str> {
    if value < minimum || value > JSON_SAFE_INTEGER_MAX {
        return Err("annotation_store.revision_invalid");
    }
    Ok(())
}

fn validate_scope(
    person_id: &str,
    component_id: &str,
    instance_id: &str,
) -> Result<(), &'static str> {
    validate_id("person_id", person_id)?;
    if !is_namespace(component_id) {
        return Err("annotation_store.component_invalid");
    }
    validate_id("instance_id", instance_id)
}

fn validate_id(_field: &str, value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
        || !value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._:-".contains(character))
    {
        return Err("annotation_store.identifier_invalid");
    }
    Ok(())
}

fn is_namespace(value: &str) -> bool {
    value.len() >= 3
        && value.len() <= 128
        && value.contains('.')
        && value.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

fn trim_oldest_mutations_to_store_budget(
    snapshot: &mut AnnotationSnapshot,
) -> Result<(), &'static str> {
    records::trim_oldest_mutations_to_store_budget(snapshot)
}

fn validate_envelope<T>(
    request: &CommandEnvelope<T>,
    command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "annotation_store.envelope_invalid")?;
    if request.command != command {
        return Err("annotation_store.command_invalid");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "annotation_store.trace_invalid")
}

fn hex_identifier(value: &str) -> String {
    value
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn current_time_ms() -> Result<u64, &'static str> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "annotation_store.time_invalid")?;
    let milliseconds =
        u64::try_from(duration.as_millis()).map_err(|_| "annotation_store.time_invalid")?;
    (milliseconds <= JSON_SAFE_INTEGER_MAX)
        .then_some(milliseconds)
        .ok_or("annotation_store.time_invalid")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::ipc::fresh_trace;
    use yichen_contracts::CommandOutcome;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "yichen-annotation-store-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("test root");
        root.canonicalize().expect("canonical root")
    }

    fn envelope<T>(command: &str, payload: T) -> CommandEnvelope<T> {
        CommandEnvelope::new(
            fresh_trace().expect("trace"),
            format!("command-{}", SEQUENCE.fetch_add(1, Ordering::Relaxed)),
            command,
            payload,
        )
        .expect("envelope")
    }

    fn mutation(expected_revision: u64, mutation_id: &str) -> AnnotationMutationRequest {
        AnnotationMutationRequest {
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            mutation_id: mutation_id.to_owned(),
            expected_revision,
            record_id: "note-01".to_owned(),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
            body: "first note".to_owned(),
            member_projection: None,
            object: None,
        }
    }

    fn list_request(include_deleted: bool) -> AnnotationScopeRequest {
        AnnotationScopeRequest {
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            cursor: None,
            limit: 20,
            include_deleted,
            member_projection: None,
            object: None,
        }
    }

    #[test]
    fn native_member_selection_manages_saved_results_without_changing_the_owner_default() {
        let root = root();
        let host = "a".repeat(64);
        let store = DesktopAnnotationStoreState::new(root.clone()).unwrap();
        let local_request = mutation(0, "local-seed");
        assert!(
            serde_json::to_value(&local_request)
                .unwrap()
                .get("member_projection")
                .is_none()
        );
        let local = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, local_request),
                    Some(&host),
                )
                .unwrap(),
        );
        let local_path = store
            .snapshot_path(&host, "yichen.reader", "reader-01")
            .unwrap();
        let local_bytes = fs::read(&local_path).unwrap();
        let selector = NativeMemberComponentProjectionSelector {
            workspace_id: "member-workspace".to_owned(),
            member_id: "d".repeat(32),
            object: Some(
                crate::component_member_data_scope::MemberAnnotationObject::ReaderDocumentSha256 {
                    sha256: "c".repeat(64),
                },
            ),
        };
        let scope = member::native_scope(&host, "yichen.reader", &selector).unwrap();
        let input = MemberAnnotationUpsertInput {
            mutation_id: "member-seed".to_owned(),
            expected_revision: 0,
            record_id: "note-01".to_owned(),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version":1,"kind":"section","index":0}),
            body: "saved member result".to_owned(),
        };
        let saved = store.member_upsert(&scope, &input).unwrap();
        let mut list = list_request(false);
        list.member_projection = Some(selector.clone());
        assert_eq!(
            succeeded(
                store
                    .handle_list(envelope(ANNOTATION_LIST_COMMAND, list), Some(&host))
                    .unwrap()
            )
            .records,
            vec![saved.clone()]
        );
        let mut replay = mutation(0, "member-seed");
        replay.body = input.body;
        replay.member_projection = Some(selector.clone());
        assert_eq!(
            succeeded(
                store
                    .handle_upsert(envelope(ANNOTATION_UPSERT_COMMAND, replay), Some(&host))
                    .unwrap()
            ),
            saved
        );
        let delete = AnnotationDeleteRequest {
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            mutation_id: "owner-delete-member-note".to_owned(),
            expected_revision: saved.revision,
            record_id: saved.record_id,
            member_projection: Some(selector),
            object: None,
        };
        let deleted = succeeded(
            store
                .handle_delete(envelope(ANNOTATION_DELETE_COMMAND, delete), Some(&host))
                .unwrap(),
        );
        assert!(deleted.deleted_at_unix_ms.is_some());
        assert!(
            store
                .member_list(
                    &scope,
                    &MemberAnnotationListInput {
                        cursor: None,
                        limit: 20,
                        include_deleted: false
                    }
                )
                .unwrap()
                .records
                .is_empty()
        );
        assert_eq!(
            succeeded(
                store
                    .handle_list(
                        envelope(ANNOTATION_LIST_COMMAND, list_request(false)),
                        Some(&host)
                    )
                    .unwrap()
            )
            .records,
            vec![local]
        );
        assert_eq!(fs::read(local_path).unwrap(), local_bytes);
        fs::remove_dir_all(root).unwrap();
    }

    fn near_capacity_snapshot(live: AnnotationRecord) -> AnnotationSnapshot {
        let created_at_unix_ms = live.created_at_unix_ms;
        let updated_at_unix_ms = live.updated_at_unix_ms;
        let retired = |index: usize| AnnotationRecord {
            record_id: format!("retired-{index:04}"),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
            body: "x".repeat(MAX_BODY_CHARS),
            created_at_unix_ms,
            updated_at_unix_ms,
            revision: 2,
            deleted_at_unix_ms: Some(updated_at_unix_ms),
        };
        let mut snapshot = AnnotationSnapshot {
            version: STORE_VERSION,
            person_id: "person-01".to_owned(),
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            records: vec![live],
            mutations: Vec::new(),
        };
        let base_size = serde_json::to_vec(&snapshot).expect("base JSON").len();
        snapshot.records.push(retired(0));
        let per_record = serde_json::to_vec(&snapshot)
            .expect("one retired record JSON")
            .len()
            - base_size;
        snapshot.records.pop();
        let target = MAX_STORE_BYTES - 12_000;
        let count = (target - base_size) / per_record;
        snapshot.records.extend((0..count).map(retired));
        if serde_json::to_vec(&snapshot).expect("seed JSON").len() < target {
            snapshot.records.push(retired(snapshot.records.len()));
        }
        let seed_size = serde_json::to_vec(&snapshot).expect("seed JSON").len();
        assert!(seed_size >= target);
        assert!(seed_size <= MAX_STORE_BYTES);
        snapshot
    }

    fn succeeded<T>(response: CommandResponseEnvelope<T>) -> T {
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("expected successful annotation response");
        };
        data
    }

    #[test]
    fn writes_reload_and_cas_fail_closed() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let created = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, mutation(0, "mutation-01")),
                    Some("person-01"),
                )
                .expect("create"),
        );
        assert_eq!(created.revision, 1);

        let reloaded = DesktopAnnotationStoreState::new(root.clone()).expect("reload");
        let page = succeeded(
            reloaded
                .handle_list(
                    envelope(ANNOTATION_LIST_COMMAND, list_request(false)),
                    Some("person-01"),
                )
                .expect("list"),
        );
        assert_eq!(page.records, vec![created]);
        assert_eq!(
            reloaded.handle_upsert(
                envelope(ANNOTATION_UPSERT_COMMAND, mutation(0, "mutation-02")),
                Some("person-01")
            ),
            Err("annotation_store.revision_conflict")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn mutation_replay_is_idempotent_and_payload_bound() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let first = mutation(0, "mutation-01");
        let created = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, first.clone()),
                    Some("person-01"),
                )
                .expect("create"),
        );
        let replayed = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, first),
                    Some("person-01"),
                )
                .expect("replay"),
        );
        assert_eq!(replayed, created);
        let mut changed = mutation(0, "mutation-01");
        changed.body = "different".to_owned();
        assert_eq!(
            store.handle_upsert(
                envelope(ANNOTATION_UPSERT_COMMAND, changed),
                Some("person-01")
            ),
            Err("annotation_store.mutation_conflict")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn mutation_fingerprint_accepts_a_maximum_length_escaped_body() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let mut request = mutation(0, "mutation-01");
        request.body = "\u{0001}".repeat(MAX_BODY_CHARS);
        let created = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, request.clone()),
                    Some("person-01"),
                )
                .expect("create maximum escaped body"),
        );
        let reloaded = DesktopAnnotationStoreState::new(root.clone()).expect("reload");
        let replayed = succeeded(
            reloaded
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, request),
                    Some("person-01"),
                )
                .expect("replay maximum escaped body"),
        );
        assert_eq!(replayed, created);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn numeric_and_body_bounds_match_the_public_json_contract() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        assert_eq!(
            store.handle_upsert(
                envelope(
                    ANNOTATION_UPSERT_COMMAND,
                    mutation(JSON_SAFE_INTEGER_MAX + 1, "mutation-01")
                ),
                Some("person-01")
            ),
            Err("annotation_store.revision_invalid")
        );
        assert_eq!(
            store.handle_delete(
                envelope(
                    ANNOTATION_DELETE_COMMAND,
                    AnnotationDeleteRequest {
                        component_id: "yichen.reader".to_owned(),
                        instance_id: "reader-01".to_owned(),
                        mutation_id: "mutation-02".to_owned(),
                        expected_revision: JSON_SAFE_INTEGER_MAX + 1,
                        record_id: "note-01".to_owned(),
                        member_projection: None,
                        object: None,
                    }
                ),
                Some("person-01")
            ),
            Err("annotation_store.revision_invalid")
        );

        let boundary = AnnotationRecord {
            record_id: "note-01".to_owned(),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
            body: "boundary".to_owned(),
            created_at_unix_ms: JSON_SAFE_INTEGER_MAX,
            updated_at_unix_ms: JSON_SAFE_INTEGER_MAX,
            revision: JSON_SAFE_INTEGER_MAX,
            deleted_at_unix_ms: Some(JSON_SAFE_INTEGER_MAX),
        };
        assert_eq!(validate_stored_record(&boundary), Ok(()));
        let mut invalid = boundary.clone();
        invalid.created_at_unix_ms = JSON_SAFE_INTEGER_MAX + 1;
        assert_eq!(
            validate_stored_record(&invalid),
            Err("annotation_store.state_invalid")
        );
        invalid = boundary.clone();
        invalid.updated_at_unix_ms = JSON_SAFE_INTEGER_MAX + 1;
        assert_eq!(
            validate_stored_record(&invalid),
            Err("annotation_store.state_invalid")
        );
        invalid = boundary.clone();
        invalid.revision = JSON_SAFE_INTEGER_MAX + 1;
        assert_eq!(
            validate_stored_record(&invalid),
            Err("annotation_store.state_invalid")
        );
        invalid = boundary.clone();
        invalid.deleted_at_unix_ms = Some(JSON_SAFE_INTEGER_MAX + 1);
        assert_eq!(
            validate_stored_record(&invalid),
            Err("annotation_store.state_invalid")
        );
        invalid = boundary;
        invalid.body = "contains\0nul".to_owned();
        assert_eq!(
            validate_stored_record(&invalid),
            Err("annotation_store.state_invalid")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn soft_delete_is_hidden_by_default_and_retained_for_recovery() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let created = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, mutation(0, "mutation-01")),
                    Some("person-01"),
                )
                .expect("create"),
        );
        let deleted = succeeded(
            store
                .handle_delete(
                    envelope(
                        ANNOTATION_DELETE_COMMAND,
                        AnnotationDeleteRequest {
                            component_id: "yichen.reader".to_owned(),
                            instance_id: "reader-01".to_owned(),
                            mutation_id: "mutation-02".to_owned(),
                            expected_revision: created.revision,
                            record_id: created.record_id.clone(),
                            member_projection: None,
                            object: None,
                        },
                    ),
                    Some("person-01"),
                )
                .expect("delete"),
        );
        assert!(deleted.deleted_at_unix_ms.is_some());
        let visible = succeeded(
            store
                .handle_list(
                    envelope(ANNOTATION_LIST_COMMAND, list_request(false)),
                    Some("person-01"),
                )
                .expect("visible list"),
        );
        assert!(visible.records.is_empty());
        let recovery = succeeded(
            store
                .handle_list(
                    envelope(ANNOTATION_LIST_COMMAND, list_request(true)),
                    Some("person-01"),
                )
                .expect("recovery list"),
        );
        assert_eq!(recovery.records, vec![deleted]);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn corrupted_primary_falls_back_to_last_valid_backup() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let first = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, mutation(0, "mutation-01")),
                    Some("person-01"),
                )
                .expect("first save"),
        );
        let mut second_request = mutation(first.revision, "mutation-02");
        second_request.body = "second note".to_owned();
        let second = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, second_request),
                    Some("person-01"),
                )
                .expect("second save"),
        );
        assert_eq!(second.revision, 2);
        let target = store
            .snapshot_path("person-01", "yichen.reader", "reader-01")
            .expect("snapshot path");
        assert!(target.with_extension("json.backup").is_file());
        fs::write(&target, b"{corrupt").expect("corrupt primary");

        let recovered = succeeded(
            store
                .handle_list(
                    envelope(ANNOTATION_LIST_COMMAND, list_request(false)),
                    Some("person-01"),
                )
                .expect("backup recovery"),
        );
        assert_eq!(recovered.records, vec![first]);

        let mut repaired_request = mutation(1, "mutation-03");
        repaired_request.body = "repaired note".to_owned();
        let repaired = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, repaired_request),
                    Some("person-01"),
                )
                .expect("repair save"),
        );
        assert_eq!(repaired.revision, 2);
        assert!(target.with_extension("json.corrupt").is_file());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn list_pages_respect_the_tool_result_budget_and_reuse_the_snapshot() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let now = current_time_ms().expect("time");
        let body = "😀".repeat(MAX_BODY_CHARS);
        let records = (0..50)
            .map(|index| AnnotationRecord {
                record_id: format!("note-{index:02}"),
                record_type: "note".to_owned(),
                anchor: serde_json::json!({
                    "version": 1,
                    "kind": "section",
                    "index": index
                }),
                body: body.clone(),
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
                revision: 1,
                deleted_at_unix_ms: None,
            })
            .collect();
        store
            .save(AnnotationSnapshot {
                version: STORE_VERSION,
                person_id: "person-01".to_owned(),
                component_id: "yichen.reader".to_owned(),
                instance_id: "reader-01".to_owned(),
                records,
                mutations: Vec::new(),
            })
            .expect("seed snapshot");

        let first_snapshot = store
            .load("person-01", "yichen.reader", "reader-01")
            .expect("first cached load");
        let second_snapshot = store
            .load("person-01", "yichen.reader", "reader-01")
            .expect("second cached load");
        assert!(Arc::ptr_eq(&first_snapshot, &second_snapshot));

        let mut request = list_request(false);
        request.limit = 50;
        let response = store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, request),
                Some("person-01"),
            )
            .expect("bounded list");
        assert!(serde_json::to_vec(&response).expect("response JSON").len() <= 1_048_576);
        let page = succeeded(response);
        assert!(!page.records.is_empty());
        assert!(page.records.len() < 50);
        assert!(page.next_cursor.is_some());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn tombstones_release_capacity_without_breaking_delete_replay() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let now = current_time_ms().expect("time");
        let deleted_request = AnnotationDeleteRequest {
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            mutation_id: "delete-capacity-tombstone".to_owned(),
            expected_revision: 1,
            record_id: "deleted-capacity-record".to_owned(),
            member_projection: None,
            object: None,
        };
        let tombstone = AnnotationRecord {
            record_id: deleted_request.record_id.clone(),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
            body: "deleted".to_owned(),
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
            revision: 2,
            deleted_at_unix_ms: Some(now),
        };
        let mut records = (0..MAX_RECORDS - 1)
            .map(|index| AnnotationRecord {
                record_id: format!("live-{index:04}"),
                record_type: "note".to_owned(),
                anchor: serde_json::json!({
                    "version": 1,
                    "kind": "section",
                    "index": index
                }),
                body: String::new(),
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
                revision: 1,
                deleted_at_unix_ms: None,
            })
            .collect::<Vec<_>>();
        records.push(tombstone.clone());
        store
            .save(AnnotationSnapshot {
                version: STORE_VERSION,
                person_id: "person-01".to_owned(),
                component_id: "yichen.reader".to_owned(),
                instance_id: "reader-01".to_owned(),
                records,
                mutations: vec![StoredMutation {
                    mutation_id: deleted_request.mutation_id.clone(),
                    fingerprint: serde_json::to_string(&deleted_request)
                        .expect("delete fingerprint"),
                    result: tombstone.clone(),
                }],
            })
            .expect("capacity snapshot");

        let mut create = mutation(0, "create-after-tombstone-compaction");
        create.record_id = "replacement-capacity-record".to_owned();
        succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, create),
                    Some("person-01"),
                )
                .expect("create after compaction"),
        );
        let compacted = store
            .load("person-01", "yichen.reader", "reader-01")
            .expect("compacted snapshot");
        assert_eq!(compacted.records.len(), MAX_RECORDS);
        assert!(
            compacted
                .records
                .iter()
                .all(|record| record.deleted_at_unix_ms.is_none())
        );

        let second_delete = AnnotationDeleteRequest {
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            mutation_id: "delete-live-for-reuse-space".to_owned(),
            expected_revision: 1,
            record_id: "live-0000".to_owned(),
            member_projection: None,
            object: None,
        };
        succeeded(
            store
                .handle_delete(
                    envelope(ANNOTATION_DELETE_COMMAND, second_delete),
                    Some("person-01"),
                )
                .expect("delete another record"),
        );
        let mut reused = mutation(0, "reuse-compacted-record-id");
        reused.record_id = deleted_request.record_id.clone();
        assert_eq!(
            store.handle_upsert(
                envelope(ANNOTATION_UPSERT_COMMAND, reused),
                Some("person-01"),
            ),
            Err("annotation_store.revision_conflict")
        );
        assert_eq!(
            succeeded(
                store
                    .handle_delete(
                        envelope(ANNOTATION_DELETE_COMMAND, deleted_request),
                        Some("person-01"),
                    )
                    .expect("replayed delete"),
            ),
            tombstone
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn tombstones_release_serialized_capacity_for_a_new_live_record() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let now = current_time_ms().expect("time");
        let retired = |index: usize| AnnotationRecord {
            record_id: format!("retired-{index:04}"),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
            body: "x".repeat(MAX_BODY_CHARS),
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
            revision: 2,
            deleted_at_unix_ms: Some(now),
        };
        let empty = AnnotationSnapshot {
            version: STORE_VERSION,
            person_id: "person-01".to_owned(),
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            records: Vec::new(),
            mutations: Vec::new(),
        };
        let empty_size = serde_json::to_vec(&empty).expect("empty JSON").len();
        let mut one = empty.clone();
        one.records.push(retired(0));
        let per_record = serde_json::to_vec(&one).expect("one record JSON").len() - empty_size;
        let target = MAX_STORE_BYTES - 12_000;
        let count = (target - empty_size) / per_record;
        let mut snapshot = empty;
        snapshot.records = (0..count).map(retired).collect();
        while serde_json::to_vec(&snapshot).expect("seed JSON").len() < target {
            snapshot.records.push(retired(snapshot.records.len()));
        }
        let seed_size = serde_json::to_vec(&snapshot).expect("seed JSON").len();
        assert!(seed_size <= MAX_STORE_BYTES);
        assert!(seed_size >= target);
        store.save(snapshot).expect("near-capacity tombstones");

        let mut create = mutation(0, "create-after-byte-compaction");
        create.record_id = "live-after-byte-compaction".to_owned();
        create.body = "y".repeat(MAX_BODY_CHARS);
        let created = succeeded(
            store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, create),
                    Some("person-01"),
                )
                .expect("create after byte compaction"),
        );
        assert_eq!(created.record_id, "live-after-byte-compaction");
        let compacted = store
            .load("person-01", "yichen.reader", "reader-01")
            .expect("compacted snapshot");
        assert_eq!(compacted.records, vec![created]);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn tombstones_release_serialized_capacity_for_updates_and_deletes() {
        let update_root = root();
        let update_store =
            DesktopAnnotationStoreState::new(update_root.clone()).expect("update store");
        let now = current_time_ms().expect("time");
        let live = AnnotationRecord {
            record_id: "note-01".to_owned(),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
            body: "small".to_owned(),
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
            revision: 1,
            deleted_at_unix_ms: None,
        };
        update_store
            .save(near_capacity_snapshot(live))
            .expect("near-capacity update seed");
        let mut update = mutation(1, "update-after-byte-compaction");
        update.body = "\u{0001}".repeat(MAX_BODY_CHARS);
        let updated = succeeded(
            update_store
                .handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, update),
                    Some("person-01"),
                )
                .expect("update after compaction"),
        );
        assert_eq!(updated.revision, 2);
        assert_eq!(
            update_store
                .load("person-01", "yichen.reader", "reader-01")
                .expect("compacted update snapshot")
                .records,
            vec![updated]
        );
        fs::remove_dir_all(update_root).expect("update cleanup");

        let delete_root = root();
        let delete_store =
            DesktopAnnotationStoreState::new(delete_root.clone()).expect("delete store");
        let live = AnnotationRecord {
            record_id: "note-01".to_owned(),
            record_type: "note".to_owned(),
            anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
            body: "\u{0001}".repeat(MAX_BODY_CHARS),
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
            revision: 1,
            deleted_at_unix_ms: None,
        };
        delete_store
            .save(near_capacity_snapshot(live))
            .expect("near-capacity delete seed");
        let request = AnnotationDeleteRequest {
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            mutation_id: "delete-after-byte-compaction".to_owned(),
            expected_revision: 1,
            record_id: "note-01".to_owned(),
            member_projection: None,
            object: None,
        };
        let deleted = succeeded(
            delete_store
                .handle_delete(
                    envelope(ANNOTATION_DELETE_COMMAND, request.clone()),
                    Some("person-01"),
                )
                .expect("delete after compaction"),
        );
        let compacted = delete_store
            .load("person-01", "yichen.reader", "reader-01")
            .expect("compacted delete snapshot");
        assert!(compacted.records.is_empty());
        assert_eq!(
            succeeded(
                delete_store
                    .handle_delete(
                        envelope(ANNOTATION_DELETE_COMMAND, request),
                        Some("person-01"),
                    )
                    .expect("replayed compacted delete"),
            ),
            deleted
        );
        fs::remove_dir_all(delete_root).expect("delete cleanup");
    }

    #[test]
    fn max_body_create_delete_churn_evicts_oldest_replay_entries_by_byte_budget() {
        let root = root();
        let store = DesktopAnnotationStoreState::new(root.clone()).expect("store");
        let now = current_time_ms().expect("time");
        let body = "\u{0001}".repeat(MAX_BODY_CHARS);
        let mut snapshot = AnnotationSnapshot {
            version: STORE_VERSION,
            person_id: "person-01".to_owned(),
            component_id: "yichen.reader".to_owned(),
            instance_id: "reader-01".to_owned(),
            records: Vec::new(),
            mutations: Vec::new(),
        };
        let mut overflow_seen = false;
        for index in 0..(MAX_MUTATIONS / 2) {
            let record_id = format!("churn-seed-record-{index:03}");
            let create_request = AnnotationMutationRequest {
                component_id: "yichen.reader".to_owned(),
                instance_id: "reader-01".to_owned(),
                mutation_id: format!("churn-seed-create-{index:03}"),
                expected_revision: 0,
                record_id: record_id.clone(),
                record_type: "note".to_owned(),
                anchor: serde_json::json!({"version": 1, "kind": "section", "index": 0}),
                body: body.clone(),
                member_projection: None,
                object: None,
            };
            let created = AnnotationRecord {
                record_id: record_id.clone(),
                record_type: "note".to_owned(),
                anchor: create_request.anchor.clone(),
                body: body.clone(),
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
                revision: 1,
                deleted_at_unix_ms: None,
            };
            let delete_request = AnnotationDeleteRequest {
                component_id: "yichen.reader".to_owned(),
                instance_id: "reader-01".to_owned(),
                mutation_id: format!("churn-seed-delete-{index:03}"),
                expected_revision: 1,
                record_id,
                member_projection: None,
                object: None,
            };
            let deleted = AnnotationRecord {
                revision: 2,
                deleted_at_unix_ms: Some(now),
                ..created.clone()
            };
            let previous_len = snapshot.mutations.len();
            snapshot.mutations.extend([
                StoredMutation {
                    mutation_id: create_request.mutation_id.clone(),
                    fingerprint: serde_json::to_string(&create_request)
                        .expect("create fingerprint"),
                    result: created,
                },
                StoredMutation {
                    mutation_id: delete_request.mutation_id.clone(),
                    fingerprint: serde_json::to_string(&delete_request)
                        .expect("delete fingerprint"),
                    result: deleted,
                },
            ]);
            if serde_json::to_vec(&snapshot).expect("seed JSON").len() > MAX_STORE_BYTES {
                snapshot.mutations.truncate(previous_len);
                overflow_seen = true;
                break;
            }
        }
        assert!(
            overflow_seen,
            "max-body replay history must hit the byte budget"
        );
        assert!(snapshot.mutations.len() < MAX_MUTATIONS);
        let seeded_mutation_count = snapshot.mutations.len();
        let oldest_mutation_id = snapshot
            .mutations
            .first()
            .expect("seeded mutation")
            .mutation_id
            .clone();
        store.save(snapshot).expect("near-capacity replay history");

        let mut latest_delete = None;
        for index in 0..3 {
            let record_id = format!("churn-live-record-{index}");
            let create_request = AnnotationMutationRequest {
                component_id: "yichen.reader".to_owned(),
                instance_id: "reader-01".to_owned(),
                mutation_id: format!("churn-live-create-{index}"),
                expected_revision: 0,
                record_id: record_id.clone(),
                record_type: "note".to_owned(),
                anchor: serde_json::json!({"version": 1, "kind": "section", "index": index}),
                body: body.clone(),
                member_projection: None,
                object: None,
            };
            let created = succeeded(
                store
                    .handle_upsert(
                        envelope(ANNOTATION_UPSERT_COMMAND, create_request),
                        Some("person-01"),
                    )
                    .expect("max-body create after replay compaction"),
            );
            let delete_request = AnnotationDeleteRequest {
                component_id: "yichen.reader".to_owned(),
                instance_id: "reader-01".to_owned(),
                mutation_id: format!("churn-live-delete-{index}"),
                expected_revision: created.revision,
                record_id,
                member_projection: None,
                object: None,
            };
            let deleted = succeeded(
                store
                    .handle_delete(
                        envelope(ANNOTATION_DELETE_COMMAND, delete_request.clone()),
                        Some("person-01"),
                    )
                    .expect("max-body delete after replay compaction"),
            );
            assert_eq!(
                succeeded(
                    store
                        .handle_delete(
                            envelope(ANNOTATION_DELETE_COMMAND, delete_request.clone()),
                            Some("person-01"),
                        )
                        .expect("latest delete replay"),
                ),
                deleted
            );
            latest_delete = Some(delete_request.mutation_id);
        }

        let compacted = store
            .load("person-01", "yichen.reader", "reader-01")
            .expect("compacted replay history");
        assert!(
            compacted
                .mutations
                .iter()
                .all(|mutation| mutation.mutation_id != oldest_mutation_id)
        );
        assert!(
            compacted.mutations.iter().any(|mutation| {
                Some(mutation.mutation_id.as_str()) == latest_delete.as_deref()
            })
        );
        assert!(compacted.mutations.len() < seeded_mutation_count + 6);
        assert!(
            compacted
                .records
                .iter()
                .all(|record| record.deleted_at_unix_ms.is_some())
        );
        assert!(
            serde_json::to_vec(compacted.as_ref())
                .expect("compacted JSON")
                .len()
                <= MAX_STORE_BYTES
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}
