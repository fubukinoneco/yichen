use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
#[cfg(test)]
use yichen_contracts::LlmToolboxPollState;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, FileReadRequest, FileReferenceCapability,
    FileReferenceKind, FileWriteRequest, LLM_TOOLBOX_MAX_AUDIO_ASSET_BYTES,
    LLM_TOOLBOX_MAX_FILE_ASSET_BYTES, LLM_TOOLBOX_MAX_IMAGE_ASSET_BYTES,
    LLM_TOOLBOX_MAX_OUTPUT_ARTIFACTS, LLM_TOOLBOX_MAX_TOTAL_OUTPUT_ARTIFACT_BYTES,
    LLM_TOOLBOX_MAX_VIDEO_ASSET_BYTES, LLM_TOOLBOX_RESOLVED_ARTIFACTS_KEY,
    LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY, LlmToolboxAssetBinding, LlmToolboxAssetHandle,
    LlmToolboxAssetKind, LlmToolboxJobRef, LlmToolboxOutputArtifact, LlmToolboxPollResult,
    LlmToolboxSubmitRequest, TransferCommitReceipt, UnifiedTransferIdentity,
};
use yichen_files::FileService;
use yichen_files::{ControlledFileRegistry, FileAccessScope};
use yichen_runtime::{DataDirectory, DataRootLayout};
use yichen_standard_tools::{
    FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE, SYSTEM_FILE_PICKER_PACKAGE_ID,
};
use yichen_transfer::core::{SourceSnapshot, TransferSource};

use crate::auth::DesktopIdentityState;
use crate::beichen_workbench_delivery::PreparedTaskInput;
use crate::component_host::DesktopComponentState;
use crate::file_picker::DesktopFilePickerState;
use crate::ipc;
use crate::workbench_gateway::AuthorizedWorkbenchCallerScope;

pub(crate) const COMPONENT_FILE_PICKER_PREPARE_ASSET_COMMAND: &str =
    "component.file_picker.prepare_asset_reference";
const ASSET_CONTRACT_VERSION: u16 = 1;
const INPUT_ASSET_LEASE_MS: u64 = 3_600_000;
const OUTPUT_ASSET_LEASE_MS: u64 = 3_600_000;
const MAX_FULL_ASSET_GET_BYTES: u64 = LLM_TOOLBOX_MAX_IMAGE_ASSET_BYTES;
const MAX_ASSET_RANGE_RESPONSE_BYTES: u64 = 8 * 1_024 * 1_024;
const MAX_ACTIVE_JOB_INPUT_PINS: usize = 10_000;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentPrepareAssetReferenceRequest {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    asset_id: String,
    item_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolvedInputAsset {
    asset_id: String,
    handle_id: String,
    kind: LlmToolboxAssetKind,
    mime_type: String,
    display_name: String,
    size_bytes: u64,
    sha256: String,
    sandbox_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolvedOutputArtifact {
    asset_id: String,
    kind: LlmToolboxAssetKind,
    mime_type: String,
    display_name: String,
    size_bytes: u64,
    sha256: String,
    sandbox_path: String,
}

#[derive(Debug, Clone)]
struct InputAssetRecord {
    owner: AuthorizedWorkbenchCallerScope,
    handle: LlmToolboxAssetHandle,
    sandbox_path: PathBuf,
    pinned_jobs: HashSet<String>,
}

#[derive(Debug, Clone)]
struct PublishedArtifactRecord {
    owner: AuthorizedWorkbenchCallerScope,
    artifact: LlmToolboxOutputArtifact,
    access_token: String,
    sandbox_path: PathBuf,
}

#[derive(Debug, Clone)]
struct JobInputPins {
    owner: AuthorizedWorkbenchCallerScope,
    handle_ids: HashSet<String>,
}

#[derive(Debug, Clone)]
struct JobReconciliation {
    owner: AuthorizedWorkbenchCallerScope,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct AssetRecords {
    inputs: HashMap<String, InputAssetRecord>,
    outputs: HashMap<String, PublishedArtifactRecord>,
    job_inputs: HashMap<String, JobInputPins>,
    reconciliations: HashMap<String, JobReconciliation>,
    materializations: HashMap<String, Arc<Mutex<()>>>,
}

struct PublishedAssetContent {
    mime_type: String,
    total_size_bytes: u64,
    range_start: u64,
    range_end: u64,
    partial: bool,
    body: Vec<u8>,
}

pub(crate) struct PreparedWorkbenchSubmit {
    pub(crate) request: LlmToolboxSubmitRequest,
}

#[derive(Clone, Copy)]
pub(crate) struct ExpectedAssetMetadata<'a> {
    pub(crate) kind: &'a str,
    pub(crate) media_type: &'a str,
    pub(crate) size_bytes: u64,
    pub(crate) sha256: &'a str,
    pub(crate) display_name: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublishedAssetReadError {
    NotFound,
    InvalidRange(u64),
    Unavailable,
}

/// Host-owned asset capability registry. Public handles never contain a path;
/// only the private sidecar exchange receives a verified frozen sandbox path.
#[derive(Clone)]
pub(crate) struct DesktopWorkbenchAssetState {
    data_root: DataRootLayout,
    files: Arc<ControlledFileRegistry>,
    records: Arc<Mutex<AssetRecords>>,
}

impl DesktopWorkbenchAssetState {
    pub(crate) fn new(
        data_root: DataRootLayout,
        files: Arc<ControlledFileRegistry>,
    ) -> Result<Self, &'static str> {
        let state = Self {
            data_root,
            files,
            records: Arc::new(Mutex::new(AssetRecords::default())),
        };
        state.sweep_previous_process_assets()?;
        Ok(state)
    }

    pub(crate) fn validate_beichen_file_target(
        &self,
        person_id: &str,
        workspace_id: &str,
        reference_id: &str,
        capability: FileReferenceCapability,
    ) -> Result<(), &'static str> {
        let scope = FileAccessScope::new(person_id.to_owned(), Some(workspace_id.to_owned()))
            .map_err(|_| "beichen.workbench.target_invalid")?;
        let resolved = self
            .files
            .resolve(reference_id, &scope, capability, current_time_ms()?)
            .map_err(|_| "beichen.workbench.target_unavailable")?;
        if resolved.kind() != FileReferenceKind::File {
            return Err("beichen.workbench.target_invalid");
        }
        Ok(())
    }

    pub(crate) fn read_beichen_file_target(
        &self,
        person_id: &str,
        workspace_id: &str,
        reference_id: &str,
        offset: u64,
        max_bytes: u32,
    ) -> Result<serde_json::Value, &'static str> {
        if max_bytes == 0 || max_bytes > 65_536 {
            return Err("beichen.workbench.target_request_invalid");
        }
        let scope = FileAccessScope::new(person_id.to_owned(), Some(workspace_id.to_owned()))
            .map_err(|_| "beichen.workbench.target_invalid")?;
        let now = current_time_ms()?;
        let resolved = self
            .files
            .resolve(reference_id, &scope, FileReferenceCapability::Read, now)
            .map_err(|_| "beichen.workbench.target_unavailable")?;
        if resolved.kind() != FileReferenceKind::File {
            return Err("beichen.workbench.target_invalid");
        }
        let size = fs::metadata(resolved.as_path())
            .map_err(|_| "beichen.workbench.target_unavailable")?
            .len();
        let sha256 = hash_file(resolved.as_path(), size)?;
        let chunk = FileService::new(self.files.as_ref())
            .read(
                &FileReadRequest {
                    reference_id: reference_id.to_owned(),
                    offset,
                    max_bytes,
                },
                &scope,
                now,
            )
            .map_err(|_| "beichen.workbench.target_unavailable")?;
        let content =
            String::from_utf8(chunk.bytes).map_err(|_| "beichen.workbench.target_not_utf8")?;
        Ok(serde_json::json!({
            "target_ref": reference_id,
            "offset": chunk.offset,
            "content": content,
            "end_of_file": chunk.end_of_file,
            "size_bytes": size,
            "sha256": sha256,
        }))
    }

    pub(crate) fn write_beichen_file_target(
        &self,
        person_id: &str,
        workspace_id: &str,
        reference_id: &str,
        expected_sha256: &str,
        content: &str,
    ) -> Result<serde_json::Value, &'static str> {
        if content.len() > 1_048_576
            || expected_sha256.len() != 64
            || !expected_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("beichen.workbench.target_request_invalid");
        }
        let scope = FileAccessScope::new(person_id.to_owned(), Some(workspace_id.to_owned()))
            .map_err(|_| "beichen.workbench.target_invalid")?;
        let now = current_time_ms()?;
        let resolved = self
            .files
            .resolve(reference_id, &scope, FileReferenceCapability::Write, now)
            .map_err(|_| "beichen.workbench.target_unavailable")?;
        if resolved.kind() != FileReferenceKind::File {
            return Err("beichen.workbench.target_invalid");
        }
        let current_size = fs::metadata(resolved.as_path())
            .map_err(|_| "beichen.workbench.target_unavailable")?
            .len();
        if hash_file(resolved.as_path(), current_size)? != expected_sha256 {
            return Err("beichen.workbench.target_revision_conflict");
        }
        let result = FileService::new(self.files.as_ref())
            .write_existing(
                &FileWriteRequest {
                    target_reference_id: reference_id.to_owned(),
                    bytes: content.as_bytes().to_vec(),
                },
                &scope,
                now,
            )
            .map_err(|_| "beichen.workbench.target_write_failed")?;
        let size = result.metadata.size_bytes;
        let reread = self
            .files
            .resolve(
                reference_id,
                &scope,
                FileReferenceCapability::Read,
                current_time_ms()?,
            )
            .map_err(|_| "beichen.workbench.target_unavailable")?;
        let sha256 = hash_file(reread.as_path(), size)?;
        Ok(serde_json::json!({
            "target_ref": reference_id,
            "size_bytes": size,
            "sha256": sha256,
            "applied": true,
        }))
    }

    fn sweep_previous_process_assets(&self) -> Result<(), &'static str> {
        let workbench_root = self.workbench_root();
        if workbench_root.exists() {
            let canonical_root = fs::canonicalize(&workbench_root)
                .map_err(|_| "llm.workbench.asset_cleanup_failed")?;
            for entry in
                fs::read_dir(&canonical_root).map_err(|_| "llm.workbench.asset_cleanup_failed")?
            {
                let entry = entry.map_err(|_| "llm.workbench.asset_cleanup_failed")?;
                let metadata = fs::symlink_metadata(entry.path())
                    .map_err(|_| "llm.workbench.asset_cleanup_failed")?;
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    continue;
                }
                let person_root = fs::canonicalize(entry.path())
                    .map_err(|_| "llm.workbench.asset_cleanup_failed")?;
                if !person_root.starts_with(&canonical_root) {
                    return Err("llm.workbench.asset_path_rejected");
                }
                clear_directory_contents(&person_root.join("assets/inputs"))?;
            }
        }
        clear_directory_contents(
            &self
                .data_root
                .directory(DataDirectory::System)
                .join("workbench-assets"),
        )
    }

    pub(crate) fn prepare_component_reference(
        &self,
        picker: &DesktopFilePickerState,
        owner: &AuthorizedWorkbenchCallerScope,
        asset_id: &str,
        item_ref: &str,
    ) -> Result<LlmToolboxAssetBinding, &'static str> {
        validate_identifier(asset_id)?;
        let now = current_time_ms()?;
        self.purge_expired(now)?;
        if !picker.component_owns_reference(
            item_ref,
            owner.actor_id(),
            owner.caller_id(),
            owner.instance_scope(),
            now,
        )? {
            return Err("file_picker.reference_scope_mismatch");
        }
        self.prepare_managed_reference(owner, asset_id, item_ref, now)
    }

    /// Only the trusted canonical component receiver supplies this source and
    /// its original receipt. Neither a path nor an asserted hash freezes bytes.
    pub(crate) fn prepare_canonical_component_input(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        asset_id: &str,
        display_name: &str,
        receipt: &TransferCommitReceipt,
        source: &mut dyn TransferSource,
    ) -> Result<LlmToolboxAssetBinding, &'static str> {
        validate_identifier(asset_id)?;
        receipt
            .validate()
            .map_err(|_| "llm.workbench.asset_binding_invalid")?;
        if safe_display_name(Path::new(display_name))? != display_name {
            return Err("llm.workbench.asset_name_invalid");
        }
        let (kind, _) = classify_asset(display_name);
        if receipt.size_bytes == 0 || receipt.size_bytes > max_kind_bytes(kind) {
            return Err("llm.workbench.asset_size_invalid");
        }
        let expected = SourceSnapshot {
            object: receipt.object.clone(),
            total_bytes: receipt.size_bytes,
        };
        if source
            .describe()
            .map_err(|_| "llm.workbench.asset_source_unavailable")?
            != expected
        {
            return Err("llm.workbench.asset_content_mismatch");
        }
        self.purge_expired(current_time_ms()?)?;
        let handle_id = deterministic_canonical_input_handle(owner, asset_id, &receipt.identity);
        let singleflight = {
            let mut records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            records
                .materializations
                .entry(handle_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let guard = singleflight
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        let result = self.prepare_canonical_component_input_once(
            owner,
            asset_id,
            display_name,
            receipt,
            source,
            handle_id.clone(),
        );
        drop(guard);
        let mut records = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        if Arc::strong_count(&singleflight) == 2 {
            records.materializations.remove(&handle_id);
        }
        result
    }

    fn prepare_canonical_component_input_once(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        asset_id: &str,
        display_name: &str,
        receipt: &TransferCommitReceipt,
        source: &mut dyn TransferSource,
        handle_id: String,
    ) -> Result<LlmToolboxAssetBinding, &'static str> {
        let (kind, mime_type) = classify_asset(display_name);
        let root = self.input_root(owner)?;
        let existing = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?
            .inputs
            .get(&handle_id)
            .cloned();
        if let Some(existing) = existing {
            if existing.owner != *owner
                || existing.handle.kind != kind
                || existing.handle.mime_type != mime_type
                || existing.handle.display_name != display_name
                || existing.handle.size_bytes != receipt.size_bytes
                || existing.handle.sha256 != receipt.sha256
            {
                return Err("llm.workbench.asset_binding_invalid");
            }
            verify_frozen_file(
                &existing.sandbox_path,
                &root,
                receipt.size_bytes,
                &receipt.sha256,
            )?;
            return Ok(LlmToolboxAssetBinding {
                asset_id: asset_id.to_owned(),
                handle: existing.handle,
            });
        }
        let destination = root.join(format!("{handle_id}.asset"));
        freeze_canonical_source(source, &destination, &root, receipt)?;
        let handle = LlmToolboxAssetHandle {
            handle_id: handle_id.clone(),
            kind,
            mime_type,
            display_name: display_name.to_owned(),
            size_bytes: receipt.size_bytes,
            sha256: receipt.sha256.clone(),
            expires_at_unix_ms: current_time_ms()?
                .checked_add(INPUT_ASSET_LEASE_MS)
                .ok_or("llm.workbench.asset_time_invalid")?,
        };
        let binding = LlmToolboxAssetBinding {
            asset_id: asset_id.to_owned(),
            handle: handle.clone(),
        };
        binding
            .validate()
            .map_err(|_| "llm.workbench.asset_binding_invalid")?;
        let mut records = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        match records.inputs.entry(handle_id) {
            Entry::Vacant(entry) => {
                entry.insert(InputAssetRecord {
                    owner: owner.clone(),
                    handle,
                    sandbox_path: destination,
                    pinned_jobs: HashSet::new(),
                });
                Ok(binding)
            }
            Entry::Occupied(_) => Err("llm.workbench.asset_store_conflict"),
        }
    }

    /// Freezes an actor-owned opaque file reference for a host-authorized
    /// module scope. The caller never supplies a filesystem path or metadata.
    pub(crate) fn prepare_module_reference(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        asset_id: &str,
        item_ref: &str,
    ) -> Result<LlmToolboxAssetBinding, &'static str> {
        if !owner.is_module() {
            return Err("llm.workbench.caller_scope_invalid");
        }
        let now = current_time_ms()?;
        self.purge_expired(now)?;
        self.prepare_managed_reference(owner, asset_id, item_ref, now)
    }

    pub(crate) fn prepare_beichen_task_input(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        call_id: &str,
        public_ref: &str,
        binding_kind: &str,
        slot: &str,
        item_ref: &str,
    ) -> Result<PreparedTaskInput, &'static str> {
        if !owner.is_module()
            || validate_identifier(slot).is_err()
            || !matches!(binding_kind, "task_file" | "asset")
        {
            return Err("llm.workbench.caller_scope_invalid");
        }
        let local_task_id = crate::beichen_workbench_delivery::local_task_id_for_call(call_id)?;
        let scope = FileAccessScope::new(owner.actor_id().to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        let resolved = self
            .files
            .resolve(
                item_ref,
                &scope,
                FileReferenceCapability::Read,
                current_time_ms()?,
            )
            .map_err(|_| "file_picker.reference_invalid")?;
        if resolved.kind() != FileReferenceKind::File {
            return Err("file_picker.reference_invalid");
        }
        let source = resolved.as_path();
        let display_name = safe_display_name(source)?;
        let (asset_kind, media_type) = classify_asset(&display_name);
        if binding_kind == "asset"
            && fs::metadata(source)
                .map_err(|_| "llm.workbench.asset_content_unavailable")?
                .len()
                == 0
        {
            return Err("llm.workbench.asset_content_empty");
        }
        let input_root = materialized_root(
            self.person_root(owner)?
                .join("assets/beichen-task-inputs")
                .join(local_task_id),
        )?;
        let path = input_root.join(format!("{slot}.asset"));
        let (size_bytes, sha256) = if path.exists() {
            let source_size = fs::metadata(source)
                .map_err(|_| "llm.workbench.asset_content_unavailable")?
                .len();
            let source_sha = hash_file(source, max_kind_bytes(asset_kind))?;
            let stored_size = fs::metadata(&path)
                .map_err(|_| "llm.workbench.asset_content_unavailable")?
                .len();
            let stored_sha = hash_file(&path, max_kind_bytes(asset_kind))?;
            if source_size != stored_size || source_sha != stored_sha {
                return Err("beichen.workbench.binding_conflict");
            }
            (stored_size, stored_sha)
        } else {
            freeze_copy(source, &path, max_kind_bytes(asset_kind))?
        };
        Ok(PreparedTaskInput {
            public_ref: public_ref.to_owned(),
            kind: if binding_kind == "task_file" {
                "task_file".to_owned()
            } else {
                asset_kind_name(asset_kind).to_owned()
            },
            path: fs::canonicalize(path).map_err(|_| "llm.workbench.asset_content_unavailable")?,
            sha256,
            size_bytes,
            media_type,
            display_name,
        })
    }

    pub(crate) fn read_beichen_task_input(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        call_id: &str,
        input: &PreparedTaskInput,
        offset: u64,
        max_bytes: u32,
    ) -> Result<serde_json::Value, &'static str> {
        if max_bytes == 0 || max_bytes > 65_536 || input.kind != "task_file" {
            return Err("beichen.workbench.target_request_invalid");
        }
        let path = self.validated_beichen_task_input_path(owner, call_id, input)?;
        let mut file = File::open(path).map_err(|_| "beichen.workbench.target_unavailable")?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| "beichen.workbench.target_unavailable")?;
        let requested =
            usize::try_from(max_bytes).map_err(|_| "beichen.workbench.target_request_invalid")?;
        let mut bytes = vec![0; requested.saturating_add(3)];
        let read = file
            .read(&mut bytes)
            .map_err(|_| "beichen.workbench.target_unavailable")?;
        bytes.truncate(read);
        let mut consumed = requested.min(read);
        let content = loop {
            match std::str::from_utf8(&bytes[..consumed]) {
                Ok(value) => break value.to_owned(),
                Err(error)
                    if error.error_len().is_none()
                        && consumed < read
                        && consumed < requested.saturating_add(3) =>
                {
                    consumed += 1;
                }
                Err(_) => return Err("beichen.workbench.binary_task_input_unsupported"),
            }
        };
        let next_offset = offset.saturating_add(consumed as u64);
        Ok(serde_json::json!({
            "target_ref": input.public_ref,
            "offset": offset,
            "next_offset": next_offset,
            "content": content,
            "end_of_file": next_offset >= input.size_bytes,
            "size_bytes": input.size_bytes,
            "sha256": input.sha256,
        }))
    }

    pub(crate) fn resolve_beichen_task_input(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        call_id: &str,
        input: &PreparedTaskInput,
        expected: ExpectedAssetMetadata<'_>,
    ) -> Result<serde_json::Value, &'static str> {
        let actual_kind = if input.kind == "task_file" {
            "file"
        } else {
            input.kind.as_str()
        };
        if actual_kind != expected.kind
            || input.media_type != expected.media_type
            || input.size_bytes != expected.size_bytes
            || input.sha256 != expected.sha256
            || expected
                .display_name
                .is_some_and(|name| name != input.display_name)
        {
            return Err("beichen.workbench.input_binding_mismatch");
        }
        let path = self.validated_beichen_task_input_path(owner, call_id, input)?;
        Ok(serde_json::json!({
            "public_ref": input.public_ref,
            "kind": actual_kind,
            "media_type": input.media_type,
            "size_bytes": input.size_bytes,
            "sha256": input.sha256,
            "display_name": input.display_name,
            "source_path": path,
        }))
    }

    fn validated_beichen_task_input_path(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        call_id: &str,
        input: &PreparedTaskInput,
    ) -> Result<PathBuf, &'static str> {
        let local_task_id = crate::beichen_workbench_delivery::local_task_id_for_call(call_id)?;
        let root = fs::canonicalize(
            self.person_root(owner)?
                .join("assets/beichen-task-inputs")
                .join(local_task_id),
        )
        .map_err(|_| "beichen.workbench.input_unavailable")?;
        let path =
            fs::canonicalize(&input.path).map_err(|_| "beichen.workbench.input_unavailable")?;
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| "beichen.workbench.input_unavailable")?;
        if !path.starts_with(&root)
            || !metadata.file_type().is_file()
            || metadata.file_type().is_symlink()
            || metadata.len() != input.size_bytes
            || hash_file(&path, input.size_bytes)? != input.sha256
        {
            return Err("beichen.workbench.input_unavailable");
        }
        Ok(path)
    }

    pub(crate) fn release_beichen_task_inputs(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        call_id: &str,
    ) -> Result<(), &'static str> {
        let local_task_id = crate::beichen_workbench_delivery::local_task_id_for_call(call_id)?;
        let path = self
            .person_root(owner)?
            .join("assets/beichen-task-inputs")
            .join(local_task_id);
        if path.exists() {
            fs::remove_dir_all(path).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
        }
        Ok(())
    }

    fn prepare_managed_reference(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        asset_id: &str,
        item_ref: &str,
        now: u64,
    ) -> Result<LlmToolboxAssetBinding, &'static str> {
        validate_identifier(asset_id)?;
        let scope = FileAccessScope::new(owner.actor_id().to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        let resolved = self
            .files
            .resolve(item_ref, &scope, FileReferenceCapability::Read, now)
            .map_err(|_| "file_picker.reference_invalid")?;
        if resolved.kind() != FileReferenceKind::File {
            return Err("file_picker.reference_invalid");
        }
        let source = resolved.as_path();
        let display_name = safe_display_name(source)?;
        let (kind, mime_type) = classify_asset(&display_name);
        let handle_id = format!("wai-v1-{}", ipc::random_hex(24)?);
        let destination = self.input_root(owner)?.join(format!("{handle_id}.asset"));
        let (size_bytes, sha256) = freeze_copy(source, &destination, max_kind_bytes(kind))?;
        let handle = LlmToolboxAssetHandle {
            handle_id: handle_id.clone(),
            kind,
            mime_type,
            display_name,
            size_bytes,
            sha256,
            expires_at_unix_ms: now
                .checked_add(INPUT_ASSET_LEASE_MS)
                .ok_or("llm.workbench.asset_time_invalid")?,
        };
        let binding = LlmToolboxAssetBinding {
            asset_id: asset_id.to_owned(),
            handle: handle.clone(),
        };
        if binding.validate().is_err() {
            let _ = fs::remove_file(&destination);
            return Err("llm.workbench.asset_binding_invalid");
        }
        self.records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?
            .inputs
            .insert(
                handle_id,
                InputAssetRecord {
                    owner: owner.clone(),
                    handle,
                    sandbox_path: destination,
                    pinned_jobs: HashSet::new(),
                },
            );
        Ok(binding)
    }

    pub(crate) fn resolve_submit_request(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<PreparedWorkbenchSubmit, &'static str> {
        request
            .validate_external()
            .map_err(|_| "llm.workbench.request_invalid")?;
        let Some(input) = request.input.as_object() else {
            return Err("llm.workbench.request_invalid");
        };
        let Some(raw_bindings) = input.get("asset_bindings") else {
            return Ok(PreparedWorkbenchSubmit {
                request: request.clone(),
            });
        };
        let bindings = serde_json::from_value::<Vec<LlmToolboxAssetBinding>>(raw_bindings.clone())
            .map_err(|_| "llm.workbench.asset_binding_invalid")?;
        let now = current_time_ms()?;
        self.purge_expired(now)?;
        let job_key = job_asset_key(owner, internal_job);
        let records = {
            let records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            bindings
                .into_iter()
                .map(|binding| {
                    let record = records
                        .inputs
                        .get(&binding.handle.handle_id)
                        .cloned()
                        .ok_or("llm.workbench.asset_handle_unavailable")?;
                    if record.owner != *owner
                        || record.handle != binding.handle
                        || (record.handle.expires_at_unix_ms <= now
                            && !record.pinned_jobs.contains(&job_key))
                    {
                        return Err("llm.workbench.asset_handle_unavailable");
                    }
                    Ok((binding.asset_id, record))
                })
                .collect::<Result<Vec<_>, &'static str>>()?
        };
        let mut resolved = Vec::with_capacity(records.len());
        for (asset_id, record) in records {
            verify_frozen_file(
                &record.sandbox_path,
                &self.input_root(owner)?,
                record.handle.size_bytes,
                &record.handle.sha256,
            )?;
            resolved.push(ResolvedInputAsset {
                asset_id,
                handle_id: record.handle.handle_id.clone(),
                kind: record.handle.kind,
                mime_type: record.handle.mime_type.clone(),
                display_name: record.handle.display_name.clone(),
                size_bytes: record.handle.size_bytes,
                sha256: record.handle.sha256.clone(),
                sandbox_path: absolute_utf8_path(&record.sandbox_path)?,
            });
        }
        let handle_ids = resolved
            .iter()
            .map(|asset| asset.handle_id.clone())
            .collect::<HashSet<_>>();
        let mut trusted = request.clone();
        trusted
            .input
            .as_object_mut()
            .ok_or("llm.workbench.request_invalid")?
            .insert(
                LLM_TOOLBOX_RESOLVED_ASSET_BINDINGS_KEY.to_owned(),
                serde_json::to_value(resolved)
                    .map_err(|_| "llm.workbench.asset_manifest_invalid")?,
            );
        self.pin_job_inputs(owner, internal_job, handle_ids)?;
        Ok(PreparedWorkbenchSubmit { request: trusted })
    }

    pub(crate) fn resolve_run_asset_bindings(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        bindings: &[LlmToolboxAssetBinding],
    ) -> Result<serde_json::Value, &'static str> {
        if bindings.is_empty() {
            return Ok(serde_json::json!([]));
        }
        let now = current_time_ms()?;
        self.purge_expired(now)?;
        let job_key = job_asset_key(owner, internal_job);
        let records = {
            let records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            bindings
                .iter()
                .map(|binding| {
                    binding
                        .validate()
                        .map_err(|_| "llm.workbench.asset_binding_invalid")?;
                    let record = records
                        .inputs
                        .get(&binding.handle.handle_id)
                        .cloned()
                        .ok_or("llm.workbench.asset_handle_unavailable")?;
                    if record.owner != *owner
                        || record.handle != binding.handle
                        || (record.handle.expires_at_unix_ms <= now
                            && !record.pinned_jobs.contains(&job_key))
                    {
                        return Err("llm.workbench.asset_handle_unavailable");
                    }
                    Ok((binding.asset_id.clone(), record))
                })
                .collect::<Result<Vec<_>, &'static str>>()?
        };
        let mut resolved = Vec::with_capacity(records.len());
        for (asset_id, record) in records {
            verify_frozen_file(
                &record.sandbox_path,
                &self.input_root(owner)?,
                record.handle.size_bytes,
                &record.handle.sha256,
            )?;
            resolved.push(ResolvedInputAsset {
                asset_id,
                handle_id: record.handle.handle_id.clone(),
                kind: record.handle.kind,
                mime_type: record.handle.mime_type.clone(),
                display_name: record.handle.display_name.clone(),
                size_bytes: record.handle.size_bytes,
                sha256: record.handle.sha256.clone(),
                sandbox_path: absolute_utf8_path(&record.sandbox_path)?,
            });
        }
        self.pin_job_inputs(
            owner,
            internal_job,
            resolved
                .iter()
                .map(|asset| asset.handle_id.clone())
                .collect(),
        )?;
        serde_json::to_value(resolved).map_err(|_| "llm.workbench.asset_manifest_invalid")
    }

    /// Resolves a component Task input only after the same owner/job pair pinned
    /// the host-owned handle during submission. The public Task sees metadata;
    /// only this private host receipt contains the frozen path.
    pub(crate) fn resolve_component_task_input(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        public_ref: &str,
        expected: ExpectedAssetMetadata<'_>,
    ) -> Result<serde_json::Value, &'static str> {
        let handle_id = public_ref
            .strip_prefix("asset:")
            .ok_or("llm.workbench.component_input_reference_invalid")?;
        validate_identifier(handle_id)?;
        let job_key = job_asset_key(owner, internal_job);
        let record = {
            let records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            let pins = records
                .job_inputs
                .get(&job_key)
                .ok_or("llm.workbench.component_input_not_bound")?;
            if pins.owner != *owner || !pins.handle_ids.contains(handle_id) {
                return Err("llm.workbench.component_input_scope_mismatch");
            }
            records
                .inputs
                .get(handle_id)
                .filter(|record| record.owner == *owner)
                .cloned()
                .ok_or("llm.workbench.component_input_not_bound")?
        };
        let actual_kind = match record.handle.kind {
            LlmToolboxAssetKind::Image => "image",
            LlmToolboxAssetKind::Audio => "audio",
            LlmToolboxAssetKind::Video => "video",
            LlmToolboxAssetKind::File => "file",
        };
        if actual_kind != expected.kind
            || record.handle.mime_type != expected.media_type
            || record.handle.size_bytes != expected.size_bytes
            || record.handle.sha256 != expected.sha256
            || expected
                .display_name
                .is_some_and(|name| name != record.handle.display_name)
        {
            return Err("llm.workbench.component_input_metadata_mismatch");
        }
        verify_frozen_file(
            &record.sandbox_path,
            &self.input_root(owner)?,
            record.handle.size_bytes,
            &record.handle.sha256,
        )?;
        Ok(serde_json::json!({
            "public_ref": public_ref,
            "kind": actual_kind,
            "media_type": record.handle.mime_type,
            "size_bytes": record.handle.size_bytes,
            "sha256": record.handle.sha256,
            "display_name": record.handle.display_name,
            "source_path": absolute_utf8_path(&record.sandbox_path)?,
        }))
    }

    fn pin_job_inputs(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        handle_ids: HashSet<String>,
    ) -> Result<(), &'static str> {
        if handle_ids.is_empty() {
            return Ok(());
        }
        let job_key = job_asset_key(owner, internal_job);
        let mut records = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        if let Some(existing) = records.job_inputs.get(&job_key) {
            return if existing.owner == *owner && existing.handle_ids == handle_ids {
                Ok(())
            } else {
                Err("llm.workbench.job_asset_binding_conflict")
            };
        }
        if records.job_inputs.len() >= MAX_ACTIVE_JOB_INPUT_PINS {
            return Err("llm.workbench.asset_capacity_reached");
        }
        for handle_id in &handle_ids {
            let record = records
                .inputs
                .get(handle_id)
                .ok_or("llm.workbench.asset_handle_unavailable")?;
            if record.owner != *owner {
                return Err("llm.workbench.asset_handle_unavailable");
            }
        }
        for handle_id in &handle_ids {
            records
                .inputs
                .get_mut(handle_id)
                .ok_or("llm.workbench.asset_handle_unavailable")?
                .pinned_jobs
                .insert(job_key.clone());
        }
        records.job_inputs.insert(
            job_key,
            JobInputPins {
                owner: owner.clone(),
                handle_ids,
            },
        );
        Ok(())
    }

    pub(crate) fn release_job_inputs(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
    ) -> Result<(), &'static str> {
        let job_key = job_asset_key(owner, internal_job);
        {
            let mut records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            if let Some(reconciliation) = records.reconciliations.remove(&job_key) {
                reconciliation.stop.store(true, Ordering::Release);
            }
            let handles = records
                .job_inputs
                .remove(&job_key)
                .map(|pins| pins.handle_ids)
                .unwrap_or_default();
            for handle_id in handles {
                if let Some(record) = records.inputs.get_mut(&handle_id) {
                    record.pinned_jobs.remove(&job_key);
                }
            }
        }
        if let Ok(now_unix_ms) = current_time_ms() {
            let _ = self.purge_expired(now_unix_ms);
        }
        Ok(())
    }

    pub(crate) fn begin_terminal_reconciliation(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
    ) -> Result<Option<Arc<AtomicBool>>, &'static str> {
        let job_key = job_asset_key(owner, internal_job);
        let mut records = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        if !records.job_inputs.contains_key(&job_key) {
            return Ok(None);
        }
        if records.reconciliations.contains_key(&job_key) {
            return Ok(None);
        }
        let stop = Arc::new(AtomicBool::new(false));
        records.reconciliations.insert(
            job_key,
            JobReconciliation {
                owner: owner.clone(),
                stop: Arc::clone(&stop),
            },
        );
        Ok(Some(stop))
    }

    pub(crate) fn finish_terminal_reconciliation(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        stop: &Arc<AtomicBool>,
    ) {
        let job_key = job_asset_key(owner, internal_job);
        if let Ok(mut records) = self.records.lock()
            && records
                .reconciliations
                .get(&job_key)
                .is_some_and(|active| Arc::ptr_eq(&active.stop, stop))
        {
            records.reconciliations.remove(&job_key);
        }
    }

    #[cfg(test)]
    pub(crate) fn release_terminal_job_inputs(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        result: &LlmToolboxPollResult,
    ) -> Result<(), &'static str> {
        if result.state == LlmToolboxPollState::Pending {
            return Ok(());
        }
        self.release_job_inputs(owner, internal_job)
    }

    pub(crate) fn materialize_poll_result(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        mut result: LlmToolboxPollResult,
    ) -> Result<LlmToolboxPollResult, &'static str> {
        self.purge_expired(current_time_ms()?)?;
        let Some(output) = result
            .output
            .as_mut()
            .and_then(serde_json::Value::as_object_mut)
        else {
            return Ok(result);
        };
        if output
            .remove("artifacts")
            .is_some_and(|value| value.as_array().is_none_or(|items| !items.is_empty()))
        {
            return Err("llm.workbench.untrusted_public_artifact");
        }
        let Some(raw_artifacts) = output.remove(LLM_TOOLBOX_RESOLVED_ARTIFACTS_KEY) else {
            return Ok(result);
        };
        let resolved = serde_json::from_value::<Vec<ResolvedOutputArtifact>>(raw_artifacts)
            .map_err(|_| "llm.workbench.artifact_manifest_invalid")?;
        if resolved.len() > LLM_TOOLBOX_MAX_OUTPUT_ARTIFACTS {
            return Err("llm.workbench.artifact_manifest_invalid");
        }
        let mut asset_ids = HashSet::with_capacity(resolved.len());
        let mut total_bytes = 0_u64;
        let mut artifacts = Vec::with_capacity(resolved.len());
        for artifact in resolved {
            validate_identifier(&artifact.asset_id)?;
            if !asset_ids.insert(artifact.asset_id.clone()) {
                return Err("llm.workbench.artifact_manifest_invalid");
            }
            total_bytes = total_bytes
                .checked_add(artifact.size_bytes)
                .ok_or("llm.workbench.artifact_manifest_invalid")?;
            if total_bytes > LLM_TOOLBOX_MAX_TOTAL_OUTPUT_ARTIFACT_BYTES {
                return Err("llm.workbench.artifact_manifest_invalid");
            }
            artifacts.push(self.materialize_artifact(owner, internal_job, artifact)?);
        }
        output.insert(
            "artifacts".to_owned(),
            serde_json::to_value(artifacts)
                .map_err(|_| "llm.workbench.artifact_manifest_invalid")?,
        );
        Ok(result)
    }

    fn read_published_asset(
        &self,
        actor_id: &str,
        handle_id: &str,
        access_token: &str,
        range_header: Option<&str>,
        include_body: bool,
        now_unix_ms: u64,
    ) -> Result<PublishedAssetContent, PublishedAssetReadError> {
        self.purge_expired(now_unix_ms)
            .map_err(|_| PublishedAssetReadError::Unavailable)?;
        let record = self
            .records
            .lock()
            .map_err(|_| PublishedAssetReadError::Unavailable)?
            .outputs
            .get(handle_id)
            .cloned()
            .ok_or(PublishedAssetReadError::NotFound)?;
        if record.owner.actor_id() != actor_id
            || record.artifact.expires_at_unix_ms <= now_unix_ms
            || !constant_time_eq(record.access_token.as_bytes(), access_token.as_bytes())
        {
            return Err(PublishedAssetReadError::NotFound);
        }
        let root = self
            .published_root(&record.owner)
            .map_err(|_| PublishedAssetReadError::Unavailable)?;
        let canonical_root =
            fs::canonicalize(root).map_err(|_| PublishedAssetReadError::Unavailable)?;
        let canonical_path = fs::canonicalize(&record.sandbox_path)
            .map_err(|_| PublishedAssetReadError::NotFound)?;
        if !canonical_path.starts_with(canonical_root) {
            return Err(PublishedAssetReadError::NotFound);
        }
        let metadata =
            fs::metadata(&canonical_path).map_err(|_| PublishedAssetReadError::NotFound)?;
        if !metadata.is_file() || metadata.len() != record.artifact.size_bytes {
            return Err(PublishedAssetReadError::NotFound);
        }
        if include_body
            && range_header.is_none()
            && record.artifact.size_bytes > MAX_FULL_ASSET_GET_BYTES
        {
            return Err(PublishedAssetReadError::InvalidRange(
                record.artifact.size_bytes,
            ));
        }
        let (range_start, range_end, partial) =
            plan_byte_range(range_header, record.artifact.size_bytes)?;
        let body = if include_body {
            let length = range_end
                .checked_sub(range_start)
                .and_then(|value| value.checked_add(1))
                .and_then(|value| usize::try_from(value).ok())
                .ok_or(PublishedAssetReadError::InvalidRange(
                    record.artifact.size_bytes,
                ))?;
            let mut body = vec![0_u8; length];
            let mut file =
                File::open(canonical_path).map_err(|_| PublishedAssetReadError::NotFound)?;
            file.seek(SeekFrom::Start(range_start))
                .map_err(|_| PublishedAssetReadError::Unavailable)?;
            file.read_exact(&mut body)
                .map_err(|_| PublishedAssetReadError::Unavailable)?;
            body
        } else {
            Vec::new()
        };
        Ok(PublishedAssetContent {
            mime_type: record.artifact.mime_type,
            total_size_bytes: record.artifact.size_bytes,
            range_start,
            range_end,
            partial,
            body,
        })
    }

    pub(crate) fn clear_actor(&self, actor_id: &str) -> Result<(), &'static str> {
        let stale = {
            let mut records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            let mut stale = Vec::new();
            records
                .job_inputs
                .retain(|_, pins| pins.owner.actor_id() != actor_id);
            records.reconciliations.retain(|_, reconciliation| {
                if reconciliation.owner.actor_id() == actor_id {
                    reconciliation.stop.store(true, Ordering::Release);
                    false
                } else {
                    true
                }
            });
            records.inputs.retain(|_, record| {
                if record.owner.actor_id() == actor_id {
                    stale.push((record.owner.clone(), false, record.sandbox_path.clone()));
                    false
                } else {
                    true
                }
            });
            records.outputs.retain(|_, record| {
                if record.owner.actor_id() == actor_id {
                    stale.push((record.owner.clone(), true, record.sandbox_path.clone()));
                    false
                } else {
                    true
                }
            });
            stale
        };
        self.remove_stale_files(stale)
    }

    fn purge_expired(&self, now_unix_ms: u64) -> Result<(), &'static str> {
        let stale = {
            let mut records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            let mut stale = Vec::new();
            records.inputs.retain(|_, record| {
                if record.handle.expires_at_unix_ms <= now_unix_ms && record.pinned_jobs.is_empty()
                {
                    stale.push((record.owner.clone(), false, record.sandbox_path.clone()));
                    false
                } else {
                    true
                }
            });
            records.outputs.retain(|_, record| {
                if record.artifact.expires_at_unix_ms <= now_unix_ms {
                    stale.push((record.owner.clone(), true, record.sandbox_path.clone()));
                    false
                } else {
                    true
                }
            });
            stale
        };
        self.remove_stale_files(stale)
    }

    fn remove_stale_files(
        &self,
        stale: Vec<(AuthorizedWorkbenchCallerScope, bool, PathBuf)>,
    ) -> Result<(), &'static str> {
        let mut first_error = None;
        for (owner, published, path) in stale {
            let root = if published {
                self.published_root(&owner)
            } else {
                self.input_root(&owner)
            };
            if root
                .and_then(|root| remove_managed_file(&path, &root))
                .is_err()
            {
                first_error.get_or_insert("llm.workbench.asset_cleanup_failed");
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn materialize_artifact(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        internal_job: &LlmToolboxJobRef,
        resolved: ResolvedOutputArtifact,
    ) -> Result<LlmToolboxOutputArtifact, &'static str> {
        let handle_id = deterministic_output_handle(owner, internal_job, &resolved);
        let singleflight = {
            let mut records = self
                .records
                .lock()
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
            records
                .materializations
                .entry(handle_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let guard = singleflight
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        let result = self.materialize_artifact_once(owner, resolved, handle_id.clone());
        drop(guard);
        let mut records = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        if Arc::strong_count(&singleflight) == 2 {
            records.materializations.remove(&handle_id);
        }
        result
    }

    fn materialize_artifact_once(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
        resolved: ResolvedOutputArtifact,
        handle_id: String,
    ) -> Result<LlmToolboxOutputArtifact, &'static str> {
        let now = current_time_ms()?;
        if let Some(existing) = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?
            .outputs
            .get(&handle_id)
            .cloned()
        {
            if existing.owner != *owner || existing.artifact.expires_at_unix_ms <= now {
                return Err("llm.workbench.artifact_scope_mismatch");
            }
            verify_frozen_file(
                &existing.sandbox_path,
                &self.published_root(owner)?,
                existing.artifact.size_bytes,
                &existing.artifact.sha256,
            )?;
            return Ok(existing.artifact);
        }
        let access_token = ipc::random_hex(24)?;
        let artifact = LlmToolboxOutputArtifact {
            asset_id: resolved.asset_id.clone(),
            handle_id: handle_id.clone(),
            kind: resolved.kind,
            mime_type: resolved.mime_type.clone(),
            display_name: resolved.display_name.clone(),
            size_bytes: resolved.size_bytes,
            sha256: resolved.sha256.clone(),
            expires_at_unix_ms: now
                .checked_add(OUTPUT_ASSET_LEASE_MS)
                .ok_or("llm.workbench.asset_time_invalid")?,
            access_url: Some(format!(
                "yichen-asset://localhost/{handle_id}?token={access_token}"
            )),
        };
        artifact
            .validate()
            .map_err(|_| "llm.workbench.artifact_manifest_invalid")?;
        let output_root = self.output_root(owner)?;
        let source = PathBuf::from(&resolved.sandbox_path);
        if !source.is_absolute() {
            return Err("llm.workbench.asset_path_rejected");
        }
        verify_frozen_file(&source, &output_root, resolved.size_bytes, &resolved.sha256)?;
        let destination = self
            .published_root(owner)?
            .join(format!("{handle_id}.asset"));
        let (copied_size, copied_sha256) =
            freeze_copy(&source, &destination, max_kind_bytes(resolved.kind))?;
        if copied_size != resolved.size_bytes || copied_sha256 != resolved.sha256 {
            let _ = fs::remove_file(&destination);
            return Err("llm.workbench.artifact_content_mismatch");
        }
        let mut records = self
            .records
            .lock()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        match records.outputs.entry(handle_id) {
            Entry::Vacant(entry) => {
                entry.insert(PublishedArtifactRecord {
                    owner: owner.clone(),
                    artifact: artifact.clone(),
                    access_token,
                    sandbox_path: destination,
                });
                Ok(artifact)
            }
            Entry::Occupied(_) => Err("llm.workbench.artifact_store_conflict"),
        }
    }

    fn workbench_root(&self) -> PathBuf {
        self.data_root.directory(DataDirectory::LlmWorkbenchSidecar)
    }

    fn person_root(&self, owner: &AuthorizedWorkbenchCallerScope) -> Result<PathBuf, &'static str> {
        if owner.actor_id().contains('/')
            || owner.actor_id().contains('\\')
            || owner.actor_id().contains("..")
        {
            return Err("llm.workbench.caller_scope_invalid");
        }
        Ok(self.workbench_root().join(owner.actor_id()))
    }

    fn input_root(&self, owner: &AuthorizedWorkbenchCallerScope) -> Result<PathBuf, &'static str> {
        materialized_root(self.person_root(owner)?.join("assets/inputs"))
    }

    fn output_root(&self, owner: &AuthorizedWorkbenchCallerScope) -> Result<PathBuf, &'static str> {
        materialized_root(self.person_root(owner)?.join("assets/outputs"))
    }

    fn published_root(
        &self,
        owner: &AuthorizedWorkbenchCallerScope,
    ) -> Result<PathBuf, &'static str> {
        materialized_root(
            self.data_root
                .directory(DataDirectory::System)
                .join("workbench-assets")
                .join(owner.actor_id()),
        )
    }
}

pub(crate) fn workbench_asset_protocol(
    context: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let webview_label = context.webview_label().to_owned();
    let app = context.app_handle().clone();
    std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
        responder.respond(workbench_asset_protocol_response(
            &webview_label,
            &app,
            request,
        ));
    }));
}

fn workbench_asset_protocol_response(
    webview_label: &str,
    app: &AppHandle,
    request: tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Method, StatusCode, header};

    if webview_label != "main" {
        return asset_protocol_error(StatusCode::FORBIDDEN, None);
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return tauri::http::Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .header(header::CACHE_CONTROL, "private, no-store")
            .header("x-content-type-options", "nosniff")
            .body(Vec::new())
            .unwrap_or_else(|_| asset_protocol_error(StatusCode::INTERNAL_SERVER_ERROR, None));
    }
    let host = request.uri().host().unwrap_or_default();
    if host != "localhost" && host != "yichen-asset.localhost" {
        return asset_protocol_error(StatusCode::NOT_FOUND, None);
    }
    let handle_id = request.uri().path().trim_matches('/');
    let Some(access_token) = request.uri().query().and_then(parse_access_token) else {
        return asset_protocol_error(StatusCode::NOT_FOUND, None);
    };
    if validate_identifier(handle_id).is_err() || !handle_id.starts_with("wao-v1-") {
        return asset_protocol_error(StatusCode::NOT_FOUND, None);
    }
    let identity = app.state::<DesktopIdentityState>();
    let Ok(Some(actor_id)) = identity.authenticated_person_id() else {
        return asset_protocol_error(StatusCode::FORBIDDEN, None);
    };
    let now_unix_ms = match current_time_ms() {
        Ok(value) => value,
        Err(_) => return asset_protocol_error(StatusCode::SERVICE_UNAVAILABLE, None),
    };
    let assets = app.state::<DesktopWorkbenchAssetState>();
    let range_header = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let content = match assets.read_published_asset(
        &actor_id,
        handle_id,
        access_token,
        range_header,
        request.method() == Method::GET,
        now_unix_ms,
    ) {
        Ok(content) => content,
        Err(PublishedAssetReadError::InvalidRange(total_size_bytes)) => {
            return asset_protocol_error(StatusCode::RANGE_NOT_SATISFIABLE, Some(total_size_bytes));
        }
        Err(PublishedAssetReadError::Unavailable) => {
            return asset_protocol_error(StatusCode::SERVICE_UNAVAILABLE, None);
        }
        Err(PublishedAssetReadError::NotFound) => {
            return asset_protocol_error(StatusCode::NOT_FOUND, None);
        }
    };
    let response_length = content
        .range_end
        .saturating_sub(content.range_start)
        .saturating_add(1);
    let mut builder = tauri::http::Response::builder()
        .status(if content.partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, content.mime_type)
        .header(header::CONTENT_LENGTH, response_length.to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline");
    if content.partial {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!(
                "bytes {}-{}/{}",
                content.range_start, content.range_end, content.total_size_bytes
            ),
        );
    }
    builder
        .body(content.body)
        .unwrap_or_else(|_| asset_protocol_error(StatusCode::INTERNAL_SERVER_ERROR, None))
}

fn asset_protocol_error(
    status: tauri::http::StatusCode,
    total_size_bytes: Option<u64>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::header;

    let mut builder = tauri::http::Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-content-type-options", "nosniff");
    if status == tauri::http::StatusCode::RANGE_NOT_SATISFIABLE {
        if let Some(total) = total_size_bytes {
            builder = builder.header(header::CONTENT_RANGE, format!("bytes */{total}"));
        }
    }
    builder
        .body(Vec::new())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

#[tauri::command]
pub(crate) async fn component_file_picker_prepare_asset_reference(
    app: AppHandle,
    request: CommandEnvelope<ComponentPrepareAssetReferenceRequest>,
) -> Result<CommandResponseEnvelope<LlmToolboxAssetBinding>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != COMPONENT_FILE_PICKER_PREPARE_ASSET_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    if request.payload.contract_version != ASSET_CONTRACT_VERSION {
        return Err("component.file_picker_asset_contract_unsupported");
    }
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let payload = request.payload.clone();
    let binding = tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        let owner = AuthorizedWorkbenchCallerScope::component(
            &person_id,
            &payload.component_id,
            &payload.instance_id,
        )?;
        let components = app.state::<DesktopComponentState>();
        let picker = app.state::<DesktopFilePickerState>();
        let assets = app.state::<DesktopWorkbenchAssetState>();
        components.with_authorized_standard_tool_scope(
            &payload.component_id,
            &payload.instance_id,
            &person_id,
            SYSTEM_FILE_PICKER_PACKAGE_ID,
            &[FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE],
            || {
                assets.prepare_component_reference(
                    &picker,
                    &owner,
                    &payload.asset_id,
                    &payload.item_ref,
                )
            },
        )
    })
    .await
    .map_err(|_| "llm.workbench.asset_worker_unavailable")??;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, binding)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn deterministic_canonical_input_handle(
    owner: &AuthorizedWorkbenchCallerScope,
    asset_id: &str,
    identity: &UnifiedTransferIdentity,
) -> String {
    let mut hasher = Sha256::new();
    let ownership_key = owner.ownership_key();
    let version = identity.protocol_version.to_be_bytes();
    for part in [
        b"yichen.workbench.canonical-component-input.v1".as_slice(),
        ownership_key.as_bytes(),
        asset_id.as_bytes(),
        version.as_slice(),
        identity.source_id.as_bytes(),
        identity.transfer_id.as_bytes(),
        identity.idempotency_key.as_bytes(),
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("wai-v1-{:x}", hasher.finalize())
}

fn deterministic_output_handle(
    owner: &AuthorizedWorkbenchCallerScope,
    job: &LlmToolboxJobRef,
    artifact: &ResolvedOutputArtifact,
) -> String {
    let mut hasher = Sha256::new();
    let size_bytes = artifact.size_bytes.to_be_bytes();
    let ownership_key = owner.ownership_key();
    for part in [
        b"yichen.workbench.output-artifact.v1".as_slice(),
        ownership_key.as_bytes(),
        job.job_id.as_bytes(),
        job.step_id.as_bytes(),
        artifact.asset_id.as_bytes(),
        asset_kind_name(artifact.kind).as_bytes(),
        artifact.mime_type.as_bytes(),
        artifact.display_name.as_bytes(),
        size_bytes.as_slice(),
        artifact.sha256.as_bytes(),
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("wao-v1-{:x}", hasher.finalize())
}

fn job_asset_key(owner: &AuthorizedWorkbenchCallerScope, job: &LlmToolboxJobRef) -> String {
    let mut hasher = Sha256::new();
    let ownership_key = owner.ownership_key();
    for part in [
        b"yichen.workbench.input-job.v1".as_slice(),
        ownership_key.as_bytes(),
        job.job_id.as_bytes(),
        job.step_id.as_bytes(),
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("waj-v1-{:x}", hasher.finalize())
}

fn asset_kind_name(kind: LlmToolboxAssetKind) -> &'static str {
    match kind {
        LlmToolboxAssetKind::Image => "image",
        LlmToolboxAssetKind::Audio => "audio",
        LlmToolboxAssetKind::Video => "video",
        LlmToolboxAssetKind::File => "file",
    }
}

fn parse_access_token(query: &str) -> Option<&str> {
    let token = query.strip_prefix("token=")?;
    if token.len() != 48
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    Some(token)
}

fn plan_byte_range(
    range_header: Option<&str>,
    total_size_bytes: u64,
) -> Result<(u64, u64, bool), PublishedAssetReadError> {
    if total_size_bytes == 0 {
        return Err(PublishedAssetReadError::NotFound);
    }
    let Some(header) = range_header else {
        return Ok((0, total_size_bytes - 1, false));
    };
    let bytes = header
        .strip_prefix("bytes=")
        .ok_or(PublishedAssetReadError::InvalidRange(total_size_bytes))?;
    if bytes.contains(',') {
        return Err(PublishedAssetReadError::InvalidRange(total_size_bytes));
    }
    let (start, end) = bytes
        .split_once('-')
        .ok_or(PublishedAssetReadError::InvalidRange(total_size_bytes))?;
    if start.is_empty() {
        let suffix = end
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or(PublishedAssetReadError::InvalidRange(total_size_bytes))?;
        let start = total_size_bytes.saturating_sub(
            suffix
                .min(total_size_bytes)
                .min(MAX_ASSET_RANGE_RESPONSE_BYTES),
        );
        return Ok((start, total_size_bytes - 1, true));
    }
    if !start.bytes().all(|byte| byte.is_ascii_digit())
        || (!end.is_empty() && !end.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(PublishedAssetReadError::InvalidRange(total_size_bytes));
    }
    let start = start
        .parse::<u64>()
        .map_err(|_| PublishedAssetReadError::InvalidRange(total_size_bytes))?;
    if start >= total_size_bytes {
        return Err(PublishedAssetReadError::InvalidRange(total_size_bytes));
    }
    let requested_end = if end.is_empty() {
        total_size_bytes - 1
    } else {
        end.parse::<u64>()
            .map_err(|_| PublishedAssetReadError::InvalidRange(total_size_bytes))?
            .min(total_size_bytes - 1)
    };
    if requested_end < start {
        return Err(PublishedAssetReadError::InvalidRange(total_size_bytes));
    }
    let end =
        requested_end.min(start.saturating_add(MAX_ASSET_RANGE_RESPONSE_BYTES.saturating_sub(1)));
    Ok((start, end, true))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

pub(crate) fn validate_canonical_component_input_metadata(
    display_name: &str,
    size_bytes: u64,
) -> Result<(), &'static str> {
    if safe_display_name(Path::new(display_name))? != display_name {
        return Err("llm.workbench.asset_name_invalid");
    }
    if size_bytes == 0 || size_bytes > max_kind_bytes(classify_asset(display_name).0) {
        return Err("llm.workbench.asset_size_invalid");
    }
    Ok(())
}

fn max_kind_bytes(kind: LlmToolboxAssetKind) -> u64 {
    match kind {
        LlmToolboxAssetKind::Image => LLM_TOOLBOX_MAX_IMAGE_ASSET_BYTES,
        LlmToolboxAssetKind::Audio => LLM_TOOLBOX_MAX_AUDIO_ASSET_BYTES,
        LlmToolboxAssetKind::Video => LLM_TOOLBOX_MAX_VIDEO_ASSET_BYTES,
        LlmToolboxAssetKind::File => LLM_TOOLBOX_MAX_FILE_ASSET_BYTES,
    }
}

fn classify_asset(display_name: &str) -> (LlmToolboxAssetKind, String) {
    let extension = Path::new(display_name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (kind, mime) = match extension.as_str() {
        "png" => (LlmToolboxAssetKind::Image, "image/png"),
        "jpg" | "jpeg" => (LlmToolboxAssetKind::Image, "image/jpeg"),
        "gif" => (LlmToolboxAssetKind::Image, "image/gif"),
        "webp" => (LlmToolboxAssetKind::Image, "image/webp"),
        "bmp" => (LlmToolboxAssetKind::Image, "image/bmp"),
        "tif" | "tiff" => (LlmToolboxAssetKind::Image, "image/tiff"),
        "avif" => (LlmToolboxAssetKind::Image, "image/avif"),
        "mp3" => (LlmToolboxAssetKind::Audio, "audio/mpeg"),
        "wav" => (LlmToolboxAssetKind::Audio, "audio/wav"),
        "ogg" | "oga" | "opus" => (LlmToolboxAssetKind::Audio, "audio/ogg"),
        "flac" => (LlmToolboxAssetKind::Audio, "audio/flac"),
        "m4a" => (LlmToolboxAssetKind::Audio, "audio/mp4"),
        "aac" => (LlmToolboxAssetKind::Audio, "audio/aac"),
        "mp4" | "m4v" => (LlmToolboxAssetKind::Video, "video/mp4"),
        "webm" => (LlmToolboxAssetKind::Video, "video/webm"),
        "mov" => (LlmToolboxAssetKind::Video, "video/quicktime"),
        "mkv" => (LlmToolboxAssetKind::Video, "video/x-matroska"),
        "pdf" => (LlmToolboxAssetKind::File, "application/pdf"),
        "txt" | "md" => (LlmToolboxAssetKind::File, "text/plain"),
        "json" => (LlmToolboxAssetKind::File, "application/json"),
        "csv" => (LlmToolboxAssetKind::File, "text/csv"),
        "epub" => (LlmToolboxAssetKind::File, "application/epub+zip"),
        "docx" => (
            LlmToolboxAssetKind::File,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        "xlsx" => (
            LlmToolboxAssetKind::File,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        "pptx" => (
            LlmToolboxAssetKind::File,
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        _ => (LlmToolboxAssetKind::File, "application/octet-stream"),
    };
    (kind, mime.to_owned())
}

fn safe_display_name(path: &Path) -> Result<String, &'static str> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("llm.workbench.asset_name_invalid")?;
    if name.is_empty()
        || name.len() > 256
        || name != name.trim()
        || name
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
    {
        return Err("llm.workbench.asset_name_invalid");
    }
    Ok(name.to_owned())
}

fn freeze_canonical_source(
    source: &mut dyn TransferSource,
    destination: &Path,
    allowed_root: &Path,
    receipt: &TransferCommitReceipt,
) -> Result<(), &'static str> {
    let expected = SourceSnapshot {
        object: receipt.object.clone(),
        total_bytes: receipt.size_bytes,
    };
    if source
        .describe()
        .map_err(|_| "llm.workbench.asset_source_unavailable")?
        != expected
    {
        return Err("llm.workbench.asset_content_mismatch");
    }
    if destination.exists() {
        return verify_frozen_file(destination, allowed_root, receipt.size_bytes, &receipt.sha256);
    }
    let temporary = allowed_root.join(format!(".asset-{}.tmp", ipc::random_hex(12)?));
    let result = (|| {
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_error| {
                #[cfg(test)]
                canonical_asset_fixture_io_error("open_temporary", &_error);
                "llm.workbench.asset_store_unavailable"
            })?;
        let mut offset = 0_u64;
        let mut hasher = Sha256::new();
        while offset < receipt.size_bytes {
            let length = (receipt.size_bytes - offset).min(65_536) as u32;
            let bytes = source
                .read_chunk(&receipt.object, offset, length)
                .map_err(|_| "llm.workbench.asset_source_unavailable")?;
            if bytes.len() != length as usize {
                return Err("llm.workbench.asset_content_mismatch");
            }
            hasher.update(&bytes);
            output
                .write_all(&bytes)
                .map_err(|_error| {
                    #[cfg(test)]
                    canonical_asset_fixture_io_error("write_temporary", &_error);
                    "llm.workbench.asset_store_unavailable"
                })?;
            offset += u64::from(length);
        }
        if format!("{:x}", hasher.finalize()) != receipt.sha256
            || source
                .describe()
                .map_err(|_| "llm.workbench.asset_source_unavailable")?
                != expected
        {
            return Err("llm.workbench.asset_content_mismatch");
        }
        output
            .sync_all()
            .map_err(|_error| {
                #[cfg(test)]
                canonical_asset_fixture_io_error("sync_temporary", &_error);
                "llm.workbench.asset_store_unavailable"
            })?;
        drop(output);
        fs::rename(&temporary, destination)
            .map_err(|_error| {
                #[cfg(test)]
                canonical_asset_fixture_io_error("publish_temporary", &_error);
                "llm.workbench.asset_store_unavailable"
            })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn freeze_copy(
    source: &Path,
    destination: &Path,
    max_bytes: u64,
) -> Result<(u64, String), &'static str> {
    let metadata = fs::metadata(source).map_err(|_| "llm.workbench.asset_source_unavailable")?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > max_bytes {
        return Err("llm.workbench.asset_size_invalid");
    }
    if destination.exists() {
        let sha256 = hash_file(destination, max_bytes)?;
        let size = fs::metadata(destination)
            .map_err(|_| "llm.workbench.asset_store_unavailable")?
            .len();
        return Ok((size, sha256));
    }
    let parent = destination
        .parent()
        .ok_or("llm.workbench.asset_store_unavailable")?;
    fs::create_dir_all(parent).map_err(|_| "llm.workbench.asset_store_unavailable")?;
    let temporary = parent.join(format!(".asset-{}.tmp", ipc::random_hex(12)?));
    let result = (|| {
        let mut input = File::open(source).map_err(|_| "llm.workbench.asset_source_unavailable")?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        let mut buffer = [0_u8; 65_536];
        loop {
            let read = input
                .read(&mut buffer)
                .map_err(|_| "llm.workbench.asset_source_unavailable")?;
            if read == 0 {
                break;
            }
            size = size
                .checked_add(read as u64)
                .ok_or("llm.workbench.asset_size_invalid")?;
            if size > max_bytes {
                return Err("llm.workbench.asset_size_invalid");
            }
            hasher.update(&buffer[..read]);
            output
                .write_all(&buffer[..read])
                .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        }
        if size == 0 {
            return Err("llm.workbench.asset_size_invalid");
        }
        output
            .sync_all()
            .map_err(|_| "llm.workbench.asset_store_unavailable")?;
        fs::rename(&temporary, destination).map_err(|_| "llm.workbench.asset_store_unavailable")?;
        Ok((size, format!("{:x}", hasher.finalize())))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn verify_frozen_file(
    path: &Path,
    allowed_root: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), &'static str> {
    let root =
        fs::canonicalize(allowed_root).map_err(|_| "llm.workbench.asset_store_unavailable")?;
    let canonical =
        fs::canonicalize(path).map_err(|_| "llm.workbench.asset_content_unavailable")?;
    if !canonical.starts_with(&root) {
        return Err("llm.workbench.asset_path_rejected");
    }
    let metadata =
        fs::metadata(&canonical).map_err(|_| "llm.workbench.asset_content_unavailable")?;
    if !metadata.is_file() || metadata.len() != expected_size {
        return Err("llm.workbench.asset_content_mismatch");
    }
    if hash_file(&canonical, expected_size)? != expected_sha256 {
        return Err("llm.workbench.asset_content_mismatch");
    }
    Ok(())
}

fn remove_managed_file(path: &Path, allowed_root: &Path) -> Result<(), &'static str> {
    if !path.exists() {
        return Ok(());
    }
    let root = fs::canonicalize(allowed_root).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
    let canonical = fs::canonicalize(path).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
    if !canonical.starts_with(root) {
        return Err("llm.workbench.asset_path_rejected");
    }
    fs::remove_file(canonical).map_err(|_| "llm.workbench.asset_cleanup_failed")
}

fn clear_directory_contents(path: &Path) -> Result<(), &'static str> {
    if !path.exists() {
        return Ok(());
    }
    let root = fs::canonicalize(path).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
    for entry in fs::read_dir(&root).map_err(|_| "llm.workbench.asset_cleanup_failed")? {
        let entry = entry.map_err(|_| "llm.workbench.asset_cleanup_failed")?;
        let entry_path = entry.path();
        let metadata =
            fs::symlink_metadata(&entry_path).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
        if metadata.file_type().is_symlink() || metadata.is_file() {
            fs::remove_file(entry_path).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
            continue;
        }
        if metadata.is_dir() {
            let canonical =
                fs::canonicalize(&entry_path).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
            if !canonical.starts_with(&root) {
                return Err("llm.workbench.asset_path_rejected");
            }
            fs::remove_dir_all(canonical).map_err(|_| "llm.workbench.asset_cleanup_failed")?;
            continue;
        }
        return Err("llm.workbench.asset_cleanup_failed");
    }
    Ok(())
}

fn hash_file(path: &Path, max_bytes: u64) -> Result<String, &'static str> {
    let mut input = File::open(path).map_err(|_| "llm.workbench.asset_content_unavailable")?;
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 65_536];
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|_| "llm.workbench.asset_content_unavailable")?;
        if read == 0 {
            break;
        }
        size = size
            .checked_add(read as u64)
            .ok_or("llm.workbench.asset_size_invalid")?;
        if size > max_bytes {
            return Err("llm.workbench.asset_size_invalid");
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn materialized_root(path: PathBuf) -> Result<PathBuf, &'static str> {
    fs::create_dir_all(&path).map_err(|_error| {
        #[cfg(test)]
        canonical_asset_fixture_io_error("create_materialized_root", &_error);
        "llm.workbench.asset_store_unavailable"
    })?;
    fs::canonicalize(path).map_err(|_error| {
        #[cfg(test)]
        canonical_asset_fixture_io_error("canonicalize_materialized_root", &_error);
        "llm.workbench.asset_store_unavailable"
    })
}

#[cfg(test)]
fn canonical_asset_fixture_io_error(stage: &str, error: &std::io::Error) {
    eprintln!("canonical asset fixture IO stage={stage} kind={:?} raw_os_error={:?}",
        error.kind(), error.raw_os_error());
}

fn absolute_utf8_path(path: &Path) -> Result<String, &'static str> {
    fs::canonicalize(path)
        .map_err(|_| "llm.workbench.asset_content_unavailable")?
        .to_str()
        .map(str::to_owned)
        .ok_or("llm.workbench.asset_path_invalid")
}

fn validate_identifier(value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        return Err("llm.workbench.asset_identifier_invalid");
    }
    Ok(())
}

fn current_time_ms() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "llm.workbench.asset_time_invalid")?
        .as_millis()
        .try_into()
        .map_err(|_| "llm.workbench.asset_time_invalid")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CanonicalBytes {
        snapshot: SourceSnapshot,
        bytes: Vec<u8>,
        reads: usize,
    }

    impl TransferSource for CanonicalBytes {
        fn describe(&self) -> Result<SourceSnapshot, yichen_transfer::core::CoreError> {
            Ok(self.snapshot.clone())
        }

        fn read_chunk(
            &mut self,
            object: &yichen_contracts::TransferObjectRef,
            offset: u64,
            length: u32,
        ) -> Result<Vec<u8>, yichen_transfer::core::CoreError> {
            if *object != self.snapshot.object || length == 0 || length > 65_536 {
                return Err(yichen_transfer::core::CoreError::Integrity);
            }
            let start = usize::try_from(offset).map_err(|_| yichen_transfer::core::CoreError::Integrity)?;
            let end = start
                .checked_add(length as usize)
                .ok_or(yichen_transfer::core::CoreError::Integrity)?;
            self.reads += 1;
            self.bytes
                .get(start..end)
                .map(<[u8]>::to_vec)
                .ok_or(yichen_transfer::core::CoreError::Integrity)
        }
    }

    #[test]
    fn canonical_input_freezes_actual_bytes_and_reuses_the_original_job_pins() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let root = workspace
            .join(".validation")
            .join(format!("t5-canonical-assets-{}", ipc::random_hex(12).unwrap()));
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        assert!(root.starts_with(workspace.join(".validation")));
        let executable = root.join("yichen.exe");
        fs::write(&executable, b"owned-test").unwrap();
        let layout = DataRootLayout::initialize(&executable, Some(&root.join("data"))).unwrap();
        let state = DesktopWorkbenchAssetState::new(
            layout,
            Arc::new(ControlledFileRegistry::default()),
        )
        .unwrap();
        let owner = AuthorizedWorkbenchCallerScope::component(
            "remote-input-owner-1",
            "yichen.component",
            "instance-1",
        )
        .unwrap();
        let bytes: Vec<u8> = (0..131_089).map(|index| (index % 251) as u8).collect();
        let object = yichen_contracts::TransferObjectRef {
            domain: "component.file_asset".to_owned(),
            object_id: "owned-component-input-1".to_owned(),
            version: "held-entity-1".to_owned(),
            binding_generation: 1,
        };
        let receipt = TransferCommitReceipt {
            identity: UnifiedTransferIdentity {
                protocol_version: 1,
                source_id: "host-source-1".to_owned(),
                transfer_id: "transfer-1".to_owned(),
                idempotency_key: "operation-1".to_owned(),
            },
            status: yichen_contracts::TransferCommitStatus::Committed,
            object: object.clone(),
            storage_owner: "host-owner-1".to_owned(),
            actor: yichen_contracts::TransferActor::ServerMember {
                member_id: "member-1".to_owned(),
                device_id: "device-1".to_owned(),
            },
            size_bytes: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            receipt_id: "receipt-1".to_owned(),
        };
        let mut source = CanonicalBytes {
            snapshot: SourceSnapshot { object, total_bytes: receipt.size_bytes },
            bytes: bytes.clone(),
            reads: 0,
        };
        let mut forged = receipt.clone();
        forged.sha256 = "0".repeat(64);
        assert!(state
            .prepare_canonical_component_input(&owner, "input-1", "input.txt", &forged, &mut source)
            .is_err());
        assert!(state.records.lock().unwrap().inputs.is_empty());
        let binding = state
            .prepare_canonical_component_input(&owner, "input-1", "input.txt", &receipt, &mut source)
            .unwrap();
        let copied_reads = source.reads;
        assert_eq!(copied_reads, 6);
        assert_eq!(state
            .prepare_canonical_component_input(&owner, "input-1", "input.txt", &receipt, &mut source)
            .unwrap(), binding);
        assert_eq!(source.reads, copied_reads, "a lost finalize ACK does not copy the input again");
        let job = LlmToolboxJobRef {
            job_id: "original-component-task-1".to_owned(),
            step_id: "task-inputs".to_owned(),
        };
        let resolved = state
            .resolve_run_asset_bindings(&owner, &job, std::slice::from_ref(&binding))
            .unwrap();
        let path = Path::new(resolved[0]["sandbox_path"].as_str().unwrap());
        assert_eq!(fs::read(path).unwrap(), bytes);
        let other_owner = AuthorizedWorkbenchCallerScope::component(
            "remote-input-owner-1", "yichen.component", "instance-2",
        )
        .unwrap();
        assert!(state
            .resolve_run_asset_bindings(&other_owner, &job, std::slice::from_ref(&binding))
            .is_err());
        let public_ref = format!("asset:{}", binding.handle.handle_id);
        assert!(state.resolve_component_task_input(
            &owner,
            &job,
            &public_ref,
            ExpectedAssetMetadata {
                kind: "file",
                media_type: &binding.handle.mime_type,
                size_bytes: binding.handle.size_bytes,
                sha256: &binding.handle.sha256,
                display_name: Some(&binding.handle.display_name),
            },
        ).is_ok());
        state.release_job_inputs(&owner, &job).unwrap();
        assert!(state.resolve_component_task_input(
            &owner,
            &job,
            &public_ref,
            ExpectedAssetMetadata {
                kind: "file",
                media_type: &binding.handle.mime_type,
                size_bytes: binding.handle.size_bytes,
                sha256: &binding.handle.sha256,
                display_name: None,
            },
        ).is_err());
    }

    fn fixture() -> (
        PathBuf,
        DesktopWorkbenchAssetState,
        AuthorizedWorkbenchCallerScope,
    ) {
        let root = std::env::temp_dir().join(format!(
            "yichen-workbench-assets-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("root");
        let executable = root.join("yichen.exe");
        fs::write(&executable, b"test").expect("executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.join("data"))).expect("data root");
        let state =
            DesktopWorkbenchAssetState::new(layout, Arc::new(ControlledFileRegistry::default()))
                .expect("asset state");
        let owner =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.component", "instance-1")
                .expect("scope");
        (root, state, owner)
    }

    fn resolved_output(
        state: &DesktopWorkbenchAssetState,
        owner: &AuthorizedWorkbenchCallerScope,
    ) -> ResolvedOutputArtifact {
        let path = state
            .output_root(owner)
            .expect("output root")
            .join("generated.png");
        fs::write(&path, b"generated-image").expect("output fixture");
        ResolvedOutputArtifact {
            asset_id: "image-1".to_owned(),
            kind: LlmToolboxAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: "image.png".to_owned(),
            size_bytes: 15,
            sha256: hash_file(&path, 20).expect("hash"),
            sandbox_path: path.to_string_lossy().into_owned(),
        }
    }

    fn insert_input(
        state: &DesktopWorkbenchAssetState,
        owner: &AuthorizedWorkbenchCallerScope,
        expires_at_unix_ms: u64,
    ) -> (LlmToolboxAssetBinding, PathBuf) {
        let handle_id = "wai-v1-test-input".to_owned();
        let path = state
            .input_root(owner)
            .expect("input root")
            .join(format!("{handle_id}.asset"));
        fs::write(&path, b"input").expect("input fixture");
        let handle = LlmToolboxAssetHandle {
            handle_id: handle_id.clone(),
            kind: LlmToolboxAssetKind::File,
            mime_type: "text/plain".to_owned(),
            display_name: "input.txt".to_owned(),
            size_bytes: 5,
            sha256: hash_file(&path, 5).expect("hash"),
            expires_at_unix_ms,
        };
        state.records.lock().expect("records").inputs.insert(
            handle_id,
            InputAssetRecord {
                owner: owner.clone(),
                handle: handle.clone(),
                sandbox_path: path.clone(),
                pinned_jobs: HashSet::new(),
            },
        );
        (
            LlmToolboxAssetBinding {
                asset_id: "input-1".to_owned(),
                handle,
            },
            path,
        )
    }

    #[test]
    fn provider_urls_are_never_copied_into_public_artifacts() {
        let artifact = LlmToolboxOutputArtifact {
            asset_id: "image-1".to_owned(),
            handle_id: "wao-v1-test".to_owned(),
            kind: LlmToolboxAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: "image.png".to_owned(),
            size_bytes: 1,
            sha256: "0".repeat(64),
            expires_at_unix_ms: 1,
            access_url: None,
        };
        assert!(artifact.access_url.is_none());
        assert!(artifact.validate().is_ok());
    }

    #[test]
    fn module_asset_ingress_freezes_only_actor_owned_managed_references() {
        let (root, state, _) = fixture();
        let source = root.join("module-input.png");
        fs::write(&source, b"module-image").expect("source");
        let now = current_time_ms().expect("clock");
        let scope = FileAccessScope::new("person-1".to_owned(), None).expect("file scope");
        let reference = state
            .files
            .register_user_selection(scope, &source, now, now + 60_000)
            .expect("managed reference");
        let owner =
            AuthorizedWorkbenchCallerScope::module("person-1", "module.example", "workspace-1")
                .expect("module scope");
        let binding = state
            .prepare_module_reference(&owner, "input-1", &reference.reference_id)
            .expect("asset binding");
        assert_eq!(binding.asset_id, "input-1");
        assert_eq!(binding.handle.kind, LlmToolboxAssetKind::Image);
        assert_eq!(binding.handle.size_bytes, 12);
        assert_ne!(binding.handle.handle_id, reference.reference_id);
        let frozen = state
            .records
            .lock()
            .expect("records")
            .inputs
            .get(&binding.handle.handle_id)
            .expect("frozen record")
            .sandbox_path
            .clone();
        assert!(frozen.starts_with(state.input_root(&owner).expect("input root")));
        assert_ne!(frozen, source);

        let other_actor =
            AuthorizedWorkbenchCallerScope::module("person-2", "module.example", "workspace-1")
                .expect("other scope");
        assert!(matches!(
            state.prepare_module_reference(&other_actor, "input-2", &reference.reference_id),
            Err("file_picker.reference_invalid")
        ));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn output_handle_is_stable_for_terminal_poll_retries() {
        let owner =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.component", "instance-1")
                .expect("scope");
        let job = LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        };
        let artifact = ResolvedOutputArtifact {
            asset_id: "image-1".to_owned(),
            kind: LlmToolboxAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: "image.png".to_owned(),
            size_bytes: 1,
            sha256: "0".repeat(64),
            sandbox_path: "private".to_owned(),
        };
        assert_eq!(
            deterministic_output_handle(&owner, &job, &artifact),
            deterministic_output_handle(&owner, &job, &artifact)
        );
    }

    #[test]
    fn terminal_retry_reuses_published_artifact_after_sidecar_source_disappears() {
        let (root, state, owner) = fixture();
        let job = LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        };
        let resolved = resolved_output(&state, &owner);
        let first = state
            .materialize_artifact(&owner, &job, resolved.clone())
            .expect("first materialization");
        fs::remove_file(&resolved.sandbox_path).expect("sidecar cleanup");
        let retried = state
            .materialize_artifact(&owner, &job, resolved)
            .expect("retry from published record");
        assert_eq!(retried, first);
        assert!(
            first
                .access_url
                .as_deref()
                .is_some_and(|url| url.starts_with("yichen-asset://localhost/"))
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn concurrent_terminal_polls_share_one_artifact_and_access_token() {
        use std::sync::Barrier;

        let (root, state, owner) = fixture();
        let job = LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        };
        let resolved = resolved_output(&state, &owner);
        let barrier = Arc::new(Barrier::new(3));
        let workers = (0..2)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                let state = state.clone();
                let owner = owner.clone();
                let job = job.clone();
                let resolved = resolved.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    state.materialize_artifact(&owner, &job, resolved)
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let artifacts = workers
            .into_iter()
            .map(|worker| worker.join().expect("worker").expect("materialization"))
            .collect::<Vec<_>>();
        assert_eq!(artifacts[0], artifacts[1]);
        assert_eq!(state.records.lock().expect("records").outputs.len(), 1);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn uncertain_submit_pin_survives_public_lease_and_retry_until_terminal() {
        let (root, state, owner) = fixture();
        let now = current_time_ms().expect("clock");
        let (binding, path) = insert_input(&state, &owner, now + 60_000);
        let job = LlmToolboxJobRef {
            job_id: "internal-job-1".to_owned(),
            step_id: "internal-step-1".to_owned(),
        };
        let request = LlmToolboxSubmitRequest {
            job_id: "external-job-1".to_owned(),
            step_id: "external-step-1".to_owned(),
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            operation: yichen_contracts::LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
            input: serde_json::json!({
                "messages": [{
                    "role": "user",
                    "content": [{"type": "asset_ref", "asset_id": "input-1"}]
                }],
                "asset_bindings": [binding]
            }),
            parameters: serde_json::json!({}),
        };
        state
            .resolve_submit_request(&owner, &job, &request)
            .expect("first submit pins input");
        let reconciliation = state
            .begin_terminal_reconciliation(&owner, &job)
            .expect("reconciler registry")
            .expect("first job starts one reconciler");
        assert!(
            state
                .begin_terminal_reconciliation(&owner, &job)
                .expect("deduplicated reconciler")
                .is_none(),
            "the same job cannot start a second background poller"
        );

        let mut expired_request = request.clone();
        let expired_handle = {
            let mut records = state.records.lock().expect("records");
            let record = records
                .inputs
                .get_mut("wai-v1-test-input")
                .expect("input record");
            record.handle.expires_at_unix_ms = 1;
            record.handle.clone()
        };
        expired_request.input["asset_bindings"][0]["handle"] =
            serde_json::to_value(expired_handle).expect("handle");
        state
            .purge_expired(u64::MAX)
            .expect("arbitrarily late pinned purge");
        assert!(
            path.exists(),
            "pending jobs retain immutable inputs without a queue-time TTL"
        );
        state
            .resolve_submit_request(&owner, &job, &expired_request)
            .expect("same deterministic job can retry after a lost response");

        let pending = LlmToolboxPollResult {
            job_id: job.job_id.clone(),
            step_id: job.step_id.clone(),
            state: LlmToolboxPollState::Pending,
            output: None,
            error: None,
            provider_interrupted: None,
            resources_released: None,
            cancellation_diagnostic: None,
        };
        state
            .release_terminal_job_inputs(&owner, &job, &pending)
            .expect("pending cancel");
        assert_eq!(state.records.lock().expect("records").job_inputs.len(), 1);
        assert!(!reconciliation.load(Ordering::Acquire));

        let terminal = LlmToolboxPollResult {
            state: LlmToolboxPollState::Cancelled,
            ..pending
        };
        state
            .release_terminal_job_inputs(&owner, &job, &terminal)
            .expect("terminal cancel");
        assert!(reconciliation.load(Ordering::Acquire));
        assert!(
            state
                .records
                .lock()
                .expect("records")
                .reconciliations
                .is_empty()
        );
        state.purge_expired(u64::MAX).expect("released purge");
        assert!(!path.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn component_provider_input_requires_the_exact_pinned_job_and_metadata() {
        let (root, state, owner) = fixture();
        let now = current_time_ms().expect("clock");
        let (binding, _) = insert_input(&state, &owner, now + 60_000);
        let job = LlmToolboxJobRef {
            job_id: "component-task-stable".to_owned(),
            step_id: "task-inputs".to_owned(),
        };
        state
            .resolve_run_asset_bindings(&owner, &job, std::slice::from_ref(&binding))
            .expect("submission pins the component input");
        let public_ref = format!("asset:{}", binding.handle.handle_id);
        let receipt = state
            .resolve_component_task_input(
                &owner,
                &job,
                &public_ref,
                ExpectedAssetMetadata {
                    kind: "file",
                    media_type: &binding.handle.mime_type,
                    size_bytes: binding.handle.size_bytes,
                    sha256: &binding.handle.sha256,
                    display_name: Some(&binding.handle.display_name),
                },
            )
            .expect("exact pinned input resolves");
        assert_eq!(receipt["public_ref"], public_ref);
        assert_eq!(receipt["kind"], "file");
        assert!(Path::new(receipt["source_path"].as_str().expect("private path")).is_file());

        let other_job = LlmToolboxJobRef {
            job_id: "component-task-other".to_owned(),
            step_id: "task-inputs".to_owned(),
        };
        assert!(matches!(
            state.resolve_component_task_input(
                &owner,
                &other_job,
                &public_ref,
                ExpectedAssetMetadata {
                    kind: "file",
                    media_type: &binding.handle.mime_type,
                    size_bytes: binding.handle.size_bytes,
                    sha256: &binding.handle.sha256,
                    display_name: None,
                },
            ),
            Err("llm.workbench.component_input_not_bound")
        ));
        assert!(matches!(
            state.resolve_component_task_input(
                &owner,
                &job,
                &public_ref,
                ExpectedAssetMetadata {
                    kind: "image",
                    media_type: &binding.handle.mime_type,
                    size_bytes: binding.handle.size_bytes,
                    sha256: &binding.handle.sha256,
                    display_name: None,
                },
            ),
            Err("llm.workbench.component_input_metadata_mismatch")
        ));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn expired_artifact_record_and_file_are_purged() {
        let (root, state, owner) = fixture();
        let job = LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        };
        let artifact = state
            .materialize_artifact(&owner, &job, resolved_output(&state, &owner))
            .expect("materialization");
        let record = state
            .records
            .lock()
            .expect("records")
            .outputs
            .get(&artifact.handle_id)
            .cloned()
            .expect("published record");
        assert!(record.sandbox_path.is_file());
        state.purge_expired(u64::MAX).expect("purge");
        assert!(!record.sandbox_path.exists());
        assert!(
            !state
                .records
                .lock()
                .expect("records")
                .outputs
                .contains_key(&artifact.handle_id)
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn startup_revokes_previous_process_inputs_and_published_assets() {
        let root = std::env::temp_dir().join(format!(
            "yichen-workbench-assets-sweep-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("root");
        let executable = root.join("yichen.exe");
        fs::write(&executable, b"test").expect("executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.join("data"))).expect("data root");
        let stale_input = layout
            .directory(DataDirectory::LlmWorkbenchSidecar)
            .join("person-1/assets/inputs/stale.asset");
        let stale_published = layout
            .directory(DataDirectory::System)
            .join("workbench-assets/person-1/stale.asset");
        fs::create_dir_all(stale_input.parent().expect("input parent")).expect("input root");
        fs::create_dir_all(stale_published.parent().expect("published parent"))
            .expect("published root");
        fs::write(&stale_input, b"stale").expect("stale input");
        fs::write(&stale_published, b"stale").expect("stale published");

        let _state =
            DesktopWorkbenchAssetState::new(layout, Arc::new(ControlledFileRegistry::default()))
                .expect("asset state");
        assert!(!stale_input.exists());
        assert!(!stale_published.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn beichen_target_is_workspace_scoped_and_revision_guarded() {
        let (root, state, _owner) = fixture();
        let target = root.join("managed-target.txt");
        fs::write(&target, b"before").expect("target");
        let now = current_time_ms().expect("clock");
        let scope = FileAccessScope::new("person-1".to_owned(), Some("workspace-1".to_owned()))
            .expect("scope");
        let reference = state
            .files
            .register_user_save_target(scope, &target, now, u64::MAX)
            .expect("managed target");
        let initial_sha = hash_file(&target, 6).expect("initial hash");

        let read = state
            .read_beichen_file_target("person-1", "workspace-1", &reference.reference_id, 0, 64)
            .expect("read target");
        assert_eq!(read.get("content"), Some(&serde_json::json!("before")));
        assert_eq!(
            state.write_beichen_file_target(
                "person-1",
                "workspace-1",
                &reference.reference_id,
                &"0".repeat(64),
                "must-not-write",
            ),
            Err("beichen.workbench.target_revision_conflict")
        );
        assert_eq!(fs::read_to_string(&target).expect("unchanged"), "before");
        assert_eq!(
            state.validate_beichen_file_target(
                "person-1",
                "another-workspace",
                &reference.reference_id,
                FileReferenceCapability::Write,
            ),
            Err("beichen.workbench.target_unavailable")
        );

        let written = state
            .write_beichen_file_target(
                "person-1",
                "workspace-1",
                &reference.reference_id,
                &initial_sha,
                "after",
            )
            .expect("write target");
        assert_eq!(written.get("applied"), Some(&serde_json::json!(true)));
        assert_eq!(fs::read_to_string(&target).expect("written"), "after");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn beichen_text_input_survives_asset_state_restart_and_preserves_utf8_boundaries() {
        let (root, state, _owner) = fixture();
        let source = root.join("input.txt");
        fs::write(&source, "北辰A").expect("input");
        let reference = state
            .files
            .register_user_selection(
                FileAccessScope::new("person-1".to_owned(), None).expect("scope"),
                &source,
                current_time_ms().expect("clock"),
                u64::MAX,
            )
            .expect("reference");
        let owner = AuthorizedWorkbenchCallerScope::module_instance(
            "person-1",
            "module.llm_workbench",
            "workspace-1",
            "beichen-primary",
        )
        .expect("owner");
        let call_id = format!("call_{}", "a".repeat(32));
        let prepared = state
            .prepare_beichen_task_input(
                &owner,
                &call_id,
                "file:beichen-test-01",
                "task_file",
                "task-file-01",
                &reference.reference_id,
            )
            .expect("prepare");
        let restarted =
            DesktopWorkbenchAssetState::new(state.data_root.clone(), Arc::clone(&state.files))
                .expect("restart");
        let first = restarted
            .read_beichen_task_input(&owner, &call_id, &prepared, 0, 1)
            .expect("utf8 chunk");
        assert_eq!(first.get("content"), Some(&serde_json::json!("北")));
        assert_eq!(first.get("next_offset"), Some(&serde_json::json!(3)));
        restarted
            .release_beichen_task_inputs(&owner, &call_id)
            .expect("release");
        assert_eq!(
            restarted.read_beichen_task_input(&owner, &call_id, &prepared, 0, 4),
            Err("beichen.workbench.input_unavailable")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn beichen_media_input_is_frozen_and_resolved_only_by_exact_binding() {
        let (root, state, _owner) = fixture();
        let source = root.join("input.png");
        fs::write(&source, b"\x89PNG\r\n\x1a\nimage").expect("input");
        let reference = state
            .files
            .register_user_selection(
                FileAccessScope::new("person-1".to_owned(), None).expect("scope"),
                &source,
                current_time_ms().expect("clock"),
                u64::MAX,
            )
            .expect("reference");
        let owner = AuthorizedWorkbenchCallerScope::module_instance(
            "person-1",
            "module.llm_workbench",
            "workspace-1",
            "beichen-primary",
        )
        .expect("owner");
        let call_id = format!("call_{}", "b".repeat(32));
        let prepared = state
            .prepare_beichen_task_input(
                &owner,
                &call_id,
                "asset:beichen-test-01",
                "asset",
                "asset-01",
                &reference.reference_id,
            )
            .expect("prepare");

        let resolved = state
            .resolve_beichen_task_input(
                &owner,
                &call_id,
                &prepared,
                ExpectedAssetMetadata {
                    kind: "image",
                    media_type: "image/png",
                    size_bytes: prepared.size_bytes,
                    sha256: &prepared.sha256,
                    display_name: None,
                },
            )
            .expect("resolve");
        assert_eq!(
            resolved
                .get("public_ref")
                .and_then(serde_json::Value::as_str),
            Some(prepared.public_ref.as_str())
        );
        assert!(
            resolved
                .get("source_path")
                .and_then(serde_json::Value::as_str)
                .is_some()
        );
        assert_eq!(
            state.resolve_beichen_task_input(
                &owner,
                &call_id,
                &prepared,
                ExpectedAssetMetadata {
                    kind: "video",
                    media_type: "image/png",
                    size_bytes: prepared.size_bytes,
                    sha256: &prepared.sha256,
                    display_name: None,
                },
            ),
            Err("beichen.workbench.input_binding_mismatch")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn byte_ranges_cover_video_seek_shapes() {
        assert_eq!(plan_byte_range(None, 10), Ok((0, 9, false)));
        assert_eq!(plan_byte_range(Some("bytes=2-5"), 10), Ok((2, 5, true)));
        assert_eq!(plan_byte_range(Some("bytes=6-"), 10), Ok((6, 9, true)));
        assert_eq!(plan_byte_range(Some("bytes=-3"), 10), Ok((7, 9, true)));
        assert!(plan_byte_range(Some("bytes=10-"), 10).is_err());
        assert!(plan_byte_range(Some("bytes=1-2,4-5"), 10).is_err());
        let total = MAX_ASSET_RANGE_RESPONSE_BYTES * 3;
        assert_eq!(
            plan_byte_range(Some("bytes=0-"), total),
            Ok((0, MAX_ASSET_RANGE_RESPONSE_BYTES - 1, true))
        );
        let suffix = format!("bytes=-{}", MAX_ASSET_RANGE_RESPONSE_BYTES * 2);
        assert_eq!(
            plan_byte_range(Some(&suffix), total),
            Ok((total - MAX_ASSET_RANGE_RESPONSE_BYTES, total - 1, true))
        );
    }
}
