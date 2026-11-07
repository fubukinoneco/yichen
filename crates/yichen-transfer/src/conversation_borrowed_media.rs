//! Native descriptors borrow the original immutable MemeLibrary source. No
//! second byte archive is created, and this owner never deletes that source.
use super::*;

const OWNER: &str = "beichen.meme_library.outgoing";
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BorrowedMediaSource {
    version: u16,
    owner: String,
    relative_path: String,
}

impl ConversationAttachmentStore {
    pub fn borrow_sidecar_media(
        &self,
        person: &str,
        path: &Path,
        id: &str,
        name: &str,
        media: &yichen_contracts::ConversationMediaRefV1,
        metadata: Option<yichen_contracts::ConversationAttachmentMetadataV1>,
        now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person)?;
        media.validate().map_err(|_| invalid())?;
        if metadata.as_ref().is_none_or(|value| value.meme.is_none())
            || !valid_display_name(name)
            || id.len() != 36
            || !id.starts_with("att_")
            || !id[4..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || now == 0
        {
            return Err(invalid());
        }
        let roots = self.ensure_roots(person, &scope(person)?)?;
        // A legacy native archive keeps its original bytes and descriptor.
        if let Ok(old) = self.stored_for_person(person, id) {
            let state = self.state.lock().map_err(|_| storage())?;
            if state.media_refs.values().any(|value| {
                value.attachment.attachment_id == id
                    && (value.media_ref.sha256 != media.sha256
                        || value.media_ref.byte_length != media.byte_length
                        || value.media_ref.mime_type != media.mime_type
                        || value.media_ref.width != media.width
                        || value.media_ref.height != media.height
                        || value.media_ref.animated != media.animated)
            }) {
                return Err(integrity());
            }
            if old.path.starts_with(&roots.favorite_path) {
                drop(state);
                return self.archive_sidecar_media(person, path, id, name, media, metadata, now);
            }
        }
        let source = source_descriptor(media)?;
        let canonical = self.borrowed_path(person, &source, media)?;
        if path.canonicalize().map_err(|_| reference())? != canonical {
            return Err(reference());
        }
        validate_source(&canonical, media)?;
        let public = BeichenConversationAttachment {
            attachment_id: id.into(),
            transfer_id: format!(
                "transfer-{}",
                &crate::integrity::sha256(format!("{person}:{id}:{}", media.sha256).as_bytes())
                    [..32]
            ),
            display_name: name.into(),
            media_kind: BeichenConversationMediaKind::Image,
            mime_type: Some(media.mime_type.clone()),
            size_bytes: media.byte_length,
            temporary: false,
            metadata,
            capabilities: attachment_capabilities(BeichenConversationMediaKind::Image, false),
        };
        public.validate().map_err(|_| invalid())?;
        let archived = ArchivedMedia {
            attachment: public.clone(),
            media_ref: media.clone(),
            native_source: Some(source),
        };
        self.persist_media_reference(&roots, &archived)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        self.restore_borrowed_media(person, &archived, &mut state)?;
        Ok(public)
    }

    pub(super) fn restore_borrowed_media(
        &self,
        person: &str,
        archived: &ArchivedMedia,
        state: &mut ConversationAttachmentState,
    ) -> Result<(), TransferError> {
        let source = archived.native_source.as_ref().ok_or_else(integrity)?;
        if archived.attachment.temporary
            || archived
                .attachment
                .metadata
                .as_ref()
                .is_none_or(|value| value.meme.is_none())
        {
            return Err(integrity());
        }
        validate_descriptor(source, &archived.media_ref)?;
        // The original source may have become unavailable. Keep its descriptor
        // without adopting a fallback or blocking unrelated attachments.
        if matches!(fs::symlink_metadata(self.beichen_root.join(person).join(&source.relative_path)),Err(error) if error.kind()==std::io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        let path = self.borrowed_path(person, source, &archived.media_ref)?;
        let parent = path.parent().ok_or_else(integrity)?;
        if let Some(saved) = state.attachments.get(&archived.attachment.attachment_id) {
            if saved.person_id != person
                || saved.path != path
                || saved.public.size_bytes != archived.media_ref.byte_length
            {
                return Err(integrity());
            }
        } else {
            let root = if let Some(root) = state.borrowed_roots.get(person) {
                root.clone()
            } else {
                let root = self
                    .registry
                    .register_root(TrustedAllowedRootRegistration {
                        scope: scope(person)?,
                        kind: FileReferenceRootKind::TransferStaging,
                        path: parent.to_path_buf(),
                        access: AllowedRootAccess::ReadOnly,
                    })
                    .map_err(|_| reference())?;
                state.borrowed_roots.insert(person.into(), root.clone());
                root
            };
            let selected = self
                .registry
                .issue_existing(
                    &root,
                    Path::new(path.file_name().ok_or_else(integrity)?),
                    FileReferenceLifetime::Persistent,
                    1,
                )
                .map_err(|_| reference())?;
            state.attachments.insert(
                archived.attachment.attachment_id.clone(),
                StoredAttachment {
                    person_id: person.into(),
                    reference_id: selected.reference_id,
                    path,
                    expires_at_unix_ms: None,
                    public: archived.attachment.clone(),
                    capture_origin: None,
                },
            );
        }
        state
            .media_refs
            .insert(media_reference_key(archived)?, archived.clone());
        Ok(())
    }

    fn borrowed_path(
        &self,
        person: &str,
        source: &BorrowedMediaSource,
        media: &yichen_contracts::ConversationMediaRefV1,
    ) -> Result<PathBuf, TransferError> {
        validate_descriptor(source, media)?;
        let person_root = self.beichen_root.join(person);
        let path = person_root.join(&source.relative_path);
        super::received_cache::check_cache_directory(
            &self.beichen_root,
            path.parent().ok_or_else(integrity)?,
        )?;
        let metadata = fs::symlink_metadata(&path).map_err(|_| reference())?;
        #[cfg(windows)]
        let linked = {
            use std::os::windows::fs::MetadataExt;
            metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let linked = metadata.file_type().is_symlink();
        if !metadata.is_file() || linked || metadata.len() != media.byte_length {
            return Err(integrity());
        }
        path.canonicalize().map_err(|_| reference())
    }

    pub(super) fn validate_borrowed_preview(
        &self,
        person: &str,
        id: &str,
    ) -> Result<(), TransferError> {
        let archived = {
            let state = self.state.lock().map_err(|_| storage())?;
            state
                .media_refs
                .values()
                .find(|value| value.attachment.attachment_id == id && value.native_source.is_some())
                .cloned()
        };
        if let Some(archived) = archived {
            let path = self.borrowed_path(
                person,
                archived.native_source.as_ref().ok_or_else(integrity)?,
                &archived.media_ref,
            )?;
            validate_source(&path, &archived.media_ref)?;
        }
        Ok(())
    }
}

fn source_descriptor(
    media: &yichen_contracts::ConversationMediaRefV1,
) -> Result<BorrowedMediaSource, TransferError> {
    media.validate().map_err(|_| invalid())?;
    let extension = match media.mime_type.as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return Err(invalid()),
    };
    Ok(BorrowedMediaSource {
        version: crate::CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION,
        owner: OWNER.into(),
        relative_path: format!("meme_library/outgoing/{}.{extension}", media.sha256),
    })
}
fn validate_descriptor(
    source: &BorrowedMediaSource,
    media: &yichen_contracts::ConversationMediaRefV1,
) -> Result<(), TransferError> {
    let expected = source_descriptor(media)?;
    if source.version != crate::CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION
        || source.owner != OWNER
        || source.relative_path != expected.relative_path
    {
        return Err(integrity());
    }
    Ok(())
}
fn validate_source(
    path: &Path,
    media: &yichen_contracts::ConversationMediaRefV1,
) -> Result<(), TransferError> {
    let file = fs::File::open(path).map_err(|_| reference())?;
    let mut bytes = Vec::with_capacity(media.byte_length as usize);
    file.take(media.byte_length + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| reference())?;
    validate_conversation_media_bytes(media, &bytes).map_err(|_| integrity())
}
fn invalid() -> TransferError {
    TransferError::new(TransferErrorKind::InvalidRequest)
}
fn integrity() -> TransferError {
    TransferError::new(TransferErrorKind::StorageIntegrity)
}
fn storage() -> TransferError {
    TransferError::new(TransferErrorKind::StorageUnavailable)
}
fn reference() -> TransferError {
    TransferError::new(TransferErrorKind::ReferenceRejected)
}
