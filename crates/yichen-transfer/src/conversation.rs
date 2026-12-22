use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use getrandom::fill;
use serde::{Deserialize, Serialize};
use yichen_contracts::{
    BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES, BEICHEN_CONVERSATION_MAX_ATTACHMENTS,
    BEICHEN_CONVERSATION_MAX_TOTAL_ATTACHMENT_BYTES, BEICHEN_CONVERSATION_MAX_VOICE_WAV_BYTES,
    BeichenConversationAttachment, BeichenConversationAttachmentCapability,
    BeichenConversationAttachmentSaveAsResult, BeichenConversationAttachmentSaveAsStatus,
    BeichenConversationMediaKind, FileReferenceCapability, FileReferenceKind,
    FileReferenceRootKind, LocalTransferRequest,
};
use yichen_files::{
    AllowedRootAccess, ControlledFileRegistry, FileAccessScope, FileError, FileReferenceLifetime,
    ScopedUserSaveTarget, TrustedAllowedRootRegistration,
};
#[cfg(windows)]
use yichen_files::local_save::{LocalOverwriteGate, LocalSaveOwner, LocalSaveTarget};

use crate::{
    LocalCopyOutcome, TransferError, TransferErrorKind, copy_local_file, copy_to_scoped_user_save_target,
};
use super::conversation_media::validate_conversation_media_bytes;

#[path = "conversation_received_cache.rs"]
mod received_cache;
pub use received_cache::ConversationReceivedMediaRunHold;
#[path = "conversation_submitted_media.rs"]
mod submitted_media;
pub use submitted_media::{ConversationMemeSnapshotRefV2, ConversationMemeSnapshotRequestV2,
    ConversationMemeSnapshotProducerV2, ConversationMemeSnapshotResultV2, ConversationSubmittedMediaRunHold,
    ConversationGeneratedChartRefV1, ConversationGeneratedChartRequestV1,
    ConversationGeneratedChartSourceV1, ConversationGeneratedChartProducerV1, ConversationGeneratedChartResultV1,
    ConversationSubmittedMediaKind,
    CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V2, CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3};
#[path="conversation_borrowed_media.rs"]
mod borrowed_media;
#[path = "conversation_local_attachments.rs"]
mod local_attachments;
pub use local_attachments::{BeichenLocalAttachmentScope, LocalConversationAttachmentPayload,
    LOCAL_CONVERSATION_COPY_LIMIT_BYTES};

const TEMPORARY_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;
const SAVE_TARGET_LIFETIME_MS: u64 = 10 * 60 * 1_000;
const MAX_TEMPORARY_CACHE_ATTACHMENTS: usize = 128;
const MAX_TEMPORARY_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
const PREVIEW_LIFETIME_MS: u64 = 30 * 60 * 1_000;
const MAX_ACTIVE_PREVIEWS_PER_PERSON: usize = 64;

pub const DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

/// Native owner policy, not a public transfer or preview authorization lease.
/// Existing persisted deadlines are preserved; only a new release uses this policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConversationAttachmentCacheRetention {
    pub submitted_media_ttl_ms: u64,
    pub received_media_ttl_ms: u64,
}
impl Default for ConversationAttachmentCacheRetention {
    fn default() -> Self {
        Self {
            submitted_media_ttl_ms: DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS,
            received_media_ttl_ms: DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationAttachmentSidecarPayload {
    pub attachment_id: String,
    pub transfer_id: String,
    pub display_name: String,
    pub media_kind: BeichenConversationMediaKind,
    pub mime_type: Option<String>,
    pub size_bytes: u64,
    pub temporary: bool,
    pub local_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<yichen_contracts::ConversationAttachmentMetadataV1>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_origin: Option<ConversationAttachmentCaptureOrigin>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationAttachmentCaptureOrigin {
    DesktopMicrophone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationAttachmentPreviewLease {
    pub preview_id: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationAttachmentPreviewContent {
    pub mime_type: String,
    pub total_size_bytes: u64,
    pub range_start: u64,
    pub range_end: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
struct StoredAttachment {
    person_id: String,
    reference_id: String,
    path: PathBuf,
    expires_at_unix_ms: Option<u64>,
    public: BeichenConversationAttachment,
    capture_origin: Option<ConversationAttachmentCaptureOrigin>,
}

#[derive(Clone)]
struct StoredPreview {
    person_id: String,
    attachment_id: String,
    expires_at_unix_ms: u64,
    native_snapshot: Option<NativePreviewSnapshot>,
}

#[derive(Clone)]
enum NativePreviewSnapshot {
    Image(super::conversation_media::VerifiedConversationMediaSnapshot),
    File(super::conversation_media::VerifiedConversationFileSnapshot),
}
impl NativePreviewSnapshot {
    fn mime_type(&self)->&str {match self {Self::Image(value)=>&value.media_ref().mime_type,Self::File(value)=>&value.file_ref().mime_type}}
    fn byte_length(&self)->u64 {match self {Self::Image(value)=>value.media_ref().byte_length,Self::File(value)=>value.file_ref().byte_length}}
    fn read(&self,offset:u64,length:u32)->Result<Vec<u8>,crate::core::CoreError> {match self {Self::Image(value)=>value.read(offset,length),Self::File(value)=>value.read(offset,length)}}
}

#[derive(Clone)]
struct PersonRoots {
    upload_root_id: String,
    favorite_root_id: String,
    upload_path: PathBuf,
    favorite_path: PathBuf,
    receiver_cache_root_id:String,
    receiver_cache_path:PathBuf,
    submitted_media_root_id:String,
    submitted_media_path:PathBuf,
}

#[derive(Default)]
struct ConversationAttachmentState {
    roots: HashMap<String, PersonRoots>,
    attachments: HashMap<String, StoredAttachment>,
    native_responses: Vec<local_attachments::NativeResponseBinding>,
    previews: HashMap<String, StoredPreview>,
    media_refs: HashMap<String, ArchivedMedia>,
    received_cache:HashMap<String,received_cache::CachedReceivedMedia>,
    submitted_media:HashMap<String,submitted_media::SubmittedMedia>,
    borrowed_roots:HashMap<String,String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchivedMedia {
    attachment: BeichenConversationAttachment,
    media_ref: yichen_contracts::ConversationMediaRefV1,
    #[serde(default,skip_serializing_if="Option::is_none")]
    native_source:Option<borrowed_media::BorrowedMediaSource>,
}

/// Conversation-specific facade over YiChen's controlled file and transfer pipeline.
///
/// Public contracts never expose paths. Paths are materialized only for the local
/// Beichen sidecar after the person-scoped attachment reference has been checked.
pub struct ConversationAttachmentStore {
    beichen_root: PathBuf,
    registry: Arc<ControlledFileRegistry>,
    cache_retention: ConversationAttachmentCacheRetention,
    state: Mutex<ConversationAttachmentState>,
    local_attachment_guard: Mutex<()>,
}

#[derive(Clone,Copy)]
enum MediaArchiveSource<'a> {
    Sidecar(&'a Path),
    Registered(&'a Path),
    Verified(&'a super::conversation_media::VerifiedConversationMediaSnapshot),
}

impl ConversationAttachmentStore {
    pub fn new(
        beichen_root: impl Into<PathBuf>,
        registry: Arc<ControlledFileRegistry>,
    ) -> Result<Self, TransferError> {
        Self::new_with_cache_retention(beichen_root, registry, ConversationAttachmentCacheRetention::default())
    }

    pub fn new_with_cache_retention(
        beichen_root: impl Into<PathBuf>,
        registry: Arc<ControlledFileRegistry>,
        cache_retention: ConversationAttachmentCacheRetention,
    ) -> Result<Self, TransferError> {
        let beichen_root = beichen_root.into();
        if !beichen_root.is_absolute() || cache_retention.submitted_media_ttl_ms == 0
            || cache_retention.received_media_ttl_ms == 0 {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        fs::create_dir_all(&beichen_root)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        let beichen_root = beichen_root
            .canonicalize()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        submitted_media::recover_submitted_media(&beichen_root)?;
        purge_temporary_directories(&beichen_root)?;
        Ok(Self {
            beichen_root,
            registry,
            cache_retention,
            state: Mutex::new(ConversationAttachmentState::default()),
            local_attachment_guard: Mutex::new(()),
        })
    }

    pub fn stage_user_files(
        &self,
        person_id: &str,
        item_refs: &[String],
        now_unix_ms: u64,
    ) -> Result<Vec<BeichenConversationAttachment>, TransferError> {
        self.stage_user_files_with_limit(person_id, item_refs, now_unix_ms, BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES)
    }

    fn stage_user_files_with_limit(
        &self,
        person_id: &str,
        item_refs: &[String],
        now_unix_ms: u64,
        max_file_bytes: u64,
    ) -> Result<Vec<BeichenConversationAttachment>, TransferError> {
        validate_person_id(person_id)?;
        self.purge_expired(now_unix_ms)?;
        if item_refs.is_empty() || item_refs.len() > BEICHEN_CONVERSATION_MAX_ATTACHMENTS {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        if item_refs.iter().collect::<HashSet<_>>().len() != item_refs.len() {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let scope = scope(person_id)?;
        let roots = self.ensure_roots(person_id, &scope)?;
        let (cached_count, cached_bytes) = {
            let state = self
                .state
                .lock()
                .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let temporary = state
                .attachments
                .values()
                .filter(|stored| stored.person_id == person_id && stored.public.temporary)
                .collect::<Vec<_>>();
            (
                temporary.len(),
                temporary
                    .iter()
                    .try_fold(0_u64, |total, stored| {
                        total.checked_add(stored.public.size_bytes)
                    })
                    .ok_or_else(|| TransferError::new(TransferErrorKind::StorageIntegrity))?,
            )
        };
        if cached_count.saturating_add(item_refs.len()) > MAX_TEMPORARY_CACHE_ATTACHMENTS {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let mut staged = Vec::with_capacity(item_refs.len());
        let mut total_bytes = 0_u64;
        for source_reference_id in item_refs {
            let mut issued_target: Option<(String, PathBuf)> = None;
            let result = (|| {
                let resolved = self
                    .registry
                    .resolve(
                        source_reference_id,
                        &scope,
                        FileReferenceCapability::Read,
                        now_unix_ms,
                    )
                    .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
                if resolved.kind() != FileReferenceKind::File {
                    return Err(TransferError::new(TransferErrorKind::FileRequired));
                }
                let size_bytes = resolved
                    .as_path()
                    .metadata()
                    .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?
                    .len();
                let next_total = total_bytes
                    .checked_add(size_bytes)
                    .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
                let next_cached = cached_bytes
                    .checked_add(next_total)
                    .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
                if size_bytes > max_file_bytes
                    || next_total > BEICHEN_CONVERSATION_MAX_TOTAL_ATTACHMENT_BYTES
                    || next_cached > MAX_TEMPORARY_CACHE_BYTES
                {
                    return Err(TransferError::new(TransferErrorKind::InvalidRequest));
                }
                let display_name = safe_filename(&display_name(resolved.as_path())?, 255);
                let attachment_id = random_attachment_id()?;
                let transfer_id = random_id("transfer")?;
                let target_name = format!("{attachment_id}-{}", safe_filename(&display_name, 180));
                let target_path = roots.upload_path.join(&target_name);
                let expires_at_unix_ms = now_unix_ms
                    .checked_add(TEMPORARY_LIFETIME_MS)
                    .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
                let target = self
                    .registry
                    .issue_new_file_target(
                        &roots.upload_root_id,
                        Path::new(&target_name),
                        FileReferenceLifetime::Session { expires_at_unix_ms },
                        now_unix_ms,
                    )
                    .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
                issued_target = Some((target.reference_id.clone(), target_path.clone()));
                let request = LocalTransferRequest {
                    transfer_id: transfer_id.clone(),
                    source_reference_id: source_reference_id.clone(),
                    target_reference_id: target.reference_id.clone(),
                };
                match copy_local_file(&self.registry, &scope, &request, now_unix_ms,
                    |progress| Ok(progress.total_units == Some(size_bytes)))?
                {
                    LocalCopyOutcome::Completed { size_bytes: copied } if copied == size_bytes => {}
                    _ => return Err(TransferError::new(TransferErrorKind::StorageIntegrity)),
                }
                Ok((
                    StoredAttachment {
                        person_id: person_id.to_owned(),
                        reference_id: target.reference_id,
                        path: target_path,
                        expires_at_unix_ms: Some(expires_at_unix_ms),
                        public: public_attachment(
                            attachment_id,
                            transfer_id,
                            display_name,
                            size_bytes,
                            true,
                        ),
                        capture_origin: None,
                    },
                    next_total,
                ))
            })();
            match result {
                Ok((attachment, next_total)) => {
                    total_bytes = next_total;
                    staged.push(attachment);
                }
                Err(error) => {
                    if let Some((reference_id, path)) = issued_target {
                        self.cleanup_reference(&reference_id, &path);
                    }
                    self.rollback(&staged);
                    return Err(error);
                }
            }
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        for attachment in &staged {
            state
                .attachments
                .insert(attachment.public.attachment_id.clone(), attachment.clone());
        }
        let attachments = staged
            .into_iter()
            .map(|attachment| attachment.public)
            .collect::<Vec<_>>();
        Ok(attachments)
    }

    pub fn stage_voice_wav(
        &self,
        person_id: &str,
        wav_bytes: &[u8],
        now_unix_ms: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person_id)?;
        if wav_bytes.len() < 44
            || wav_bytes.len() > BEICHEN_CONVERSATION_MAX_VOICE_WAV_BYTES
            || &wav_bytes[..4] != b"RIFF"
            || &wav_bytes[8..12] != b"WAVE"
        {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let scope = scope(person_id)?;
        let roots = self.ensure_roots(person_id, &scope)?;
        let capture_path = roots
            .upload_path
            .join(format!("voice-capture-{}.wav", random_id("capture")?));
        fs::write(&capture_path, wav_bytes)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        let result = self.stage_sidecar_file(
            person_id,
            &capture_path,
            Some("voice-input.wav"),
            now_unix_ms,
        );
        let _ = fs::remove_file(capture_path);
        let attachment = result?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        let stored = state
            .attachments
            .get_mut(&attachment.attachment_id)
            .ok_or_else(|| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        stored.capture_origin = Some(ConversationAttachmentCaptureOrigin::DesktopMicrophone);
        Ok(attachment)
    }

    pub fn stage_image_png(
        &self,
        person_id: &str,
        png_bytes: &[u8],
        now_unix_ms: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person_id)?;
        const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
        if png_bytes.len() < 24
            || png_bytes.len() > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES as usize
            || &png_bytes[..8] != PNG_SIGNATURE
        {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let scope = scope(person_id)?;
        let roots = self.ensure_roots(person_id, &scope)?;
        let capture_path = roots
            .upload_path
            .join(format!("image-capture-{}.png", random_id("capture")?));
        fs::write(&capture_path, png_bytes)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        let result = self.stage_sidecar_file(
            person_id,
            &capture_path,
            Some("visual-capture.png"),
            now_unix_ms,
        );
        let _ = fs::remove_file(capture_path);
        result
    }

    pub fn stage_clipboard_image(
        &self,
        person_id: &str,
        mime_type: &str,
        bytes: &[u8],
        now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person_id)?;
        let name = match mime_type {
            "image/png" => "clipboard.png",
            "image/jpeg" => "clipboard.jpg",
            "image/webp" => "clipboard.webp",
            "image/gif" => "clipboard.gif",
            _ => return Err(TransferError::new(TransferErrorKind::InvalidRequest)),
        };
        if bytes.is_empty() || bytes.len() as u64 > yichen_contracts::CONVERSATION_MEDIA_MAX_BYTES {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let roots = self.ensure_roots(person_id, &scope(person_id)?)?;
        let capture = roots.upload_path.join(format!("{}-{name}", random_id("capture")?));
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&capture)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        let written = file.write_all(bytes);
        drop(file);
        let result = written.map_err(|_| TransferError::new(TransferErrorKind::IoFailure))
            .and_then(|()| self.stage_sidecar_file(person_id, &capture, Some(name), now));
        let _ = fs::remove_file(&capture);
        result
    }

    pub fn materialize_for_sidecar(
        &self,
        person_id: &str,
        requested: &[BeichenConversationAttachment],
        now_unix_ms: u64,
    ) -> Result<Vec<ConversationAttachmentSidecarPayload>, TransferError> {
        validate_person_id(person_id)?;
        self.purge_expired(now_unix_ms)?;
        let scope = scope(person_id)?;
        self.ensure_roots(person_id, &scope)?;
        let state = self
            .state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        let mut payloads = Vec::with_capacity(requested.len());
        for public in requested {
            public
                .validate()
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
            let stored = state
                .attachments
                .get(&public.attachment_id)
                .filter(|stored| stored.person_id == person_id && (stored.public == *public
                    || state.media_refs.values().any(|entry| entry.attachment == *public
                        && stored.public.transfer_id == entry.attachment.transfer_id)))
                .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            let resolved = self
                .registry
                .resolve(
                    &stored.reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    now_unix_ms,
                )
                .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            payloads.push(ConversationAttachmentSidecarPayload {
                attachment_id: public.attachment_id.clone(),
                transfer_id: public.transfer_id.clone(),
                display_name: public.display_name.clone(),
                media_kind: public.media_kind,
                mime_type: public.mime_type.clone(),
                size_bytes: public.size_bytes,
                temporary: public.temporary,
                local_path: resolved.as_path().to_string_lossy().into_owned(),
                metadata: public.metadata.clone(),
                capture_origin: stored.capture_origin,
            });
        }
        Ok(payloads)
    }

    /// Enrich the existing user-selected temporary attachment; no library or
    /// favorites copy is created and public metadata never contains its path.
    pub fn prepare_selected_image(&self,person_id:&str,attachment:&BeichenConversationAttachment,now:u64)
        ->Result<yichen_contracts::ConversationContentAttachmentV1,TransferError> {
        validate_person_id(person_id)?;self.purge_expired(now)?;
        let stored=self.stored_for_person(person_id,&attachment.attachment_id)?;
        if stored.public!=*attachment || !stored.public.temporary {return Err(TransferError::new(TransferErrorKind::ReferenceRejected));}
        let selected=self.registry.resolve(&stored.reference_id,&scope(person_id)?,FileReferenceCapability::Read,now)
            .map_err(|_|TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let input=fs::File::open(selected.as_path()).map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?;
        if input.metadata().map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?.len()!=attachment.size_bytes
            || attachment.size_bytes>yichen_contracts::CONVERSATION_MEDIA_MAX_BYTES {return Err(TransferError::new(TransferErrorKind::SourceChanged));}
        let mut bytes=Vec::with_capacity(attachment.size_bytes as usize);
        input.take(attachment.size_bytes+1).read_to_end(&mut bytes).map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?;
        let media_id=attachment.attachment_id.strip_prefix("att_").ok_or_else(||TransferError::new(TransferErrorKind::InvalidRequest))?;
        let media=super::conversation_media::describe_conversation_media_bytes(media_id,&bytes)
            .map_err(|_|TransferError::new(TransferErrorKind::InvalidRequest))?;
        if attachment.mime_type.as_deref()!=Some(media.mime_type.as_str()) {return Err(TransferError::new(TransferErrorKind::InvalidRequest));}
        let metadata=yichen_contracts::ConversationAttachmentMetadataV1::default();
        let content=yichen_contracts::ConversationContentAttachmentV1 {media_ref:media.clone(),display_name:attachment.display_name.clone(),metadata:metadata.clone()};
        content.validate().map_err(|_|TransferError::new(TransferErrorKind::InvalidRequest))?;
        let mut public=attachment.clone();public.metadata=Some(metadata);
        let archived=ArchivedMedia {attachment:public.clone(),media_ref:media,native_source:None};
        let key=media_reference_key(&archived)?;
        let mut state=self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?;
        state.attachments.get_mut(&attachment.attachment_id).ok_or_else(||TransferError::new(TransferErrorKind::ReferenceRejected))?.public=public;
        state.media_refs.insert(key,archived);
        Ok(content)
    }

    pub fn stage_sidecar_file(
        &self,
        person_id: &str,
        path: &Path,
        preferred_display_name: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        let canonical = self.canonical_sidecar_file(person_id, path)?;
        let expires_at = now_unix_ms
            .checked_add(TEMPORARY_LIFETIME_MS)
            .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let scope = scope(person_id)?;
        let source = self
            .registry
            .register_user_selection(scope, &canonical, now_unix_ms, expires_at)
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let staged = self.stage_user_files(
            person_id,
            std::slice::from_ref(&source.reference_id),
            now_unix_ms,
        );
        let _ = self.registry.revoke_reference(&source.reference_id);
        let mut attachment = staged?
            .into_iter()
            .next()
            .ok_or_else(|| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        if let Some(display_name) = preferred_display_name.filter(|name| valid_display_name(name)) {
            attachment.display_name = display_name.to_owned();
            let (media_kind, mime_type) = media_kind_and_mime(display_name);
            attachment.media_kind = media_kind;
            attachment.mime_type = mime_type;
            attachment.capabilities = attachment_capabilities(media_kind, attachment.temporary);
            if let Some(stored) = self
                .state
                .lock()
                .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?
                .attachments
                .get_mut(&attachment.attachment_id)
            {
                stored.public = attachment.clone();
            }
        }
        Ok(attachment)
    }

    fn canonical_sidecar_file(&self, person_id: &str, path: &Path) -> Result<PathBuf, TransferError> {
        validate_person_id(person_id)?;
        let rejected = || TransferError::new(TransferErrorKind::ReferenceRejected);
        let canonical = path.canonicalize().map_err(|_| rejected())?;
        let root = self.beichen_root.join(person_id).canonicalize().map_err(|_| rejected())?;
        if !canonical.is_file() || !canonical.starts_with(root) {
            return Err(rejected());
        }
        Ok(canonical)
    }

    /// Native sidecar output is copied into the conversation's persistent
    /// controlled root. The sidecar's stable ID is also the history block ID.
    pub fn archive_sidecar_media(&self, person_id: &str, path: &Path, attachment_id: &str,
        display_name: &str, media: &yichen_contracts::ConversationMediaRefV1,
        metadata: Option<yichen_contracts::ConversationAttachmentMetadataV1>, now_unix_ms: u64)
        -> Result<BeichenConversationAttachment, TransferError> {
        self.archive_media(person_id,MediaArchiveSource::Sidecar(path),attachment_id,display_name,media,metadata,now_unix_ms,false)
    }

    pub fn archive_registered_media(&self,person_id:&str,reference_id:&str,attachment_id:&str,display_name:&str,
        media:&yichen_contracts::ConversationMediaRefV1,metadata:Option<yichen_contracts::ConversationAttachmentMetadataV1>,now_unix_ms:u64)
        ->Result<BeichenConversationAttachment,TransferError>{
        validate_person_id(person_id)?;
        let resolved=self.registry.resolve(reference_id,&scope(person_id)?,FileReferenceCapability::Read,now_unix_ms)
            .map_err(|_|TransferError::new(TransferErrorKind::ReferenceRejected))?;
        if resolved.kind()!=FileReferenceKind::File{return Err(TransferError::new(TransferErrorKind::FileRequired));}
        self.archive_media(person_id,MediaArchiveSource::Registered(resolved.as_path()),attachment_id,display_name,media,metadata,now_unix_ms,false)
    }

    pub fn prepare_registered_media(&self,person_id:&str,reference_id:&str,attachment_id:&str,display_name:&str,
        media:&yichen_contracts::ConversationMediaRefV1,metadata:Option<yichen_contracts::ConversationAttachmentMetadataV1>,now:u64)
        ->Result<BeichenConversationAttachment,TransferError>{
        validate_person_id(person_id)?;
        let resolved=self.registry.resolve(reference_id,&scope(person_id)?,FileReferenceCapability::Read,now)
            .map_err(|_|TransferError::new(TransferErrorKind::ReferenceRejected))?;
        if resolved.kind()!=FileReferenceKind::File {return Err(TransferError::new(TransferErrorKind::FileRequired));}
        self.archive_media(person_id,MediaArchiveSource::Registered(resolved.as_path()),attachment_id,display_name,media,metadata,now,true)
    }

    pub fn archive_verified_media(&self,person_id:&str,snapshot:&super::conversation_media::VerifiedConversationMediaSnapshot,
        display_name:&str,metadata:Option<yichen_contracts::ConversationAttachmentMetadataV1>,now_unix_ms:u64)
        ->Result<BeichenConversationAttachment,TransferError>{
        let encoded=serde_json::to_vec(&("yichen.conversation.received-attachment.v1",person_id,snapshot.namespace(),snapshot.media_ref(),display_name,&metadata))
            .map_err(|_|TransferError::new(TransferErrorKind::InvalidRequest))?;
        let attachment_id=format!("att_{}",&crate::integrity::sha256(&encoded)[..32]);
        self.archive_media(person_id,MediaArchiveSource::Verified(snapshot),&attachment_id,display_name,snapshot.media_ref(),metadata,now_unix_ms,false)
    }

    fn archive_media(&self,person_id:&str,source:MediaArchiveSource<'_>,
        attachment_id:&str,display_name:&str,media:&yichen_contracts::ConversationMediaRefV1,
        metadata:Option<yichen_contracts::ConversationAttachmentMetadataV1>,now_unix_ms:u64,temporary:bool)->Result<BeichenConversationAttachment,TransferError>{
        validate_person_id(person_id)?;
        if attachment_id.len() != 36 || !attachment_id.starts_with("att_")
            || !attachment_id[4..].bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !valid_display_name(display_name) {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        media.validate().map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let access_scope = scope(person_id)?;
        let roots = self.ensure_roots(person_id, &access_scope)?;
        self.purge_expired(now_unix_ms)?;
        let existing=self.stored_for_person(person_id,attachment_id).ok();
        let temporary=temporary && existing.as_ref().is_none_or(|stored|stored.public.temporary);
        let transfer_id = format!("transfer-{}", &crate::integrity::sha256(
            format!("{person_id}:{attachment_id}:{}", media.sha256).as_bytes())[..32]);
        let extension = match media.mime_type.as_str() {"image/png"=>"png","image/jpeg"=>"jpg","image/gif"=>"gif","image/webp"=>"webp",_=>return Err(TransferError::new(TransferErrorKind::InvalidRequest))};
        let name = format!("{attachment_id}--{transfer_id}--snapshot.{extension}");
        let target_path = if temporary {&roots.upload_path}else{&roots.favorite_path}.join(&name);
        let public = BeichenConversationAttachment {attachment_id:attachment_id.into(),transfer_id,
            display_name:display_name.into(),media_kind:BeichenConversationMediaKind::Image,
            mime_type:Some(media.mime_type.clone()),size_bytes:media.byte_length,temporary,metadata,
            capabilities:attachment_capabilities(BeichenConversationMediaKind::Image,temporary)};
        public.validate().map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let archived = ArchivedMedia {attachment:public.clone(),media_ref:media.clone(),native_source:None};
        if let Some(stored) = existing {
            if (stored.path != target_path && !(temporary && self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?.submitted_media.contains_key(attachment_id)))
                || stored.public.size_bytes != media.byte_length || stored.public.temporary!=temporary || stored.public.transfer_id!=public.transfer_id {
                return Err(TransferError::new(TransferErrorKind::StorageIntegrity));
            }
            if self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?.media_refs.values()
                .filter(|entry|entry.attachment.attachment_id==attachment_id)
                .any(|entry|entry.media_ref.sha256!=media.sha256||entry.media_ref.byte_length!=media.byte_length
                    ||entry.media_ref.mime_type!=media.mime_type||entry.media_ref.width!=media.width||entry.media_ref.height!=media.height
                    ||entry.media_ref.animated!=media.animated) {
                return Err(TransferError::new(TransferErrorKind::StorageIntegrity));
            }
            if !temporary {self.persist_media_reference(&roots,&archived)?;}
            self.state.lock().map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?
                .media_refs.insert(media_reference_key(&archived)?,archived);
            return Ok(public);
        }
        if temporary {
            let state=self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let mut count=0usize;let mut bytes=0u64;
            for saved in state.attachments.values().filter(|saved|saved.person_id==person_id && saved.public.temporary) {
                count+=1;bytes=bytes.checked_add(saved.public.size_bytes).ok_or_else(||TransferError::new(TransferErrorKind::StorageIntegrity))?;
            }
            if count>=MAX_TEMPORARY_CACHE_ATTACHMENTS || bytes.checked_add(media.byte_length).is_none_or(|bytes|bytes>MAX_TEMPORARY_CACHE_BYTES) {
                return Err(TransferError::new(TransferErrorKind::InvalidRequest));
            }
        }
        let mut bytes = Vec::with_capacity(media.byte_length as usize);
        if let MediaArchiveSource::Verified(snapshot)=source {
            if snapshot.media_ref()!=media{return Err(TransferError::new(TransferErrorKind::StorageIntegrity));}
            let mut offset=0;
            while offset<media.byte_length {
                let length=(media.byte_length-offset).min(1_048_576) as u32;
                bytes.extend(snapshot.read(offset,length).map_err(|_|TransferError::new(TransferErrorKind::StorageIntegrity))?);
                offset+=u64::from(length);
            }
        }else{
        let path=match source {MediaArchiveSource::Sidecar(path)|MediaArchiveSource::Registered(path)=>path,_=>unreachable!()};
        let canonical = path.canonicalize().map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        if let MediaArchiveSource::Sidecar(_)=source {
            let allowed_root = self.beichen_root.join(person_id).canonicalize()
                .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            if !canonical.starts_with(&allowed_root){return Err(TransferError::new(TransferErrorKind::ReferenceRejected));}
        }
        if !canonical.is_file() {
            return Err(TransferError::new(TransferErrorKind::ReferenceRejected));
        }
        let source = fs::File::open(&canonical).map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        if source.metadata().map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?.len() != media.byte_length {
            return Err(TransferError::new(TransferErrorKind::SourceChanged));
        }
        source.take(media.byte_length + 1).read_to_end(&mut bytes)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        validate_conversation_media_bytes(media, &bytes)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        }
        let expiry=if temporary {Some(now_unix_ms.checked_add(TEMPORARY_LIFETIME_MS).ok_or_else(||TransferError::new(TransferErrorKind::InvalidRequest))?)}else{None};
        let lifetime=expiry.map_or(FileReferenceLifetime::Persistent,|expires_at_unix_ms|FileReferenceLifetime::Session {expires_at_unix_ms});
        let target = self.registry.issue_new_file_target(if temporary {&roots.upload_root_id}else{&roots.favorite_root_id}, Path::new(&name),
            lifetime, now_unix_ms)
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let result = (|| {
            use std::io::Write;
            let mut output = fs::OpenOptions::new().create_new(true).write(true).open(&target_path)
                .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
            output.write_all(&bytes).and_then(|()| output.sync_all())
                .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
            drop(output);
            self.registry.commit_created(&target.reference_id,&access_scope,now_unix_ms)
                .map_err(|_|TransferError::new(TransferErrorKind::CommitFailed))?;
            if !temporary {self.persist_media_reference(&roots,&archived)?;}
            let stored = StoredAttachment {person_id:person_id.into(),reference_id:target.reference_id.clone(),
                path:target_path.clone(),expires_at_unix_ms:expiry,public:public.clone(),capture_origin:None};
            let mut state=self.state.lock().map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            state.attachments.insert(attachment_id.into(),stored);
            state.media_refs.insert(media_reference_key(&archived)?,archived);
            Ok(public.clone())
        })();
        if result.is_err() { self.cleanup_reference(&target.reference_id,&target_path); }
        result
    }

    /// Resolve only an exact reference and metadata previously prepared by the
    /// trusted native bridge. Browser-authored metadata never becomes trusted.
    pub fn media_attachment(&self, person_id: &str, media: &yichen_contracts::ConversationMediaRefV1,
        metadata: &yichen_contracts::ConversationAttachmentMetadataV1, now_unix_ms: u64)
        -> Result<BeichenConversationAttachment, TransferError> {
        self.ensure_roots(person_id,&scope(person_id)?)?;
        self.purge_expired(now_unix_ms)?;
        let state=self.state.lock().map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        state.media_refs.values().find(|entry| entry.media_ref==*media && entry.attachment.metadata.as_ref()==Some(metadata)
            && state.attachments.get(&entry.attachment.attachment_id).is_some_and(|stored|stored.person_id==person_id))
            .map(|entry|entry.attachment.clone()).ok_or_else(||TransferError::new(TransferErrorKind::ReferenceRejected))
    }

    pub fn read_archived_media(&self, person_id: &str, attachment_id: &str,
        media: &yichen_contracts::ConversationMediaRefV1, offset: u64, length: u32, now_unix_ms: u64)
        -> Result<Vec<u8>, TransferError> {
        self.ensure_roots(person_id,&scope(person_id)?)?;
        if length==0 || length>1_048_576 || offset.checked_add(u64::from(length)).is_none_or(|end|end>media.byte_length) {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let stored=self.stored_for_person(person_id,attachment_id)?;
        {
            let state=self.state.lock().map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            if !state.media_refs.values().any(|entry|entry.media_ref==*media&&entry.attachment.attachment_id==attachment_id) {
                return Err(TransferError::new(TransferErrorKind::ReferenceRejected));
            }
        }
        let resolved=self.registry.resolve(&stored.reference_id,&scope(person_id)?,FileReferenceCapability::Read,now_unix_ms)
            .map_err(|_|TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let mut file=fs::File::open(resolved.as_path()).map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?;
        if file.metadata().map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?.len()!=media.byte_length {
            return Err(TransferError::new(TransferErrorKind::SourceChanged));
        }
        file.seek(SeekFrom::Start(offset)).map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?;
        let mut bytes=vec![0;length as usize];file.read_exact(&mut bytes).map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?;
        Ok(bytes)
    }

    fn persist_media_reference(&self, roots: &PersonRoots, archived: &ArchivedMedia) -> Result<(), TransferError> {
        use std::io::Write;
        let bytes=serde_json::to_vec(archived).map_err(|_|TransferError::new(TransferErrorKind::StorageIntegrity))?;
        if bytes.len()>16_384{return Err(TransferError::new(TransferErrorKind::InvalidRequest));}
        let path=roots.favorite_path.join(format!("media-ref-{}.json",media_reference_key(archived)?));
        match fs::OpenOptions::new().create_new(true).write(true).open(&path) {
            Ok(mut file)=>file.write_all(&bytes).and_then(|()|file.sync_all()).map_err(|_|TransferError::new(TransferErrorKind::IoFailure)),
            Err(error) if error.kind()==std::io::ErrorKind::AlreadyExists=>{
                if fs::read(&path).map_err(|_|TransferError::new(TransferErrorKind::IoFailure))?==bytes{Ok(())}
                else{Err(TransferError::new(TransferErrorKind::StorageIntegrity))}
            },
            Err(_)=>Err(TransferError::new(TransferErrorKind::IoFailure))
        }
    }

    pub fn save_as(
        &self,
        person_id: &str,
        attachment_id: &str,
        target_path: &Path,
        now_unix_ms: u64,
    ) -> Result<BeichenConversationAttachmentSaveAsResult, TransferError> {
        self.save_as_using(person_id, attachment_id, now_unix_ms,
            |scope, expires_at| self.registry.register_scoped_user_save_target(scope, target_path, now_unix_ms, expires_at),
            #[cfg(windows)]
            None,
        )
    }

    #[cfg(windows)]
    pub fn save_qualified_as(
        &self,
        person_id: &str,
        attachment_id: &str,
        selection: LocalSaveTarget,
        owner: Option<&LocalSaveOwner>,
        local_operation: &str,
        now_unix_ms: u64,
        gate: &mut dyn LocalOverwriteGate,
    ) -> Result<BeichenConversationAttachmentSaveAsResult, TransferError> {
        if selection.requires_overwrite_confirmation() != owner.is_some()
            || owner.is_some_and(|value| !value.matches_person(person_id))
        {
            return Err(TransferError::new(TransferErrorKind::ReferenceRejected));
        }
        self.save_as_using(person_id, attachment_id, now_unix_ms,
            |scope, expires_at| self.registry.register_qualified_user_save_target(scope, selection, now_unix_ms, expires_at),
            Some(super::NativeSaveAuthority { owner, operation: local_operation, gate }),
        )
    }

    fn save_as_using<'a>(
        &'a self,
        person_id: &str,
        attachment_id: &str,
        now_unix_ms: u64,
        register: impl FnOnce(FileAccessScope, u64) -> Result<ScopedUserSaveTarget<'a>, FileError>,
        #[cfg(windows)] authority: Option<super::NativeSaveAuthority<'_>>,
    ) -> Result<BeichenConversationAttachmentSaveAsResult, TransferError> {
        validate_person_id(person_id)?;
        self.purge_expired(now_unix_ms)?;
        let scope = scope(person_id)?;
        self.ensure_roots(person_id, &scope)?;
        let stored = self.stored_for_person(person_id, attachment_id)?;
        let expires_at = now_unix_ms
            .checked_add(SAVE_TARGET_LIFETIME_MS)
            .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let target = register(scope.clone(), expires_at)
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let transfer_id = random_id("transfer")?;
        let request = LocalTransferRequest {
            transfer_id: transfer_id.clone(),
            source_reference_id: stored.reference_id,
            target_reference_id: target.reference().reference_id.clone(),
        };
        #[cfg(windows)]
        let copy = if let Some(authority) = authority {
            super::copy_to_native_user_save_target(&scope, &request, &target, now_unix_ms, authority, |_| Ok(true))
        } else {
            copy_to_scoped_user_save_target(&scope, &request, &target, now_unix_ms, |_| Ok(true))
        };
        #[cfg(not(windows))]
        let copy = copy_to_scoped_user_save_target(&scope, &request, &target, now_unix_ms, |_| Ok(true));
        let size_bytes = match copy? {
            LocalCopyOutcome::Completed { size_bytes } => size_bytes,
            LocalCopyOutcome::Stopped => {
                return Err(TransferError::new(TransferErrorKind::ControlUnavailable));
            }
        };
        Ok(BeichenConversationAttachmentSaveAsResult {
            status: BeichenConversationAttachmentSaveAsStatus::Saved,
            transfer_id: Some(transfer_id),
            target_display_name: Some(target.reference().display_name.clone()),
            size_bytes: Some(size_bytes),
        })
    }

    pub fn attachment(
        &self,
        person_id: &str,
        attachment_id: &str,
        now_unix_ms: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person_id)?;
        self.purge_expired(now_unix_ms)?;
        let scope = scope(person_id)?;
        self.ensure_roots(person_id, &scope)?;
        Ok(self.stored_for_person(person_id, attachment_id)?.public)
    }

    pub fn open_preview(
        &self,
        person_id: &str,
        attachment_id: &str,
        now_unix_ms: u64,
    ) -> Result<ConversationAttachmentPreviewLease, TransferError> {
        validate_person_id(person_id)?;
        self.ensure_roots(person_id,&scope(person_id)?)?;
        self.purge_expired(now_unix_ms)?;
        self.validate_borrowed_preview(person_id,attachment_id)?;
        let preview_id = random_id("preview")?;
        let expires_at_unix_ms = now_unix_ms
            .checked_add(PREVIEW_LIFETIME_MS)
            .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let (mime_type, size_bytes) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let stored = state
                .attachments
                .get(attachment_id)
                .filter(|stored| stored.person_id == person_id)
                .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            if !stored
                .public
                .capabilities
                .contains(&BeichenConversationAttachmentCapability::Preview)
            {
                return Err(TransferError::new(TransferErrorKind::InvalidRequest));
            }
            let mime_type = stored
                .public
                .mime_type
                .clone()
                .filter(|value| {
                    value.starts_with("image/")
                        || value.starts_with("audio/")
                        || value.starts_with("video/")
                })
                .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
            let size_bytes = stored.public.size_bytes;
            if state
                .previews
                .values()
                .filter(|preview| preview.person_id == person_id)
                .count()
                >= MAX_ACTIVE_PREVIEWS_PER_PERSON
            {
                return Err(TransferError::new(TransferErrorKind::ControlUnavailable));
            }
            state.previews.insert(
                preview_id.clone(),
                StoredPreview {
                    person_id: person_id.to_owned(),
                    attachment_id: attachment_id.to_owned(),
                    expires_at_unix_ms,
                    native_snapshot: None,
                },
            );
            (mime_type, size_bytes)
        };
        Ok(ConversationAttachmentPreviewLease {
            preview_id,
            mime_type,
            size_bytes,
        })
    }

    pub fn read_preview(
        &self,
        preview_id: &str,
        requested_range: Option<(u64, Option<u64>)>,
        now_unix_ms: u64,
    ) -> Result<ConversationAttachmentPreviewContent, TransferError> {
        self.purge_expired(now_unix_ms)?;
        if let Some(snapshot)=self.native_preview(preview_id,now_unix_ms)? {
            let total_size_bytes=snapshot.byte_length();
            let (range_start,range_end)=requested_range.map(|(start,end)|(start,end.unwrap_or(total_size_bytes-1)))
                .unwrap_or((0,total_size_bytes-1));
            if range_start>range_end||range_start>=total_size_bytes{return Err(TransferError::new(TransferErrorKind::InvalidRequest));}
            let range_end=range_end.min(total_size_bytes-1);let mut bytes=Vec::with_capacity((range_end-range_start+1) as usize);
            let mut offset=range_start;
            while offset<=range_end {
                let length=(range_end-offset+1).min(1_048_576) as u32;
                bytes.extend(snapshot.read(offset,length).map_err(|_|TransferError::new(TransferErrorKind::StorageIntegrity))?);
                offset+=u64::from(length);
            }
            return Ok(ConversationAttachmentPreviewContent {mime_type:snapshot.mime_type().into(),total_size_bytes,range_start,range_end,bytes});
        }
        let (preview, stored) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let preview = state
                .previews
                .get(preview_id)
                .filter(|preview| preview.expires_at_unix_ms > now_unix_ms)
                .cloned()
                .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            let stored = state
                .attachments
                .get(&preview.attachment_id)
                .filter(|stored| stored.person_id == preview.person_id)
                .cloned()
                .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            if let Some(active) = state.previews.get_mut(preview_id) {
                active.expires_at_unix_ms = now_unix_ms
                    .checked_add(PREVIEW_LIFETIME_MS)
                    .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
            }
            (preview, stored)
        };
        let resolved = self
            .registry
            .resolve(
                &stored.reference_id,
                &scope(&preview.person_id)?,
                FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        if resolved.kind() != FileReferenceKind::File {
            return Err(TransferError::new(TransferErrorKind::FileRequired));
        }
        let total_size_bytes = resolved
            .as_path()
            .metadata()
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?
            .len();
        if total_size_bytes != stored.public.size_bytes
            || total_size_bytes > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES
        {
            return Err(TransferError::new(TransferErrorKind::SourceChanged));
        }
        let mime_type = stored
            .public
            .mime_type
            .clone()
            .ok_or_else(|| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        if total_size_bytes == 0 {
            if requested_range.is_some() {
                return Err(TransferError::new(TransferErrorKind::InvalidRequest));
            }
            return Ok(ConversationAttachmentPreviewContent {
                mime_type,
                total_size_bytes,
                range_start: 0,
                range_end: 0,
                bytes: Vec::new(),
            });
        }
        let (range_start, range_end) = requested_range
            .map(|(start, end)| (start, end.unwrap_or(total_size_bytes.saturating_sub(1))))
            .unwrap_or((0, total_size_bytes.saturating_sub(1)));
        if range_start > range_end || range_start >= total_size_bytes {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let range_end = range_end.min(total_size_bytes - 1);
        let range_length = range_end
            .checked_sub(range_start)
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let mut file = fs::File::open(resolved.as_path())
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        file.seek(SeekFrom::Start(range_start))
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        let mut bytes = vec![0_u8; range_length as usize];
        file.read_exact(&mut bytes)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        Ok(ConversationAttachmentPreviewContent {
            mime_type,
            total_size_bytes,
            range_start,
            range_end,
            bytes,
        })
    }

    pub fn preview_metadata(
        &self,
        preview_id: &str,
        now_unix_ms: u64,
    ) -> Result<ConversationAttachmentPreviewLease, TransferError> {
        self.purge_expired(now_unix_ms)?;
        if let Some(snapshot)=self.native_preview(preview_id,now_unix_ms)? {
            return Ok(ConversationAttachmentPreviewLease {preview_id:preview_id.into(),mime_type:snapshot.mime_type().into(),size_bytes:snapshot.byte_length()});
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        let preview = state
            .previews
            .get(preview_id)
            .filter(|preview| preview.expires_at_unix_ms > now_unix_ms)
            .cloned()
            .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let stored = state
            .attachments
            .get(&preview.attachment_id)
            .filter(|stored| stored.person_id == preview.person_id)
            .cloned()
            .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        if let Some(active) = state.previews.get_mut(preview_id) {
            active.expires_at_unix_ms = now_unix_ms
                .checked_add(PREVIEW_LIFETIME_MS)
                .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
        }
        Ok(ConversationAttachmentPreviewLease {
            preview_id: preview_id.to_owned(),
            mime_type: stored
                .public
                .mime_type
                .ok_or_else(|| TransferError::new(TransferErrorKind::StorageIntegrity))?,
            size_bytes: stored.public.size_bytes,
        })
    }

    pub fn release_preview(&self, person_id: &str, preview_id: &str) -> Result<(), TransferError> {
        validate_person_id(person_id)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        if state
            .previews
            .get(preview_id)
            .is_none_or(|preview| preview.person_id != person_id)
        {
            return Err(TransferError::new(TransferErrorKind::ReferenceRejected));
        }
        state.previews.remove(preview_id);
        Ok(())
    }

    pub fn open_media_snapshot_preview(&self,person_id:&str,snapshot:super::conversation_media::VerifiedConversationMediaSnapshot,
        now_unix_ms:u64)->Result<ConversationAttachmentPreviewLease,TransferError>{
        validate_person_id(person_id)?;self.purge_expired(now_unix_ms)?;
        let mut state=self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?;
        if state.previews.values().filter(|preview|preview.person_id==person_id).count()>=MAX_ACTIVE_PREVIEWS_PER_PERSON{return Err(TransferError::new(TransferErrorKind::ControlUnavailable));}
        let preview_id=random_id("preview")?;
        let result=ConversationAttachmentPreviewLease {preview_id:preview_id.clone(),mime_type:snapshot.media_ref().mime_type.clone(),size_bytes:snapshot.media_ref().byte_length};
        state.previews.insert(preview_id,StoredPreview {person_id:person_id.into(),attachment_id:String::new(),
            expires_at_unix_ms:now_unix_ms.checked_add(PREVIEW_LIFETIME_MS).ok_or_else(||TransferError::new(TransferErrorKind::InvalidRequest))?,native_snapshot:Some(NativePreviewSnapshot::Image(snapshot))});
        Ok(result)
    }

    pub fn open_file_snapshot_preview(&self,person_id:&str,snapshot:super::conversation_media::VerifiedConversationFileSnapshot,now:u64)
        ->Result<ConversationAttachmentPreviewLease,TransferError> {
        validate_person_id(person_id)?;self.purge_expired(now)?;
        let file=snapshot.file_ref();
        if file.byte_length==0 || file.byte_length>yichen_contracts::CONVERSATION_FILE_MAX_BYTES {return Err(TransferError::new(TransferErrorKind::InvalidRequest));}
        validate_file_preview(&snapshot)?;
        let mut state=self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?;
        if state.previews.values().filter(|preview|preview.person_id==person_id).count()>=MAX_ACTIVE_PREVIEWS_PER_PERSON {return Err(TransferError::new(TransferErrorKind::ControlUnavailable));}
        let preview_id=random_id("preview")?;
        let result=ConversationAttachmentPreviewLease {preview_id:preview_id.clone(),mime_type:file.mime_type.clone(),size_bytes:file.byte_length};
        state.previews.insert(preview_id,StoredPreview {person_id:person_id.into(),attachment_id:String::new(),
            expires_at_unix_ms:now.checked_add(PREVIEW_LIFETIME_MS).ok_or_else(||TransferError::new(TransferErrorKind::InvalidRequest))?,
            native_snapshot:Some(NativePreviewSnapshot::File(snapshot))});
        Ok(result)
    }

    fn native_preview(&self,preview_id:&str,now:u64)->Result<Option<NativePreviewSnapshot>,TransferError>{
        let mut state=self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?;
        let preview=state.previews.get_mut(preview_id).filter(|preview|preview.expires_at_unix_ms>now)
            .ok_or_else(||TransferError::new(TransferErrorKind::ReferenceRejected))?;
        preview.expires_at_unix_ms=now.checked_add(PREVIEW_LIFETIME_MS).ok_or_else(||TransferError::new(TransferErrorKind::InvalidRequest))?;
        Ok(preview.native_snapshot.clone())
    }

    pub fn favorite(
        &self,
        person_id: &str,
        attachment_id: &str,
        now_unix_ms: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person_id)?;
        self.purge_expired(now_unix_ms)?;
        let scope = scope(person_id)?;
        let roots = self.ensure_roots(person_id, &scope)?;
        let stored = self.stored_for_person(person_id, attachment_id)?;
        if !stored.public.temporary {
            return Ok(stored.public);
        }
        if !stored.public.capabilities.contains(&BeichenConversationAttachmentCapability::Favorite)
            || self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?
                .submitted_media.contains_key(attachment_id)
            || self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?
                .received_cache.contains_key(attachment_id)
            || self.state.lock().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?
                .media_refs.values().any(|value|value.attachment.attachment_id==attachment_id && value.attachment.temporary) {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let transfer_id = random_id("transfer")?;
        let target_name = format!(
            "{}--{}--{}",
            stored.public.attachment_id,
            transfer_id,
            safe_filename(&stored.public.display_name, 160)
        );
        let target_path = roots.favorite_path.join(&target_name);
        let target = self
            .registry
            .issue_new_file_target(
                &roots.favorite_root_id,
                Path::new(&target_name),
                FileReferenceLifetime::Persistent,
                now_unix_ms,
            )
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let request = LocalTransferRequest {
            transfer_id: transfer_id.clone(),
            source_reference_id: stored.reference_id.clone(),
            target_reference_id: target.reference_id.clone(),
        };
        let outcome = copy_local_file(&self.registry, &scope, &request, now_unix_ms, |_| Ok(true));
        let size_bytes = match outcome {
            Err(error) => {
                self.cleanup_reference(&target.reference_id, &target_path);
                return Err(error);
            }
            Ok(LocalCopyOutcome::Completed { size_bytes }) => size_bytes,
            Ok(LocalCopyOutcome::Stopped) => {
                self.cleanup_reference(&target.reference_id, &target_path);
                return Err(TransferError::new(TransferErrorKind::ControlUnavailable));
            }
        };
        if size_bytes != stored.public.size_bytes {
            self.cleanup_reference(&target.reference_id, &target_path);
            return Err(TransferError::new(TransferErrorKind::StorageIntegrity));
        }
        let public = BeichenConversationAttachment {
            transfer_id,
            temporary: false,
            capabilities: attachment_capabilities(stored.public.media_kind, false),
            ..stored.public
        };
        let replacement = StoredAttachment {
            person_id: person_id.to_owned(),
            reference_id: target.reference_id,
            path: target_path,
            expires_at_unix_ms: None,
            public: public.clone(),
            capture_origin: stored.capture_origin,
        };
        self.state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?
            .attachments
            .insert(public.attachment_id.clone(), replacement);
        self.cleanup_reference(&stored.reference_id, &stored.path);
        Ok(public)
    }

    pub fn discard(
        &self,
        person_id: &str,
        attachment_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), TransferError> {
        validate_person_id(person_id)?;
        self.purge_expired(now_unix_ms)?;
        let scope = scope(person_id)?;
        self.ensure_roots(person_id, &scope)?;
        let stored = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let stored = state
                .attachments
                .get(attachment_id)
                .filter(|stored| stored.person_id == person_id)
                .cloned()
                .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            if !stored.public.temporary {
                return Err(TransferError::new(TransferErrorKind::InvalidRequest));
            }
            if state.received_cache.contains_key(attachment_id)
                || state.submitted_media.get(attachment_id).is_some_and(|saved|saved.is_held()) {
                return Err(TransferError::new(TransferErrorKind::InvalidRequest));
            }
            // Submitted snapshots retire through their durable marker and TTL,
            // not an eager UI discard that could race an active preview.
            if state.submitted_media.get(attachment_id).is_some_and(|saved| saved.is_registered_output()) { return Ok(()); }
            state.attachments.remove(attachment_id);
            state
                .previews
                .retain(|_, preview| preview.attachment_id != attachment_id);
            stored
        };
        self.cleanup_reference(&stored.reference_id, &stored.path);
        Ok(())
    }

    pub fn clear(&self) -> Result<(), TransferError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        state.attachments.clear();
        state.native_responses.clear();
        state.previews.clear();
        state.roots.clear();
        state.media_refs.clear();
        state.received_cache.clear();
        state.submitted_media.clear();
        state.borrowed_roots.clear();
        drop(state);
        purge_temporary_directories(&self.beichen_root)
    }

    fn ensure_roots(
        &self,
        person_id: &str,
        scope: &FileAccessScope,
    ) -> Result<PersonRoots, TransferError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        if let Some(roots) = state.roots.get(person_id) {
            return Ok(roots.clone());
        }
        let person_root = self.beichen_root.join(person_id);
        let upload_root = person_root.join("uploads");
        let favorite_root = person_root.join("favorites");
        let receiver_cache=person_root.join("conversation-receive-cache");
        let submitted=person_root.join("submitted-media");
        fs::create_dir_all(&upload_root)
            .and_then(|()| fs::create_dir_all(&favorite_root))
            .and_then(|()| fs::create_dir_all(&receiver_cache))
            .and_then(|()| fs::create_dir_all(&submitted))
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        received_cache::check_cache_directory(&self.beichen_root,&receiver_cache)?;
        received_cache::check_cache_directory(&self.beichen_root,&submitted)?;
        let upload_root_id = self
            .registry
            .register_root(TrustedAllowedRootRegistration {
                scope: scope.clone(),
                kind: FileReferenceRootKind::TransferStaging,
                path: upload_root.clone(),
                access: AllowedRootAccess::ReadWrite,
            })
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let favorite_root_id = self
            .registry
            .register_root(TrustedAllowedRootRegistration {
                scope: scope.clone(),
                kind: FileReferenceRootKind::TransferStaging,
                path: favorite_root.clone(),
                access: AllowedRootAccess::ReadWrite,
            })
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let roots = PersonRoots {
            upload_root_id,
            favorite_root_id,
            upload_path: upload_root,
            favorite_path: favorite_root,
            receiver_cache_root_id:self.registry.register_root(TrustedAllowedRootRegistration {
                scope:scope.clone(),kind:FileReferenceRootKind::TransferStaging,path:receiver_cache.clone(),access:AllowedRootAccess::ReadWrite,
            }).map_err(|_|TransferError::new(TransferErrorKind::ReferenceRejected))?,
            receiver_cache_path:receiver_cache,
            submitted_media_root_id:self.registry.register_root(TrustedAllowedRootRegistration {
                scope:scope.clone(),kind:FileReferenceRootKind::TransferStaging,path:submitted.clone(),access:AllowedRootAccess::ReadWrite,
            }).map_err(|_|TransferError::new(TransferErrorKind::ReferenceRejected))?,
            submitted_media_path:submitted,
        };
        self.restore_favorites(person_id, &roots, 1, &mut state)?;
        for entry in fs::read_dir(&roots.favorite_path).map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))? {
            let entry=entry.map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let name=entry.file_name();let Some(name)=name.to_str()else{continue};
            if !name.starts_with("media-ref-")||!name.ends_with(".json"){continue;}
            let file=fs::File::open(entry.path()).map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?;
            if file.metadata().map_err(|_|TransferError::new(TransferErrorKind::StorageUnavailable))?.len()>16_384{continue;}
            let archived:ArchivedMedia=serde_json::from_reader(file).map_err(|_|TransferError::new(TransferErrorKind::StorageIntegrity))?;
            archived.attachment.validate().map_err(|_|TransferError::new(TransferErrorKind::StorageIntegrity))?;
            archived.media_ref.validate().map_err(|_|TransferError::new(TransferErrorKind::StorageIntegrity))?;
            if name!=format!("media-ref-{}.json",media_reference_key(&archived)?)||archived.attachment.size_bytes!=archived.media_ref.byte_length
                ||archived.attachment.mime_type.as_deref()!=Some(archived.media_ref.mime_type.as_str()){return Err(TransferError::new(TransferErrorKind::StorageIntegrity));}
            if archived.native_source.is_some() {self.restore_borrowed_media(person_id,&archived,&mut state)?;continue;}
            if let Some(stored)=state.attachments.get_mut(&archived.attachment.attachment_id).filter(|stored|stored.person_id==person_id) {
                stored.public=archived.attachment.clone();state.media_refs.insert(media_reference_key(&archived)?,archived);
            }
        }
        self.restore_received_cache(person_id,&roots,&mut state)?;
        self.restore_submitted_media(person_id,&roots,&mut state)?;
        state.roots.insert(person_id.to_owned(), roots.clone());
        Ok(roots)
    }

    fn stored_for_person(
        &self,
        person_id: &str,
        attachment_id: &str,
    ) -> Result<StoredAttachment, TransferError> {
        self.state
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?
            .attachments
            .get(attachment_id)
            .filter(|stored| stored.person_id == person_id)
            .cloned()
            .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))
    }

    fn restore_favorites(
        &self,
        person_id: &str,
        roots: &PersonRoots,
        now_unix_ms: u64,
        state: &mut ConversationAttachmentState,
    ) -> Result<(), TransferError> {
        let entries = fs::read_dir(&roots.favorite_path)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        for entry in entries {
            let entry =
                entry.map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some((attachment_id, transfer_id, display_name)) = parse_favorite_filename(&name)
            else {
                continue;
            };
            if state.attachments.contains_key(&attachment_id) {
                continue;
            }
            let Ok(metadata) = path.metadata() else {
                continue;
            };
            if metadata.len() > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES {
                continue;
            }
            let Ok(reference) = self.registry.issue_existing(
                &roots.favorite_root_id,
                Path::new(&name),
                FileReferenceLifetime::Persistent,
                now_unix_ms,
            ) else {
                continue;
            };
            state.attachments.insert(
                attachment_id.clone(),
                StoredAttachment {
                    person_id: person_id.to_owned(),
                    reference_id: reference.reference_id,
                    path,
                    expires_at_unix_ms: None,
                    public: public_attachment(
                        attachment_id,
                        transfer_id,
                        display_name,
                        metadata.len(),
                        false,
                    ),
                    capture_origin: None,
                },
            );
        }
        Ok(())
    }

    fn purge_expired(&self, now_unix_ms: u64) -> Result<(), TransferError> {
        self.purge_submitted_media(now_unix_ms)?;
        let expired = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let ids = state
                .attachments
                .iter()
                .filter(|(_, stored)| {
                    stored
                        .expires_at_unix_ms
                        .is_some_and(|expires_at| expires_at <= now_unix_ms)
                })
                .map(|(attachment_id, _)| attachment_id.clone())
                .collect::<Vec<_>>();
            ids.into_iter()
                .filter_map(|attachment_id| state.attachments.remove(&attachment_id))
                .collect::<Vec<_>>()
        };
        for stored in expired {
            self.cleanup_reference(&stored.reference_id, &stored.path);
        }
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            let active_attachments = state.attachments.keys().cloned().collect::<HashSet<_>>();
            state.media_refs.retain(|_,media|active_attachments.contains(&media.attachment.attachment_id));
            state.previews.retain(|_, preview| {
                preview.expires_at_unix_ms > now_unix_ms
                    && (preview.native_snapshot.is_some() || active_attachments.contains(&preview.attachment_id))
            });
        }
        self.registry
            .purge_expired(now_unix_ms)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))
    }

    fn cleanup_reference(&self, reference_id: &str, path: &Path) {
        if path.is_file() {
            let _ = fs::remove_file(path);
        }
        let _ = self.registry.revoke_reference(reference_id);
    }

    fn rollback(&self, staged: &[StoredAttachment]) {
        for attachment in staged {
            self.cleanup_reference(&attachment.reference_id, &attachment.path);
        }
    }
}

fn validate_file_preview(
    snapshot: &super::conversation_media::VerifiedConversationFileSnapshot,
) -> Result<(), TransferError> {
    use sha2::{Digest, Sha256};
    let file = snapshot.file_ref();
    let video = matches!(file.mime_type.as_str(), "video/mp4" | "video/webm");
    // Video is played from the original snapshot via range requests. Keep only
    // the header, but verify the digest of the whole file before issuing a lease.
    let keep = if video { 4096 } else { file.byte_length as usize };
    let mut bytes = Vec::with_capacity(keep);
    let mut digest = Sha256::new();
    let mut offset = 0;
    while offset < file.byte_length {
        let length = (file.byte_length - offset).min(1_048_576) as u32;
        let chunk = snapshot.read(offset, length)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        digest.update(&chunk);
        bytes.extend_from_slice(&chunk[..chunk.len().min(keep - bytes.len())]);
        offset += u64::from(length);
    }
    if crate::integrity::hex(&digest.finalize()) != file.sha256 {
        return Err(TransferError::new(TransferErrorKind::StorageIntegrity));
    }
    let supported = if file.mime_type.starts_with("image/") {
        super::conversation_media::describe_conversation_media_bytes(&file.file_id, &bytes)
            .is_ok_and(|image| image.mime_type == file.mime_type)
    } else if video {
        video_preview_magic(&file.mime_type, &bytes)
    } else {
        audio_preview_magic(&file.mime_type, &bytes)
    };
    if supported { Ok(()) } else { Err(TransferError::new(TransferErrorKind::InvalidRequest)) }
}

// A bounded subset of the WHATWG MP4/WebM signatures. The existing player,
// not a filename or this header check, decides codec support.
fn video_preview_magic(mime: &str, header: &[u8]) -> bool {
    match mime {
        "video/mp4" if header.len() >= 16 && &header[4..8] == b"ftyp" => {
            let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
            (16..=header.len()).contains(&size) && size % 4 == 0
                && (header[8..12].starts_with(b"mp4")
                    || header[16..size].chunks_exact(4).any(|brand| brand.starts_with(b"mp4")))
        }
        "video/webm" if header.starts_with(b"\x1a\x45\xdf\xa3") => {
            // EBML alone is also Matroska. Require the WebM DocType in the header.
            header[4..header.len().min(44)].windows(7).any(|tag| tag == b"\x42\x82\x84webm")
        }
        _ => false,
    }
}

// Container sniffing is an admission filter, not a new audio decoder. Actual
// playback remains in the existing WebView2 player and voice-ownership owner.
fn audio_preview_magic(mime:&str,bytes:&[u8])->bool {
    match mime {
        "audio/wav"|"audio/x-wav"=>{
            if bytes.len()<44 || &bytes[..4]!=b"RIFF" || &bytes[8..12]!=b"WAVE"
                || u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize+8!=bytes.len() {return false;}
            let (mut offset,mut format,mut data)=(12usize,false,false);
            while offset.checked_add(8).is_some_and(|end|end<=bytes.len()) {
                let size=u32::from_le_bytes(bytes[offset+4..offset+8].try_into().unwrap()) as usize;
                let start=offset+8;
                let Some(end)=start.checked_add(size).filter(|end|*end<=bytes.len()) else {return false;};
                if &bytes[offset..offset+4]==b"fmt " {
                    if size<16 {return false;}
                    let encoding=u16::from_le_bytes(bytes[start..start+2].try_into().unwrap());
                    let channels=u16::from_le_bytes(bytes[start+2..start+4].try_into().unwrap());
                    let rate=u32::from_le_bytes(bytes[start+4..start+8].try_into().unwrap());
                    let align=u16::from_le_bytes(bytes[start+12..start+14].try_into().unwrap());
                    format=matches!(encoding,1|3|0xfffe) && (1..=8).contains(&channels) && (8000..=384000).contains(&rate) && align>0;
                }
                if &bytes[offset..offset+4]==b"data" {data=size>0;}
                let Some(next)=end.checked_add(size%2).filter(|next|*next<=bytes.len()) else {return false;};
                offset=next;
            }
            format && data && offset==bytes.len()
        }
        "audio/mpeg"=>{
            let mut offset=0usize;
            if bytes.starts_with(b"ID3") {
                if bytes.len()<10 || !matches!(bytes[3],2..=4) || bytes[6..10].iter().any(|byte|byte&0x80!=0) {return false;}
                let length=bytes[6..10].iter().fold(0usize,|length,byte|(length<<7)|usize::from(*byte));
                let Some(end)=10usize.checked_add(length).and_then(|end|end.checked_add(if bytes[3]==4 && bytes[5]&0x10!=0 {10}else{0})) else {return false;};
                offset=end;
            }
            let Some(frame)=bytes.get(offset..offset.saturating_add(4)) else {return false;};
            frame[0]==0xff && frame[1]&0xe0==0xe0 && (frame[1]>>3)&3!=1 && (frame[1]>>1)&3!=0
                && !matches!(frame[2]>>4,0|15) && (frame[2]>>2)&3!=3
        }
        "audio/aac"=>{
            if bytes.len()<7 || bytes[0]!=0xff || bytes[1]&0xf6!=0xf0 || (bytes[2]>>2)&15>12 {return false;}
            let length=((usize::from(bytes[3])&3)<<11)|(usize::from(bytes[4])<<3)|(usize::from(bytes[5])>>5);
            let minimum=if bytes[1]&1==0 {9}else{7};
            (minimum..=bytes.len()).contains(&length)
        },
        "audio/ogg"|"audio/opus"=>{
            if bytes.len()<28 || !bytes.starts_with(b"OggS\0") || bytes[5]&2==0 {return false;}
            let count=usize::from(bytes[26]);
            let Some(segments)=bytes.get(27..27+count) else {return false;};
            let size=segments.iter().map(|byte|usize::from(*byte)).sum::<usize>();
            let Some(body)=bytes.get(27+count..27+count+size) else {return false;};
            body.starts_with(b"OpusHead") || mime=="audio/ogg" && body.starts_with(b"\x01vorbis")
        }
        "audio/flac"=>{
            if bytes.len()<42 || !bytes.starts_with(b"fLaC") {return false;}
            let mut offset=4usize;
            for index in 0..128 {
                let Some(header)=bytes.get(offset..offset+4) else {return false;};
                let size=(usize::from(header[1])<<16)|(usize::from(header[2])<<8)|usize::from(header[3]);
                if index==0 && (header[0]&127!=0 || size!=34) {return false;}
                offset=match offset.checked_add(4).and_then(|offset|offset.checked_add(size)).filter(|offset|*offset<=bytes.len()) {Some(offset)=>offset,None=>return false};
                if header[0]&128!=0 {return bytes.get(offset)==Some(&0xff) && bytes.get(offset+1).is_some_and(|byte|byte&0xfc==0xf8);}
            }
            false
        }
        _=>false,
    }
}

fn public_attachment(
    attachment_id: String,
    transfer_id: String,
    display_name: String,
    size_bytes: u64,
    temporary: bool,
) -> BeichenConversationAttachment {
    let (media_kind, mime_type) = media_kind_and_mime(&display_name);
    BeichenConversationAttachment {
        attachment_id,
        transfer_id,
        display_name,
        media_kind,
        mime_type,
        size_bytes,
        temporary,
        metadata: None,
        capabilities: attachment_capabilities(media_kind, temporary),
    }
}

fn media_reference_key(archived: &ArchivedMedia) -> Result<String, TransferError> {
    Ok(crate::integrity::sha256(&serde_json::to_vec(archived).map_err(|_|TransferError::new(TransferErrorKind::StorageIntegrity))?))
}

fn attachment_capabilities(
    media_kind: BeichenConversationMediaKind,
    temporary: bool,
) -> Vec<BeichenConversationAttachmentCapability> {
    let mut capabilities = vec![BeichenConversationAttachmentCapability::SaveAs];
    if temporary {
        capabilities.push(BeichenConversationAttachmentCapability::Favorite);
    }
    if matches!(
        media_kind,
        BeichenConversationMediaKind::Image
            | BeichenConversationMediaKind::Audio
            | BeichenConversationMediaKind::Video
    ) {
        capabilities.push(BeichenConversationAttachmentCapability::Preview);
    }
    capabilities
}

fn media_kind_and_mime(name: &str) -> (BeichenConversationMediaKind, Option<String>) {
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (kind, mime) = match extension.as_str() {
        "png" => (BeichenConversationMediaKind::Image, "image/png"),
        "jpg" | "jpeg" => (BeichenConversationMediaKind::Image, "image/jpeg"),
        "gif" => (BeichenConversationMediaKind::Image, "image/gif"),
        "webp" => (BeichenConversationMediaKind::Image, "image/webp"),
        "bmp" => (BeichenConversationMediaKind::Image, "image/bmp"),
        "svg" => (BeichenConversationMediaKind::Image, "image/svg+xml"),
        "mp3" => (BeichenConversationMediaKind::Audio, "audio/mpeg"),
        "aac" => (BeichenConversationMediaKind::Audio, "audio/aac"),
        "wav" => (BeichenConversationMediaKind::Audio, "audio/wav"),
        "ogg" | "oga" => (BeichenConversationMediaKind::Audio, "audio/ogg"),
        "opus" => (BeichenConversationMediaKind::Audio, "audio/opus"),
        "m4a" => (BeichenConversationMediaKind::Audio, "audio/mp4"),
        "flac" => (BeichenConversationMediaKind::Audio, "audio/flac"),
        "mp4" => (BeichenConversationMediaKind::Video, "video/mp4"),
        "m4v" => (BeichenConversationMediaKind::Video, "video/x-m4v"),
        "webm" => (BeichenConversationMediaKind::Video, "video/webm"),
        "mov" => (BeichenConversationMediaKind::Video, "video/quicktime"),
        "avi" => (BeichenConversationMediaKind::Video, "video/x-msvideo"),
        "mkv" => (BeichenConversationMediaKind::Video, "video/x-matroska"),
        "txt" | "md" | "log" => (BeichenConversationMediaKind::File, "text/plain"),
        "pdf" => (BeichenConversationMediaKind::File, "application/pdf"),
        "json" => (BeichenConversationMediaKind::File, "application/json"),
        "csv" => (BeichenConversationMediaKind::File, "text/csv"),
        "tsv" => (
            BeichenConversationMediaKind::File,
            "text/tab-separated-values",
        ),
        "zip" => (BeichenConversationMediaKind::File, "application/zip"),
        _ => (
            BeichenConversationMediaKind::File,
            "application/octet-stream",
        ),
    };
    (kind, Some(mime.to_owned()))
}

fn scope(person_id: &str) -> Result<FileAccessScope, TransferError> {
    FileAccessScope::new(person_id.to_owned(), None)
        .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))
}

fn validate_person_id(value: &str) -> Result<(), TransferError> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte != b'0')
    {
        Ok(())
    } else {
        Err(TransferError::new(TransferErrorKind::InvalidRequest))
    }
}

fn display_name(path: &Path) -> Result<String, TransferError> {
    path.file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))
}

fn valid_display_name(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 255 && !value.contains(['\0', '/', '\\'])
}

fn safe_filename(value: &str, max_bytes: usize) -> String {
    let result = value
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    let result = truncate_filename(&result, max_bytes);
    if result
        .trim_matches(|character| character == ' ' || character == '.')
        .is_empty()
    {
        "attachment.bin".to_owned()
    } else {
        result
    }
}

fn truncate_filename(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let suffix = value
        .rfind('.')
        .filter(|index| *index > 0)
        .map(|index| &value[index..])
        .filter(|suffix| suffix.len() <= 32 && suffix.len() < max_bytes)
        .unwrap_or_default();
    let mut end = max_bytes.saturating_sub(suffix.len());
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = value[..end].to_owned();
    if !suffix.is_empty() && !truncated.ends_with(suffix) {
        truncated.push_str(suffix);
    }
    truncated
}

fn parse_favorite_filename(value: &str) -> Option<(String, String, String)> {
    let mut parts = value.splitn(3, "--");
    let attachment_id = parts.next()?.to_owned();
    let transfer_id = parts.next()?.to_owned();
    let display_name = parts.next()?.to_owned();
    if attachment_id.len() != 36
        || !attachment_id.starts_with("att_")
        || !attachment_id[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || transfer_id.len() != 41
        || !transfer_id.starts_with("transfer-")
        || !transfer_id[9..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || !valid_display_name(&display_name)
    {
        return None;
    }
    Some((attachment_id, transfer_id, display_name))
}

fn random_id(prefix: &str) -> Result<String, TransferError> {
    Ok(format!("{prefix}-{}", random_hex()?))
}

fn random_attachment_id() -> Result<String, TransferError> {
    Ok(format!("att_{}", random_hex()?))
}

fn random_hex() -> Result<String, TransferError> {
    let mut bytes = [0_u8; 16];
    fill(&mut bytes).map_err(|_| TransferError::new(TransferErrorKind::RandomUnavailable))?;
    Ok(bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>())
}

fn purge_temporary_directories(beichen_root: &Path) -> Result<(), TransferError> {
    let entries = fs::read_dir(beichen_root)
        .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
    for entry in entries {
        let entry = entry.map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        // Generated artifacts can still be referenced by an admitted Run or an
        // Unknown outbox. Their original artifact owner decides retirement.
        for name in ["uploads"] {
            if name=="uploads" && submitted_media::has_pending_move(&path)? {continue;}
            let temporary = path.join(name);
            if temporary.is_dir() {
                fs::remove_dir_all(&temporary)
                    .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    const NOW: u64 = 10_000;
    static NEXT_TEST_ROOT_ID: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let suffix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("test clock")
                .as_nanos();
            let sequence = NEXT_TEST_ROOT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "yichen-conversation-transfer-{}-{suffix}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("test root");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn person_id() -> String {
        "1".repeat(64)
    }

    fn source_policy_image() -> (Vec<u8>,yichen_contracts::ConversationMediaRefV1) {
        let mut encoded=std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2,3).write_to(&mut encoded,image::ImageFormat::Png).unwrap();
        let bytes=encoded.into_inner();
        let media=yichen_contracts::ConversationMediaRefV1 {version:1,media_id:"a".repeat(32),sha256:crate::integrity::sha256(&bytes),
            byte_length:bytes.len() as u64,mime_type:"image/png".into(),width:2,height:3,animated:false};
        (bytes,media)
    }

    #[test]
    fn conversation_source_policy_meme_borrows_exact_read_only_original_without_another_byte_archive() {
        let root=TestRoot::new();let beichen=root.0.join("beichen");let (bytes,media)=source_policy_image();
        let outgoing=beichen.join(person_id()).join("meme_library/outgoing");fs::create_dir_all(&outgoing).unwrap();
        let source=outgoing.join(format!("{}.png",media.sha256));fs::write(&source,&bytes).unwrap();
        let metadata:yichen_contracts::ConversationAttachmentMetadataV1=serde_json::from_value(serde_json::json!({"meme":{
            "id":"m_12345678-1234-1234-1234-123456789abc","category":"joy","tags":["yes"],"variant":"small"}})).unwrap();
        let id=format!("att_{}","b".repeat(32));let registry=Arc::new(ControlledFileRegistry::default());
        let store=ConversationAttachmentStore::new(&beichen,registry.clone()).unwrap();
        let first=store.borrow_sidecar_media(&person_id(),&source,&id,"meme.png",&media,Some(metadata.clone()),NOW).unwrap();
        let mut revised=metadata.clone();revised.meme.as_mut().unwrap().category="agreement".into();
        let mut repeated=media.clone();repeated.media_id="f".repeat(32);
        store.borrow_sidecar_media(&person_id(),&source,&id,"meme.png",&repeated,Some(revised.clone()),NOW+1).unwrap();
        let stored=store.stored_for_person(&person_id(),&id).unwrap();
        assert_eq!(stored.path,source.canonicalize().unwrap());assert!(!first.temporary);
        assert!(registry.resolve(&stored.reference_id,&scope(&person_id()).unwrap(),FileReferenceCapability::Write,NOW).is_err());
        assert!(store.discard(&person_id(),&id,NOW).is_err());
        assert!(fs::read_dir(beichen.join(person_id()).join("favorites")).unwrap().all(|entry|entry.unwrap().path().extension().unwrap()=="json"));
        drop(store);
        let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();let later=NOW+TEMPORARY_LIFETIME_MS*3;
        for (media,metadata) in [(&media,&metadata),(&repeated,&revised)] {
            let public=store.media_attachment(&person_id(),media,metadata,later).unwrap();
            assert_eq!(store.materialize_for_sidecar(&person_id(),&[public],later).unwrap()[0].local_path,source.canonicalize().unwrap().to_string_lossy());
        }
        store.complete_media_publication(&person_id(),&media,&metadata,&"2".repeat(64),later).unwrap();
        assert_eq!(fs::read(&source).unwrap(),bytes,"one publication never deletes the shared original source");
        let preview=store.open_preview(&person_id(),&id,later).unwrap();assert_eq!(store.read_preview(&preview.preview_id,None,later).unwrap().bytes,bytes);
        store.release_preview(&person_id(),&preview.preview_id).unwrap();
        let mut changed=bytes.clone();changed[30]^=1;fs::write(&source,&changed).unwrap();
        assert!(store.open_preview(&person_id(),&id,later).is_err(),"same-length source corruption must not be previewed");
        fs::remove_file(&source).unwrap();drop(store);
        let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();
        assert!(store.media_attachment(&person_id(),&media,&metadata,later).is_err(),"missing source has no local-data fallback");
        assert!(store.ensure_roots(&person_id(),&scope(&person_id()).unwrap()).is_ok(),"an unavailable borrowed source does not block unrelated attachments");
        assert_eq!(fs::read_dir(beichen.join(person_id()).join("favorites")).unwrap().count(),2,"original descriptors remain");
    }

    #[test]
    fn conversation_source_policy_cache_root_does_not_grant_unadmitted_or_cross_person_references() {
        let root=TestRoot::new();let beichen=root.0.join("beichen");let (bytes,media)=source_policy_image();
        for directory in ["conversation-receive-cache","submitted-media"] {
            let path=beichen.join(person_id()).join(directory);fs::create_dir_all(&path).unwrap();fs::write(path.join("unadmitted.png"),&bytes).unwrap();
        }
        let registry=Arc::new(ControlledFileRegistry::default());let store=ConversationAttachmentStore::new(&beichen,registry.clone()).unwrap();
        let metadata=yichen_contracts::ConversationAttachmentMetadataV1::default();
        assert!(store.media_attachment(&person_id(),&media,&metadata,NOW).is_err(),"directory read policy is not native item admission");
        assert!(store.prepare_registered_media(&person_id(),"forged-ref",&format!("att_{}","b".repeat(32)),"image.png",&media,Some(metadata.clone()),NOW).is_err());
        let source=root.0.join("selected.png");fs::write(&source,&bytes).unwrap();
        let selected=registry.register_user_selection(scope(&person_id()).unwrap(),&source,NOW,NOW+1000).unwrap();
        let other="2".repeat(64);let id=format!("att_{}","c".repeat(32));
        assert!(store.prepare_registered_media(&other,&selected.reference_id,&id,"image.png",&media,Some(metadata.clone()),NOW).is_err());
        store.prepare_registered_media(&person_id(),&selected.reference_id,&id,"image.png",&media,Some(metadata.clone()),NOW).unwrap();
        assert!(store.media_attachment(&person_id(),&media,&metadata,NOW).is_ok());
        assert!(store.media_attachment(&other,&media,&metadata,NOW).is_err());
        assert!(store.read_archived_media(&other,&id,&media,0,bytes.len() as u32,NOW).is_err());
    }

    #[test]
    fn conversation_source_policy_unknown_borrow_owner_version_or_path_stays_rejected_after_retry() {
        for (field,value) in [("version",serde_json::json!(999)),("owner",serde_json::json!("unknown.owner")),("relative_path",serde_json::json!("../other.png"))] {
            let root=TestRoot::new();let beichen=root.0.join("beichen");let (bytes,media)=source_policy_image();
            let outgoing=beichen.join(person_id()).join("meme_library/outgoing");fs::create_dir_all(&outgoing).unwrap();
            let source=outgoing.join(format!("{}.png",media.sha256));fs::write(&source,&bytes).unwrap();
            let metadata:yichen_contracts::ConversationAttachmentMetadataV1=serde_json::from_value(serde_json::json!({"meme":{
                "id":"m_12345678-1234-1234-1234-123456789abc","category":"joy","tags":[],"variant":"small"}})).unwrap();
            let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();
            store.borrow_sidecar_media(&person_id(),&source,&format!("att_{}","b".repeat(32)),"meme.png",&media,Some(metadata),NOW).unwrap();drop(store);
            let favorite=beichen.join(person_id()).join("favorites");let marker=fs::read_dir(&favorite).unwrap().next().unwrap().unwrap().path();
            let mut wire:serde_json::Value=serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();wire["native_source"][field]=value;
            let archived:ArchivedMedia=serde_json::from_value(wire).unwrap();let replacement=favorite.join(format!("media-ref-{}.json",media_reference_key(&archived).unwrap()));
            fs::write(&marker,serde_json::to_vec(&archived).unwrap()).unwrap();fs::rename(&marker,&replacement).unwrap();
            let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();
            for _ in 0..2 {assert!(store.ensure_roots(&person_id(),&scope(&person_id()).unwrap()).is_err(),"failed restoration must not cache a partially initialized owner");}
            assert_eq!(fs::read(&source).unwrap(),bytes);assert!(replacement.is_file());
        }
    }

    #[test]
    fn conversation_source_policy_sticker_selection_is_temporary_then_held_by_original_publication() {
        let root=TestRoot::new();let beichen=root.0.join("beichen");let (bytes,media)=source_policy_image();
        let source=root.0.join("library.png");fs::write(&source,&bytes).unwrap();let registry=Arc::new(ControlledFileRegistry::default());
        let selected=registry.register_user_selection(scope(&person_id()).unwrap(),&source,NOW,NOW+TEMPORARY_LIFETIME_MS).unwrap();
        let metadata:yichen_contracts::ConversationAttachmentMetadataV1=serde_json::from_value(serde_json::json!({"sticker":{"id":"sticker-original","tags":["yes"]}})).unwrap();
        let store=ConversationAttachmentStore::new(&beichen,registry).unwrap();let id=format!("att_{}","c".repeat(32));
        let selected=store.prepare_registered_media(&person_id(),&selected.reference_id,&id,"sticker.png",&media,Some(metadata.clone()),NOW).unwrap();
        assert!(selected.temporary);assert!(store.favorite(&person_id(),&id,NOW).is_err());
        assert_eq!(fs::read_dir(beichen.join(person_id()).join("favorites")).unwrap().count(),0);
        let key="3".repeat(64);store.hold_media_publication(&person_id(),&media,&metadata,&key,NOW).unwrap();drop(store);
        let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();let later=NOW+TEMPORARY_LIFETIME_MS*2;
        assert_eq!(store.read_archived_media(&person_id(),&id,&media,0,bytes.len() as u32,later).unwrap(),bytes);
        store.complete_media_publication(&person_id(),&media,&metadata,&key,later).unwrap();
        assert!(store.media_attachment(&person_id(),&media,&metadata,later+DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS+1).is_err());
        assert_eq!(fs::read(&source).unwrap(),bytes,"the imported library source is not owned by the sending cache");
        assert_eq!(fs::read_dir(beichen.join(person_id()).join("favorites")).unwrap().count(),0);
    }

    #[test]
    fn conversation_source_policy_ai_snapshot_cold_unknown_holds_and_only_exact_known_publications_release() {
        let root=TestRoot::new();let beichen=root.0.join("beichen");let (bytes,media)=source_policy_image();
        let artifacts=beichen.join(person_id()).join("artifacts");fs::create_dir_all(&artifacts).unwrap();let source=artifacts.join("original.png");fs::write(&source,&bytes).unwrap();
        let id=format!("att_{}","d".repeat(32));let first="4".repeat(64);let second="5".repeat(64);let metadata=yichen_contracts::ConversationAttachmentMetadataV1::default();
        let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();
        let public=store.freeze_sidecar_media_source(&person_id(),&source,&id,"image.png",&media,Some(metadata.clone()),&first,NOW).unwrap();
        store.freeze_sidecar_media_source(&person_id(),&source,&id,"image.png",&media,Some(metadata.clone()),&second,NOW).unwrap();
        let frozen=PathBuf::from(store.materialize_for_sidecar(&person_id(),&[public],NOW).unwrap()[0].local_path.clone());
        let pending=frozen.with_file_name(format!("{}.{}.part",frozen.file_name().unwrap().to_str().unwrap(),"a".repeat(32)));
        fs::rename(&frozen,&pending).unwrap();drop(store);
        let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();let later=NOW+TEMPORARY_LIFETIME_MS*2;
        assert_eq!(fs::read(&source).unwrap(),bytes,"startup never deletes original artifacts with unproved Run/outbox ownership");
        assert!(pending.is_file() && !frozen.exists(),"cold restoration does not retry an incomplete capture or drop Unknown evidence");
        store.freeze_sidecar_media_source(&person_id(),&source,&id,"image.png",&media,Some(metadata.clone()),&first,later).unwrap();
        store.complete_media_publication(&person_id(),&media,&metadata,&first,later).unwrap();
        assert_eq!(store.read_archived_media(&person_id(),&id,&media,0,bytes.len() as u32,later+TEMPORARY_LIFETIME_MS).unwrap(),bytes,"another original publication remains Unknown");
        store.complete_media_publication(&person_id(),&media,&metadata,&second,later+TEMPORARY_LIFETIME_MS).unwrap();
        assert!(store.media_attachment(&person_id(),&media,&metadata,later+TEMPORARY_LIFETIME_MS+DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS+1).is_err());
        assert!(!frozen.exists() && !pending.exists());assert_eq!(fs::read(&source).unwrap(),bytes);
        assert_eq!(fs::read_dir(beichen.join(person_id()).join("favorites")).unwrap().count(),0);
    }

    #[test]
    fn clipboard_staging_uses_validated_image_references_and_safe_names() {
        let root = TestRoot::new();
        let store = ConversationAttachmentStore::new(&root.0.join("beichen"), Arc::new(ControlledFileRegistry::default())).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 3).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        let person = person_id();
        let cached = store.stage_clipboard_image(&person, "image/png", &png, NOW).unwrap();
        let content = store.prepare_selected_image(&person, &cached, NOW).unwrap();
        assert_eq!(content.display_name, "clipboard.png");
        assert_eq!(content.media_ref.sha256, crate::integrity::sha256(&png));
        let wrong_type = store.stage_clipboard_image(&person, "image/jpeg", &png, NOW).unwrap();
        assert!(store.prepare_selected_image(&person, &wrong_type, NOW).is_err());
        assert!(store.stage_clipboard_image(&person, "image/svg+xml", b"<svg/>", NOW).is_err());
    }

    #[test]
    fn conversation_selected_image_reuses_temporary_owner_without_creating_a_library_copy() {
        let root=TestRoot::new();let beichen=root.0.join("beichen");
        let source=root.0.join("selected.png");let mut bytes=std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2,3).write_to(&mut bytes,image::ImageFormat::Png).unwrap();let bytes=bytes.into_inner();
        fs::write(&source,&bytes).unwrap();
        let registry=Arc::new(ControlledFileRegistry::default());
        let selected=registry.register_user_selection(scope(&person_id()).unwrap(),&source,NOW,NOW+TEMPORARY_LIFETIME_MS).unwrap();
        let store=ConversationAttachmentStore::new(&beichen,registry).unwrap();
        let staged=store.stage_user_files(&person_id(),&[selected.reference_id],NOW).unwrap();
        let content=store.prepare_selected_image(&person_id(),&staged[0],NOW).unwrap();
        assert_eq!(content.media_ref.sha256,crate::integrity::sha256(&bytes));assert_eq!((content.media_ref.width,content.media_ref.height),(2,3));
        assert_eq!(content.metadata,yichen_contracts::ConversationAttachmentMetadataV1::default());
        let prepared=store.media_attachment(&person_id(),&content.media_ref,&content.metadata,NOW).unwrap();
        assert!(prepared.temporary);
        assert_eq!(fs::read_dir(beichen.join(person_id()).join("favorites")).unwrap().count(),0);
        assert_eq!(store.read_archived_media(&person_id(),&prepared.attachment_id,&content.media_ref,0,bytes.len() as u32,NOW).unwrap(),bytes);
        store.discard(&person_id(),&prepared.attachment_id,NOW).unwrap();
        assert!(store.media_attachment(&person_id(),&content.media_ref,&content.metadata,NOW).is_err());
    }

    #[test]
    fn conversation_submitted_image_holds_exact_publications_across_cold_start_and_expiry() {
        let root=TestRoot::new();let beichen=root.0.join("beichen");let source=root.0.join("selected.png");
        let mut encoded=std::io::Cursor::new(Vec::new());image::DynamicImage::new_rgba8(2,3).write_to(&mut encoded,image::ImageFormat::Png).unwrap();
        let bytes=encoded.into_inner();fs::write(&source,&bytes).unwrap();
        let registry=Arc::new(ControlledFileRegistry::default());
        let selected=registry.register_user_selection(scope(&person_id()).unwrap(),&source,NOW,NOW+TEMPORARY_LIFETIME_MS).unwrap();
        let store=ConversationAttachmentStore::new(&beichen,registry).unwrap();
        let staged=store.stage_user_files(&person_id(),&[selected.reference_id],NOW).unwrap();
        let content=store.prepare_selected_image(&person_id(),&staged[0],NOW).unwrap();
        let prepared=store.media_attachment(&person_id(),&content.media_ref,&content.metadata,NOW).unwrap();
        let initial=store.materialize_for_sidecar(&person_id(),std::slice::from_ref(&prepared),NOW).unwrap();
        let upload=PathBuf::from(&initial[0].local_path);
        let first="2".repeat(64);let second="3".repeat(64);
        store.hold_media_publication(&person_id(),&content.media_ref,&content.metadata,&first,NOW).unwrap();
        store.hold_media_publication(&person_id(),&content.media_ref,&content.metadata,&second,NOW).unwrap();
        assert!(!upload.exists(),"freeze moves the original temporary bytes rather than copying them");
        assert!(store.discard(&person_id(),&prepared.attachment_id,NOW).is_err(),"closing/removing a draft cannot discard an unresolved publication");
        drop(store);
        let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();
        let later=NOW+TEMPORARY_LIFETIME_MS+100;
        assert_eq!(store.read_archived_media(&person_id(),&prepared.attachment_id,&content.media_ref,0,bytes.len() as u32,later).unwrap(),bytes);
        store.complete_media_publication(&person_id(),&content.media_ref,&content.metadata,&first,later).unwrap();
        store.complete_media_publication(&person_id(),&content.media_ref,&content.metadata,&"f".repeat(64),later).unwrap();
        assert!(store.media_attachment(&person_id(),&content.media_ref,&content.metadata,later+TEMPORARY_LIFETIME_MS).is_ok(),"one successful publication or an unrelated receipt cannot clear another Unknown");
        store.complete_media_publication(&person_id(),&content.media_ref,&content.metadata,&second,later+TEMPORARY_LIFETIME_MS).unwrap();
        assert!(store.media_attachment(&person_id(),&content.media_ref,&content.metadata,later+TEMPORARY_LIFETIME_MS+DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS-1).is_ok());
        assert!(store.media_attachment(&person_id(),&content.media_ref,&content.metadata,later+TEMPORARY_LIFETIME_MS+DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS+1).is_err());
        assert_eq!(fs::read_dir(beichen.join(person_id()).join("favorites")).unwrap().count(),0);
    }

    #[test]
    fn conversation_submitted_image_interrupted_move_recovers_read_only_before_upload_purge() {
        let root=TestRoot::new();let beichen=root.0.join("beichen");let source=root.0.join("selected.png");
        let mut encoded=std::io::Cursor::new(Vec::new());image::DynamicImage::new_rgba8(2,3).write_to(&mut encoded,image::ImageFormat::Png).unwrap();
        let bytes=encoded.into_inner();fs::write(&source,&bytes).unwrap();
        let registry=Arc::new(ControlledFileRegistry::default());let selected=registry.register_user_selection(scope(&person_id()).unwrap(),&source,NOW,NOW+TEMPORARY_LIFETIME_MS).unwrap();
        let store=ConversationAttachmentStore::new(&beichen,registry).unwrap();let staged=store.stage_user_files(&person_id(),&[selected.reference_id],NOW).unwrap();
        let content=store.prepare_selected_image(&person_id(),&staged[0],NOW).unwrap();let key="4".repeat(64);
        store.hold_media_publication(&person_id(),&content.media_ref,&content.metadata,&key,NOW).unwrap();
        let prepared=store.media_attachment(&person_id(),&content.media_ref,&content.metadata,NOW).unwrap();
        let frozen=PathBuf::from(store.materialize_for_sidecar(&person_id(),std::slice::from_ref(&prepared),NOW).unwrap()[0].local_path.clone());
        let upload=beichen.join(person_id()).join("uploads").join(frozen.file_name().unwrap());
        fs::rename(&frozen,&upload).unwrap();drop(store);
        let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();
        assert!(upload.is_file() && !frozen.exists(),"startup reads the intent without retrying a move or deleting its source");
        assert_eq!(store.read_archived_media(&person_id(),&prepared.attachment_id,&content.media_ref,0,bytes.len() as u32,NOW+TEMPORARY_LIFETIME_MS).unwrap(),bytes);
        store.hold_media_publication(&person_id(),&content.media_ref,&content.metadata,&key,NOW+TEMPORARY_LIFETIME_MS).unwrap();
        assert!(frozen.is_file() && !upload.exists(),"only the original publication resumes its atomic freeze");
    }

    #[test]
    fn conversation_submitted_files_keep_empty_and_nonempty_bytes_without_image_or_ai_projection() {
        for bytes in [b"".as_slice(),b"ordinary Human-only file".as_slice()] {
            let root=TestRoot::new();let beichen=root.0.join("beichen");let source=root.0.join("record.txt");fs::write(&source,bytes).unwrap();
            let registry=Arc::new(ControlledFileRegistry::default());
            let selected=registry.register_user_selection(scope(&person_id()).unwrap(),&source,NOW,NOW+TEMPORARY_LIFETIME_MS).unwrap();
            let store=ConversationAttachmentStore::new(&beichen,registry).unwrap();let staged=store.stage_user_files(&person_id(),&[selected.reference_id],NOW).unwrap();
            let file=yichen_contracts::ConversationFileAttachmentV1 {display_name:staged[0].display_name.clone(),file_ref:yichen_contracts::ConversationFileRefV1 {
                version:1,file_id:staged[0].attachment_id[4..].into(),sha256:crate::integrity::sha256(bytes),byte_length:bytes.len() as u64,mime_type:"text/plain".into()}};
            let key="5".repeat(64);store.hold_file_publication(&person_id(),&file,&key,NOW).unwrap();drop(store);
            let store=ConversationAttachmentStore::new(&beichen,Arc::new(ControlledFileRegistry::default())).unwrap();
            let attachment=store.attachment(&person_id(),&staged[0].attachment_id,NOW+TEMPORARY_LIFETIME_MS).unwrap();
            let source=store.materialize_for_sidecar(&person_id(),&[attachment],NOW+TEMPORARY_LIFETIME_MS).unwrap();
            let path=PathBuf::from(&source[0].local_path);assert_eq!(fs::read(&path).unwrap(),bytes);
            let marker=beichen.join(person_id()).join("submitted-media").join(format!("{}.json",staged[0].attachment_id));
            let wire:serde_json::Value=serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
            assert_eq!(wire["blob"]["kind"],"file");assert!(wire["blob"].get("archived").is_none());
            assert!(store.discard(&person_id(),&staged[0].attachment_id,NOW+TEMPORARY_LIFETIME_MS).is_err());
            store.complete_file_publication(&person_id(),&file,&key,NOW+TEMPORARY_LIFETIME_MS).unwrap();
            store.received_media_run_holds(&person_id(),NOW+TEMPORARY_LIFETIME_MS+DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS+1).unwrap();
            assert!(!path.exists());assert!(!marker.exists());
        }
    }

    #[test]
    fn conversation_audio_preview_requires_real_container_magic_not_extension_or_claimed_mime() {
        assert!(!audio_preview_magic("audio/wav",b"<html>not audio</html>"));
        assert!(!audio_preview_magic("text/html",b"RIFF fake WAVE"));
        let mut wav=vec![0u8;48];wav[..4].copy_from_slice(b"RIFF");wav[4..8].copy_from_slice(&40u32.to_le_bytes());
        wav[8..16].copy_from_slice(b"WAVEfmt ");wav[16..20].copy_from_slice(&16u32.to_le_bytes());
        wav[20..22].copy_from_slice(&1u16.to_le_bytes());wav[22..24].copy_from_slice(&1u16.to_le_bytes());
        wav[24..28].copy_from_slice(&8000u32.to_le_bytes());wav[28..32].copy_from_slice(&16000u32.to_le_bytes());
        wav[32..34].copy_from_slice(&2u16.to_le_bytes());wav[34..36].copy_from_slice(&16u16.to_le_bytes());
        wav[36..40].copy_from_slice(b"data");wav[40..44].copy_from_slice(&4u32.to_le_bytes());
        assert!(audio_preview_magic("audio/wav",&wav));
        assert!(!audio_preview_magic("audio/mpeg",&wav));wav.pop();assert!(!audio_preview_magic("audio/wav",&wav));
        assert!(!audio_preview_magic("audio/ogg",b"OggS\0\x02not an audio page"));
        assert!(!audio_preview_magic("audio/mpeg",b"ID3\x04\0\0\x7f\x7f\x7f\x7f"));
        assert!(!audio_preview_magic("audio/flac",b"fLaC not a frame"));
    }

    #[test]
    fn conversation_media_archive_preserves_id_and_each_metadata_snapshot_across_cold_expiry() {
        let root=TestRoot::new();let beichen_root=root.0.join("beichen");
        let outgoing=beichen_root.join(person_id()).join("meme_library").join("outgoing");
        fs::create_dir_all(&outgoing).unwrap();let source=outgoing.join("immutable.png");
        let mut bytes=std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2,3).write_to(&mut bytes,image::ImageFormat::Png).unwrap();let bytes=bytes.into_inner();fs::write(&source,&bytes).unwrap();
        let media=yichen_contracts::ConversationMediaRefV1 {version:1,media_id:"a".repeat(32),sha256:crate::integrity::sha256(&bytes),byte_length:bytes.len() as u64,mime_type:"image/png".into(),width:2,height:3,animated:false};
        let first:yichen_contracts::ConversationAttachmentMetadataV1=serde_json::from_value(serde_json::json!({"meme":{"id":"m_12345678-1234-1234-1234-123456789abc","category":"joy","tags":["yes"],"variant":"small"}})).unwrap();
        let mut second=first.clone();second.meme.as_mut().unwrap().category="agreement".into();
        let registry=Arc::new(ControlledFileRegistry::default());
        let store=ConversationAttachmentStore::new(&beichen_root,registry).unwrap();let id=format!("att_{}","b".repeat(32));
        let original=store.archive_sidecar_media(&person_id(),&source,&id,"reaction.png",&media,Some(first.clone()),NOW).unwrap();
        let revised=store.archive_sidecar_media(&person_id(),&source,&id,"reaction.png",&media,Some(second.clone()),NOW+1).unwrap();
        assert_eq!(original.attachment_id,revised.attachment_id);assert!(!original.temporary);
        let private=store.materialize_for_sidecar(&person_id(),std::slice::from_ref(&original),NOW+1).unwrap();assert_eq!(private[0].metadata,Some(first.clone()));
        fs::remove_file(&source).unwrap();drop(store);
        let restored_registry=Arc::new(ControlledFileRegistry::default());
        let restored=ConversationAttachmentStore::new(&beichen_root,restored_registry.clone()).unwrap();let later=NOW+TEMPORARY_LIFETIME_MS*3;
        assert_eq!(restored.media_attachment(&person_id(),&media,&first,later).unwrap(),original);
        assert_eq!(restored.media_attachment(&person_id(),&media,&second,later).unwrap(),revised);
        let mut forged=first.clone();forged.meme.as_mut().unwrap().category="forged".into();assert!(restored.media_attachment(&person_id(),&media,&forged,later).is_err());
        let mut wrong=media.clone();wrong.width=5;
        assert!(restored.archive_sidecar_media(&person_id(),&source,&id,"reaction.png",&wrong,Some(first),later).is_err());
        let preview=restored.open_preview(&person_id(),&id,later).unwrap();assert_eq!(restored.read_preview(&preview.preview_id,None,later).unwrap().bytes,bytes);
        let public=serde_json::to_value(&original).unwrap();assert!(public.get("local_path").is_none());
        let sticker_root=root.0.join("native-stickers");fs::create_dir_all(&sticker_root).unwrap();
        let sticker=sticker_root.join("received.png");fs::write(&sticker,&bytes).unwrap();
        let reference=restored_registry.register_user_selection(scope(&person_id()).unwrap(),&sticker,later,later+10_000).unwrap();
        let registered_id=format!("att_{}","c".repeat(32));
        assert!(restored.archive_sidecar_media(&person_id(),&sticker,&registered_id,"native.png",&media,None,later).is_err());
        assert!(restored.archive_registered_media(&"2".repeat(64),&reference.reference_id,&registered_id,"native.png",&media,None,later).is_err());
        let registered=restored.archive_registered_media(&person_id(),&reference.reference_id,&registered_id,"native.png",&media,None,later).unwrap();
        let payload=restored.materialize_for_sidecar(&person_id(),std::slice::from_ref(&registered),later).unwrap();
        assert_eq!(fs::read(&payload[0].local_path).unwrap(),bytes);
    }

    #[test]
    fn conversation_files_use_controlled_stage_save_and_favorite_transfers() {
        let root = TestRoot::new();
        let source_dir = root.0.join("source");
        let save_dir = root.0.join("saved");
        let beichen_root = root.0.join("beichen");
        fs::create_dir_all(&source_dir).expect("source directory");
        fs::create_dir_all(&save_dir).expect("save directory");
        let source_path = source_dir.join("report.txt");
        fs::write(&source_path, b"conversation attachment").expect("source file");

        let registry = Arc::new(ControlledFileRegistry::default());
        let scope = scope(&person_id()).expect("scope");
        let source = registry
            .register_user_selection(scope, &source_path, NOW, NOW + 100_000)
            .expect("source reference");
        let store = ConversationAttachmentStore::new(&beichen_root, Arc::clone(&registry))
            .expect("conversation store");

        let staged = store
            .stage_user_files(&person_id(), &[source.reference_id], NOW)
            .expect("stage attachment")
            .pop()
            .expect("staged attachment");
        assert!(staged.attachment_id.starts_with("att_"));
        assert_eq!(staged.media_kind, BeichenConversationMediaKind::File);
        assert!(staged.temporary);

        fs::remove_file(&source_path).expect("remove original after staging");
        let staged_payload = store
            .materialize_for_sidecar(&person_id(), std::slice::from_ref(&staged), NOW)
            .expect("sidecar materialization")
            .pop()
            .expect("sidecar payload");
        let staged_path = PathBuf::from(&staged_payload.local_path);
        assert_eq!(
            fs::read(&staged_path).expect("staged bytes"),
            b"conversation attachment"
        );

        let save_target = save_dir.join("copy.txt");
        let saved = store
            .save_as(&person_id(), &staged.attachment_id, &save_target, NOW)
            .expect("save as transfer");
        assert_eq!(
            saved.status,
            BeichenConversationAttachmentSaveAsStatus::Saved
        );
        assert_eq!(saved.target_display_name.as_deref(), Some("copy.txt"));
        assert_eq!(
            fs::read(&save_target).expect("saved bytes"),
            b"conversation attachment"
        );
        fs::write(&save_target, b"obsolete").expect("existing save target");
        #[cfg(not(windows))]
        store
            .save_as(&person_id(), &staged.attachment_id, &save_target, NOW)
            .expect("confirmed overwrite transfer");
        #[cfg(windows)]
        {
            use yichen_files::local_save::{LocalOverwriteError, LocalOverwriteStep};

            struct Permit;
            impl LocalOverwriteGate for Permit {
                fn run(
                    &mut self,
                    _: Option<LocalOverwriteStep>,
                    effect: &mut dyn FnMut() -> Result<(), LocalOverwriteError>,
                ) -> Result<(), LocalOverwriteError> { effect() }
            }
            assert_eq!(store.save_as(&person_id(), &staged.attachment_id, &save_target, NOW)
                .unwrap_err().kind(), TransferErrorKind::ReferenceRejected);
            let private = root.0.join("private");
            let profile = private.join("identities").join(person_id());
            fs::create_dir_all(&profile).unwrap();
            let owner = LocalSaveOwner::bind(&private, &profile, &person_id()).unwrap();
            let mut denied = LocalSaveTarget::from_native_file_dialog(save_target.clone()).unwrap();
            assert!(!denied.confirm_overwrite(&owner, |_| false));
            assert!(store.save_qualified_as(&person_id(), &staged.attachment_id, denied,
                Some(&owner), "denied", NOW, &mut Permit).is_err());
            assert_eq!(fs::read(&save_target).unwrap(), b"obsolete");
            let mut selected = LocalSaveTarget::from_native_file_dialog(save_target.clone()).unwrap();
            assert!(selected.confirm_overwrite(&owner, |_| true));
            store.save_qualified_as(&person_id(), &staged.attachment_id, selected,
                Some(&owner), "approved", NOW, &mut Permit).expect("confirmed overwrite transfer");
            let mut replay = LocalSaveTarget::from_native_file_dialog(save_target.clone()).unwrap();
            assert!(replay.confirm_overwrite(&owner, |_| true));
            let replay_error = store.save_qualified_as(&person_id(), &staged.attachment_id, replay,
                Some(&owner), "approved", NOW, &mut Permit).unwrap_err();
            assert_eq!(replay_error.kind(), TransferErrorKind::CommitFailed);
            assert!(!replay_error.effect_uncertain(), "a durable terminal receipt is a definite refusal, not a suspected write");
        }
        assert_eq!(
            fs::read(&save_target).expect("overwritten bytes"),
            b"conversation attachment"
        );

        let favorite = store
            .favorite(&person_id(), &staged.attachment_id, NOW)
            .expect("favorite transfer");
        assert!(!favorite.temporary);
        assert_eq!(
            favorite.capabilities,
            vec![BeichenConversationAttachmentCapability::SaveAs]
        );
        let favorite_payload = store
            .materialize_for_sidecar(&person_id(), std::slice::from_ref(&favorite), NOW)
            .expect("favorite materialization")
            .pop()
            .expect("favorite payload");
        let favorite_path = PathBuf::from(favorite_payload.local_path);
        assert!(favorite_path.is_file());

        let restored_store = ConversationAttachmentStore::new(
            &beichen_root,
            Arc::new(ControlledFileRegistry::default()),
        )
        .expect("restored conversation store");
        let restored = restored_store
            .materialize_for_sidecar(&person_id(), std::slice::from_ref(&favorite), NOW)
            .expect("restored favorite materialization");
        assert_eq!(PathBuf::from(&restored[0].local_path), favorite_path);

        let model_artifact = beichen_root
            .join(person_id())
            .join("artifacts")
            .join("generated.bin");
        fs::create_dir_all(model_artifact.parent().expect("artifact parent"))
            .expect("artifact directory");
        fs::write(&model_artifact, b"generated output").expect("model artifact");
        let output = restored_store
            .stage_sidecar_file(&person_id(), &model_artifact, Some("answer.pdf"), NOW)
            .expect("stage model output");
        assert_eq!(output.display_name, "answer.pdf");
        assert_eq!(output.media_kind, BeichenConversationMediaKind::File);
        assert_eq!(output.mime_type.as_deref(), Some("application/pdf"));

        restored_store.clear().expect("clear temporary cache");
        assert!(!staged_path.exists());
        assert_eq!(fs::read(&model_artifact).unwrap(),b"generated output",
            "view/auth cache clearing has no proof that the original Run/outbox released its artifact");
        assert!(favorite_path.is_file());
    }

    #[cfg(windows)]
    #[test]
    fn native_conversation_large_reference_is_scoped_persistent_and_never_unlinked() {
        use std::io::Write;
        use yichen_files::exact_local_read::ExactLocalFileRead;

        let root = TestRoot::new();
        let home = root.0.join("beichen");
        let edge = root.0.join("exact-threshold.txt");
        let original = root.0.join("large-local-original.txt");
        fs::File::create(&edge).unwrap().set_len(LOCAL_CONVERSATION_COPY_LIMIT_BYTES).unwrap();
        let mut writer = fs::File::create(&original).unwrap();
        writer.write_all(b"approved original\nsecond line\n").unwrap();
        writer.set_len(LOCAL_CONVERSATION_COPY_LIMIT_BYTES + 1).unwrap();
        drop(writer);
        let registry = Arc::new(ControlledFileRegistry::default());
        let person = person_id();
        let selector = scope(&person).unwrap();
        let small_ref = registry.register_user_selection(selector.clone(), &edge, NOW, NOW + 1_000).unwrap();
        let large_ref = registry.register_user_selection(selector, &original, NOW, NOW + 1_000).unwrap();
        let authority = BeichenLocalAttachmentScope::new(&person, "workspace", "principal", "real-session").unwrap();
        let other = BeichenLocalAttachmentScope::new(&person, "workspace", "principal", "other-session").unwrap();
        let evidence = ExactLocalFileRead::capture_selected(&original).unwrap();
        let store = ConversationAttachmentStore::new(&home, Arc::clone(&registry)).unwrap();
        let large = (large_ref.reference_id.clone(), Some(evidence));
        assert!(store.stage_local_conversation_user_files(&person, None, &[large.clone()], NOW).is_err());
        let staged = store.stage_local_conversation_user_files(&person, Some(&authority),
            &[large, (small_ref.reference_id, None)], NOW).unwrap();
        let [borrowed, copy] = staged.as_slice() else { panic!("two ordered attachments"); };
        assert_eq!(borrowed.capabilities, [BeichenConversationAttachmentCapability::LocalBorrowedReadOnly]);
        assert_ne!(copy.capabilities, borrowed.capabilities);
        assert_eq!(fs::read_dir(home.join(&person).join("uploads")).unwrap().count(), 1);
        let payload = store.materialize_local_conversation_attachments(&authority, &staged, NOW).unwrap();
        let wire = serde_json::to_value(payload).unwrap();
        assert_eq!(wire[0]["source_kind"], "native_borrowed_file");
        assert!(wire[0].get("local_path").is_none() && wire[1]["local_path"].is_string());
        let cached_signature = wire[1]["native_note_signature"].as_str().unwrap();
        let note_range = |store: &ConversationAttachmentStore, scope, id: &BeichenConversationAttachment,
                          offset, length, signature| {
            store.read_local_note_range(scope, &id.attachment_id, &id.transfer_id, id.size_bytes,
                offset, length, signature, NOW)
        };
        assert_eq!(note_range(&store, &authority, copy, copy.size_bytes - 1, 1, Some(cached_signature)).unwrap(), [0]);
        assert!(note_range(&store, &authority, copy, 0, 1, None).is_err());
        assert!(note_range(&store, &authority, copy, 0, 1, Some("wrong snapshot")).is_err());
        assert!(note_range(&store, &other, copy, 0, 1, Some(cached_signature)).is_err());
        assert_eq!(note_range(&store, &authority, borrowed, 0, 17, None).unwrap(), b"approved original");
        assert!(note_range(&store, &other, borrowed, 0, 1, None).is_err());
        assert!(note_range(&store, &authority, borrowed, 0, 1024 * 1024 + 1, None).is_err());
        assert!(note_range(&store, &authority, borrowed, borrowed.size_bytes, 1, None).is_err());
        assert!(note_range(&store, &authority, borrowed, borrowed.size_bytes - 1, 0, None).is_err());
        assert!(note_range(&store, &authority, borrowed, borrowed.size_bytes, 0, None).unwrap().is_empty());
        let mut unrelated = borrowed.clone();
        unrelated.transfer_id = copy.transfer_id.clone();
        assert!(note_range(&store, &authority, &unrelated, 0, 1, None).is_err());
        let working_copy = Path::new(wire[1]["local_path"].as_str().unwrap());
        let renamed_copy = working_copy.with_extension("displaced");
        fs::rename(working_copy, &renamed_copy).unwrap();
        fs::File::create(working_copy).unwrap().set_len(copy.size_bytes).unwrap();
        assert!(note_range(&store, &authority, copy, 0, 1, Some(cached_signature)).is_err());
        assert!(store.materialize_for_sidecar(&person, std::slice::from_ref(borrowed), NOW).is_err());
        assert!(store.describe_local_borrowed_attachment(&other, &borrowed.attachment_id).is_err());
        let (path, _) = store.describe_local_borrowed_attachment(&authority, &borrowed.attachment_id).unwrap();
        assert!(store.read_local_borrowed_text(&other, &path, 1, 1, 1_024).unwrap().is_none());
        drop(store);
        let registry = Arc::new(ControlledFileRegistry::default());
        let store = ConversationAttachmentStore::new(&home, Arc::clone(&registry)).unwrap();
        let read = store.read_local_borrowed_text(&authority, &path, 1, 1, 1_024).unwrap().unwrap();
        assert_eq!(read["content"], "approved original\n");
        assert_eq!(read["next_start_line"], 2);
        assert_eq!(store.read_local_note_range(&authority, &borrowed.attachment_id, &borrowed.transfer_id,
            borrowed.size_bytes, 18, 11, None, NOW).unwrap(), b"second line");
        let moved = root.0.join("external-moved.txt");
        fs::rename(&original, &moved).unwrap();
        fs::File::create(&original).unwrap().set_len(LOCAL_CONVERSATION_COPY_LIMIT_BYTES + 1).unwrap();
        assert!(store.describe_local_borrowed_attachment(&authority, &borrowed.attachment_id).is_err());
        assert!(store.read_local_note_range(&authority, &borrowed.attachment_id, &borrowed.transfer_id,
            borrowed.size_bytes, borrowed.size_bytes, 0, None, NOW).is_err());
        assert!(store.discard_local_borrowed_attachment(&person, "principal", "workspace", &borrowed.attachment_id).unwrap());
        assert!(original.is_file() && moved.is_file());
        assert!(store.read_local_borrowed_text(&authority, &path, 1, 1, 1_024).unwrap().is_none());
        // The same source passed through the existing transferable API is a real copy.
        let reselected = registry.register_user_selection(scope(&person).unwrap(), &original, NOW, NOW + 1_000).unwrap();
        let transfer = store.stage_user_files(&person, &[reselected.reference_id], NOW).unwrap();
        assert_ne!(transfer[0].capabilities, borrowed.capabilities);
        assert!(store.materialize_for_sidecar(&person, &transfer, NOW).unwrap()[0].local_path.contains("uploads"));
    }

    #[test]
    fn sidecar_outputs_are_confined_to_the_person_data_root() {
        let root = TestRoot::new();
        let beichen_root = root.0.join("beichen");
        let registry = Arc::new(ControlledFileRegistry::default());
        let store =
            ConversationAttachmentStore::new(&beichen_root, registry).expect("conversation store");
        let outside = root.0.join("outside.txt");
        fs::write(&outside, b"outside").expect("outside file");

        let error = store
            .stage_sidecar_file(&person_id(), &outside, Some("outside.txt"), NOW)
            .expect_err("outside sidecar file must be rejected");

        assert_eq!(error.kind(), TransferErrorKind::ReferenceRejected);
    }

    #[test]
    fn native_response_files_bind_each_producer_id_only_to_its_original_message() {
        let root = TestRoot::new();
        let home = root.0.join("beichen");
        let person = person_id();
        let source = home.join(&person).join("ordinary-name.txt");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, b"one").unwrap();
        let registry = Arc::new(ControlledFileRegistry::default());
        let store = ConversationAttachmentStore::new(&home, registry.clone()).unwrap();
        let authority = BeichenLocalAttachmentScope::new(&person, "workspace", "principal", "chat").unwrap();
        let other = BeichenLocalAttachmentScope::new(&person, "workspace", "principal", "other-chat").unwrap();
        let first_id = format!("att_{}", "a".repeat(32));
        let second_id = format!("att_{}", "b".repeat(32));
        let stage = |id: &str| store.stage_native_response_file(
            &authority, "epoch", "request", id, &source, Some("output.txt"), false, NOW,
        ).unwrap();
        let (first, replay) = std::thread::scope(|threads| {
            let original = threads.spawn(|| stage(&first_id));
            let retry = threads.spawn(|| stage(&first_id));
            (original.join().unwrap(), retry.join().unwrap())
        });
        let second = stage(&second_id);
        assert_eq!(first, replay);
        assert_ne!(first.attachment_id, second.attachment_id);
        assert_eq!(fs::read_dir(home.join(&person).join("uploads")).unwrap().count(), 2);
        assert!(store.attachment(&person, &first_id, NOW).is_err(), "a history ID is not a person-wide handle");
        for (producer, staged) in [(&first_id, &first), (&second_id, &second)] {
            for presented in [producer, &staged.attachment_id] {
                let admitted = store.native_message_history_attachment_id(&authority, "epoch", "request", presented, NOW).unwrap();
                assert_eq!(&admitted, producer);
                #[cfg(windows)]
                {
                    let (file, public) = store.resolve_admitted_native_message_attachment(
                        &authority, "epoch", "request", presented, &admitted, NOW,
                    ).unwrap();
                    assert_eq!(file.read_range(0, 3).unwrap(), b"one");
                    assert_eq!(&public, staged);
                }
            }
        }
        for (owner, epoch, request) in [(&authority, "epoch", "other"), (&other, "epoch", "request"), (&authority, "old", "request")] {
            for id in [&first_id, &first.attachment_id] {
                assert!(store.native_message_history_attachment_id(owner, epoch, request, id, NOW).is_err());
                assert!(store.resolve_admitted_native_message_attachment(owner, epoch, request, id, id, NOW).is_err());
                assert!(store.resolve_admitted_native_message_attachment(owner, epoch, request, id, &first_id, NOW).is_err());
            }
        }
        assert!(store.resolve_admitted_native_message_attachment(
            &authority, "epoch", "request", &first.attachment_id, &second_id, NOW,
        ).is_err());
        let selected = registry.register_user_selection(scope(&person).unwrap(), &source, NOW, NOW + 100).unwrap();
        let input = store.stage_user_files(&person, &[selected.reference_id], NOW).unwrap().remove(0);
        assert_eq!(store.native_message_history_attachment_id(
            &authority, "epoch", "request", &input.attachment_id, NOW,
        ).unwrap(), input.attachment_id);
        assert!(store.stage_native_response_file(
            &authority, "epoch", "request", &input.attachment_id, &source, None, false, NOW,
        ).is_err(), "a producer cannot relabel a selected input");
    }

    #[test]
    fn native_response_retry_does_not_replace_bytes_or_renew_a_discarded_or_expired_copy() {
        let root = TestRoot::new();
        let person = person_id();
        let home = root.0.join("beichen");
        let dir = home.join(&person);
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.txt");
        fs::write(&source, b"123").unwrap();
        let copy = dir.join("another-materialization.txt");
        fs::write(&copy, b"123").unwrap();
        let store = ConversationAttachmentStore::new(&home, Arc::new(ControlledFileRegistry::default())).unwrap();
        let authority = BeichenLocalAttachmentScope::new(&person, "workspace", "principal", "chat").unwrap();
        let first = format!("att_{}", "1".repeat(32));
        let second = format!("att_{}", "2".repeat(32));
        let stage = |id: &str, source: &Path, seen, now| store.stage_native_response_file(
            &authority, "epoch", "request", id, source, Some("file.txt"), seen, now,
        );
        let a = stage(&first, &source, false, NOW).unwrap();
        let b = stage(&second, &source, false, NOW).unwrap();
        assert_eq!(a, stage(&first, &copy, true, NOW + 1).unwrap());
        fs::write(&copy, b"XYZ").unwrap();
        assert_eq!(stage(&first, &copy, true, NOW + 2).unwrap_err().kind(), TransferErrorKind::SourceChanged);
        store.discard(&person, &a.attachment_id, NOW + 3).unwrap();
        assert!(stage(&first, &source, false, NOW + 3).is_err());
        assert!(store.native_message_history_attachment_id(&authority, "epoch", "request", &first, NOW + 3).is_err());
        let deadline = NOW + TEMPORARY_LIFETIME_MS;
        assert!(stage(&second, &source, true, deadline).is_err());
        assert!(store.attachment(&person, &b.attachment_id, deadline).is_err());
        store.clear().unwrap();
        assert!(stage(&first, &source, true, deadline).is_err());
        assert!(store.attachment(&person, &first, deadline).is_err());
        assert_eq!(fs::read(source).unwrap(), b"123");
    }

    #[test]
    fn native_response_delivered_replay_can_only_reuse_the_original_live_copy() {
        let root = TestRoot::new();
        let home = root.0.join("beichen");
        let person = person_id();
        let project = home.join(&person).join("project");
        fs::create_dir_all(&project).unwrap();
        let source = project.join("output.png");
        let (png, _) = source_policy_image();
        fs::write(&source, &png).unwrap();
        let open = || ConversationAttachmentStore::new(&home, Arc::new(ControlledFileRegistry::default())).unwrap();
        let store = open();
        let owner = BeichenLocalAttachmentScope::new(&person, "workspace", "principal", "chat").unwrap();
        let old_id = format!("att_{}", "4".repeat(32));
        let q = store.stage_native_response_file(&owner, "epoch", "request", &old_id, &source, None, false, NOW).unwrap();
        let deadline = NOW + TEMPORARY_LIFETIME_MS;
        let replay = store.replay_delivered_native_response(&owner, "epoch", "request", &old_id, deadline - 1).unwrap().unwrap();
        assert_eq!(replay, q);
        assert!(store.replay_delivered_native_response(&owner, "epoch", "other", &old_id, NOW).is_err());
        assert!(store.replay_delivered_native_response(&owner, "epoch", "request", &q.attachment_id, NOW).is_err());
        let preview = store.open_preview(&person, &replay.attachment_id, deadline - 1).unwrap();
        assert_eq!(store.read_preview(&preview.preview_id, None, deadline - 1).unwrap().bytes, png);
        store.release_preview(&person, &preview.preview_id).unwrap();
        assert!(store.read_preview(&preview.preview_id, None, deadline - 1).is_err());
        assert!(store.replay_delivered_native_response(&owner, "epoch", "request", &old_id, deadline).is_err());
        let target = root.0.join("late-save.png");
        assert!(store.save_as(&person, &q.attachment_id, &target, deadline).is_err());
        assert!(!target.exists());
        drop(store);

        // A FIFO worker with an empty process-local store still sees the persistent project source.
        let cold = open();
        assert_eq!(fs::read(&source).unwrap(), png);
        assert_eq!(cold.replay_delivered_native_response(&owner, "epoch", "request", &old_id, deadline + 1).unwrap(), None);
        assert!(!home.join(&person).join("uploads").exists());
        let new_id = format!("att_{}", "5".repeat(32));
        let fresh = cold.stage_native_response_file(&owner, "epoch", "request", &new_id, &source, None, false, deadline + 1).unwrap();
        cold.discard(&person, &fresh.attachment_id, deadline + 2).unwrap();
        assert!(cold.replay_delivered_native_response(&owner, "epoch", "request", &new_id, deadline + 2).is_err());
    }

    #[test]
    fn pcm_voice_capture_uses_the_controlled_attachment_pipeline() {
        let root = TestRoot::new();
        let beichen_root = root.0.join("beichen");
        let registry = Arc::new(ControlledFileRegistry::default());
        let store =
            ConversationAttachmentStore::new(&beichen_root, registry).expect("conversation store");
        let mut wav = vec![0_u8; 44];
        wav[..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");

        let attachment = store
            .stage_voice_wav(&person_id(), &wav, NOW)
            .expect("voice attachment");

        assert_eq!(attachment.display_name, "voice-input.wav");
        assert_eq!(attachment.media_kind, BeichenConversationMediaKind::Audio);
        assert_eq!(attachment.mime_type.as_deref(), Some("audio/wav"));
        assert!(attachment.temporary);
        let materialized = store
            .materialize_for_sidecar(&person_id(), &[attachment], NOW)
            .expect("sidecar voice");
        assert_eq!(
            materialized[0].capture_origin,
            Some(ConversationAttachmentCaptureOrigin::DesktopMicrophone)
        );
        assert_eq!(
            fs::read(&materialized[0].local_path).expect("voice bytes"),
            wav
        );
    }

    #[test]
    fn staged_user_files_preserve_reference_order_and_reject_duplicates() {
        let root = TestRoot::new();
        let beichen_root = root.0.join("beichen");
        let registry = Arc::new(ControlledFileRegistry::default());
        let access_scope = scope(&person_id()).expect("scope");
        let mut references = Vec::new();
        for (name, bytes) in [
            ("first.txt", b"first".as_slice()),
            ("second.txt", b"second".as_slice()),
            ("third.tsv", b"third".as_slice()),
        ] {
            let path = root.0.join(name);
            fs::write(&path, bytes).expect("source file");
            references.push(
                registry
                    .register_user_selection(
                        access_scope.clone(),
                        &path,
                        NOW,
                        NOW + TEMPORARY_LIFETIME_MS,
                    )
                    .expect("source reference")
                    .reference_id,
            );
        }
        let store = ConversationAttachmentStore::new(&beichen_root, Arc::clone(&registry))
            .expect("conversation store");
        let requested = vec![
            references[2].clone(),
            references[0].clone(),
            references[1].clone(),
        ];

        let staged = store
            .stage_user_files(&person_id(), &requested, NOW)
            .expect("ordered stage");
        assert_eq!(
            staged
                .iter()
                .map(|attachment| attachment.display_name.as_str())
                .collect::<Vec<_>>(),
            ["third.tsv", "first.txt", "second.txt"]
        );
        let payloads = store
            .materialize_for_sidecar(&person_id(), &staged, NOW)
            .expect("ordered materialization");
        assert_eq!(
            payloads[0].mime_type.as_deref(),
            Some("text/tab-separated-values")
        );
        assert_eq!(
            payloads
                .iter()
                .map(|payload| payload.display_name.as_str())
                .collect::<Vec<_>>(),
            ["third.tsv", "first.txt", "second.txt"]
        );
        assert_eq!(
            payloads
                .iter()
                .map(|payload| fs::read(&payload.local_path).expect("staged bytes"))
                .collect::<Vec<_>>(),
            [b"third".to_vec(), b"first".to_vec(), b"second".to_vec()]
        );

        let error = store
            .stage_user_files(
                &person_id(),
                &[references[0].clone(), references[0].clone()],
                NOW,
            )
            .expect_err("duplicate references must be rejected by the store");
        assert_eq!(error.kind(), TransferErrorKind::InvalidRequest);
        assert_eq!(
            fs::read_dir(beichen_root.join(person_id()).join("uploads"))
                .expect("upload directory")
                .count(),
            3
        );
    }

    #[test]
    fn picker_audio_and_video_extensions_keep_their_media_kinds() {
        for (name, expected_kind, expected_mime) in [
            (
                "voice.aac",
                BeichenConversationMediaKind::Audio,
                "audio/aac",
            ),
            (
                "voice.opus",
                BeichenConversationMediaKind::Audio,
                "audio/opus",
            ),
            (
                "clip.m4v",
                BeichenConversationMediaKind::Video,
                "video/x-m4v",
            ),
            (
                "clip.mkv",
                BeichenConversationMediaKind::Video,
                "video/x-matroska",
            ),
        ] {
            let (kind, mime) = media_kind_and_mime(name);
            assert_eq!(kind, expected_kind, "{name}");
            assert_eq!(mime.as_deref(), Some(expected_mime), "{name}");
        }
    }

    #[test]
    fn media_preview_leases_stream_bounded_ranges_without_exposing_paths() {
        let root = TestRoot::new();
        let source_path = root.0.join("portrait.png");
        let bytes = b"bounded-preview-content";
        fs::write(&source_path, bytes).expect("preview source");
        let registry = Arc::new(ControlledFileRegistry::default());
        let source = registry
            .register_user_selection(
                scope(&person_id()).expect("scope"),
                &source_path,
                NOW,
                NOW + TEMPORARY_LIFETIME_MS,
            )
            .expect("source reference");
        let store = ConversationAttachmentStore::new(root.0.join("beichen"), Arc::clone(&registry))
            .expect("conversation store");
        let attachment = store
            .stage_user_files(&person_id(), &[source.reference_id], NOW)
            .expect("staged preview")
            .pop()
            .expect("attachment");
        assert!(
            attachment
                .capabilities
                .contains(&BeichenConversationAttachmentCapability::Preview)
        );

        let preview = store
            .open_preview(&person_id(), &attachment.attachment_id, NOW)
            .expect("preview lease");
        assert!(preview.preview_id.starts_with("preview-"));
        assert_eq!(preview.mime_type, "image/png");
        assert_eq!(
            store
                .release_preview(&"2".repeat(64), &preview.preview_id)
                .expect_err("another person must not release the preview")
                .kind(),
            TransferErrorKind::ReferenceRejected
        );
        let content = store
            .read_preview(&preview.preview_id, Some((2, Some(8))), NOW + 1)
            .expect("preview range");
        assert_eq!(content.bytes, bytes[2..=8]);
        assert_eq!(content.total_size_bytes, bytes.len() as u64);
        assert_eq!(content.range_start, 2);
        assert_eq!(content.range_end, 8);
        assert_eq!(
            store
                .read_preview(
                    &preview.preview_id,
                    Some((bytes.len() as u64, None)),
                    NOW + 1,
                )
                .expect_err("out-of-range reads must be rejected")
                .kind(),
            TransferErrorKind::InvalidRequest
        );

        store
            .release_preview(&person_id(), &preview.preview_id)
            .expect("release preview");
        assert_eq!(
            store
                .read_preview(&preview.preview_id, None, NOW + 2)
                .expect_err("released token must stop resolving")
                .kind(),
            TransferErrorKind::ReferenceRejected
        );
    }

    #[test]
    fn media_preview_ranges_clip_short_audio_at_eof_without_accepting_invalid_ranges() {
        for size in [0_usize, 12_530] {
            let root = TestRoot::new();
            let source_path = root.0.join("short-speech.wav");
            let bytes: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
            fs::write(&source_path, &bytes).expect("audio preview source");
            let registry = Arc::new(ControlledFileRegistry::default());
            let source = registry
                .register_user_selection(
                    scope(&person_id()).expect("scope"),
                    &source_path,
                    NOW,
                    NOW + TEMPORARY_LIFETIME_MS,
                )
                .expect("audio source reference");
            let store =
                ConversationAttachmentStore::new(root.0.join("beichen"), Arc::clone(&registry))
                    .expect("conversation store");
            let attachment = store
                .stage_user_files(&person_id(), &[source.reference_id], NOW)
                .expect("staged audio preview")
                .pop()
                .expect("audio attachment");
            let preview = store
                .open_preview(&person_id(), &attachment.attachment_id, NOW)
                .expect("audio preview lease");
            for range in [(8, Some(2)), (size as u64, None), (u64::MAX, None)] {
                assert_eq!(
                    store
                        .read_preview(&preview.preview_id, Some(range), NOW + 1)
                        .expect_err("invalid range must remain rejected")
                        .kind(),
                    TransferErrorKind::InvalidRequest,
                );
            }
            if size == 0 {
                assert_eq!(
                    store
                        .read_preview(&preview.preview_id, Some((0, Some(65_535))), NOW + 1)
                        .expect_err("empty media cannot satisfy a byte range")
                        .kind(),
                    TransferErrorKind::InvalidRequest,
                );
                continue;
            }
            for end in [Some(65_535), Some(u64::MAX), None] {
                let content = store
                    .read_preview(&preview.preview_id, Some((0, end)), NOW + 1)
                    .expect("valid audio range clipped to EOF");
                assert_eq!(content.bytes, bytes);
                assert_eq!(content.mime_type, "audio/wav");
                assert_eq!(content.total_size_bytes, 12_530);
                assert_eq!((content.range_start, content.range_end), (0, 12_529));
            }
            let content = store
                .read_preview(&preview.preview_id, Some((44, Some(87))), NOW + 1)
                .expect("bounded audio subrange");
            assert_eq!(content.bytes, bytes[44..=87]);
            assert_eq!((content.range_start, content.range_end), (44, 87));
            assert_eq!(content.total_size_bytes, 12_530);
        }
    }

    #[test]
    fn unicode_names_are_truncated_only_at_character_boundaries() {
        let value = format!("{}😀.pdf", "文".repeat(90));
        let public = safe_filename(&value, 255);
        let internal = safe_filename(&value, 180);

        assert!(public.len() <= 255);
        assert!(internal.len() <= 180);
        assert!(public.ends_with(".pdf"));
        assert!(internal.ends_with(".pdf"));
        assert!(std::str::from_utf8(public.as_bytes()).is_ok());
        assert!(std::str::from_utf8(internal.as_bytes()).is_ok());
    }

    #[test]
    fn failed_batch_rolls_back_files_and_discard_removes_staged_content() {
        let root = TestRoot::new();
        let source_path = root.0.join("source.txt");
        let beichen_root = root.0.join("beichen");
        fs::write(&source_path, b"rollback").expect("source file");
        let registry = Arc::new(ControlledFileRegistry::default());
        let source = registry
            .register_user_selection(
                scope(&person_id()).expect("scope"),
                &source_path,
                NOW,
                NOW + TEMPORARY_LIFETIME_MS,
            )
            .expect("source reference");
        let store = ConversationAttachmentStore::new(&beichen_root, Arc::clone(&registry))
            .expect("conversation store");

        assert!(
            store
                .stage_user_files(
                    &person_id(),
                    &[source.reference_id.clone(), "missing-reference".to_owned()],
                    NOW,
                )
                .is_err()
        );
        let upload_root = beichen_root.join(person_id()).join("uploads");
        assert_eq!(fs::read_dir(&upload_root).expect("uploads").count(), 0);

        let staged = store
            .stage_user_files(&person_id(), &[source.reference_id], NOW)
            .expect("staged")
            .pop()
            .expect("attachment");
        let payload = store
            .materialize_for_sidecar(&person_id(), std::slice::from_ref(&staged), NOW)
            .expect("payload");
        let staged_path = PathBuf::from(&payload[0].local_path);
        store
            .discard(&person_id(), &staged.attachment_id, NOW)
            .expect("discard");
        assert!(!staged_path.exists());
        assert!(
            store
                .materialize_for_sidecar(&person_id(), std::slice::from_ref(&staged), NOW,)
                .is_err()
        );
    }

    #[test]
    fn expired_temporary_file_is_deleted_on_next_access() {
        let root = TestRoot::new();
        let source_path = root.0.join("source.txt");
        let beichen_root = root.0.join("beichen");
        fs::write(&source_path, b"expires").expect("source file");
        let registry = Arc::new(ControlledFileRegistry::default());
        let source = registry
            .register_user_selection(
                scope(&person_id()).expect("scope"),
                &source_path,
                NOW,
                NOW + TEMPORARY_LIFETIME_MS * 2,
            )
            .expect("source reference");
        let store =
            ConversationAttachmentStore::new(&beichen_root, registry).expect("conversation store");
        let staged = store
            .stage_user_files(&person_id(), &[source.reference_id], NOW)
            .expect("staged")
            .pop()
            .expect("attachment");
        let payload = store
            .materialize_for_sidecar(&person_id(), std::slice::from_ref(&staged), NOW)
            .expect("payload");
        let staged_path = PathBuf::from(&payload[0].local_path);

        assert!(
            store
                .materialize_for_sidecar(
                    &person_id(),
                    std::slice::from_ref(&staged),
                    NOW + TEMPORARY_LIFETIME_MS,
                )
                .is_err()
        );
        assert!(!staged_path.exists());
    }
}
