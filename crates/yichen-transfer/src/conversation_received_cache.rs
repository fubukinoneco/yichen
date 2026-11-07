//! New receiver materialization stays in the existing attachment owner. Its
//! exact accepted Run, not a timer or UI close, grants byte-retirement eligibility.
use super::*;
use crate::CONVERSATION_RECEIVE_CACHE_SCHEMA_VERSION as CACHE_VERSION;
use std::collections::BTreeSet;
use std::io::Write;

const MAX_CACHE_FILES: usize = MAX_TEMPORARY_CACHE_ATTACHMENTS * 3;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CachedReceivedMedia {
    version: u16,
    person_id: String,
    owner_key: String,
    archived: ArchivedMedia,
    run_id: Option<String>,
    run_released: bool,
    publication_keys: BTreeSet<String>,
    expires_at_unix_ms: Option<u64>,
}
impl CachedReceivedMedia {
    pub(super) fn attachment_id(&self) -> &str {
        &self.archived.attachment.attachment_id
    }
    pub(super) fn holds_publication(&self, key: &str) -> bool {
        self.publication_keys.contains(key)
    }
    pub(super) fn matches(
        &self,
        person: &str,
        media: &yichen_contracts::ConversationMediaRefV1,
        metadata: &yichen_contracts::ConversationAttachmentMetadataV1,
    ) -> bool {
        self.person_id == person
            && self.archived.media_ref == *media
            && self.archived.attachment.metadata.as_ref() == Some(metadata)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationReceivedMediaRunHold {
    pub attachment_id: String,
    pub sha256: String,
    pub run_id: String,
}

impl ConversationAttachmentStore {
    pub fn cache_received_media(
        &self,
        person: &str,
        snapshot: &super::super::conversation_media::VerifiedConversationMediaSnapshot,
        display_name: &str,
        metadata: Option<yichen_contracts::ConversationAttachmentMetadataV1>,
        owner_key: &str,
        now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person)?;
        if !valid_key(owner_key) || !valid_display_name(display_name) || now == 0 {
            return Err(invalid());
        }
        let encoded = serde_json::to_vec(&(
            "yichen.conversation.received-cache.v1",
            person,
            owner_key,
            snapshot.namespace(),
            snapshot.media_ref(),
            display_name,
            &metadata,
        ))
        .map_err(|_| invalid())?;
        let id = format!("att_{}", &crate::integrity::sha256(&encoded)[..32]);
        let roots = self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        if let Some(saved) = state.received_cache.get(&id) {
            if saved.owner_key != owner_key || saved.archived.media_ref != *snapshot.media_ref() {
                return Err(integrity());
            }
            return Ok(saved.archived.attachment.clone());
        }
        let mut count = 0usize;
        let mut total = 0u64;
        for (index, entry) in fs::read_dir(&roots.receiver_cache_path)
            .map_err(|_| storage())?
            .enumerate()
        {
            if index >= MAX_CACHE_FILES {
                return Err(invalid());
            }
            let path = entry.map_err(|_| storage())?.path();
            let meta = check_cache_file(&path)?;
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                count += 1;
                total = total.checked_add(meta.len()).ok_or_else(invalid)?;
            }
        }
        if count >= MAX_TEMPORARY_CACHE_ATTACHMENTS
            || total
                .checked_add(snapshot.media_ref().byte_length)
                .is_none_or(|n| n > MAX_TEMPORARY_CACHE_BYTES)
        {
            return Err(invalid());
        }
        let mut bytes = Vec::with_capacity(snapshot.media_ref().byte_length as usize);
        let mut offset = 0;
        while offset < snapshot.media_ref().byte_length {
            let length = (snapshot.media_ref().byte_length - offset).min(1_048_576) as u32;
            bytes.extend(snapshot.read(offset, length).map_err(|_| integrity())?);
            offset += u64::from(length);
        }
        validate_conversation_media_bytes(snapshot.media_ref(), &bytes).map_err(|_| integrity())?;
        let public = BeichenConversationAttachment {
            attachment_id: id.clone(),
            transfer_id: format!("transfer-{}", &crate::integrity::sha256(&encoded)[..32]),
            display_name: display_name.into(),
            media_kind: BeichenConversationMediaKind::Image,
            mime_type: Some(snapshot.media_ref().mime_type.clone()),
            size_bytes: snapshot.media_ref().byte_length,
            temporary: true,
            metadata,
            capabilities: vec![
                BeichenConversationAttachmentCapability::SaveAs,
                BeichenConversationAttachmentCapability::Favorite,
                BeichenConversationAttachmentCapability::Preview,
            ],
        };
        public.validate().map_err(|_| invalid())?;
        let value = CachedReceivedMedia {
            version: CACHE_VERSION,
            person_id: person.into(),
            owner_key: owner_key.into(),
            archived: ArchivedMedia {
                attachment: public.clone(),
                media_ref: snapshot.media_ref().clone(),
                native_source: None,
            },
            run_id: None,
            run_released: false,
            publication_keys: BTreeSet::new(),
            expires_at_unix_ms: None,
        };
        let path = roots.receiver_cache_path.join(cache_name(&value)?);
        write_new_identical(&path, &bytes)?;
        write_cache_record(&roots, &value)?;
        self.register_received_cache(&roots, &value, &mut state)?;
        Ok(public)
    }

    pub fn bind_received_media_run(
        &self,
        person: &str,
        attachment_id: &str,
        run_id: &str,
    ) -> Result<(), TransferError> {
        if !valid_run(run_id) {
            return Err(invalid());
        }
        let roots = self.ensure_roots(person, &scope(person)?)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let Some(saved) = state
            .received_cache
            .get(attachment_id)
            .filter(|value| value.person_id == person)
        else {
            // An old permanent archive is deliberately not adopted or retired.
            return Ok(());
        };
        if saved.run_id.as_deref().is_some_and(|old| old != run_id) {
            return Err(integrity());
        }
        let mut saved = saved.clone();
        saved.run_id = Some(run_id.into());
        write_cache_record(&roots, &saved)?;
        state.received_cache.insert(attachment_id.into(), saved);
        Ok(())
    }

    pub fn received_media_run_holds(
        &self,
        person: &str,
        now: u64,
    ) -> Result<Vec<ConversationReceivedMediaRunHold>, TransferError> {
        self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let state = self.state.lock().map_err(|_| storage())?;
        Ok(state
            .received_cache
            .values()
            .filter(|value| value.person_id == person)
            .filter_map(|value| {
                value
                    .run_id
                    .as_ref()
                    .map(|run| ConversationReceivedMediaRunHold {
                        attachment_id: value.archived.attachment.attachment_id.clone(),
                        sha256: value.archived.media_ref.sha256.clone(),
                        run_id: run.clone(),
                    })
            })
            .collect())
    }

    /// The trusted native caller has just re-read the exact original Run and
    /// every response as known terminal. An unknown read never calls this.
    pub fn release_received_media_run(
        &self,
        person: &str,
        hold: &ConversationReceivedMediaRunHold,
        now: u64,
    ) -> Result<(), TransferError> {
        if now == 0 {
            return Err(invalid());
        }
        let roots = self.ensure_roots(person, &scope(person)?)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let saved = state
            .received_cache
            .get(&hold.attachment_id)
            .filter(|value| {
                value.person_id == person
                    && value.run_id.as_deref() == Some(hold.run_id.as_str())
                    && value.archived.media_ref.sha256 == hold.sha256
            })
            .ok_or_else(integrity)?;
        if !saved.run_released {
            let mut saved = saved.clone();
            saved.run_released = true;
            if saved.publication_keys.is_empty() {
                saved.expires_at_unix_ms = Some(now.checked_add(self.cache_retention.received_media_ttl_ms).ok_or_else(invalid)?);
            }
            write_cache_record(&roots, &saved)?;
            state
                .received_cache
                .insert(hold.attachment_id.clone(), saved);
        }
        drop(state);
        self.purge_received_cache(person, &hold.attachment_id, now)
    }

    pub(super) fn restore_received_cache(
        &self,
        person: &str,
        roots: &PersonRoots,
        state: &mut ConversationAttachmentState,
    ) -> Result<(), TransferError> {
        for (index, entry) in fs::read_dir(&roots.receiver_cache_path)
            .map_err(|_| storage())?
            .enumerate()
        {
            if index >= MAX_CACHE_FILES {
                return Err(invalid());
            }
            let path = entry.map_err(|_| storage())?.path();
            check_cache_file(&path)?;
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(|_| storage())?;
            if bytes.len() > 16_384 {
                return Err(invalid());
            }
            let saved: CachedReceivedMedia =
                serde_json::from_slice(&bytes).map_err(|_| integrity())?;
            if saved.version != CACHE_VERSION
                || saved.person_id != person
                || !valid_key(&saved.owner_key)
                || saved.run_id.as_deref().is_some_and(|run| !valid_run(run))
                || saved.run_released && saved.run_id.is_none()
                || saved.expires_at_unix_ms.is_some()
                    && (!saved.run_released || !saved.publication_keys.is_empty())
                || saved.publication_keys.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS
                || saved.publication_keys.iter().any(|key| !valid_key(key))
                || path != record_path(roots, &saved.archived.attachment.attachment_id)
            {
                return Err(integrity());
            }
            saved
                .archived
                .attachment
                .validate()
                .map_err(|_| integrity())?;
            saved
                .archived
                .media_ref
                .validate()
                .map_err(|_| integrity())?;
            if saved.archived.native_source.is_some()
                || !saved.archived.attachment.temporary
                || saved.archived.attachment.size_bytes != saved.archived.media_ref.byte_length
                || saved.archived.attachment.mime_type.as_deref()
                    != Some(saved.archived.media_ref.mime_type.as_str())
            {
                return Err(integrity());
            }
            self.register_received_cache(roots, &saved, state)?;
        }
        Ok(())
    }

    pub(super) fn hold_received_media_publication(
        &self,
        person: &str,
        id: &str,
        key: &str,
    ) -> Result<(), TransferError> {
        if !valid_key(key) {
            return Err(invalid());
        }
        let roots = self.ensure_roots(person, &scope(person)?)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let mut saved = state
            .received_cache
            .get(id)
            .filter(|saved| saved.person_id == person)
            .cloned()
            .ok_or_else(integrity)?;
        if saved.publication_keys.len() >= MAX_TEMPORARY_CACHE_ATTACHMENTS
            && !saved.publication_keys.contains(key)
        {
            return Err(invalid());
        }
        saved.publication_keys.insert(key.into());
        saved.expires_at_unix_ms = None;
        write_cache_record(&roots, &saved)?;
        state.received_cache.insert(id.into(), saved);
        Ok(())
    }
    pub(super) fn complete_received_media_publication(
        &self,
        person: &str,
        id: &str,
        key: &str,
        now: u64,
    ) -> Result<(), TransferError> {
        let roots = self.ensure_roots(person, &scope(person)?)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let mut saved = state
            .received_cache
            .get(id)
            .filter(|saved| saved.person_id == person)
            .cloned()
            .ok_or_else(integrity)?;
        if !saved.publication_keys.remove(key) {
            return Ok(());
        }
        if saved.publication_keys.is_empty() && saved.run_released {
            saved.expires_at_unix_ms = Some(now.checked_add(self.cache_retention.received_media_ttl_ms).ok_or_else(invalid)?);
        }
        write_cache_record(&roots, &saved)?;
        state.received_cache.insert(id.into(), saved);
        Ok(())
    }

    fn register_received_cache(
        &self,
        roots: &PersonRoots,
        saved: &CachedReceivedMedia,
        state: &mut ConversationAttachmentState,
    ) -> Result<(), TransferError> {
        let name = cache_name(saved)?;
        let path = roots.receiver_cache_path.join(&name);
        match fs::symlink_metadata(&path) {
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && saved.expires_at_unix_ms.is_some() =>
            {
                state.received_cache.insert(
                    saved.archived.attachment.attachment_id.clone(),
                    saved.clone(),
                );
                return Ok(());
            }
            Err(_) => return Err(storage()),
            Ok(_) => {}
        }
        if check_cache_file(&path)?.len() != saved.archived.media_ref.byte_length {
            return Err(integrity());
        }
        let reference = self
            .registry
            .issue_existing(
                &roots.receiver_cache_root_id,
                Path::new(&name),
                FileReferenceLifetime::Persistent,
                1,
            )
            .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let id = &saved.archived.attachment.attachment_id;
        if state.attachments.contains_key(id) {
            return Err(integrity());
        }
        state.attachments.insert(
            id.clone(),
            StoredAttachment {
                person_id: saved.person_id.clone(),
                reference_id: reference.reference_id,
                path,
                expires_at_unix_ms: None,
                public: saved.archived.attachment.clone(),
                capture_origin: None,
            },
        );
        state.media_refs.insert(
            media_reference_key(&saved.archived)?,
            saved.archived.clone(),
        );
        state.received_cache.insert(id.clone(), saved.clone());
        Ok(())
    }

    // TTL is only a minimum age. Only the exact current owner read above may
    // retire bytes; a past proof, cold start or ordinary access cannot do so.
    fn purge_received_cache(&self, person: &str, id: &str, now: u64) -> Result<(), TransferError> {
        let mut state = self.state.lock().map_err(|_| storage())?;
        let expired = state
            .received_cache
            .values()
            .filter(|saved| {
                saved.person_id == person
                    && saved.archived.attachment.attachment_id == id
                    && saved.run_released
                    && saved.publication_keys.is_empty()
                    && saved.expires_at_unix_ms.is_some_and(|expiry| expiry <= now)
                    && !state.previews.values().any(|preview| {
                        preview.attachment_id == saved.archived.attachment.attachment_id
                            && preview.expires_at_unix_ms > now
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        for saved in expired {
            let roots = state.roots.get(&saved.person_id).ok_or_else(integrity)?;
            let path = roots.receiver_cache_path.join(cache_name(&saved)?);
            check_cache_directory(&self.beichen_root, &roots.receiver_cache_path)?;
            remove_cache_file(&path)?;
            remove_cache_file(&record_path(
                roots,
                &saved.archived.attachment.attachment_id,
            ))?;
            if let Some(stored) = state
                .attachments
                .remove(&saved.archived.attachment.attachment_id)
            {
                let _ = self.registry.revoke_reference(&stored.reference_id);
            }
            state.media_refs.retain(|_, value| {
                value.attachment.attachment_id != saved.archived.attachment.attachment_id
            });
            state
                .received_cache
                .remove(&saved.archived.attachment.attachment_id);
        }
        Ok(())
    }
}

fn cache_name(saved: &CachedReceivedMedia) -> Result<String, TransferError> {
    let extension = match saved.archived.media_ref.mime_type.as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return Err(invalid()),
    };
    let id = &saved.archived.attachment.attachment_id;
    if id.len() != 36 || !id.starts_with("att_") || !valid_key32(&id[4..]) {
        return Err(integrity());
    }
    Ok(format!("{id}.{extension}"))
}
fn record_path(roots: &PersonRoots, id: &str) -> PathBuf {
    roots.receiver_cache_path.join(format!("{id}.json"))
}
fn write_cache_record(
    roots: &PersonRoots,
    value: &CachedReceivedMedia,
) -> Result<(), TransferError> {
    let bytes = serde_json::to_vec(value).map_err(|_| integrity())?;
    let target = record_path(roots, &value.archived.attachment.attachment_id);
    if target.exists() {
        check_cache_file(&target)?;
    }
    let pending = target.with_extension(format!("{}.part", random_hex()?));
    write_new_identical(&pending, &bytes)?;
    fs::rename(pending, target).map_err(|_| storage())
}
fn write_new_identical(path: &Path, bytes: &[u8]) -> Result<(), TransferError> {
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| storage()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if check_cache_file(path)?.len() != bytes.len() as u64
                || fs::read(path).map_err(|_| storage())? != bytes
            {
                return Err(integrity());
            }
            Ok(())
        }
        Err(_) => Err(storage()),
    }
}
fn remove_cache_file(path: &Path) -> Result<(), TransferError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(storage()),
        Ok(_) => {}
    }
    check_cache_file(path)?;
    fs::remove_file(path).map_err(|_| storage())
}
fn check_cache_file(path: &Path) -> Result<fs::Metadata, TransferError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| storage())?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(integrity());
    }
    Ok(metadata)
}
pub(super) fn check_cache_directory(root: &Path, path: &Path) -> Result<(), TransferError> {
    let relative = path.strip_prefix(root).map_err(|_| integrity())?;
    let mut current = root.to_path_buf();
    for part in relative.components() {
        if !matches!(part, std::path::Component::Normal(_)) {
            return Err(integrity());
        }
        current.push(part);
        let metadata = fs::symlink_metadata(&current).map_err(|_| storage())?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(integrity());
        }
    }
    Ok(())
}
fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}
fn valid_run(run: &str) -> bool {
    !run.is_empty()
        && run.len() <= 128
        && run.is_ascii()
        && !run.chars().any(|c| c.is_whitespace() || c.is_control())
}
fn valid_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn valid_key32(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_image_received_owners_release_only_the_original_matching_publication_key() {
        let root = std::env::temp_dir().join(format!(
            "yichen-received-publication-test-{}-{}",
            std::process::id(),
            random_hex().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let person = "1".repeat(64);
        let store = ConversationAttachmentStore::new(
            root.join("beichen"),
            Arc::new(ControlledFileRegistry::default()),
        )
        .unwrap();
        let roots = store
            .ensure_roots(&person, &scope(&person).unwrap())
            .unwrap();
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 3)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let bytes = encoded.into_inner();
        let media = yichen_contracts::ConversationMediaRefV1 {
            version: 1,
            media_id: "a".repeat(32),
            sha256: crate::integrity::sha256(&bytes),
            byte_length: bytes.len() as u64,
            mime_type: "image/png".into(),
            width: 2,
            height: 3,
            animated: false,
        };
        let metadata = yichen_contracts::ConversationAttachmentMetadataV1::default();
        for token in ["b", "c"] {
            let saved = CachedReceivedMedia {
                version: CACHE_VERSION,
                person_id: person.clone(),
                owner_key: token.repeat(64),
                archived: ArchivedMedia {
                    attachment: BeichenConversationAttachment {
                        attachment_id: format!("att_{}", token.repeat(32)),
                        transfer_id: format!("transfer-{}", token.repeat(32)),
                        display_name: "image.png".into(),
                        media_kind: BeichenConversationMediaKind::Image,
                        mime_type: Some(media.mime_type.clone()),
                        size_bytes: media.byte_length,
                        temporary: true,
                        metadata: Some(metadata.clone()),
                        capabilities: attachment_capabilities(
                            BeichenConversationMediaKind::Image,
                            true,
                        ),
                    },
                    media_ref: media.clone(),
                    native_source: None,
                },
                run_id: Some(format!("run-{token}")),
                run_released: false,
                publication_keys: BTreeSet::new(),
                expires_at_unix_ms: None,
            };
            fs::write(
                roots.receiver_cache_path.join(cache_name(&saved).unwrap()),
                &bytes,
            )
            .unwrap();
            write_cache_record(&roots, &saved).unwrap();
            store
                .register_received_cache(&roots, &saved, &mut store.state.lock().unwrap())
                .unwrap();
        }
        let (other, original) = {
            let state = store.state.lock().unwrap();
            let mut values = state.received_cache.values();
            (
                values.next().unwrap().attachment_id().to_owned(),
                values.next().unwrap().attachment_id().to_owned(),
            )
        };
        let known = "d".repeat(64);
        let unknown = "e".repeat(64);
        store
            .hold_received_media_publication(&person, &other, &unknown)
            .unwrap();
        store
            .hold_received_media_publication(&person, &original, &known)
            .unwrap();
        store
            .complete_media_publication(&person, &media, &metadata, &known, 100)
            .unwrap();
        let state = store.state.lock().unwrap();
        assert!(state.received_cache[&original].publication_keys.is_empty());
        assert_eq!(
            state.received_cache[&other].publication_keys,
            BTreeSet::from([unknown])
        );
        drop(state);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}
