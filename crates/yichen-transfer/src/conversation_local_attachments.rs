//! Only the native Beichen conversation uses these persistent read receipts.
//! The ordinary transfer store never holds or cleans a borrowed source path.

use std::io::Write;
use std::time::{Duration, Instant};

use super::*;
use yichen_files::exact_local_read::ExactLocalFileRead;

#[path = "conversation_response_bindings.rs"]
mod response_bindings;
pub(super) use response_bindings::NativeResponseBinding;

pub use yichen_contracts::BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES as LOCAL_CONVERSATION_COPY_LIMIT_BYTES;
const GRANT_ROOT: &str = "_native-local-conversation-attachments";
const MAX_RECORD_BYTES: u64 = 32 * 1024;
const MAX_TEXT_REPLY_BYTES: usize = 64 * 1024;
const MAX_NOTE_RANGE_BYTES: u32 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeichenLocalAttachmentScope {
    person_id: String,
    workspace_id: String,
    principal_id: String,
    session_id: String,
}

impl BeichenLocalAttachmentScope {
    pub fn new(
        person_id: &str,
        workspace_id: &str,
        principal_id: &str,
        session_id: &str,
    ) -> Result<Self, TransferError> {
        validate_person_id(person_id)?;
        if [workspace_id, principal_id, session_id]
            .into_iter()
            .any(|id| {
                id.is_empty()
                    || id.len() > 256
                    || !id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
            })
        {
            return Err(invalid());
        }
        Ok(Self {
            person_id: person_id.into(),
            workspace_id: workspace_id.into(),
            principal_id: principal_id.into(),
            session_id: session_id.into(),
        })
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum LocalConversationAttachmentPayload {
    Cached(LocalCachedAttachmentPayload),
    Borrowed(LocalBorrowedAttachmentPayload),
}

#[derive(Serialize)]
pub struct LocalCachedAttachmentPayload {
    #[serde(flatten)]
    attachment: ConversationAttachmentSidecarPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_note_signature: Option<String>,
}

#[derive(Serialize)]
pub struct LocalBorrowedAttachmentPayload {
    source_kind: &'static str,
    attachment_id: String,
    transfer_id: String,
    display_name: String,
    media_kind: BeichenConversationMediaKind,
    mime_type: Option<String>,
    size_bytes: u64,
    temporary: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BorrowedRecord {
    scope: BeichenLocalAttachmentScope,
    public: BeichenConversationAttachment,
    source: ExactLocalFileRead,
}

impl BorrowedRecord {
    fn payload(&self) -> LocalBorrowedAttachmentPayload {
        LocalBorrowedAttachmentPayload {
            source_kind: "native_borrowed_file",
            attachment_id: self.public.attachment_id.clone(),
            transfer_id: self.public.transfer_id.clone(),
            display_name: self.public.display_name.clone(),
            media_kind: self.public.media_kind,
            mime_type: self.public.mime_type.clone(),
            size_bytes: self.public.size_bytes,
            temporary: true,
        }
    }

    fn model_path(&self) -> Result<&str, TransferError> {
        let path = self.source.path().to_str().ok_or_else(rejected)?;
        Ok(path.strip_prefix(r"\\?\").unwrap_or(path))
    }
}

impl ConversationAttachmentStore {
    pub fn stage_local_conversation_user_files(
        &self,
        person: &str,
        authority: Option<&BeichenLocalAttachmentScope>,
        items: &[(String, Option<ExactLocalFileRead>)],
        now: u64,
    ) -> Result<Vec<BeichenConversationAttachment>, TransferError> {
        validate_person_id(person)?;
        if authority.is_some_and(|scope| scope.person_id != person)
            || items.is_empty()
            || items.len() > BEICHEN_CONVERSATION_MAX_ATTACHMENTS
            || items
                .iter()
                .map(|(reference, _)| reference)
                .collect::<HashSet<_>>()
                .len()
                != items.len()
        {
            return Err(invalid());
        }
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        let access = scope(person)?;
        let mut bytes = 0_u64;
        let mut borrowed = Vec::new();
        let mut copied = Vec::new();
        for (index, (reference, selected)) in items.iter().enumerate() {
            let path = self
                .registry
                .resolve(reference, &access, FileReferenceCapability::Read, now)
                .map_err(|_| rejected())?;
            if path.kind() != FileReferenceKind::File {
                return Err(invalid());
            }
            let size = path.as_path().metadata().map_err(|_| rejected())?.len();
            bytes = bytes.checked_add(size).ok_or_else(invalid)?;
            if size > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES
                || bytes > BEICHEN_CONVERSATION_MAX_TOTAL_ATTACHMENT_BYTES
            {
                return Err(invalid());
            }
            if size <= LOCAL_CONVERSATION_COPY_LIMIT_BYTES {
                // A changed large selection must not silently become a copy.
                if selected.is_some() {
                    return Err(rejected());
                }
                copied.push((index, reference.clone()));
                continue;
            }
            let authority = authority.ok_or_else(rejected)?;
            let source = selected
                .as_ref()
                .filter(|source| source.length() == size)
                .ok_or_else(rejected)?;
            if source.path().canonicalize().map_err(|_| rejected())? != path.as_path() {
                return Err(rejected());
            }
            source.verify().map_err(|_| rejected())?;
            let mut public = public_attachment(
                random_attachment_id()?,
                random_id("transfer")?,
                safe_filename(&display_name(path.as_path())?, 255),
                size,
                true,
            );
            public.capabilities =
                vec![BeichenConversationAttachmentCapability::LocalBorrowedReadOnly];
            borrowed.push((
                index,
                BorrowedRecord {
                    scope: authority.clone(),
                    public,
                    source: source.clone(),
                },
            ));
        }

        let root = if borrowed.is_empty() {
            None
        } else {
            Some(self.borrowed_directory(person, true)?)
        };
        if let Some(root) = &root {
            let existing = fs::read_dir(root)
                .map_err(|_| storage())?
                .take(MAX_TEMPORARY_CACHE_ATTACHMENTS + 1)
                .count();
            if existing.saturating_add(borrowed.len()) > MAX_TEMPORARY_CACHE_ATTACHMENTS {
                return Err(invalid());
            }
        }
        let mut result = Vec::with_capacity(items.len());
        if !copied.is_empty() {
            let refs = copied
                .iter()
                .map(|(_, reference)| reference.clone())
                .collect::<Vec<_>>();
            let cached = self.stage_user_files_with_limit(
                person,
                &refs,
                now,
                LOCAL_CONVERSATION_COPY_LIMIT_BYTES,
            )?;
            let actual = cached.iter().map(|row| row.size_bytes).sum::<u64>()
                + borrowed
                    .iter()
                    .map(|(_, row)| row.public.size_bytes)
                    .sum::<u64>();
            if actual > BEICHEN_CONVERSATION_MAX_TOTAL_ATTACHMENT_BYTES {
                for row in cached {
                    let _ = self.discard(person, &row.attachment_id, now);
                }
                return Err(invalid());
            }
            result.extend(copied.iter().map(|(index, _)| *index).zip(cached));
        }
        if let Some(root) = root {
            let mut written = Vec::new();
            for (index, record) in borrowed {
                let id = &record.public.attachment_id;
                if let Err(error) = write_record(&root, &record) {
                    // These are private receipt files, never original paths.
                    for path in written {
                        let _ = fs::remove_file(path);
                    }
                    for (_, row) in result {
                        let _ = self.discard(person, &row.attachment_id, now);
                    }
                    return Err(error);
                }
                written.push(root.join(format!("{id}.json")));
                result.push((index, record.public));
            }
        }
        result.sort_by_key(|(index, _)| *index);
        Ok(result
            .into_iter()
            .map(|(_, attachment)| attachment)
            .collect())
    }

    pub fn materialize_local_conversation_attachments(
        &self,
        authority: &BeichenLocalAttachmentScope,
        requested: &[BeichenConversationAttachment],
        now: u64,
    ) -> Result<Vec<LocalConversationAttachmentPayload>, TransferError> {
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        let mut result = Vec::with_capacity(requested.len());
        for item in requested {
            if let Some(record) = self.borrowed_record(&authority.person_id, &item.attachment_id)? {
                if record.scope != *authority || record.public != *item {
                    return Err(rejected());
                }
                record.source.verify().map_err(|_| rejected())?;
                result.push(LocalConversationAttachmentPayload::Borrowed(
                    record.payload(),
                ));
            } else {
                let mut cached = self.materialize_for_sidecar(
                    &authority.person_id,
                    std::slice::from_ref(item),
                    now,
                )?;
                let attachment = cached.pop().ok_or_else(storage)?;
                let native_note_signature = if matches!(attachment.media_kind,
                    BeichenConversationMediaKind::File | BeichenConversationMediaKind::Image)
                {
                    ExactLocalFileRead::capture_selected(Path::new(&attachment.local_path)).ok()
                        .filter(|source| source.length() == attachment.size_bytes)
                        .and_then(|source| note_source_signature(
                            authority, &attachment.attachment_id, &attachment.transfer_id, &source,
                        ).ok())
                } else { None };
                result.push(LocalConversationAttachmentPayload::Cached(LocalCachedAttachmentPayload {
                    attachment, native_note_signature,
                }));
            }
        }
        Ok(result)
    }

    pub fn describe_local_borrowed_attachment(
        &self,
        authority: &BeichenLocalAttachmentScope,
        attachment_id: &str,
    ) -> Result<(String, u64), TransferError> {
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        let record = self
            .borrowed_record(&authority.person_id, attachment_id)?
            .ok_or_else(rejected)?;
        if record.scope != *authority {
            return Err(rejected());
        }
        record.source.verify().map_err(|_| rejected())?;
        let path = record.model_path()?.to_owned();
        Ok((path, record.source.length()))
    }

    /// Read the original selection under its exact, still-live conversation receipt.
    /// A zero-length range at EOF revalidates the selection without exposing its path.
    pub fn read_local_note_range(
        &self,
        authority: &BeichenLocalAttachmentScope,
        attachment_id: &str,
        transfer_id: &str,
        size_bytes: u64,
        offset: u64,
        length: u32,
        cached_signature: Option<&str>,
        now: u64,
    ) -> Result<Vec<u8>, TransferError> {
        if length > MAX_NOTE_RANGE_BYTES || (length == 0 && offset != size_bytes)
            || offset.checked_add(u64::from(length)).is_none_or(|end| end > size_bytes)
        {
            return Err(invalid());
        }
        fn read_exact(source: &ExactLocalFileRead, offset: u64, length: u32) -> Result<Vec<u8>, TransferError> {
            if length == 0 {
                source.verify().map_err(|_| rejected())?;
                return Ok(Vec::new());
            }
            source.read_range(offset, length).map_err(|_| rejected())
        }
        let matches_input = |public: &BeichenConversationAttachment| {
            public.transfer_id == transfer_id && public.size_bytes == size_bytes
                && matches!(public.media_kind, BeichenConversationMediaKind::File | BeichenConversationMediaKind::Image)
        };
        if let Some(signature) = cached_signature {
            let (source, public) = self.resolve_native_message_attachment(authority, attachment_id, now)?;
            if public.capabilities.contains(&BeichenConversationAttachmentCapability::LocalBorrowedReadOnly)
                || !matches_input(&public)
                || note_source_signature(authority, attachment_id, transfer_id, &source)? != signature
            {
                return Err(rejected());
            }
            return read_exact(&source, offset, length);
        }
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        let record = self.borrowed_record(&authority.person_id, attachment_id)?.ok_or_else(rejected)?;
        if record.scope != *authority || !matches_input(&record.public) {
            return Err(rejected());
        }
        read_exact(&record.source, offset, length)
    }

    /// The native presentation must first admit this exact message attachment.
    /// The result stays in the desktop host and does not mint a reusable grant.
    pub fn resolve_native_message_attachment(
        &self,
        authority: &BeichenLocalAttachmentScope,
        attachment_id: &str,
        now_unix_ms: u64,
    ) -> Result<(ExactLocalFileRead, BeichenConversationAttachment), TransferError> {
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        if let Some(record) = self.borrowed_record(&authority.person_id, attachment_id)? {
            if record.scope != *authority {
                return Err(rejected());
            }
            return Ok((record.source, record.public));
        }
        self.purge_expired(now_unix_ms)?;
        let file_scope = scope(&authority.person_id)?;
        self.ensure_roots(&authority.person_id, &file_scope)?;
        let stored = self.stored_for_person(&authority.person_id, attachment_id)?;
        let resolved = self.registry.resolve(&stored.reference_id, &file_scope,
            FileReferenceCapability::Read, now_unix_ms).map_err(|_| rejected())?;
        let source = ExactLocalFileRead::capture_selected(resolved.as_path()).map_err(|_| rejected())?;
        if source.length() != stored.public.size_bytes {
            return Err(rejected());
        }
        Ok((source, stored.public))
    }

    pub fn read_local_borrowed_text(
        &self,
        authority: &BeichenLocalAttachmentScope,
        path: &str,
        start_line: u64,
        max_lines: u64,
        max_bytes: u64,
    ) -> Result<Option<serde_json::Value>, TransferError> {
        if start_line == 0
            || max_lines == 0
            || max_lines > 10_000
            || max_bytes == 0
            || path.len() > 32_768
        {
            return Err(invalid());
        }
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        let candidate = self
            .beichen_root
            .join(GRANT_ROOT)
            .join(&authority.person_id);
        if !candidate.exists() {
            return Ok(None);
        }
        let directory = self.borrowed_directory(&authority.person_id, false)?;
        let mut matched = None;
        let mut stale = false;
        for entry in fs::read_dir(&directory)
            .map_err(|_| storage())?
            .take(MAX_TEMPORARY_CACHE_ATTACHMENTS + 1)
        {
            let entry = entry.map_err(|_| storage())?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            let Some(record) = self.borrowed_record(&authority.person_id, id)? else {
                continue;
            };
            if record.scope == *authority && record.model_path()? == path {
                if record.source.verify().is_ok() {
                    matched = Some(record);
                    break;
                }
                stale = true;
            }
        }
        let Some(record) = matched else {
            return if stale { Err(rejected()) } else { Ok(None) };
        };
        let limit = max_bytes.min(MAX_TEXT_REPLY_BYTES as u64) as usize;
        let (content, lines, next) = bounded_text(&record.source, start_line, max_lines, limit)?;
        Ok(Some(
            serde_json::json!({"path": path, "content": content, "start_line": start_line,
            "end_line": (lines > 0).then(|| start_line + lines - 1), "next_start_line": next,
            "outcome": if next.is_some() { "limit_exceeded" } else { "complete" },
            "limit_reached": next.is_some(), "size_bytes": record.source.length()}),
        ))
    }

    pub fn discard_local_borrowed_attachment(
        &self,
        person: &str,
        principal: &str,
        workspace: &str,
        attachment_id: &str,
    ) -> Result<bool, TransferError> {
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        let Some(record) = self.borrowed_record(person, attachment_id)? else {
            return Ok(false);
        };
        if record.scope.principal_id != principal || record.scope.workspace_id != workspace {
            return Err(rejected());
        }
        let directory = self.borrowed_directory(person, false)?;
        fs::remove_file(directory.join(format!("{attachment_id}.json"))).map_err(|_| storage())?;
        Ok(true)
    }

    fn borrowed_directory(&self, person: &str, create: bool) -> Result<PathBuf, TransferError> {
        validate_person_id(person)?;
        let parent = self.beichen_root.join(GRANT_ROOT);
        let directory = parent.join(person);
        if create {
            for path in [&parent, &directory] {
                match fs::create_dir(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(storage()),
                }
                received_cache::check_cache_directory(&self.beichen_root, path)?;
            }
        }
        received_cache::check_cache_directory(&self.beichen_root, &directory)?;
        Ok(directory)
    }

    fn borrowed_record(
        &self,
        person: &str,
        id: &str,
    ) -> Result<Option<BorrowedRecord>, TransferError> {
        validate_person_id(person)?;
        if !id.strip_prefix("att_").is_some_and(|value| {
            value.len() == 32
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        }) {
            return Ok(None);
        }
        let directory = self.beichen_root.join(GRANT_ROOT).join(person);
        let path = directory.join(format!("{id}.json"));
        let metadata = match fs::symlink_metadata(&path) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(storage()),
        };
        self.borrowed_directory(person, false)?;
        if !metadata.is_file() || metadata.len() > MAX_RECORD_BYTES {
            return Err(storage());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err(storage());
            }
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .map_err(|_| storage())?
            .take(MAX_RECORD_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| storage())?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(storage());
        }
        let value: BorrowedRecord = serde_json::from_slice(&bytes).map_err(|_| storage())?;
        if value.scope.person_id != person
            || value.public.attachment_id != id
            || value.public.validate().is_err()
            || !value.public.temporary
            || value.source.length() != value.public.size_bytes
            || value.public.capabilities
                != [BeichenConversationAttachmentCapability::LocalBorrowedReadOnly]
            || value.public.size_bytes <= LOCAL_CONVERSATION_COPY_LIMIT_BYTES
        {
            return Err(storage());
        }
        Ok(Some(value))
    }
}

fn note_source_signature(
    authority: &BeichenLocalAttachmentScope,
    attachment_id: &str,
    transfer_id: &str,
    source: &ExactLocalFileRead,
) -> Result<String, TransferError> {
    let proof = ("native-note-source-v1", authority, attachment_id, transfer_id, source);
    Ok(crate::integrity::sha256(&serde_json::to_vec(&proof).map_err(|_| storage())?))
}

fn bounded_text(
    source: &ExactLocalFileRead,
    start: u64,
    maximum: u64,
    limit: usize,
) -> Result<(String, u64, Option<u64>), TransferError> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut offset = 0;
    let mut line = 1;
    let mut count = 0;
    let mut pending = Vec::new();
    let mut text = String::new();
    while offset < source.length() {
        if Instant::now() >= deadline {
            return Err(rejected());
        }
        let length = (source.length() - offset).min(512 * 1024) as u32;
        let bytes = source.read_range(offset, length).map_err(|_| rejected())?;
        offset += u64::from(length);
        for (index, byte) in bytes.into_iter().enumerate() {
            if byte == 0 {
                return Err(rejected());
            }
            if line >= start {
                if count >= maximum {
                    return Ok((text, count, Some(line)));
                }
                pending.push(byte);
                if pending.len() > limit {
                    return if count == 0 {
                        Err(rejected())
                    } else {
                        Ok((text, count, Some(line)))
                    };
                }
            }
            if byte == b'\n' || (offset == source.length() && index + 1 == length as usize) {
                if line >= start {
                    let content = std::str::from_utf8(&pending).map_err(|_| rejected())?;
                    let content = if line == 1 {
                        content.strip_prefix('\u{feff}').unwrap_or(content)
                    } else {
                        content
                    };
                    if text.len() + content.len() > limit {
                        return Ok((text, count, Some(line)));
                    }
                    text.push_str(content);
                    pending.clear();
                    count += 1;
                }
                line += 1;
            }
        }
    }
    Ok((text, count, None))
}

fn write_record(root: &Path, record: &BorrowedRecord) -> Result<(), TransferError> {
    let id = &record.public.attachment_id;
    let path = root.join(format!("{id}.json"));
    let pending = root.join(format!("{id}.part"));
    let bytes = serde_json::to_vec(record).map_err(|_| storage())?;
    if bytes.len() as u64 > MAX_RECORD_BYTES || path.exists() {
        return Err(storage());
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)
        .map_err(|_| storage())?;
    let persisted = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = persisted.and_then(|()| fs::rename(&pending, &path));
    if result.is_err() {
        let _ = fs::remove_file(&pending);
    }
    result.map_err(|_| storage())
}

fn invalid() -> TransferError {
    TransferError::new(TransferErrorKind::InvalidRequest)
}
fn rejected() -> TransferError {
    TransferError::new(TransferErrorKind::ReferenceRejected)
}
fn storage() -> TransferError {
    TransferError::new(TransferErrorKind::StorageUnavailable)
}
