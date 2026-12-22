use std::{collections::{BTreeMap, BTreeSet, VecDeque}, ffi::OsStr, path::{Path, PathBuf},
    sync::{Arc, Mutex, TryLockError, Weak, atomic::{AtomicBool, Ordering}}};

use sha2::{Digest, Sha256};
use yichen_contracts::*;
use yichen_interconnect::client::{ClientError, random_hex, unix_time_ms};
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use crate::{component_projection::PortLease, native_files::NativeFiles};
use crate::native_files::BulkPermit;
use crate::native_files::platform::{self, NativeError, ObjectSnapshot, RemoteDirectory, RemoteFile, validate_new_name};
use yichen_files::local_save::{LocalSaveOutcome, LocalSaveTarget};
#[cfg(not(windows))]
use yichen_files::local_save::save_bytes;
#[cfg(windows)]
use yichen_files::local_save::{LocalOverwriteGate, LocalOverwriteStep, LocalSaveOwner, LocalSaveReadback};

const SELECTION_TTL_MS: u64 = 600_000;
const ENUMERATED_TTL_MS: u64 = 86_400_000;
const MAX_ACTIVE_REFERENCES: usize = 4_096;
const MAX_SCAN_ITEMS: usize = 20_000;

/// Only a trusted Rust system dialog implements this port. Its return values
/// are never supplied by a renderer or deserialized from a remote request.
pub(crate) trait NativeFileDialogs {
    fn select(&mut self, request: &SystemFilePickerRequest) -> Result<Option<Vec<PathBuf>>, &'static str>;
    fn save(&mut self, request: &super::LocalSaveRequest) -> Result<Option<PathBuf>, &'static str>;

    #[cfg(windows)]
    fn local_recovery_base(&self) -> Result<PathBuf, &'static str> { Err("file_picker.native_unavailable") }

    #[cfg(windows)]
    fn confirm_overwrite(&mut self, _path: &Path) -> bool { false }

    #[cfg(windows)]
    fn show_overwrite_readback(&mut self, _readback: &LocalSaveReadback) {}
}

struct Entry {
    live: AtomicBool,
    state: Mutex<Reference>,
}

struct Reference {
    expires_at: u64,
    display_name: String,
    value: HeldReference,
    upload: Option<super::upload::UploadIntent>,
}

enum HeldReference {
    File(LocalFileSource),
    Directory { directory: RemoteDirectory, snapshot: ObjectSnapshot, recursive: bool },
}

#[derive(Clone)]
pub(crate) struct LocalFileSource {
    file: Arc<Mutex<RemoteFile>>,
    snapshot: ObjectSnapshot,
    object: TransferObjectRef,
}

impl LocalFileSource {
    fn from_held(file: RemoteFile) -> Result<Self, ClientError> {
        let snapshot = file.snapshot().map_err(native_error)?;
        if snapshot.directory { return Err("file_picker.reference_invalid".into()); }
        let revision = serde_json::to_vec(&(entity_key(snapshot)?, snapshot.length,
            snapshot.last_write_time, snapshot.change_time, snapshot.attributes)).map_err(|_| "file_picker.reference_invalid")?;
        let object = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: random_hex::<32>()?,
            version: format!("{:x}", Sha256::digest(revision)), binding_generation: 1 };
        object.validate().map_err(|_| "file_picker.reference_invalid")?;
        Ok(Self { file: Arc::new(Mutex::new(file)), snapshot, object })
    }

    fn unchanged(&self) -> Result<(), CoreError> {
        if self.file.lock().map_err(|_| CoreError::SourceUnavailable)?
            .snapshot().map_err(|_| CoreError::SourceUnavailable)? != self.snapshot { return Err(CoreError::Conflict); }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct HeldMediaFile {
    port: Weak<PortLease>,
    source: LocalFileSource,
    display_name: String,
}

impl HeldMediaFile {
    pub(crate) fn size_bytes(&self) -> u64 { self.source.snapshot.length }
    pub(crate) fn display_name(&self) -> &str { &self.display_name }
    pub(crate) fn validate(&self) -> Result<(), ClientError> {
        let port = self.port.upgrade().ok_or("remote.request_context_changed")?;
        ComponentFileAssets::current(&port)?;
        self.source.unchanged().map_err(core_error)?;
        ComponentFileAssets::current(&port)
    }
    pub(crate) fn read_range(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, ClientError> {
        if length == 0 || length > 1_048_576 || offset > self.size_bytes()
            || u64::from(length) > self.size_bytes() - offset
        {
            return Err("file_picker.read_invalid".into());
        }
        let port = self.port.upgrade().ok_or("remote.request_context_changed")?;
        ComponentFileAssets::current(&port)?;
        let bytes = self.source.read_chunk(&self.source.object.clone(), offset, length).map_err(core_error)?;
        ComponentFileAssets::current(&port)?;
        Ok(bytes)
    }
}

impl TransferSource for LocalFileSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.unchanged()?;
        Ok(SourceSnapshot { object: self.object.clone(), total_bytes: self.snapshot.length })
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        if object != &self.object || length > 1_048_576 { return Err(CoreError::Conflict); }
        let mut file = self.file.lock().map_err(|_| CoreError::SourceUnavailable)?;
        if file.snapshot().map_err(|_| CoreError::SourceUnavailable)? != self.snapshot { return Err(CoreError::Conflict); }
        let bytes = file.read_range(self.snapshot, offset, length).map_err(|_| CoreError::SourceUnavailable)?;
        if file.snapshot().map_err(|_| CoreError::SourceUnavailable)? != self.snapshot { return Err(CoreError::Conflict); }
        Ok(bytes)
    }
}

#[derive(Default)]
pub(crate) struct ComponentFileAssets {
    references: Mutex<BTreeMap<String, Arc<Entry>>>,
    save: Mutex<Option<LocalSave>>,
    saving: AtomicBool,
}

struct LocalSave {
    id: String,
    state: LocalSaveState,
}

type LocalSaveResult = Result<SystemSaveFileResult, &'static str>;

enum LocalSaveState {
    Pending(PendingLocalSave),
    Finishing,
    Finished(LocalSaveResult),
}

struct PendingLocalSave {
    target: LocalSaveTarget,
    #[cfg(windows)]
    recovery: Option<LocalSaveOwner>,
    size_bytes: u32,
    bytes: Vec<u8>,
    _bulk: BulkPermit,
}

enum LocalSaveFinish {
    Publish(PendingLocalSave),
    Recorded(LocalSaveResult),
}

impl LocalSave {
    fn is_busy(&self) -> bool { !matches!(&self.state, LocalSaveState::Finished(_)) }
}

impl PendingLocalSave {
    fn publish(self, #[cfg(windows)] operation: &str, #[cfg(windows)] gate: &mut dyn LocalOverwriteGate) -> LocalSaveResult {
        #[cfg(windows)]
        let outcome = if let Some(owner) = &self.recovery {
            self.target.overwrite_with(owner, operation, u64::from(self.size_bytes),
                |stage| stage.write_all(&self.bytes), gate)
                .unwrap_or(LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed))
        } else {
            self.target.save_new_bytes(&self.bytes, gate)
        };
        #[cfg(not(windows))]
        let outcome = save_bytes(&self.target, &self.bytes, platform::move_no_replace);
        match outcome {
            LocalSaveOutcome::Saved { .. } => Ok(SystemSaveFileResult { status: SystemSaveFileStatus::Saved,
                display_name: Some(self.target.display_name().into()), size_bytes: Some(self.size_bytes), failure: None,
                message_key: "system_file_picker.save_file.saved".into() }),
            LocalSaveOutcome::Failed(failure) => Ok(failed_save(failure)),
            LocalSaveOutcome::EffectUncertain => Err("file_picker.effect_uncertain"),
        }
    }
}

#[cfg(windows)]
struct ThinSaveGate<'a>(&'a PortLease);

#[cfg(windows)]
impl LocalOverwriteGate for ThinSaveGate<'_> {
    fn run(&mut self, _: Option<LocalOverwriteStep>, effect: &mut dyn FnMut() -> Result<(), NativeError>)
        -> Result<(), NativeError>
    {
        self.0.try_with_local_save_effect(effect).map_err(|_| NativeError::AccessDenied)?
    }
}

impl ComponentFileAssets {
    pub(crate) fn local_bound_tool_ids(&self) -> &'static [&'static str] {
        if platform::local_save_ready() {
            yichen_standard_tools::component_local_file_tool_ids()
        } else {
            &[
                yichen_standard_tools::SYSTEM_FILE_PICKER_TOOL_ID,
                yichen_standard_tools::SYSTEM_FILE_PICKER_ENUMERATE_TOOL_ID,
                yichen_standard_tools::SYSTEM_FILE_PICKER_READ_TOOL_ID,
                yichen_standard_tools::SYSTEM_FILE_PICKER_RELEASE_TOOL_ID,
                yichen_standard_tools::SYSTEM_FILE_PICKER_RENEW_TOOL_ID,
            ]
        }
    }

    fn current(port: &PortLease) -> Result<(), ClientError> {
        if !port.is_current() { return Err("remote.request_context_changed".into()); }
        Ok(())
    }

    pub(crate) fn retire(&self) {
        if let Ok(mut entries) = self.references.try_lock() {
            for entry in entries.values() { entry.live.store(false, Ordering::Release); }
            entries.clear();
        }
        if let Ok(mut save) = self.save.try_lock() { save.take(); }
    }

    fn lookup(&self, reference: &str) -> Result<Arc<Entry>, ClientError> {
        valid_id(reference)?;
        let entry = self.references.lock().map_err(|_| "file_picker.state_unavailable")?
            .get(reference).cloned().ok_or("file_picker.reference_invalid")?;
        if !entry.live.load(Ordering::Acquire) { return Err("file_picker.reference_invalid".into()); }
        Ok(entry)
    }

    fn publish(&self, staged: Vec<(String, Reference)>, now: u64) -> Result<(), ClientError> {
        let mut entries = self.references.lock().map_err(|_| "file_picker.state_unavailable")?;
        entries.retain(|_, entry| {
            let keep = entry.live.load(Ordering::Acquire) && match entry.state.try_lock() {
                Ok(state) => state.expires_at > now,
                Err(TryLockError::WouldBlock) => true,
                Err(TryLockError::Poisoned(_)) => false,
            };
            if !keep { entry.live.store(false, Ordering::Release); }
            keep
        });
        if entries.len().saturating_add(staged.len()) > MAX_ACTIVE_REFERENCES { return Err("file_picker.capacity_reached".into()); }
        if staged.iter().any(|(id, _)| entries.contains_key(id)) { return Err("file_picker.reference_invalid".into()); }
        for (id, state) in staged { entries.insert(id, Arc::new(Entry { live: AtomicBool::new(true), state: Mutex::new(state) })); }
        Ok(())
    }

    pub(crate) fn select(&self, port: &PortLease, native: &NativeFiles, request: SystemFilePickerRequest,
        dialogs: &mut dyn NativeFileDialogs) -> Result<SystemFilePickerSelection, ClientError> {
        request.validate().map_err(|_| "file_picker.selection_invalid")?;
        Self::current(port)?;
        let (client, _, _) = port.native_file_context();
        let _dialog = client.core.native_file_picker.begin()?;
        let Some(paths) = dialogs.select(&request)? else {
            Self::current(port)?;
            return Ok(SystemFilePickerSelection { request_id: request.request_id, status: SystemFilePickerSelectionStatus::Cancelled,
                selection_id: None, items: vec![], expires_at_unix_ms: None });
        };
        Self::current(port)?;
        if paths.is_empty() || paths.len() > if request.multiple { SYSTEM_FILE_PICKER_MAX_ITEMS } else { 1 } {
            return Err("file_picker.selection_invalid".into());
        }
        let now = unix_time_ms()?;
        let expires_at = now.checked_add(SELECTION_TTL_MS).ok_or("file_picker.time_invalid")?;
        let mut staged = Vec::with_capacity(paths.len());
        let mut items = Vec::with_capacity(paths.len());
        let mut entities = BTreeSet::new();
        for path in paths {
            let display_name = display_name(&path)?;
            let value = match request.mode {
                SystemFilePickerMode::Directories => {
                    let directory = native.open_selected_directory(&path).map_err(native_error)?;
                    let snapshot = directory.snapshot().map_err(native_error)?;
                    if !snapshot.directory { return Err("file_picker.selection_invalid".into()); }
                    HeldReference::Directory { directory, snapshot, recursive: request.recursive }
                }
                SystemFilePickerMode::Files => {
                    if !accepts_filter(&request, &display_name) { return Err("file_picker.selection_invalid".into()); }
                    let file = platform::open_selected_file(native, &path).map_err(native_error)?;
                    HeldReference::File(LocalFileSource::from_held(file)?)
                }
            };
            let (snapshot, kind, size_bytes) = match &value {
                HeldReference::File(source) => (source.snapshot, SystemFilePickerItemKind::File, Some(source.snapshot.length)),
                HeldReference::Directory { snapshot, .. } => (*snapshot, SystemFilePickerItemKind::Directory, None),
            };
            if !entities.insert(entity_key(snapshot)?) { return Err("file_picker.selection_invalid".into()); }
            let item_ref = random_hex::<24>()?;
            items.push(SystemFilePickerItem { item_ref: item_ref.clone(), display_name: display_name.clone(), kind, size_bytes });
            staged.push((item_ref, Reference { expires_at, display_name, value, upload: None }));
        }
        Self::current(port)?;
        let result = SystemFilePickerSelection { request_id: request.request_id, status: SystemFilePickerSelectionStatus::Selected,
            selection_id: Some(random_hex::<24>()?), items, expires_at_unix_ms: Some(expires_at) };
        result.validate().map_err(|_| "file_picker.selection_invalid")?;
        self.publish(staged, now)?;
        Self::current(port)?;
        Ok(result)
    }

    pub(crate) fn read(&self, port: &PortLease, reference: &str, offset: u64, max_bytes: u32) -> Result<FileReadChunk, ClientError> {
        if max_bytes == 0 || max_bytes > 1_048_576 { return Err("file_picker.read_invalid".into()); }
        Self::current(port)?;
        let entry = self.lookup(reference)?;
        let mut state = entry.state.lock().map_err(|_| "file_picker.state_unavailable")?;
        if state.expires_at <= unix_time_ms()? { return Err("file_picker.reference_expired".into()); }
        let HeldReference::File(source) = &mut state.value else { return Err("file_picker.reference_invalid".into()); };
        if offset > source.snapshot.length { return Err("file_picker.read_invalid".into()); }
        let length = u32::try_from((source.snapshot.length - offset).min(u64::from(max_bytes))).map_err(|_| "file_picker.read_invalid")?;
        let bytes = if length == 0 { source.unchanged().map_err(core_error)?; vec![] }
            else { source.read_chunk(&source.object.clone(), offset, length).map_err(core_error)? };
        Self::current(port)?;
        if !entry.live.load(Ordering::Acquire) { return Err("file_picker.reference_invalid".into()); }
        Ok(FileReadChunk { reference_id: reference.into(), offset, end_of_file: offset + u64::from(length) == source.snapshot.length, bytes })
    }

    pub(crate) fn media_file(&self, port: Arc<PortLease>, reference: &str) -> Result<HeldMediaFile, ClientError> {
        Self::current(&port)?;
        let entry = self.lookup(reference)?;
        let state = entry.state.lock().map_err(|_| "file_picker.state_unavailable")?;
        if state.expires_at <= unix_time_ms()? || !entry.live.load(Ordering::Acquire) {
            return Err("file_picker.reference_expired".into());
        }
        let HeldReference::File(source) = &state.value else { return Err("file_picker.reference_invalid".into()); };
        let file = HeldMediaFile { port: Arc::downgrade(&port), source: source.clone(), display_name: state.display_name.clone() };
        file.validate()?;
        Ok(file)
    }

    pub(crate) fn enumerate(&self, port: &PortLease, reference: &str, recursive: bool,
        extensions: Vec<String>, max_items: u16) -> Result<SystemFilePickerEnumerateResult, ClientError> {
        let request = SystemFilePickerEnumerateRequest { component_scope: Some(SystemFilePickerComponentScope {
            component_id: port.instance.component_id.clone(), instance_id: port.instance.instance_id.clone() }),
            directory_ref: reference.into(), recursive, extensions: extensions.clone(), max_items };
        request.validate().map_err(|_| "file_picker.enumeration_invalid")?;
        Self::current(port)?;
        let entry = self.lookup(reference)?;
        let state = entry.state.lock().map_err(|_| "file_picker.state_unavailable")?;
        if state.expires_at <= unix_time_ms()? { return Err("file_picker.reference_expired".into()); }
        let HeldReference::Directory { directory, snapshot, recursive: allowed_recursive } = &state.value
            else { return Err("file_picker.reference_invalid".into()); };
        if recursive && !allowed_recursive { return Err("file_picker.reference_scope_mismatch".into()); }
        if directory.snapshot().map_err(native_error)? != *snapshot { return Err("file_picker.selected_file_changed".into()); }
        let directory = directory.clone();
        drop(state);
        let now = unix_time_ms()?;
        let expires_at = now.checked_add(ENUMERATED_TTL_MS).ok_or("file_picker.time_invalid")?;
        let mut queue = VecDeque::from([(directory, String::new(), 0u8)]);
        let mut visited = BTreeSet::new();
        let mut scan = 0usize;
        let mut staged = vec![];
        let mut items = vec![];
        let mut truncated = false;
        'scan: while let Some((directory, prefix, depth)) = queue.pop_front() {
            Self::current(port)?;
            let before = directory.snapshot().map_err(native_error)?;
            if !visited.insert(entity_key(before)?) { continue; }
            let mut skip = 0;
            loop {
                let (names, more) = directory.list_page(skip, 128).map_err(native_error)?;
                if names.is_empty() && more { return Err("file_picker.enumeration_invalid".into()); }
                skip += names.len();
                let metadata = directory.metadata_batch(&names).map_err(native_error)?;
                for (name, snapshot) in names.into_iter().zip(metadata) {
                    scan += 1;
                    if scan > MAX_SCAN_ITEMS {
                        if directory.snapshot().map_err(native_error)? != before { return Err("file_picker.selected_file_changed".into()); }
                        truncated = true; break 'scan;
                    }
                    let Ok(snapshot) = snapshot else { continue; };
                    let Some(display_name) = name.to_str().filter(|name| validate_new_name(name).is_ok() && !name.contains('\\')) else { continue; };
                    let relative = if prefix.is_empty() { display_name.to_owned() } else { format!("{prefix}/{display_name}") };
                    if snapshot.directory {
                        if recursive && depth < SYSTEM_FILE_PICKER_MAX_ENUMERATION_DEPTH {
                            let child = directory.open_directory(&name).map_err(native_error)?;
                            if entity_key(child.snapshot().map_err(native_error)?)? != entity_key(snapshot)? {
                                return Err("file_picker.selected_file_changed".into());
                            }
                            queue.push_back((child, relative, depth + 1));
                        } else if recursive { truncated = true; }
                        continue;
                    }
                    if !extension(display_name).is_some_and(|extension| extensions.iter().any(|expected| expected.eq_ignore_ascii_case(extension))) { continue; }
                    if items.len() >= usize::from(max_items) {
                        if directory.snapshot().map_err(native_error)? != before { return Err("file_picker.selected_file_changed".into()); }
                        truncated = true; break 'scan;
                    }
                    let file = directory.open_file(&name, false).map_err(native_error)?;
                    let source = LocalFileSource::from_held(file)?;
                    if source.snapshot != snapshot { return Err("file_picker.selected_file_changed".into()); }
                    let item_ref = random_hex::<24>()?;
                    items.push(SystemFilePickerEnumeratedItem { item_ref: item_ref.clone(), display_name: display_name.into(),
                        kind: SystemFilePickerItemKind::File, relative_display_path: relative, size_bytes: snapshot.length });
                    staged.push((item_ref, Reference { expires_at, display_name: display_name.into(), value: HeldReference::File(source), upload: None }));
                }
                if !more { break; }
            }
            if directory.snapshot().map_err(native_error)? != before { return Err("file_picker.selected_file_changed".into()); }
        }
        Self::current(port)?;
        if !entry.live.load(Ordering::Acquire) { return Err("file_picker.reference_invalid".into()); }
        let result = SystemFilePickerEnumerateResult { directory_ref: reference.into(), items, truncated };
        result.validate().map_err(|_| "file_picker.enumeration_invalid")?;
        self.publish(staged, now)?;
        Self::current(port)?;
        Ok(result)
    }

    pub(crate) fn release(&self, port: &PortLease, references: Vec<String>) -> Result<SystemFilePickerReleaseResult, ClientError> {
        validate_batch(&references)?;
        Self::current(port)?;
        let mut entries = self.references.lock().map_err(|_| "file_picker.state_unavailable")?;
        let mut released_item_refs = vec![];
        for reference in references {
            if let Some(entry) = entries.remove(&reference) {
                entry.live.store(false, Ordering::Release);
                released_item_refs.push(reference);
            }
        }
        drop(entries);
        Self::current(port)?;
        Ok(SystemFilePickerReleaseResult { released_item_refs })
    }

    pub(crate) fn renew(&self, port: &PortLease, references: Vec<String>) -> Result<SystemFilePickerRenewResult, ClientError> {
        validate_batch(&references)?;
        Self::current(port)?;
        let now = unix_time_ms()?;
        let expires_at_unix_ms = now.checked_add(ENUMERATED_TTL_MS).ok_or("file_picker.time_invalid")?;
        let mut renewed_item_refs = vec![];
        for reference in references {
            let Ok(entry) = self.lookup(&reference) else { continue; };
            let mut state = entry.state.lock().map_err(|_| "file_picker.state_unavailable")?;
            if state.expires_at <= now || !entry.live.load(Ordering::Acquire) { continue; }
            state.expires_at = expires_at_unix_ms;
            renewed_item_refs.push(reference);
        }
        Self::current(port)?;
        Ok(SystemFilePickerRenewResult { renewed_item_refs, expires_at_unix_ms })
    }

    pub(crate) fn save_begin(&self, port: &PortLease, request: super::LocalSaveRequest,
        dialogs: &mut dyn NativeFileDialogs) -> Result<super::LocalSaveBegin, ClientError> {
        if !platform::local_save_ready() { return Err("client.native_files_unsupported".into()); }
        request.validate()?;
        Self::current(port)?;
        // The original two-bulk budget bounds all active <=32 MiB buffers.
        // Admission precedes both the system dialog and any body allocation.
        let (client, _, _) = port.native_file_context();
        let bulk = client.core.native_file_owner.begin_bulk()?;
        let _dialog = client.core.native_file_picker.begin()?;
        {
            let save = self.save.lock().map_err(|_| "file_picker.state_unavailable")?;
            if self.saving.load(Ordering::Acquire) || save.as_ref().is_some_and(LocalSave::is_busy) {
                return Err("remote.control_busy".into());
            }
        }
        let Some(path) = dialogs.save(&request)? else {
            Self::current(port)?;
            return Ok(cancelled_save_begin());
        };
        Self::current(port)?;
        let target = match LocalSaveTarget::from_native_dialog(path, &request.format) {
            Ok(target) => target,
            Err(failure) => return Ok(super::LocalSaveBegin { save_id: None, result: Some(failed_save(failure)) }),
        };
        #[cfg(windows)]
        let (target, recovery) = if target.requires_overwrite_confirmation() {
            let (_, scope, _) = port.native_file_context();
            let person = scope.material.identity.identity().person_id().as_str();
            let owner = LocalSaveOwner::bind(&dialogs.local_recovery_base()?, &scope.material.directory, person)
                .map_err(native_error)?;
            let Some(target) = confirm_existing_save(target, &owner, dialogs, || {
                port.try_current()?.then_some(()).ok_or("remote.request_context_changed".into())
            })? else {
                return Ok(cancelled_save_begin());
            };
            (target, Some(owner))
        } else {
            (target, None)
        };
        let id = random_hex::<24>()?;
        let mut save = self.save.lock().map_err(|_| "file_picker.state_unavailable")?;
        if self.saving.load(Ordering::Acquire) || save.as_ref().is_some_and(LocalSave::is_busy) {
            return Err("remote.control_busy".into());
        }
        *save = Some(LocalSave { id: id.clone(), state: LocalSaveState::Pending(PendingLocalSave {
            target,
            #[cfg(windows)]
            recovery,
            size_bytes: request.size_bytes, bytes: vec![], _bulk: bulk,
        }) });
        drop(save);
        Self::current(port)?;
        Ok(super::LocalSaveBegin { save_id: Some(id), result: None })
    }

    pub(crate) fn prepare_asset(&self, port: Arc<PortLease>, work: crate::state::NativeWork,
        asset_id: &str, reference: &str,
        finalize: impl FnOnce(&super::ComponentUploadCompletion) -> Result<LlmToolboxAssetBinding, ClientError>)
        -> Result<LlmToolboxAssetBinding, ClientError> {
        valid_id(asset_id)?;
        Self::current(&port)?;
        let (client, _, _) = port.native_file_context();
        let bulk = client.core.native_file_owner.begin_bulk()?;
        let entry = self.lookup(reference)?;
        let mut state = entry.state.lock().map_err(|_| "file_picker.state_unavailable")?;
        if state.expires_at <= unix_time_ms()? { return Err("file_picker.reference_expired".into()); }
        let Reference { value, display_name, upload, .. } = &mut *state;
        let HeldReference::File(source) = value else { return Err("file_picker.reference_invalid".into()); };
        let snapshot = source.describe().map_err(core_error)?;
        if let Some(original) = upload {
            if !matches!(&original.request().resource, TransferResourceRequest::ComponentAssetUpload {
                asset_id: original_asset, source: original_source, total_bytes, .. }
                if original_asset == asset_id && original_source == &snapshot.object && *total_bytes == snapshot.total_bytes) {
                return Err("transfer.conflict".into());
            }
        } else {
            *upload = Some(super::upload::UploadIntent::new(TransferEnqueueRequest {
                operation_id: random_hex::<24>()?, chunk_bytes: yichen_transfer::select_new_transfer_chunk_bytes(snapshot.total_bytes,
                    Default::default()).map_err(core_error)?, resource: TransferResourceRequest::ComponentAssetUpload {
                    component_id: port.instance.component_id.clone(), instance_id: port.instance.instance_id.clone(),
                    client_session_id: port.client_session_nonce().into(), asset_id: asset_id.into(), display_name: display_name.clone(),
                    source: snapshot.object, total_bytes: snapshot.total_bytes } })?);
        }
        // Only this original selected cap is locked. No registry or native
        // owner mutex spans network/worker IO or canonical receipt polling.
        let binding = super::upload::UploadDriver::new(port.clone(), work, bulk)
            .run(upload.as_mut().expect("reserved original upload"), source, finalize)?;
        port.check_captured_source().map_err(|_| ClientError::from("remote.mutation_effect_uncertain"))?;
        Ok(binding)
    }

    pub(crate) fn save_chunk(&self, port: &PortLease, id: &str, offset: u32, bytes: &[u8]) -> Result<(), ClientError> {
        if !platform::local_save_ready() { return Err("client.native_files_unsupported".into()); }
        valid_id(id)?;
        if bytes.is_empty() || bytes.len() > 32_768 { return Err("file_picker.save_invalid".into()); }
        Self::current(port)?;
        let mut save = self.save.lock().map_err(|_| "file_picker.state_unavailable")?;
        let save = save.as_mut().filter(|save| save.id == id).ok_or("file_picker.save_invalid")?;
        let LocalSaveState::Pending(save) = &mut save.state else { return Err("file_picker.save_invalid".into()); };
        if u64::from(offset) + bytes.len() as u64 > u64::from(save.size_bytes) {
            return Err("file_picker.save_invalid".into());
        }
        let offset = offset as usize;
        if offset < save.bytes.len() {
            if save.bytes.get(offset..offset + bytes.len()) != Some(bytes) { return Err("file_picker.save_conflict".into()); }
        } else if offset == save.bytes.len() { save.bytes.extend_from_slice(bytes); }
        else { return Err("file_picker.save_invalid".into()); }
        Self::current(port)
    }

    pub(crate) fn save_finish(&self, port: &PortLease, id: &str) -> Result<SystemSaveFileResult, ClientError> {
        if !platform::local_save_ready() { return Err("client.native_files_unsupported".into()); }
        valid_id(id)?;
        Self::current(port)?;
        self.saving.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "remote.control_busy")?;
        struct Finishing<'a>(&'a AtomicBool);
        impl Drop for Finishing<'_> { fn drop(&mut self) { self.0.store(false, Ordering::Release); } }
        let _finishing = Finishing(&self.saving);
        // No registry mutex spans the shared synchronous native transaction.
        let outcome = match self.claim_save_finish(id)? {
            LocalSaveFinish::Publish(pending) => pending.publish(
                #[cfg(windows)]
                &format!("thin-component/{id}"),
                #[cfg(windows)]
                &mut ThinSaveGate(port),
            ),
            LocalSaveFinish::Recorded(outcome) => return outcome.map_err(Into::into),
        };
        self.record_save_finish(id, outcome.clone())?;
        if Self::current(port).is_err() { return Err("file_picker.effect_uncertain".into()); }
        outcome.map_err(Into::into)
    }

    fn claim_save_finish(&self, id: &str) -> Result<LocalSaveFinish, &'static str> {
        let mut stored = self.save.lock().map_err(|_| "file_picker.state_unavailable")?;
        let save = stored.as_mut().filter(|save| save.id == id).ok_or("file_picker.save_invalid")?;
        match &save.state {
            LocalSaveState::Finished(outcome) => return Ok(LocalSaveFinish::Recorded(outcome.clone())),
            LocalSaveState::Pending(pending) if pending.bytes.len() == pending.size_bytes as usize => {}
            _ => return Err("file_picker.save_invalid"),
        }
        let LocalSaveState::Pending(pending) = std::mem::replace(&mut save.state, LocalSaveState::Finishing)
            else { unreachable!("only a complete pending save can be claimed") };
        Ok(LocalSaveFinish::Publish(pending))
    }

    fn record_save_finish(&self, id: &str, outcome: LocalSaveResult) -> Result<(), &'static str> {
        let mut stored = self.save.lock().map_err(|_| "file_picker.effect_uncertain")?;
        let save = stored.as_mut().filter(|save| save.id == id && matches!(&save.state, LocalSaveState::Finishing))
            .ok_or("file_picker.effect_uncertain")?;
        // Pending owns the target and bulk permit; the receipt cannot retain either or replay an effect.
        save.state = LocalSaveState::Finished(outcome);
        Ok(())
    }
}

#[cfg(windows)]
fn confirm_existing_save(mut target: LocalSaveTarget, owner: &LocalSaveOwner, dialogs: &mut dyn NativeFileDialogs,
    current: impl Fn() -> Result<(), ClientError>) -> Result<Option<LocalSaveTarget>, ClientError> {
    current()?;
    let prior = target.observe_prior_overwrite(owner).map_err(|_| "file_picker.effect_uncertain")?;
    current()?;
    if let Some(prior) = prior {
        dialogs.show_overwrite_readback(&prior);
        return Err("file_picker.effect_uncertain".into());
    }
    let confirmed = target.confirm_overwrite(owner, |path| dialogs.confirm_overwrite(path));
    current()?;
    Ok(confirmed.then_some(target))
}

fn cancelled_save_begin() -> super::LocalSaveBegin {
    super::LocalSaveBegin { save_id: None, result: Some(SystemSaveFileResult {
        status: SystemSaveFileStatus::Cancelled, display_name: None, size_bytes: None, failure: None,
        message_key: "system_file_picker.save_file.cancelled".into(),
    }) }
}

fn failed_save(failure: SystemSaveFileFailure) -> SystemSaveFileResult {
    SystemSaveFileResult { status: SystemSaveFileStatus::Failed, display_name: None, size_bytes: None,
        failure: Some(failure), message_key: "system_file_picker.save_file.failed".into() }
}

fn validate_batch(references: &[String]) -> Result<(), ClientError> {
    if references.is_empty() || references.len() > 1_000 || references.iter().collect::<BTreeSet<_>>().len() != references.len() {
        return Err("file_picker.reference_batch_invalid".into());
    }
    for reference in references { valid_id(reference)?; }
    Ok(())
}
fn valid_id(value: &str) -> Result<(), ClientError> {
    if value.is_empty() || value.len() > 128 || !value.bytes().all(|byte|
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')) { return Err("file_picker.reference_invalid".into()); }
    Ok(())
}
#[cfg(windows)]
fn entity_key(snapshot: ObjectSnapshot) -> Result<(u64, [u8; 16], i64), ClientError> {
    let (volume, id) = snapshot.identity.id128_parts().ok_or("file_picker.reference_invalid")?;
    if snapshot.creation_time <= 0 { return Err("file_picker.reference_invalid".into()); }
    Ok((volume, id, snapshot.creation_time))
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn entity_key(snapshot: ObjectSnapshot) -> Result<Vec<u8>, ClientError> {
    platform::entity_key(snapshot).map_err(native_error)
}
fn display_name(path: &Path) -> Result<String, ClientError> {
    let name = path.file_name().and_then(OsStr::to_str).ok_or("file_picker.selection_invalid")?;
    validate_new_name(name).map_err(native_error)?;
    Ok(name.into())
}
fn extension(name: &str) -> Option<&str> { name.rsplit_once('.').map(|(_, extension)| extension) }
fn accepts_filter(request: &SystemFilePickerRequest, name: &str) -> bool {
    request.filters.is_empty() || extension(name).is_some_and(|extension|
        request.filters.iter().any(|filter| filter.extensions.iter().any(|expected| expected.eq_ignore_ascii_case(extension))))
}
fn native_error(error: NativeError) -> ClientError {
    match error {
        NativeError::Conflict | NativeError::VersionConflict => "file_picker.selected_file_changed",
        NativeError::LimitExceeded => "file_picker.capacity_reached",
        NativeError::EffectUncertain => "file_picker.effect_uncertain",
        _ => "file_picker.native_unavailable",
    }.into()
}
fn core_error(error: CoreError) -> ClientError {
    match error {
        CoreError::Conflict => "file_picker.selected_file_changed",
        CoreError::Integrity => "transfer.integrity",
        _ => "file_picker.native_unavailable",
    }.into()
}

#[cfg(all(test, windows))]
mod tests {
    use std::fs;

    use super::*;
    use crate::native_files::NativeOwner;

    struct Permit;

    impl LocalOverwriteGate for Permit {
        fn run(&mut self, _: Option<LocalOverwriteStep>, effect: &mut dyn FnMut() -> Result<(), NativeError>)
            -> Result<(), NativeError> { effect() }
    }

    fn save_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("yichen-component-save-{}", random_hex::<16>().unwrap()));
        fs::create_dir(&root).expect("fixture root");
        root.canonicalize().expect("canonical fixture root")
    }

    fn select_save(files: &ComponentFileAssets, owner: &NativeOwner, id: &str, parent: &Path) {
        fs::create_dir(parent).unwrap();
        let target = LocalSaveTarget::from_native_dialog(parent.join("result.bin"), "bin").unwrap();
        *files.save.lock().unwrap() = Some(LocalSave {
            id: id.into(),
            state: LocalSaveState::Pending(PendingLocalSave {
                target,
                recovery: None,
                size_bytes: 4,
                bytes: b"save".to_vec(),
                _bulk: owner.begin_bulk().unwrap(),
            }),
        });
    }

    #[test]
    fn component_save_terminal_releases_parent_and_replays_outcome() {
        let root = save_root();
        for competing_leaf in [false, true] {
            let files = ComponentFileAssets::default();
            let owner = NativeOwner::default();
            let parent = root.join(format!("selected-{competing_leaf}"));
            let moved = parent.with_extension("moved");
            select_save(&files, &owner, "original", &parent);
            let _other_permit = owner.begin_bulk().unwrap();
            assert!(owner.begin_bulk().is_err(), "pending save owns part of the bulk budget");
            assert!(fs::rename(&parent, &moved).is_err(), "pending save pins its parent");
            if competing_leaf {
                fs::write(parent.join("result.bin"), b"peer").unwrap();
            }

            let LocalSaveFinish::Publish(pending) = files.claim_save_finish("original").unwrap() else {
                panic!("first finish must own the pending effect");
            };
            let outcome = pending.publish("original", &mut Permit);
            assert_eq!(outcome.as_ref().unwrap().status, if competing_leaf {
                SystemSaveFileStatus::Failed
            } else {
                SystemSaveFileStatus::Saved
            });
            files.record_save_finish("original", outcome.clone()).unwrap();
            let _released_permit = owner.begin_bulk().expect("receipt has no bulk permit");
            fs::rename(&parent, &moved).expect("active port's receipt must not pin the directory");
            let LocalSaveFinish::Recorded(repeated) = files.claim_save_finish("original").unwrap() else {
                panic!("receipt must not redispatch the effect");
            };
            assert_eq!(repeated, outcome);
            assert_eq!(fs::read(moved.join("result.bin")).unwrap(), if competing_leaf { b"peer" } else { b"save" });
            assert_eq!(fs::read_dir(&moved).unwrap().count(), 1);
        }
        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn component_save_late_finish_cannot_replace_other_slot_and_unknown_cannot_replay() {
        let root = save_root();
        let files = ComponentFileAssets::default();
        let owner = NativeOwner::default();
        let original_parent = root.join("original");
        select_save(&files, &owner, "original", &original_parent);
        let LocalSaveFinish::Publish(original) = files.claim_save_finish("original").unwrap() else {
            panic!("expected original pending save");
        };
        files.retire();
        drop(original);
        let unknown = Err("file_picker.effect_uncertain");
        assert_eq!(files.record_save_finish("original", unknown.clone()), Err("file_picker.effect_uncertain"));
        fs::rename(&original_parent, root.join("retired")).expect("retired in-flight target is released");

        let next_parent = root.join("next");
        select_save(&files, &owner, "next", &next_parent);
        assert_eq!(files.record_save_finish("original", unknown.clone()), Err("file_picker.effect_uncertain"));
        let LocalSaveFinish::Publish(next) = files.claim_save_finish("next").unwrap() else {
            panic!("late original must not replace the next pending save");
        };
        drop(next);
        files.record_save_finish("next", unknown).unwrap();
        assert!(matches!(files.claim_save_finish("next"),
            Ok(LocalSaveFinish::Recorded(Err("file_picker.effect_uncertain")))));
        fs::rename(&next_parent, root.join("moved-next")).expect("unknown receipt does not pin the directory");
        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn component_save_existing_requires_native_consent_and_the_original_context() {
        struct Consent { answer: bool, called: bool }
        impl NativeFileDialogs for Consent {
            fn select(&mut self, _: &SystemFilePickerRequest) -> Result<Option<Vec<PathBuf>>, &'static str> { Ok(None) }
            fn save(&mut self, _: &super::super::LocalSaveRequest) -> Result<Option<PathBuf>, &'static str> { Ok(None) }
            fn confirm_overwrite(&mut self, path: &Path) -> bool {
                assert_eq!(path.file_name().unwrap(), "existing.bin");
                self.called = true;
                self.answer
            }
        }
        let root = save_root();
        let local = root.join("local");
        let person = "1".repeat(64);
        let profile = root.join("roaming/identities").join(&person);
        fs::create_dir(&local).unwrap();
        fs::create_dir_all(&profile).unwrap();
        let recovery = LocalSaveOwner::bind(&local, &profile, &person).unwrap();
        let path = root.join("existing.bin");
        fs::write(&path, b"original").unwrap();
        let bind = || LocalSaveTarget::from_native_dialog(path.clone(), "bin").unwrap();

        let mut no = Consent { answer: false, called: false };
        assert!(confirm_existing_save(bind(), &recovery, &mut no, || Ok(())).unwrap().is_none());
        assert!(no.called);
        let steps = std::cell::Cell::new(0);
        let mut yes = Consent { answer: true, called: false };
        let stale = confirm_existing_save(bind(), &recovery, &mut yes, || {
            steps.set(steps.get() + 1);
            if steps.get() == 3 { Err("remote.request_context_changed".into()) } else { Ok(()) }
        });
        assert!(yes.called);
        assert_eq!(stale.err().unwrap().code(), "remote.request_context_changed");
        assert!(!local.join("local-save-recovery-v1").exists());
        assert_eq!(fs::read(&path).unwrap(), b"original");

        let target = confirm_existing_save(bind(), &recovery, &mut yes, || Ok(())).unwrap().unwrap();
        let owner = NativeOwner::default();
        let files = ComponentFileAssets::default();
        *files.save.lock().unwrap() = Some(LocalSave { id: "approved".into(),
            state: LocalSaveState::Pending(PendingLocalSave {
                target, recovery: Some(recovery), size_bytes: 4, bytes: b"save".to_vec(), _bulk: owner.begin_bulk().unwrap(),
            }),
        });
        let LocalSaveFinish::Publish(pending) = files.claim_save_finish("approved").unwrap() else { panic!("qualified pending save"); };
        let outcome = pending.publish("thin-component/approved", &mut Permit);
        assert_eq!(outcome.as_ref().unwrap().status, SystemSaveFileStatus::Saved);
        files.record_save_finish("approved", outcome.clone()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"save");
        let LocalSaveFinish::Recorded(repeated) = files.claim_save_finish("approved").unwrap() else { panic!("must not replay writes"); };
        assert_eq!(repeated, outcome);
        fs::remove_dir_all(root).expect("fixture cleanup");
    }
}
