//! A native response has a producer history ID and a separate temporary file handle.
//! Only an admitted message may translate between them. Never persist this index.

use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub(in super::super) struct NativeResponseBinding {
    scope: BeichenLocalAttachmentScope,
    epoch: String,
    request_id: String,
    producer_id: String,
    staged: BeichenConversationAttachment,
    expires_at: u64,
    digest: [u8; 32],
    copy: Option<ExactLocalFileRead>,
}

impl NativeResponseBinding {
    fn owns(&self, scope: &BeichenLocalAttachmentScope, epoch: &str, request: &str) -> bool {
        self.scope == *scope && self.epoch == epoch && self.request_id == request
    }

    fn matches_id(&self, id: &str) -> bool {
        self.producer_id == id || self.staged.attachment_id == id
    }
}

impl ConversationAttachmentStore {
    /// Called only for a normal native worker's sidecar frame, never for a renderer-supplied ID.
    #[allow(clippy::too_many_arguments)]
    pub fn stage_native_response_file(
        &self, scope: &BeichenLocalAttachmentScope, epoch: &str, request: &str,
        producer_id: &str, path: &Path, name: Option<&str>, previously_staged: bool, now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        if epoch.is_empty() || epoch.len() > 256 || request.is_empty() || request.len() > 128
            || !producer_id.strip_prefix("att_").is_some_and(|s| {
            s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) {
            return Err(invalid());
        }
        let _guard = self.local_attachment_guard.lock().map_err(|_| storage())?;
        let path = self.canonical_sidecar_file(&scope.person_id, path)?;
        self.ensure_roots(&scope.person_id, &super::super::scope(&scope.person_id)?)?;
        let name = match name.filter(|value| valid_display_name(value)) {
            Some(value) => value.to_owned(),
            None => safe_filename(&display_name(&path)?, 255),
        };
        let old = {
            let mut state = self.state.lock().map_err(|_| storage())?;
            let old = state.native_responses.iter().find(|item| item.matches_id(producer_id)).cloned();
            if let Some(old) = &old {
                if !old.owns(scope, epoch, request) || old.producer_id != producer_id
                    || old.expires_at <= now || old.staged.display_name != name
                    || state.attachments.get(&old.staged.attachment_id).is_none_or(|s| s.public != old.staged)
                {
                    return Err(rejected());
                }
            } else {
                if previously_staged || state.attachments.contains_key(producer_id) {
                    return Err(rejected());
                }
                state.native_responses.retain(|item| item.expires_at > now);
                // A discarded handle remains a refusal until its original deadline.
                if state.native_responses.iter().filter(|item| item.scope.person_id == scope.person_id).count()
                    >= MAX_TEMPORARY_CACHE_ATTACHMENTS * BEICHEN_CONVERSATION_MAX_ATTACHMENTS {
                    return Err(TransferError::new(TransferErrorKind::ControlUnavailable));
                }
            }
            old
        };
        if let Some(old) = old {
            if let Some(copy) = &old.copy { copy.verify().map_err(|_| rejected())?; }
            if checked_digest(&path, old.staged.size_bytes)?.0 != old.digest {
                return Err(TransferError::new(TransferErrorKind::SourceChanged));
            }
            return Ok(old.staged);
        }
        if self.borrowed_record(&scope.person_id, producer_id)?.is_some() {
            return Err(rejected());
        }
        let staged = self.stage_sidecar_file(&scope.person_id, &path, Some(&name), now)?;
        let bound = (|| {
            let record = self.stored_for_person(&scope.person_id, &staged.attachment_id)?;
            let (digest, copy) = checked_digest(&record.path, staged.size_bytes)?;
            let binding = NativeResponseBinding {
                scope: scope.clone(), epoch: epoch.to_owned(), request_id: request.to_owned(),
                producer_id: producer_id.to_owned(), staged: staged.clone(),
                expires_at: record.expires_at_unix_ms.ok_or_else(rejected)?,
                digest, copy,
            };
            let mut state = self.state.lock().map_err(|_| storage())?;
            if staged.attachment_id == producer_id
                || state.native_responses.iter().any(|item| item.matches_id(&staged.attachment_id))
                || state.attachments.get(&staged.attachment_id).is_none_or(|s| s.public != staged) {
                return Err(rejected());
            }
            state.native_responses.push(binding);
            Ok(())
        })();
        if let Err(error) = bound {
            let _ = self.discard(&scope.person_id, &staged.attachment_id, now);
            return Err(error);
        }
        Ok(staged)
    }

    fn bound_native_response(
        &self, scope: &BeichenLocalAttachmentScope, epoch: &str, request: &str, id: &str, now: u64,
    ) -> Result<Option<NativeResponseBinding>, TransferError> {
        let state = self.state.lock().map_err(|_| storage())?;
        let found = state.native_responses.iter().find(|item| item.matches_id(id));
        if found.is_some_and(|item| !item.owns(scope, epoch, request) || item.expires_at <= now
            || state.attachments.get(&item.staged.attachment_id).is_none_or(|s| s.public != item.staged)) {
            return Err(rejected());
        }
        Ok(found.cloned())
    }

    /// A delivered outbox item has no new file authority, even after a process restart.
    pub fn replay_delivered_native_response(
        &self, scope: &BeichenLocalAttachmentScope, epoch: &str, request: &str, producer_id: &str, now: u64,
    ) -> Result<Option<BeichenConversationAttachment>, TransferError> {
        let Some(old) = self.bound_native_response(scope, epoch, request, producer_id, now)? else {
            return Ok(None);
        };
        if old.producer_id != producer_id { return Err(rejected()); }
        if let Some(copy) = &old.copy {
            copy.verify().map_err(|_| rejected())?;
        } else {
            let record = self.stored_for_person(&scope.person_id, &old.staged.attachment_id)?;
            if checked_digest(&record.path, old.staged.size_bytes)?.0 != old.digest {
                return Err(TransferError::new(TransferErrorKind::SourceChanged));
            }
        }
        Ok(Some(old.staged))
    }

    /// This is an ID for the existing sidecar admission only, not a byte grant.
    pub fn native_message_history_attachment_id(
        &self, scope: &BeichenLocalAttachmentScope, epoch: &str, request: &str, id: &str, now: u64,
    ) -> Result<String, TransferError> {
        Ok(self.bound_native_response(scope, epoch, request, id, now)?
            .map_or_else(|| id.to_owned(), |item| item.producer_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_admitted_native_message_attachment(
        &self, scope: &BeichenLocalAttachmentScope, epoch: &str, request: &str, presented: &str,
        admitted: &str, now: u64,
    ) -> Result<(ExactLocalFileRead, BeichenConversationAttachment), TransferError> {
        let binding = self.bound_native_response(scope, epoch, request, presented, now)?;
        if admitted != binding.as_ref().map_or(presented, |item| item.producer_id.as_str()) {
            return Err(rejected());
        }
        let id = binding.as_ref().map_or(presented, |item| item.staged.attachment_id.as_str());
        let (file, public) = self.resolve_native_message_attachment(scope, id, now)?;
        if let Some(item) = binding {
            if item.staged != public { return Err(rejected()); }
            if item.copy.as_ref().is_some_and(|copy| copy != &file) { return Err(rejected()); }
        }
        Ok((file, public))
    }
}

fn checked_digest(path: &Path, expected: u64) -> Result<([u8; 32], Option<ExactLocalFileRead>), TransferError> {
    if expected > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES { return Err(invalid()); }
    let read = |path: &Path| -> Result<[u8; 32], TransferError> {
        let mut file = fs::File::open(path).map_err(|_| rejected())?.take(expected + 1);
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 16 * 1024];
        let mut length = 0u64;
        loop {
            let n = file.read(&mut buffer).map_err(|_| rejected())?;
            if n == 0 { break; }
            hash.update(&buffer[..n]);
            length += n as u64;
        }
        if length != expected { return Err(TransferError::new(TransferErrorKind::SourceChanged)); }
        Ok(hash.finalize().into())
    };
    #[cfg(windows)]
    {
        let file = ExactLocalFileRead::capture_selected(path).map_err(|_| rejected())?;
        let digest = file.with_verified_path(read).map_err(|_| rejected())??;
        Ok((digest, Some(file)))
    }
    #[cfg(not(windows))]
    read(path).map(|digest| (digest, None))
}
