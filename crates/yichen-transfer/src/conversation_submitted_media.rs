//! The original attachment owner freezes selected bytes in place for an exact
//! publication. This is retention metadata, never a second delivery journal.
use super::*;
use crate::CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION as LEGACY_CACHE_VERSION;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

const OWNER: &str = "yichen.conversation.selected-media.v1";
pub const CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V2: u16 = 2;
pub const CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3: u16 = 3;
const CACHE_VERSION: u16 = CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V2;
const CHART_CACHE_VERSION: u16 = CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3;
const SNAPSHOT_OWNER: &str = "yichen.conversation.meme-snapshot.v2";
const GENERATED_CHART_OWNER: &str = "yichen.conversation.generated-chart.v1";
#[cfg(test)]
const CACHE_TTL_MS: u64 = DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SubmittedMedia {
    version: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<ConversationSubmittedMediaKind>,
    owner: String,
    person_id: String,
    source_name: String,
    blob: SubmittedBlob,
    publication_keys: BTreeSet<String>,
    expires_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot: Option<ConversationMemeSnapshotRefV2>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generated_chart: Option<ConversationGeneratedChartRefV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generated_chart_source: Option<ConversationGeneratedChartSourceV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    producer: Option<ConversationSubmittedMediaRunHold>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    producer_released: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    publication_aliases: BTreeMap<String, Vec<yichen_contracts::ConversationMediaRefV1>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    materialization_complete: bool,
}
impl SubmittedMedia {
    pub(super) fn is_held(&self) -> bool {
        !self.publication_keys.is_empty() || self.producer.is_some() && !self.producer_released
    }
    pub(super) fn is_registered_output(&self) -> bool { self.snapshot.is_some() || self.generated_chart.is_some() }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationMemeSnapshotRefV2 {
    pub version: u16,
    pub owner: String,
    pub person_id: String,
    pub request_id: String,
    pub snapshot_id: String,
    pub attachment_id: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationSubmittedMediaRunHold {
    pub version: u16,
    pub run_id: String,
    pub tool_execution_id: Option<String>,
    pub request_id: String,
    pub snapshot_id: String,
    pub attachment_id: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ConversationSubmittedMediaKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSubmittedMediaKind {
    GeneratedChart,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationGeneratedChartRefV1 {
    pub version: u16,
    pub owner: String,
    pub person_id: String,
    pub request_id: String,
    pub snapshot_id: String,
    pub attachment_id: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationGeneratedChartSourceV1 {
    pub scope: String,
    pub relative_path: String,
    pub chart_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationGeneratedChartProducerV1 {
    pub run_id: String,
    pub tool_execution_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationGeneratedChartRequestV1 {
    pub version: u16,
    pub request_id: String,
    pub attachment_id: String,
    pub display_name: String,
    pub media_ref: yichen_contracts::ConversationMediaRefV1,
    pub producer: ConversationGeneratedChartProducerV1,
    pub source: ConversationGeneratedChartSourceV1,
}

#[derive(Clone, Serialize)]
pub struct ConversationGeneratedChartResultV1 {
    pub version: u16,
    pub generated_chart_ref: ConversationGeneratedChartRefV1,
    pub local_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationMemeSnapshotProducerV2 {
    pub run_id: String,
    pub tool_execution_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationMemeSnapshotRequestV2 {
    pub version: u16,
    pub request_id: String,
    pub attachment_id: String,
    pub display_name: String,
    pub media_ref: yichen_contracts::ConversationMediaRefV1,
    pub metadata: yichen_contracts::ConversationAttachmentMetadataV1,
    pub variant: String,
    pub producer: Option<ConversationMemeSnapshotProducerV2>,
    pub draft_request_id: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct ConversationMemeSnapshotResultV2 {
    pub version: u16,
    pub snapshot_ref: ConversationMemeSnapshotRefV2,
    pub local_path: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SubmittedBlob {
    Image {
        archived: ArchivedMedia,
    },
    File {
        attachment: BeichenConversationAttachment,
        file_ref: yichen_contracts::ConversationFileRefV1,
    },
}
impl SubmittedBlob {
    fn attachment(&self) -> &BeichenConversationAttachment {
        match self {
            Self::Image { archived } => &archived.attachment,
            Self::File { attachment, .. } => attachment,
        }
    }
    fn length(&self) -> u64 {
        self.attachment().size_bytes
    }
    fn validate(&self) -> Result<(), TransferError> {
        self.attachment().validate().map_err(|_| integrity())?;
        match self {
            Self::Image { archived } => {
                archived.media_ref.validate().map_err(|_| integrity())?;
                if archived.native_source.is_some()
                    || archived.attachment.metadata.is_none()
                    || archived.attachment.size_bytes != archived.media_ref.byte_length
                    || archived.attachment.mime_type.as_deref()
                        != Some(archived.media_ref.mime_type.as_str())
                {
                    return Err(integrity());
                }
            }
            Self::File {
                attachment,
                file_ref,
            } => {
                file_ref.validate().map_err(|_| integrity())?;
                if attachment.attachment_id != format!("att_{}", file_ref.file_id)
                    || attachment.size_bytes != file_ref.byte_length
                    || attachment
                        .mime_type
                        .as_deref()
                        .unwrap_or("application/octet-stream")
                        != file_ref.mime_type
                {
                    return Err(integrity());
                }
            }
        }
        Ok(())
    }
    fn validate_bytes(&self, path: &Path) -> Result<(), TransferError> {
        if regular(path)?.len() != self.length() {
            return Err(integrity());
        }
        let bytes = fs::read(path).map_err(|_| storage())?;
        match self {
            Self::Image { archived } => {
                validate_conversation_media_bytes(&archived.media_ref, &bytes)
                    .map_err(|_| integrity())
            }
            Self::File { file_ref, .. } => {
                if crate::integrity::sha256(&bytes) == file_ref.sha256 {
                    Ok(())
                } else {
                    Err(integrity())
                }
            }
        }
    }
}

impl ConversationAttachmentStore {
    /// A chart source is derived from the authenticated person and original Run.
    /// It is copied into the existing submitted owner; its source is never removed here.
    pub fn freeze_generated_chart(
        &self, person: &str, request: &ConversationGeneratedChartRequestV1, now: u64,
    ) -> Result<ConversationGeneratedChartResultV1, TransferError> {
        self.materialize_generated_chart(person, request, now, false)
    }

    pub fn resume_generated_chart(
        &self, person: &str, request: &ConversationGeneratedChartRequestV1, now: u64,
    ) -> Result<Option<ConversationGeneratedChartResultV1>, TransferError> {
        validate_generated_chart_request(person, request, now)?;
        self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        if !self.state.lock().map_err(|_| storage())?.submitted_media.get(&request.attachment_id)
            .is_some_and(|saved| saved.person_id == person && saved.generated_chart.is_some()) { return Ok(None); }
        self.materialize_generated_chart(person, request, now, true).map(Some)
    }

    fn materialize_generated_chart(
        &self, person: &str, request: &ConversationGeneratedChartRequestV1, now: u64, existing_only: bool,
    ) -> Result<ConversationGeneratedChartResultV1, TransferError> {
        validate_generated_chart_request(person, request, now)?;
        let roots = self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let transfer_id = format!("transfer-{}", &crate::integrity::sha256(
            format!("{person}:{}:{}", request.attachment_id, request.media_ref.sha256).as_bytes())[..32]);
        let source_name = format!("{}--{transfer_id}--generated-chart.png", request.attachment_id);
        let public = BeichenConversationAttachment {
            attachment_id: request.attachment_id.clone(), transfer_id,
            display_name: request.display_name.clone(), media_kind: BeichenConversationMediaKind::Image,
            mime_type: Some(request.media_ref.mime_type.clone()), size_bytes: request.media_ref.byte_length,
            temporary: true, metadata: Some(Default::default()),
            capabilities: attachment_capabilities(BeichenConversationMediaKind::Image, true),
        };
        let blob = SubmittedBlob::Image { archived: ArchivedMedia {
            attachment: public.clone(), media_ref: request.media_ref.clone(), native_source: None,
        }};
        blob.validate()?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let mut saved = if let Some(saved) = state.submitted_media.get(&request.attachment_id) {
            let chart = saved.generated_chart.as_ref().ok_or_else(integrity)?;
            if saved.person_id != person || chart.request_id != request.request_id
                || saved.source_name != source_name || saved.generated_chart_source.as_ref() != Some(&request.source)
                || serde_json::to_vec(&saved.blob).map_err(|_| integrity())? != serde_json::to_vec(&blob).map_err(|_| integrity())?
                || saved.producer.as_ref().map(|hold| (&hold.run_id, &hold.tool_execution_id))
                    != Some((&request.producer.run_id, &request.producer.tool_execution_id))
            { return Err(integrity()); }
            saved.clone()
        } else {
            if existing_only { return Err(TransferError::new(TransferErrorKind::ReferenceRejected)); }
            if state.attachments.contains_key(&request.attachment_id)
                || state.submitted_media.values().any(|saved| saved.person_id == person
                    && (saved.generated_chart.as_ref().is_some_and(|chart| chart.request_id == request.request_id)
                        || saved.snapshot.as_ref().is_some_and(|snapshot| snapshot.request_id == request.request_id)))
            { return Err(integrity()); }
            check_snapshot_capacity(&state, person, request.media_ref.byte_length)?;
            let chart = ConversationGeneratedChartRefV1 {
                version: 1, owner: GENERATED_CHART_OWNER.into(), person_id: person.into(),
                request_id: request.request_id.clone(), snapshot_id: generated_chart_identity(person, &request.request_id, &request.attachment_id, &request.media_ref.sha256),
                attachment_id: request.attachment_id.clone(), sha256: request.media_ref.sha256.clone(),
            };
            let producer = ConversationSubmittedMediaRunHold {
                version: CACHE_VERSION, run_id: request.producer.run_id.clone(), tool_execution_id: request.producer.tool_execution_id.clone(),
                request_id: chart.request_id.clone(), snapshot_id: chart.snapshot_id.clone(),
                attachment_id: chart.attachment_id.clone(), sha256: chart.sha256.clone(),
                kind: Some(ConversationSubmittedMediaKind::GeneratedChart),
            };
            SubmittedMedia {
                version: CHART_CACHE_VERSION, kind: Some(ConversationSubmittedMediaKind::GeneratedChart),
                owner: OWNER.into(), person_id: person.into(), source_name: source_name.clone(),
                blob: blob.clone(), publication_keys: BTreeSet::new(), expires_at_unix_ms: None,
                snapshot: None, generated_chart: Some(chart), generated_chart_source: Some(request.source.clone()),
                producer: Some(producer), producer_released: false, publication_aliases: BTreeMap::new(),
                draft_request_id: None, materialization_complete: false,
            }
        };
        let target = roots.submitted_media_path.join(&source_name);
        if saved.materialization_complete && !target.exists()
            || !saved.materialization_complete && saved.producer_released {
            return Err(integrity());
        }
        let bytes = if target.exists() {
            blob.validate_bytes(&target)?;
            None
        } else {
            let source = self.beichen_root.join(person).join("artifacts/data-chart")
                .join(&request.source.scope).join(&request.source.relative_path);
            super::received_cache::check_cache_directory(&self.beichen_root, source.parent().ok_or_else(integrity)?)?;
            if regular(&source)?.len() != request.media_ref.byte_length { return Err(integrity()); }
            let mut bytes = Vec::with_capacity(request.media_ref.byte_length as usize);
            fs::File::open(&source).map_err(|_| storage())?.take(request.media_ref.byte_length + 1)
                .read_to_end(&mut bytes).map_err(|_| storage())?;
            validate_conversation_media_bytes(&request.media_ref, &bytes).map_err(|_| integrity())?;
            Some(bytes)
        };
        // Commit the original owner before byte publication, as for selected media.
        if !saved.materialization_complete {
            write_record(&roots.submitted_media_path, &saved)?;
            state.submitted_media.insert(request.attachment_id.clone(), saved.clone());
        }
        if let Some(bytes) = bytes {
            let pending = target.with_file_name(format!("{source_name}.{}.part", random_hex()?));
            let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&pending).map_err(|_| storage())?;
            file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| storage())?;
            drop(file);
            fs::rename(pending, &target).map_err(|_| storage())?;
            blob.validate_bytes(&target)?;
        }
        if !saved.materialization_complete {
            saved.materialization_complete = true;
            write_record(&roots.submitted_media_path, &saved)?;
            state.submitted_media.insert(request.attachment_id.clone(), saved.clone());
        }
        let reference = self.registry.issue_existing(&roots.submitted_media_root_id, Path::new(&source_name),
            FileReferenceLifetime::Persistent, now).map_err(|_| invalid())?;
        if let Some(old) = state.attachments.insert(request.attachment_id.clone(), StoredAttachment {
            person_id: person.into(), reference_id: reference.reference_id, path: target.clone(), expires_at_unix_ms: None,
            public, capture_origin: None,
        }) { let _ = self.registry.revoke_reference(&old.reference_id); }
        if let SubmittedBlob::Image { archived } = &blob {
            state.media_refs.insert(media_reference_key(archived)?, archived.clone());
        }
        Ok(ConversationGeneratedChartResultV1 { version: 1, generated_chart_ref: saved.generated_chart.ok_or_else(integrity)?,
            local_path: target.to_str().ok_or_else(integrity)?.into() })
    }

    pub fn resolve_generated_chart(
        &self, person: &str, chart: &ConversationGeneratedChartRefV1, now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let state = self.state.lock().map_err(|_| storage())?;
        let saved = generated_chart_record(&state, person, chart)?;
        if !saved.materialization_complete { return Err(integrity()); }
        let stored = state.attachments.get(&chart.attachment_id).filter(|stored| stored.person_id == person).ok_or_else(integrity)?;
        saved.blob.validate_bytes(&stored.path)?;
        Ok(stored.public.clone())
    }

    pub fn generated_chart_reference(&self, person: &str, id: &str) -> Result<Option<ConversationGeneratedChartRefV1>, TransferError> {
        self.ensure_roots(person, &scope(person)?)?;
        Ok(self.state.lock().map_err(|_| storage())?.submitted_media.get(id)
            .filter(|saved| saved.person_id == person && saved.materialization_complete).and_then(|saved| saved.generated_chart.clone()))
    }

    pub fn hold_generated_chart_publication(
        &self, person: &str, chart: &ConversationGeneratedChartRefV1,
        media: &yichen_contracts::ConversationMediaRefV1, name: &str, metadata: &yichen_contracts::ConversationAttachmentMetadataV1,
        key: &str, now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        if !valid_key(key) || now == 0 { return Err(invalid()); }
        media.validate().map_err(|_| invalid())?;
        let roots = self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let mut saved = generated_chart_record(&state, person, chart)?.clone();
        if !saved.materialization_complete { return Err(integrity()); }
        let SubmittedBlob::Image { archived } = &saved.blob else { return Err(integrity()); };
        if !same_media_bytes(&archived.media_ref, media) || archived.attachment.display_name != name
            || archived.attachment.metadata.as_ref() != Some(metadata)
            || state.submitted_media.values().any(|other| other.person_id == person
                && other.blob.attachment().attachment_id != chart.attachment_id
                && other.publication_aliases.get(key).is_some_and(|aliases| aliases.contains(media)))
        { return Err(integrity()); }
        let stored = state.attachments.get(&chart.attachment_id).filter(|stored| stored.person_id == person).cloned().ok_or_else(integrity)?;
        saved.blob.validate_bytes(&stored.path)?;
        let aliases = saved.publication_aliases.entry(key.into()).or_default();
        if !aliases.contains(media) { aliases.push(media.clone()); }
        if aliases.len() > 4 || saved.publication_aliases.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS { return Err(invalid()); }
        saved.publication_keys.insert(key.into());
        saved.expires_at_unix_ms = None;
        write_record(&roots.submitted_media_path, &saved)?;
        let alias = ArchivedMedia { attachment: stored.public.clone(), media_ref: media.clone(), native_source: None };
        state.media_refs.insert(media_reference_key(&alias)?, alias);
        state.submitted_media.insert(chart.attachment_id.clone(), saved);
        Ok(stored.public)
    }

    /// Only the authenticated Desktop composition root calls this entry. No
    /// caller path is accepted: the source is one exact owner library variant.
    pub fn freeze_meme_snapshot(
        &self,
        person: &str,
        request: &ConversationMemeSnapshotRequestV2,
        now: u64,
    ) -> Result<ConversationMemeSnapshotResultV2, TransferError> {
        self.materialize_meme_snapshot(person, request, now, false)
    }

    /// A cold query may finish only an existing, still-authorized marker. It
    /// cannot create a request, resurrect retired bytes or renew any holder.
    pub fn resume_meme_snapshot(
        &self, person: &str, request: &ConversationMemeSnapshotRequestV2, now: u64,
    ) -> Result<Option<ConversationMemeSnapshotResultV2>, TransferError> {
        self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        if !self.state.lock().map_err(|_| storage())?.submitted_media.get(&request.attachment_id)
            .is_some_and(|saved| saved.person_id == person && saved.snapshot.is_some()) { return Ok(None); }
        self.materialize_meme_snapshot(person, request, now, true).map(Some)
    }

    fn materialize_meme_snapshot(
        &self, person: &str, request: &ConversationMemeSnapshotRequestV2, now: u64, existing_only: bool,
    ) -> Result<ConversationMemeSnapshotResultV2, TransferError> {
        validate_person_id(person)?;
        request.media_ref.validate().map_err(|_| invalid())?;
        yichen_contracts::ConversationContentAttachmentV1 { media_ref: request.media_ref.clone(),
            display_name: request.display_name.clone(), metadata: request.metadata.clone() }.validate().map_err(|_| invalid())?;
        if request.version != CACHE_VERSION || !valid_key(&request.request_id)
            || !valid_attachment_id(&request.attachment_id) || !valid_display_name(&request.display_name)
            || request.media_ref.media_id != request.attachment_id[4..]
            || request.metadata.meme.as_ref().is_none_or(|meme| !matches!((meme.variant, request.variant.as_str()),
                (yichen_contracts::ConversationMemeVariantV1::Small, "small") | (yichen_contracts::ConversationMemeVariantV1::Original, "original")))
            || !matches!(request.variant.as_str(), "small" | "original") || now == 0
            || request.producer.as_ref().is_some_and(|producer| !valid_identity(&producer.run_id)
                || producer.tool_execution_id.as_ref().is_some_and(|id| !valid_identity(id)))
            || (request.producer.is_some() == request.draft_request_id.is_some())
            || request.draft_request_id.as_ref().is_some_and(|id| !valid_identity(id))
        { return Err(invalid()); }
        let roots = self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let extension = image_extension(&request.media_ref.mime_type)?;
        let transfer_id = format!("transfer-{}", &crate::integrity::sha256(
            format!("{person}:{}:{}", request.attachment_id, request.media_ref.sha256).as_bytes())[..32]);
        let source_name = format!("{}--{transfer_id}--snapshot.{extension}", request.attachment_id);
        let public = BeichenConversationAttachment {
            attachment_id: request.attachment_id.clone(), transfer_id,
            display_name: request.display_name.clone(), media_kind: BeichenConversationMediaKind::Image,
            mime_type: Some(request.media_ref.mime_type.clone()), size_bytes: request.media_ref.byte_length,
            temporary: true, metadata: Some(request.metadata.clone()),
            capabilities: attachment_capabilities(BeichenConversationMediaKind::Image, true),
        };
        let blob = SubmittedBlob::Image { archived: ArchivedMedia {
            attachment: public.clone(), media_ref: request.media_ref.clone(), native_source: None,
        }};
        blob.validate()?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let mut saved = if let Some(saved) = state.submitted_media.get(&request.attachment_id) {
            let snapshot = saved.snapshot.as_ref().ok_or_else(integrity)?;
            if saved.person_id != person || snapshot.request_id != request.request_id
                || saved.source_name != source_name
                || serde_json::to_vec(&saved.blob).map_err(|_| integrity())? != serde_json::to_vec(&blob).map_err(|_| integrity())?
                || saved.producer.as_ref().map(|hold| (&hold.run_id, &hold.tool_execution_id))
                    != request.producer.as_ref().map(|producer| (&producer.run_id, &producer.tool_execution_id))
                || saved.draft_request_id != request.draft_request_id
            { return Err(integrity()); }
            saved.clone()
        } else {
            if existing_only { return Err(TransferError::new(TransferErrorKind::ReferenceRejected)); }
            if state.attachments.contains_key(&request.attachment_id)
                || state.submitted_media.values().any(|saved| saved.snapshot.as_ref()
                    .is_some_and(|snapshot| snapshot.person_id == person && snapshot.request_id == request.request_id)
                    || saved.generated_chart.as_ref().is_some_and(|chart| chart.person_id == person && chart.request_id == request.request_id))
            { return Err(integrity()); }
            check_snapshot_capacity(&state, person, request.media_ref.byte_length)?;
            let snapshot = ConversationMemeSnapshotRefV2 {
                version: CACHE_VERSION, owner: SNAPSHOT_OWNER.into(), person_id: person.into(),
                request_id: request.request_id.clone(), snapshot_id: snapshot_identity(person, &request.request_id, &request.attachment_id, &request.media_ref.sha256),
                attachment_id: request.attachment_id.clone(), sha256: request.media_ref.sha256.clone(),
            };
            let producer = request.producer.as_ref().map(|producer| ConversationSubmittedMediaRunHold {
                version: CACHE_VERSION, run_id: producer.run_id.clone(), tool_execution_id: producer.tool_execution_id.clone(),
                request_id: snapshot.request_id.clone(), snapshot_id: snapshot.snapshot_id.clone(),
                attachment_id: snapshot.attachment_id.clone(), sha256: snapshot.sha256.clone(),
                kind: None,
            });
            SubmittedMedia {
                version: CACHE_VERSION, kind: None, owner: OWNER.into(), person_id: person.into(), source_name: source_name.clone(),
                blob: blob.clone(), publication_keys: BTreeSet::new(),
                expires_at_unix_ms: if producer.is_none() { Some(now.checked_add(self.cache_retention.submitted_media_ttl_ms).ok_or_else(invalid)?) } else { None },
                snapshot: Some(snapshot), producer_released: producer.is_none(), producer, publication_aliases: BTreeMap::new(),
                generated_chart: None, generated_chart_source: None,
                draft_request_id: request.draft_request_id.clone(),
                materialization_complete: false,
            }
        };
        let target = roots.submitted_media_path.join(&source_name);
        if saved.materialization_complete && !target.exists()
            || !saved.materialization_complete && saved.producer.is_some() && saved.producer_released {
            return Err(integrity());
        }
        let bytes = if target.exists() {
            blob.validate_bytes(&target)?;
            None
        } else {
            let source = self.beichen_root.join(person).join("meme_library")
                .join(if request.variant == "small" { "small" } else { "originals" })
                .join(&request.media_ref.sha256);
            super::received_cache::check_cache_directory(&self.beichen_root, source.parent().ok_or_else(integrity)?)?;
            blob.validate_bytes(&source)?;
            let mut bytes = Vec::with_capacity(request.media_ref.byte_length as usize);
            fs::File::open(&source).map_err(|_| storage())?.take(request.media_ref.byte_length + 1)
                .read_to_end(&mut bytes).map_err(|_| storage())?;
            validate_conversation_media_bytes(&request.media_ref, &bytes).map_err(|_| integrity())?;
            Some(bytes)
        };
        // Persist the original request and all holders before exposing any bytes.
        if !saved.materialization_complete {
            write_record(&roots.submitted_media_path, &saved)?;
            state.submitted_media.insert(request.attachment_id.clone(), saved.clone());
        }
        if let Some(bytes) = bytes {
            let pending = target.with_file_name(format!("{source_name}.{}.part", random_hex()?));
            let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&pending).map_err(|_| storage())?;
            file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| storage())?;
            drop(file);
            fs::rename(pending, &target).map_err(|_| storage())?;
            blob.validate_bytes(&target)?;
        }
        if !saved.materialization_complete {
            saved.materialization_complete = true;
            write_record(&roots.submitted_media_path, &saved)?;
            state.submitted_media.insert(request.attachment_id.clone(), saved.clone());
        }
        let reference = self.registry.issue_existing(&roots.submitted_media_root_id, Path::new(&source_name),
            FileReferenceLifetime::Persistent, now).map_err(|_| invalid())?;
        if let Some(old) = state.attachments.insert(request.attachment_id.clone(), StoredAttachment {
            person_id: person.into(), reference_id: reference.reference_id, path: target.clone(), expires_at_unix_ms: None,
            public, capture_origin: None,
        }) { let _ = self.registry.revoke_reference(&old.reference_id); }
        if let SubmittedBlob::Image { archived } = &blob {
            state.media_refs.insert(media_reference_key(archived)?, archived.clone());
        }
        Ok(ConversationMemeSnapshotResultV2 { version: CACHE_VERSION, snapshot_ref: saved.snapshot.ok_or_else(integrity)?,
            local_path: target.to_str().ok_or_else(integrity)?.into() })
    }

    pub fn resolve_meme_snapshot(
        &self, person: &str, snapshot: &ConversationMemeSnapshotRefV2, now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let state = self.state.lock().map_err(|_| storage())?;
        let saved = snapshot_record(&state, person, snapshot)?;
        if !saved.materialization_complete { return Err(integrity()); }
        let stored = state.attachments.get(&snapshot.attachment_id).filter(|stored| stored.person_id == person).ok_or_else(integrity)?;
        saved.blob.validate_bytes(&stored.path)?;
        Ok(stored.public.clone())
    }

    pub fn meme_snapshot_reference(&self, person: &str, id: &str) -> Result<Option<ConversationMemeSnapshotRefV2>, TransferError> {
        self.ensure_roots(person, &scope(person)?)?;
        Ok(self.state.lock().map_err(|_| storage())?.submitted_media.get(id)
            .filter(|saved| saved.person_id == person && saved.materialization_complete).and_then(|saved| saved.snapshot.clone()))
    }

    pub fn hold_meme_snapshot_publication(
        &self, person: &str, snapshot: &ConversationMemeSnapshotRefV2,
        media: &yichen_contracts::ConversationMediaRefV1, name: &str, metadata: &yichen_contracts::ConversationAttachmentMetadataV1,
        key: &str, now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        if !valid_key(key) || now == 0 { return Err(invalid()); }
        media.validate().map_err(|_| invalid())?;
        let roots = self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let mut saved = snapshot_record(&state, person, snapshot)?.clone();
        if !saved.materialization_complete { return Err(integrity()); }
        let SubmittedBlob::Image { archived } = &saved.blob else { return Err(integrity()); };
        if !same_media_bytes(&archived.media_ref, media) || archived.attachment.display_name != name
            || archived.attachment.metadata.as_ref() != Some(metadata)
            || state.submitted_media.values().any(|other| other.person_id == person
                && other.blob.attachment().attachment_id != snapshot.attachment_id
                && other.publication_aliases.get(key).is_some_and(|aliases| aliases.contains(media)))
        { return Err(integrity()); }
        let stored = state.attachments.get(&snapshot.attachment_id).filter(|stored| stored.person_id == person).cloned().ok_or_else(integrity)?;
        saved.blob.validate_bytes(&stored.path)?;
        let aliases = saved.publication_aliases.entry(key.into()).or_default();
        if !aliases.contains(media) { aliases.push(media.clone()); }
        if aliases.len() > 4 || saved.publication_aliases.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS { return Err(invalid()); }
        saved.publication_keys.insert(key.into());
        saved.expires_at_unix_ms = None;
        write_record(&roots.submitted_media_path, &saved)?;
        let alias = ArchivedMedia { attachment: stored.public.clone(), media_ref: media.clone(), native_source: None };
        state.media_refs.insert(media_reference_key(&alias)?, alias);
        state.submitted_media.insert(snapshot.attachment_id.clone(), saved);
        Ok(stored.public)
    }

    pub fn submitted_media_run_holds(&self, person: &str, now: u64) -> Result<Vec<ConversationSubmittedMediaRunHold>, TransferError> {
        self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        Ok(self.state.lock().map_err(|_| storage())?.submitted_media.values()
            .filter(|saved| saved.person_id == person && !saved.producer_released).filter_map(|saved| saved.producer.clone()).collect())
    }

    pub fn release_submitted_media_run(&self, person: &str, hold: &ConversationSubmittedMediaRunHold, now: u64) -> Result<(), TransferError> {
        if now == 0 { return Err(invalid()); }
        let roots = self.ensure_roots(person, &scope(person)?)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let mut saved = state.submitted_media.get(&hold.attachment_id).filter(|saved| saved.person_id == person && saved.producer.as_ref() == Some(hold))
            .cloned().ok_or_else(integrity)?;
        if saved.producer_released { return Ok(()); }
        saved.producer_released = true;
        if !saved.is_held() { saved.expires_at_unix_ms = Some(now.checked_add(self.cache_retention.submitted_media_ttl_ms).ok_or_else(invalid)?); }
        write_record(&roots.submitted_media_path, &saved)?;
        state.submitted_media.insert(hold.attachment_id.clone(), saved);
        Ok(())
    }

    pub fn freeze_sidecar_media_source(
        &self,
        person: &str,
        path: &Path,
        id: &str,
        name: &str,
        media: &yichen_contracts::ConversationMediaRefV1,
        metadata: Option<yichen_contracts::ConversationAttachmentMetadataV1>,
        key: &str,
        now: u64,
    ) -> Result<BeichenConversationAttachment, TransferError> {
        validate_person_id(person)?;
        media.validate().map_err(|_| invalid())?;
        if !valid_key(key)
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
        if let Ok(old) = self.stored_for_person(person, id) {
            if !old.public.temporary {
                return self.archive_sidecar_media(person, path, id, name, media, metadata, now);
            }
            self.hold_media_publication(
                person,
                media,
                metadata.as_ref().ok_or_else(invalid)?,
                key,
                now,
            )?;
            return Ok(old.public);
        }
        let transfer_id = format!(
            "transfer-{}",
            &crate::integrity::sha256(format!("{person}:{id}:{}", media.sha256).as_bytes())[..32]
        );
        let extension = match media.mime_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => return Err(invalid()),
        };
        let source_name = format!("{id}--{transfer_id}--snapshot.{extension}");
        let public = BeichenConversationAttachment {
            attachment_id: id.into(),
            transfer_id,
            display_name: name.into(),
            media_kind: BeichenConversationMediaKind::Image,
            mime_type: Some(media.mime_type.clone()),
            size_bytes: media.byte_length,
            temporary: true,
            metadata,
            capabilities: attachment_capabilities(BeichenConversationMediaKind::Image, true),
        };
        let blob = SubmittedBlob::Image {
            archived: ArchivedMedia {
                attachment: public.clone(),
                media_ref: media.clone(),
                native_source: None,
            },
        };
        blob.validate()?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let target = roots.submitted_media_path.join(&source_name);
        let mut saved = if let Some(saved) = state.submitted_media.get(id) {
            saved.clone()
        } else {
            let mut count = 0usize;
            let mut total = 0u64;
            for saved in state
                .attachments
                .values()
                .filter(|value| value.person_id == person && value.public.temporary)
            {
                count += 1;
                total = total
                    .checked_add(saved.public.size_bytes)
                    .ok_or_else(integrity)?;
            }
            for saved in state.submitted_media.values().filter(|value| {
                value.person_id == person
                    && !state
                        .attachments
                        .contains_key(&value.blob.attachment().attachment_id)
            }) {
                count += 1;
                total = total
                    .checked_add(saved.blob.length())
                    .ok_or_else(integrity)?;
            }
            if count >= MAX_TEMPORARY_CACHE_ATTACHMENTS
                || total
                    .checked_add(media.byte_length)
                    .is_none_or(|bytes| bytes > MAX_TEMPORARY_CACHE_BYTES)
            {
                return Err(invalid());
            }
            SubmittedMedia {
                version: CACHE_VERSION,
                kind: None,
                owner: OWNER.into(),
                person_id: person.into(),
                source_name: source_name.clone(),
                blob: blob.clone(),
                publication_keys: BTreeSet::new(),
                expires_at_unix_ms: None,
                snapshot: None,
                generated_chart: None,
                generated_chart_source: None,
                producer: None,
                producer_released: false,
                publication_aliases: BTreeMap::new(),
                draft_request_id: None,
                materialization_complete: false,
            }
        };
        if saved.source_name != source_name
            || serde_json::to_vec(&saved.blob).map_err(|_| integrity())?
                != serde_json::to_vec(&blob).map_err(|_| integrity())?
        {
            return Err(integrity());
        }
        saved.publication_keys.insert(key.into());
        saved.expires_at_unix_ms = None;
        if saved.publication_keys.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS {
            return Err(invalid());
        }
        write_record(&roots.submitted_media_path, &saved)?;
        if target.exists() {
            blob.validate_bytes(&target)?;
        } else {
            let canonical = path
                .canonicalize()
                .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            let allowed = self
                .beichen_root
                .join(person)
                .canonicalize()
                .map_err(|_| storage())?;
            if !canonical.starts_with(&allowed) {
                return Err(invalid());
            }
            blob.validate_bytes(&canonical)?;
            let file = fs::File::open(&canonical).map_err(|_| storage())?;
            let mut bytes = Vec::with_capacity(media.byte_length as usize);
            file.take(media.byte_length + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| storage())?;
            validate_conversation_media_bytes(media, &bytes).map_err(|_| integrity())?;
            let pending = target.with_file_name(format!("{source_name}.{}.part", random_hex()?));
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&pending)
                .map_err(|_| storage())?;
            file.write_all(&bytes)
                .and_then(|()| file.sync_all())
                .map_err(|_| storage())?;
            drop(file);
            fs::rename(pending, &target).map_err(|_| storage())?;
        }
        let reference = self
            .registry
            .issue_existing(
                &roots.submitted_media_root_id,
                Path::new(&source_name),
                FileReferenceLifetime::Persistent,
                now,
            )
            .map_err(|_| invalid())?;
        state.attachments.insert(
            id.into(),
            StoredAttachment {
                person_id: person.into(),
                reference_id: reference.reference_id,
                path: target,
                expires_at_unix_ms: None,
                public: public.clone(),
                capture_origin: None,
            },
        );
        if let SubmittedBlob::Image { archived } = &blob {
            state
                .media_refs
                .insert(media_reference_key(archived)?, archived.clone());
        }
        state.submitted_media.insert(id.into(), saved);
        Ok(public)
    }

    pub fn hold_media_publication(
        &self,
        person: &str,
        media: &yichen_contracts::ConversationMediaRefV1,
        metadata: &yichen_contracts::ConversationAttachmentMetadataV1,
        key: &str,
        now: u64,
    ) -> Result<(), TransferError> {
        if !valid_key(key) || now == 0 {
            return Err(invalid());
        }
        self.ensure_roots(person, &scope(person)?)?;
        self.purge_expired(now)?;
        let state = self.state.lock().map_err(|_| storage())?;
        let archived = state
            .media_refs
            .values()
            .find(|value| {
                value.media_ref == *media
                    && value.attachment.metadata.as_ref() == Some(metadata)
                    && state
                        .attachments
                        .get(&value.attachment.attachment_id)
                        .is_some_and(|item| item.person_id == person)
            })
            .cloned()
            .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?;
        let stored = state
            .attachments
            .get(&archived.attachment.attachment_id)
            .cloned()
            .ok_or_else(integrity)?;
        if !stored.public.temporary {
            return Ok(());
        }
        if let Some(snapshot) = state.submitted_media.get(&stored.public.attachment_id).and_then(|saved| saved.snapshot.clone()) {
            drop(state);
            return self.hold_meme_snapshot_publication(person, &snapshot, media, &archived.attachment.display_name, metadata, key, now).map(|_| ());
        }
        if let Some(chart) = state.submitted_media.get(&stored.public.attachment_id).and_then(|saved| saved.generated_chart.clone()) {
            drop(state);
            return self.hold_generated_chart_publication(person, &chart, media, &archived.attachment.display_name, metadata, key, now).map(|_| ());
        }
        if state
            .received_cache
            .contains_key(&stored.public.attachment_id)
        {
            drop(state);
            return self.hold_received_media_publication(person, &stored.public.attachment_id, key);
        }
        drop(state);
        self.freeze_selected_publication(
            person,
            stored,
            SubmittedBlob::Image { archived },
            key,
            now,
        )
    }

    pub fn hold_file_publication(
        &self,
        person: &str,
        file: &yichen_contracts::ConversationFileAttachmentV1,
        key: &str,
        now: u64,
    ) -> Result<(), TransferError> {
        file.validate().map_err(|_| invalid())?;
        let attachment = self.attachment(person, &format!("att_{}", file.file_ref.file_id), now)?;
        if attachment.display_name != file.display_name {
            return Err(integrity());
        }
        let stored = self.stored_for_person(person, &attachment.attachment_id)?;
        self.freeze_selected_publication(
            person,
            stored,
            SubmittedBlob::File {
                attachment,
                file_ref: file.file_ref.clone(),
            },
            key,
            now,
        )
    }

    fn freeze_selected_publication(
        &self,
        person: &str,
        stored: StoredAttachment,
        blob: SubmittedBlob,
        key: &str,
        now: u64,
    ) -> Result<(), TransferError> {
        if !valid_key(key) || now == 0 {
            return Err(invalid());
        }
        blob.validate()?;
        let roots = self.ensure_roots(person, &scope(person)?)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        if !state
            .attachments
            .get(&stored.public.attachment_id)
            .is_some_and(|current| current.path == stored.path && current.public == stored.public)
        {
            return Err(integrity());
        }
        if !stored.public.temporary {
            return Ok(());
        }
        let mut saved = if let Some(saved) = state.submitted_media.get(&stored.public.attachment_id)
        {
            saved.clone()
        } else {
            if !stored.path.starts_with(&roots.upload_path) {
                return Err(integrity());
            }
            let name = stored
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| valid_name(name))
                .ok_or_else(integrity)?;
            SubmittedMedia {
                version: CACHE_VERSION,
                kind: None,
                owner: OWNER.into(),
                person_id: person.into(),
                source_name: name.into(),
                blob: blob.clone(),
                publication_keys: BTreeSet::new(),
                expires_at_unix_ms: None,
                snapshot: None,
                generated_chart: None,
                generated_chart_source: None,
                producer: None,
                producer_released: false,
                publication_aliases: BTreeMap::new(),
                draft_request_id: None,
                materialization_complete: false,
            }
        };
        if serde_json::to_vec(&saved.blob).map_err(|_| integrity())?
            != serde_json::to_vec(&blob).map_err(|_| integrity())?
        {
            return Err(integrity());
        }
        saved.publication_keys.insert(key.into());
        saved.expires_at_unix_ms = None;
        if saved.publication_keys.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS {
            return Err(invalid());
        }
        write_record(&roots.submitted_media_path, &saved)?;
        let target = roots.submitted_media_path.join(&saved.source_name);
        if stored.path != target {
            blob.validate_bytes(&stored.path)?;
            if target.exists() {
                blob.validate_bytes(&target)?;
            } else {
                fs::rename(&stored.path, &target).map_err(|_| storage())?;
            }
            let reference = self
                .registry
                .issue_existing(
                    &roots.submitted_media_root_id,
                    Path::new(&saved.source_name),
                    FileReferenceLifetime::Persistent,
                    now,
                )
                .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            let updated = StoredAttachment {
                path: target,
                reference_id: reference.reference_id,
                expires_at_unix_ms: None,
                ..stored.clone()
            };
            state
                .attachments
                .insert(updated.public.attachment_id.clone(), updated);
            let _ = self.registry.revoke_reference(&stored.reference_id);
        } else if let Some(stored) = state
            .attachments
            .get_mut(&saved.blob.attachment().attachment_id)
        {
            stored.expires_at_unix_ms = None;
        }
        state
            .submitted_media
            .insert(saved.blob.attachment().attachment_id.clone(), saved);
        Ok(())
    }

    /// Only called after the existing publication owner validates its exact
    /// Published result/receipt. Accepted, NotFound and Unknown never call it.
    pub fn complete_media_publication(
        &self,
        person: &str,
        media: &yichen_contracts::ConversationMediaRefV1,
        metadata: &yichen_contracts::ConversationAttachmentMetadataV1,
        key: &str,
        now: u64,
    ) -> Result<(), TransferError> {
        if !valid_key(key) || now == 0 {
            return Err(invalid());
        }
        self.ensure_roots(person, &scope(person)?)?;
        let state = self.state.lock().map_err(|_| storage())?;
        let received = state
            .received_cache
            .values()
            .find(|saved| saved.matches(person, media, metadata) && saved.holds_publication(key))
            .map(|saved| saved.attachment_id().to_owned());
        if let Some(id) = received {
            drop(state);
            return self.complete_received_media_publication(person, &id, key, now);
        }
        let id=state.submitted_media.values().find(|saved|saved.person_id==person && saved.publication_keys.contains(key) && matches!(&saved.blob,
            SubmittedBlob::Image{archived} if (saved.publication_aliases.get(key).is_some_and(|aliases|aliases.contains(media))
                || !saved.is_registered_output() && archived.media_ref==*media) && archived.attachment.metadata.as_ref()==Some(metadata)))
            .map(|saved|saved.blob.attachment().attachment_id.clone());
        drop(state);
        let Some(id) = id else { return Ok(()) };
        self.complete_selected_publication(person, &id, key, now)
    }

    pub fn complete_file_publication(
        &self,
        person: &str,
        file: &yichen_contracts::ConversationFileAttachmentV1,
        key: &str,
        now: u64,
    ) -> Result<(), TransferError> {
        file.validate().map_err(|_| invalid())?;
        self.ensure_roots(person, &scope(person)?)?;
        let state = self.state.lock().map_err(|_| storage())?;
        let id=state.submitted_media.values().find(|saved|saved.person_id==person && saved.publication_keys.contains(key) && matches!(&saved.blob,
            SubmittedBlob::File{attachment,file_ref} if file_ref==&file.file_ref && attachment.display_name==file.display_name))
            .map(|saved|saved.blob.attachment().attachment_id.clone());
        drop(state);
        let Some(id) = id else { return Ok(()) };
        self.complete_selected_publication(person, &id, key, now)
    }

    fn complete_selected_publication(
        &self,
        person: &str,
        id: &str,
        key: &str,
        now: u64,
    ) -> Result<(), TransferError> {
        if !valid_key(key) || now == 0 {
            return Err(invalid());
        }
        let roots = self.ensure_roots(person, &scope(person)?)?;
        let mut state = self.state.lock().map_err(|_| storage())?;
        let Some(saved) = state
            .submitted_media
            .get(id)
            .filter(|saved| saved.person_id == person)
            .cloned()
        else {
            return Ok(());
        };
        if !saved.publication_keys.contains(key) {
            return Ok(());
        }
        let mut saved = saved;
        saved.publication_keys.remove(key);
        if !saved.is_held() {
            saved.expires_at_unix_ms = Some(now.checked_add(self.cache_retention.submitted_media_ttl_ms).ok_or_else(invalid)?);
        }
        write_record(&roots.submitted_media_path, &saved)?;
        state
            .submitted_media
            .insert(saved.blob.attachment().attachment_id.clone(), saved);
        Ok(())
    }

    pub(super) fn restore_submitted_media(
        &self,
        person: &str,
        roots: &PersonRoots,
        state: &mut ConversationAttachmentState,
    ) -> Result<(), TransferError> {
        for saved in records(&roots.submitted_media_path, person)? {
            if saved.is_registered_output() && !saved.materialization_complete {
                state.submitted_media.insert(saved.blob.attachment().attachment_id.clone(), saved);
                continue;
            }
            let target = roots.submitted_media_path.join(&saved.source_name);
            let (path, root) = if target.exists() {
                (target, &roots.submitted_media_root_id)
            } else {
                (
                    roots.upload_path.join(&saved.source_name),
                    &roots.upload_root_id,
                )
            };
            if !path.exists() {
                state
                    .submitted_media
                    .insert(saved.blob.attachment().attachment_id.clone(), saved);
                continue;
            }
            if saved.is_registered_output() {
                saved.blob.validate_bytes(&path)?;
            } else if regular(&path)?.len() != saved.blob.length() {
                return Err(integrity());
            }
            let reference = self
                .registry
                .issue_existing(
                    root,
                    Path::new(&saved.source_name),
                    FileReferenceLifetime::Persistent,
                    1,
                )
                .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            let id = saved.blob.attachment().attachment_id.clone();
            if state.attachments.contains_key(&id) {
                return Err(integrity());
            }
            state.attachments.insert(
                id.clone(),
                StoredAttachment {
                    person_id: person.into(),
                    reference_id: reference.reference_id,
                    path,
                    expires_at_unix_ms: None,
                    public: saved.blob.attachment().clone(),
                    capture_origin: None,
                },
            );
            if let SubmittedBlob::Image { archived } = &saved.blob {
                state
                    .media_refs
                    .insert(media_reference_key(archived)?, archived.clone());
                for media in saved.publication_aliases.values().flatten() {
                    let alias = ArchivedMedia { media_ref: media.clone(), ..archived.clone() };
                    state.media_refs.insert(media_reference_key(&alias)?, alias);
                }
            }
            state.submitted_media.insert(id, saved);
        }
        Ok(())
    }

    pub(super) fn purge_submitted_media(&self, now: u64) -> Result<(), TransferError> {
        let mut state = self.state.lock().map_err(|_| storage())?;
        let expired = state
            .submitted_media
            .values()
            .filter(|saved| {
                !saved.is_held()
                    && saved.expires_at_unix_ms.is_some_and(|expiry| expiry <= now)
                    && !state.previews.values().any(|preview| {
                        preview.attachment_id == saved.blob.attachment().attachment_id
                            && preview.expires_at_unix_ms > now
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        for saved in expired {
            let roots = state.roots.get(&saved.person_id).ok_or_else(integrity)?;
            let path = roots.submitted_media_path.join(&saved.source_name);
            let mut pending_files = Vec::new();
            for (index, entry) in fs::read_dir(&roots.submitted_media_path)
                .map_err(|_| storage())?
                .enumerate()
            {
                if index >= MAX_TEMPORARY_CACHE_ATTACHMENTS * 3 {
                    return Err(integrity());
                }
                let pending = entry.map_err(|_| storage())?.path();
                let Some(name) = pending.file_name().and_then(|name| name.to_str()) else {
                    return Err(integrity());
                };
                let prefix = if name.starts_with(&format!("{}.", saved.source_name)) { Some(saved.source_name.as_str()) }
                    else if saved.is_registered_output() && name.starts_with(&format!("{}.", saved.blob.attachment().attachment_id)) { Some(saved.blob.attachment().attachment_id.as_str()) }
                    else { None };
                if let Some(nonce) = prefix.and_then(|prefix| name.strip_prefix(prefix))
                    .and_then(|suffix| suffix.strip_prefix('.')).and_then(|suffix| suffix.strip_suffix(".part")) {
                    if nonce.len() == 32
                        && nonce
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    {
                        regular(&pending)?;
                        pending_files.push(pending);
                    }
                }
            }
            if path.exists() {
                regular(&path)?;
                fs::remove_file(&path).map_err(|_| storage())?;
            }
            let marker = record_path(&roots.submitted_media_path, &saved);
            for pending in pending_files {
                fs::remove_file(pending).map_err(|_| storage())?;
            }
            regular(&marker)?;
            fs::remove_file(marker).map_err(|_| storage())?;
            if let Some(stored) = state
                .attachments
                .remove(&saved.blob.attachment().attachment_id)
            {
                let _ = self.registry.revoke_reference(&stored.reference_id);
            }
            state.media_refs.retain(|_, value| {
                value.attachment.attachment_id != saved.blob.attachment().attachment_id
            });
            state
                .submitted_media
                .remove(&saved.blob.attachment().attachment_id);
        }
        Ok(())
    }
}

/// Recovery is read-only. A freeze interrupted before its atomic move keeps
/// uploads intact until the same original publication can resume that move.
pub(super) fn recover_submitted_media(root: &Path) -> Result<(), TransferError> {
    for entry in fs::read_dir(root).map_err(|_| storage())? {
        let path = entry.map_err(|_| storage())?.path();
        let Some(person) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if validate_person_id(person).is_err() {
            continue;
        }
        let cache = path.join("submitted-media");
        if !cache.exists() {
            continue;
        }
        super::received_cache::check_cache_directory(root, &cache)?;
        let _ = records(&cache, person)?;
    }
    Ok(())
}
pub(super) fn has_pending_move(person_root: &Path) -> Result<bool, TransferError> {
    let cache = person_root.join("submitted-media");
    if !cache.exists() {
        return Ok(false);
    }
    let person = person_root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(integrity)?;
    Ok(records(&cache, person)?.iter().any(|saved| {
        !cache.join(&saved.source_name).exists()
            && person_root
                .join("uploads")
                .join(&saved.source_name)
                .exists()
    }))
}
fn records(directory: &Path, person: &str) -> Result<Vec<SubmittedMedia>, TransferError> {
    let mut values = Vec::new();
    for (index, entry) in fs::read_dir(directory).map_err(|_| storage())?.enumerate() {
        if index >= MAX_TEMPORARY_CACHE_ATTACHMENTS * 3 {
            return Err(invalid());
        }
        let path = entry.map_err(|_| storage())?.path();
        let metadata = regular(&path)?;
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        if metadata.len() > 16_384 {
            return Err(invalid());
        }
        let bytes = fs::read(&path).map_err(|_| storage())?;
        let wire: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| integrity())?;
        let fields = wire.as_object().ok_or_else(integrity)?;
        let chart_fields_present = ["kind", "generated_chart", "generated_chart_source"].iter().any(|key| fields.contains_key(*key));
        let saved: SubmittedMedia = serde_json::from_value(wire).map_err(|_| integrity())?;
        saved.blob.validate()?;
        let attachment = saved.blob.attachment();
        if !matches!(saved.version, LEGACY_CACHE_VERSION | CACHE_VERSION | CHART_CACHE_VERSION)
            || (saved.version == CHART_CACHE_VERSION) != (saved.kind == Some(ConversationSubmittedMediaKind::GeneratedChart))
            || saved.version != CHART_CACHE_VERSION && chart_fields_present
            || saved.owner != OWNER
            || saved.person_id != person
            || !valid_name(&saved.source_name)
            || !saved
                .source_name
                .starts_with(&format!("{}-", attachment.attachment_id))
            || !attachment.temporary
            || saved.publication_keys.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS
            || saved.publication_keys.iter().any(|key| !valid_key(key))
            || attachment.attachment_id.len() != 36
            || !attachment.attachment_id.starts_with("att_")
            || !attachment.attachment_id[4..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || saved.expires_at_unix_ms == Some(0)
            || !saved.is_held() != saved.expires_at_unix_ms.is_some()
            || path != record_path(directory, &saved)
            || validate_snapshot_record(&saved).is_err()
        {
            return Err(integrity());
        }
        values.push(saved);
    }
    Ok(values)
}
fn record_path(directory: &Path, saved: &SubmittedMedia) -> PathBuf {
    directory.join(format!("{}.json", saved.blob.attachment().attachment_id))
}
fn write_record(directory: &Path, saved: &SubmittedMedia) -> Result<(), TransferError> {
    let mut saved = saved.clone();
    saved.version = if saved.generated_chart.is_some() { CHART_CACHE_VERSION } else { CACHE_VERSION };
    validate_snapshot_record(&saved)?;
    let bytes = serde_json::to_vec(&saved).map_err(|_| integrity())?;
    if bytes.len() > 16_384 {
        return Err(invalid());
    }
    let target = record_path(directory, &saved);
    if target.exists() {
        regular(&target)?;
    }
    let pending = target.with_extension(format!("{}.part", random_hex()?));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)
        .map_err(|_| storage())?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| storage())?;
    drop(file);
    fs::rename(pending, target).map_err(|_| storage())
}
fn regular(path: &Path) -> Result<fs::Metadata, TransferError> {
    let value = fs::symlink_metadata(path).map_err(|_| storage())?;
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        value.file_type().is_symlink() || value.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let linked = value.file_type().is_symlink();
    if !value.is_file() || linked {
        return Err(integrity());
    }
    Ok(value)
}
fn valid_name(name: &str) -> bool {
    name.len() <= 255
        && !name.is_empty()
        && name.chars().all(|c| !c.is_control())
        && Path::new(name).components().count() == 1
        && matches!(
            Path::new(name).components().next(),
            Some(std::path::Component::Normal(_))
        )
}
fn valid_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn valid_attachment_id(value: &str) -> bool {
    value.len() == 36 && value.starts_with("att_") && value[4..].bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn snapshot_identity(person: &str, request: &str, attachment: &str, sha256: &str) -> String {
    let binding = serde_json::to_vec(&(SNAPSHOT_OWNER, person, request, attachment, sha256)).expect("string tuple");
    crate::integrity::sha256(&binding)[..32].into()
}
fn generated_chart_identity(person: &str, request: &str, attachment: &str, sha256: &str) -> String {
    let binding = serde_json::to_vec(&(GENERATED_CHART_OWNER, person, request, attachment, sha256)).expect("string tuple");
    crate::integrity::sha256(&binding)[..32].into()
}
fn portable_chart_identifier(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-'))
        && !matches!(value, "con" | "prn" | "aux" | "nul" | "com1" | "com2" | "com3" | "com4" | "com5" | "com6" | "com7" | "com8" | "com9" | "lpt1" | "lpt2" | "lpt3" | "lpt4" | "lpt5" | "lpt6" | "lpt7" | "lpt8" | "lpt9")
}
fn validate_generated_chart_source(source: &ConversationGeneratedChartSourceV1, run: &str) -> Result<(), TransferError> {
    let parts = source.relative_path.split('/').collect::<Vec<_>>();
    if !valid_identity(run) || !valid_key(&source.scope) || source.scope != crate::integrity::sha256(run.as_bytes())
        || !portable_chart_identifier(&source.chart_id, 80) || parts.len() != 3 || parts[0] != "outputs"
        || !portable_chart_identifier(parts[1], 64) || parts[2] != format!("{}.png", source.chart_id)
    { return Err(invalid()); }
    Ok(())
}
fn validate_generated_chart_media(media: &yichen_contracts::ConversationMediaRefV1) -> Result<(), TransferError> {
    media.validate().map_err(|_| invalid())?;
    if media.mime_type != "image/png" || media.animated || media.byte_length > 32 * 1024 * 1024
        || media.width > 16_384 || media.height > 16_384
        || u64::from(media.width) * u64::from(media.height) > 64 * 1024 * 1024 {
        return Err(invalid());
    }
    Ok(())
}
fn validate_generated_chart_request(person: &str, request: &ConversationGeneratedChartRequestV1, now: u64) -> Result<(), TransferError> {
    validate_person_id(person)?;
    validate_generated_chart_media(&request.media_ref)?;
    validate_generated_chart_source(&request.source, &request.producer.run_id)?;
    if request.version != 1 || !valid_key(&request.request_id) || !valid_attachment_id(&request.attachment_id)
        || request.media_ref.media_id != request.attachment_id[4..] || !valid_display_name(&request.display_name)
        || request.producer.tool_execution_id.as_ref().is_some_and(|id| !valid_identity(id)) || now == 0 {
        return Err(invalid());
    }
    Ok(())
}
fn valid_identity(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.is_ascii() && !value.chars().any(char::is_whitespace)
        && !value.chars().any(char::is_control)
}
fn image_extension(mime: &str) -> Result<&'static str, TransferError> {
    match mime { "image/png" => Ok("png"), "image/jpeg" => Ok("jpg"), "image/gif" => Ok("gif"), "image/webp" => Ok("webp"), _ => Err(invalid()) }
}
fn same_media_bytes(left: &yichen_contracts::ConversationMediaRefV1, right: &yichen_contracts::ConversationMediaRefV1) -> bool {
    left.sha256 == right.sha256 && left.byte_length == right.byte_length && left.mime_type == right.mime_type
        && left.width == right.width && left.height == right.height && left.animated == right.animated
}
fn check_snapshot_capacity(state: &ConversationAttachmentState, person: &str, length: u64) -> Result<(), TransferError> {
    let mut ids = HashSet::new();
    let mut total = length;
    for stored in state.attachments.values().filter(|stored| stored.person_id == person && stored.public.temporary) {
        ids.insert(stored.public.attachment_id.clone());
        total = total.checked_add(stored.public.size_bytes).ok_or_else(integrity)?;
    }
    for saved in state.submitted_media.values().filter(|saved| saved.person_id == person) {
        if ids.insert(saved.blob.attachment().attachment_id.clone()) {
            total = total.checked_add(saved.blob.length()).ok_or_else(integrity)?;
        }
    }
    if ids.len() >= MAX_TEMPORARY_CACHE_ATTACHMENTS || total > MAX_TEMPORARY_CACHE_BYTES { Err(invalid()) } else { Ok(()) }
}
fn snapshot_record<'a>(state: &'a ConversationAttachmentState, person: &str, snapshot: &ConversationMemeSnapshotRefV2) -> Result<&'a SubmittedMedia, TransferError> {
    state.submitted_media.get(&snapshot.attachment_id)
        .filter(|saved| saved.person_id == person && snapshot.person_id == person && saved.snapshot.as_ref() == Some(snapshot))
        .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))
}
fn generated_chart_record<'a>(state: &'a ConversationAttachmentState, person: &str, chart: &ConversationGeneratedChartRefV1) -> Result<&'a SubmittedMedia, TransferError> {
    state.submitted_media.get(&chart.attachment_id)
        .filter(|saved| saved.person_id == person && chart.person_id == person && saved.generated_chart.as_ref() == Some(chart))
        .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))
}
fn validate_snapshot_record(saved: &SubmittedMedia) -> Result<(), TransferError> {
    if saved.generated_chart.is_some() { return validate_generated_chart_record(saved); }
    if saved.version == CHART_CACHE_VERSION || saved.kind.is_some() { return Err(integrity()); }
    let Some(snapshot) = &saved.snapshot else {
        return if saved.producer.is_none() && !saved.producer_released && saved.publication_aliases.is_empty()
            && saved.generated_chart_source.is_none() && saved.draft_request_id.is_none() && !saved.materialization_complete { Ok(()) } else { Err(integrity()) };
    };
    let SubmittedBlob::Image { archived } = &saved.blob else { return Err(integrity()); };
    if saved.version != CACHE_VERSION || snapshot.version != CACHE_VERSION || snapshot.owner != SNAPSHOT_OWNER || saved.generated_chart_source.is_some()
        || snapshot.person_id != saved.person_id || snapshot.attachment_id != archived.attachment.attachment_id
        || snapshot.sha256 != archived.media_ref.sha256 || !valid_key(&snapshot.request_id)
        || snapshot.snapshot_id.len() != 32 || !snapshot.snapshot_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || snapshot.snapshot_id != snapshot_identity(&saved.person_id, &snapshot.request_id, &snapshot.attachment_id, &snapshot.sha256)
        || archived.media_ref.media_id != snapshot.attachment_id[4..]
        || archived.attachment.metadata.as_ref().is_none_or(|metadata| metadata.meme.is_none())
        || saved.producer.is_none() && !saved.producer_released
        || saved.producer.is_some() == saved.draft_request_id.is_some()
        || saved.draft_request_id.as_ref().is_some_and(|id| !valid_identity(id))
        || saved.publication_keys.iter().any(|key| !saved.publication_aliases.contains_key(key))
        || saved.publication_aliases.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS
        || !saved.materialization_complete && !saved.publication_aliases.is_empty()
    { return Err(integrity()); }
    let transfer_id = format!("transfer-{}", &crate::integrity::sha256(
        format!("{}:{}:{}", saved.person_id, snapshot.attachment_id, snapshot.sha256).as_bytes())[..32]);
    if archived.attachment.transfer_id != transfer_id || saved.source_name != format!("{}--{transfer_id}--snapshot.{}",
        snapshot.attachment_id, image_extension(&archived.media_ref.mime_type)?) { return Err(integrity()); }
    if let Some(hold) = &saved.producer {
        if hold.version != CACHE_VERSION || !valid_identity(&hold.run_id)
            || hold.kind.is_some()
            || hold.tool_execution_id.as_ref().is_some_and(|id| !valid_identity(id))
            || hold.snapshot_id != snapshot.snapshot_id || hold.request_id != snapshot.request_id
            || hold.attachment_id != snapshot.attachment_id || hold.sha256 != snapshot.sha256
        { return Err(integrity()); }
    }
    for (key, aliases) in &saved.publication_aliases {
        if !valid_key(key) || aliases.is_empty() || aliases.len() > 4
            || aliases.iter().any(|media| media.validate().is_err() || !same_media_bytes(&archived.media_ref, media))
            || aliases.iter().enumerate().any(|(index, media)| aliases[..index].contains(media))
        { return Err(integrity()); }
    }
    Ok(())
}
fn validate_generated_chart_record(saved: &SubmittedMedia) -> Result<(), TransferError> {
    let chart = saved.generated_chart.as_ref().ok_or_else(integrity)?;
    let source = saved.generated_chart_source.as_ref().ok_or_else(integrity)?;
    let hold = saved.producer.as_ref().ok_or_else(integrity)?;
    let SubmittedBlob::Image { archived } = &saved.blob else { return Err(integrity()); };
    if saved.version != CHART_CACHE_VERSION || saved.kind != Some(ConversationSubmittedMediaKind::GeneratedChart)
        || chart.version != 1 || chart.owner != GENERATED_CHART_OWNER || saved.snapshot.is_some()
        || saved.draft_request_id.is_some() || chart.person_id != saved.person_id || chart.attachment_id != archived.attachment.attachment_id
        || chart.sha256 != archived.media_ref.sha256 || !valid_key(&chart.request_id)
        || chart.snapshot_id != generated_chart_identity(&saved.person_id, &chart.request_id, &chart.attachment_id, &chart.sha256)
        || archived.media_ref.media_id != chart.attachment_id[4..] || archived.attachment.metadata.as_ref() != Some(&Default::default())
        || hold.version != CACHE_VERSION || hold.kind != Some(ConversationSubmittedMediaKind::GeneratedChart)
        || hold.request_id != chart.request_id || hold.snapshot_id != chart.snapshot_id
        || hold.attachment_id != chart.attachment_id || hold.sha256 != chart.sha256
        || hold.tool_execution_id.as_ref().is_some_and(|id| !valid_identity(id))
        || validate_generated_chart_source(source, &hold.run_id).is_err() || validate_generated_chart_media(&archived.media_ref).is_err()
        || saved.publication_keys.iter().any(|key| !saved.publication_aliases.contains_key(key))
        || saved.publication_aliases.len() > MAX_TEMPORARY_CACHE_ATTACHMENTS
        || !saved.materialization_complete && !saved.publication_aliases.is_empty()
    { return Err(integrity()); }
    let transfer_id = format!("transfer-{}", &crate::integrity::sha256(
        format!("{}:{}:{}", saved.person_id, chart.attachment_id, chart.sha256).as_bytes())[..32]);
    if archived.attachment.transfer_id != transfer_id || saved.source_name != format!("{}--{transfer_id}--generated-chart.png", chart.attachment_id) {
        return Err(integrity());
    }
    for (key, aliases) in &saved.publication_aliases {
        if !valid_key(key) || aliases.is_empty() || aliases.len() > 4
            || aliases.iter().any(|media| media.validate().is_err() || !same_media_bytes(&archived.media_ref, media))
            || aliases.iter().enumerate().any(|(index, media)| aliases[..index].contains(media))
        { return Err(integrity()); }
    }
    Ok(())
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

    struct SnapshotFixture {
        root: PathBuf,
        beichen: PathBuf,
        person: String,
        source: PathBuf,
        bytes: Vec<u8>,
        request: ConversationMemeSnapshotRequestV2,
    }
    impl SnapshotFixture {
        fn new(producer: bool) -> Self {
            let root = std::env::temp_dir().join(format!("yichen-meme-snapshot-{}-{}", std::process::id(), random_hex().unwrap()));
            let beichen = root.join("beichen");
            let person = "1".repeat(64);
            let mut encoded = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(2, 3).write_to(&mut encoded, image::ImageFormat::Png).unwrap();
            let bytes = encoded.into_inner();
            let media = yichen_contracts::ConversationMediaRefV1 { version: 1, media_id: "a".repeat(32), sha256: crate::integrity::sha256(&bytes),
                byte_length: bytes.len() as u64, mime_type: "image/png".into(), width: 2, height: 3, animated: false };
            let source = beichen.join(&person).join("meme_library/small").join(&media.sha256);
            fs::create_dir_all(source.parent().unwrap()).unwrap();
            fs::write(&source, &bytes).unwrap();
            let metadata = serde_json::from_value(serde_json::json!({"meme":{"id":"m_original","category":"test","tags":[],"variant":"small"}})).unwrap();
            let request = ConversationMemeSnapshotRequestV2 { version: 2, request_id: "2".repeat(64), attachment_id: format!("att_{}", "a".repeat(32)),
                display_name: "snapshot.png".into(), media_ref: media, metadata, variant: "small".into(),
                producer: producer.then(|| ConversationMemeSnapshotProducerV2 { run_id: "run-original".into(), tool_execution_id: Some("tool-original".into()) }),
                draft_request_id: (!producer).then(|| "native-draft-request".into()) };
            Self { root, beichen, person, source, bytes, request }
        }
        fn store(&self) -> ConversationAttachmentStore {
            ConversationAttachmentStore::new(&self.beichen, Arc::new(ControlledFileRegistry::default())).unwrap()
        }
        fn cache(&self) -> PathBuf { self.beichen.join(&self.person).join("submitted-media") }
    }
    impl Drop for SnapshotFixture {
        fn drop(&mut self) {
            assert!(self.root.canonicalize().unwrap().starts_with(std::env::temp_dir().canonicalize().unwrap()));
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    fn generated_chart_fixture() -> (SnapshotFixture, ConversationGeneratedChartRequestV1, PathBuf) {
        let fixture = SnapshotFixture::new(true);
        let run_id = "run-chart-original";
        let source = ConversationGeneratedChartSourceV1 {
            scope: crate::integrity::sha256(run_id.as_bytes()),
            relative_path: "outputs/render-12345678-1234-4234-8234-123456789abc/sales.png".into(),
            chart_id: "sales".into(),
        };
        let path = fixture.beichen.join(&fixture.person).join("artifacts/data-chart")
            .join(&source.scope).join(&source.relative_path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &fixture.bytes).unwrap();
        let request = ConversationGeneratedChartRequestV1 {
            version: 1, request_id: "6".repeat(64), attachment_id: fixture.request.attachment_id.clone(),
            display_name: "sales.png".into(), media_ref: fixture.request.media_ref.clone(),
            producer: ConversationGeneratedChartProducerV1 { run_id: run_id.into(), tool_execution_id: Some("tool-chart-original".into()) },
            source,
        };
        (fixture, request, path)
    }

    #[test]
    fn generated_chart_uses_original_cache_holders_without_meme_metadata_or_retry_renewal() {
        let (fixture, request, source) = generated_chart_fixture();
        let store = fixture.store();
        assert!(store.resume_generated_chart(&fixture.person, &request, 99).unwrap().is_none());
        let result = store.freeze_generated_chart(&fixture.person, &request, 100).unwrap();
        let marker = fixture.cache().join(format!("{}.json", request.attachment_id));
        let original = fs::read(&marker).unwrap();
        let wire: serde_json::Value = serde_json::from_slice(&original).unwrap();
        assert_eq!(wire["version"], 3);
        assert_eq!(wire["kind"], "generated_chart");
        assert!(wire.get("snapshot").is_none());
        assert_eq!(wire["producer"]["kind"], "generated_chart");
        assert_eq!(wire["blob"]["archived"]["attachment"]["metadata"], serde_json::json!({}));
        assert_eq!(fs::read(&result.local_path).unwrap(), fixture.bytes);
        assert!(result.local_path.ends_with("--generated-chart.png"));
        assert!(store.meme_snapshot_reference(&fixture.person, &request.attachment_id).unwrap().is_none());
        drop(store);
        let store = fixture.store();
        let hidden_source = source.with_extension("unavailable");
        fs::rename(&source, &hidden_source).unwrap();
        let retry = store.resume_generated_chart(&fixture.person, &request, CACHE_TTL_MS * 4).unwrap().unwrap();
        assert_eq!(retry.generated_chart_ref, result.generated_chart_ref);
        assert_eq!(retry.local_path, result.local_path);
        assert_eq!(fs::read(&marker).unwrap(), original, "confirmed retry keeps original request, tool and lease");
        fs::rename(&hidden_source, &source).unwrap();
        let first_key = "3".repeat(64); let second_key = "4".repeat(64);
        let mut first = request.media_ref.clone(); first.media_id = "b".repeat(32);
        let mut second = request.media_ref.clone(); second.media_id = "c".repeat(32);
        for (media, key) in [(&first, &first_key), (&second, &second_key)] {
            store.hold_generated_chart_publication(&fixture.person, &result.generated_chart_ref, media,
                &request.display_name, &Default::default(), key, CACHE_TTL_MS * 4).unwrap();
        }
        let hold = store.submitted_media_run_holds(&fixture.person, CACHE_TTL_MS * 4).unwrap().pop().unwrap();
        store.complete_media_publication(&fixture.person, &first, &Default::default(), &first_key, CACHE_TTL_MS * 4).unwrap();
        let mut wrong = hold.clone(); wrong.tool_execution_id = Some("another-tool".into());
        assert!(store.release_submitted_media_run(&fixture.person, &wrong, CACHE_TTL_MS * 4).is_err());
        store.release_submitted_media_run(&fixture.person, &hold, CACHE_TTL_MS * 4).unwrap();
        drop(store);
        let store = fixture.store();
        assert_eq!(store.read_archived_media(&fixture.person, &request.attachment_id, &second, 0,
            fixture.bytes.len() as u32, CACHE_TTL_MS * 8).unwrap(), fixture.bytes, "the other Unknown publication is still held");
        let released = CACHE_TTL_MS * 9;
        store.complete_media_publication(&fixture.person, &second, &Default::default(), &second_key, released).unwrap();
        let before_retry = fs::read(&marker).unwrap();
        store.release_submitted_media_run(&fixture.person, &hold, released + 1).unwrap();
        store.resume_generated_chart(&fixture.person, &request, released + 2).unwrap().unwrap();
        assert_eq!(fs::read(&marker).unwrap(), before_retry, "re-query and repeated release cannot refresh an expiry");
        let expiry = released + DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS;
        let preview = store.open_preview(&fixture.person, &request.attachment_id, expiry - 1).unwrap();
        store.purge_expired(expiry + 1).unwrap();
        assert!(Path::new(&result.local_path).is_file());
        store.release_preview(&fixture.person, &preview.preview_id).unwrap();
        store.purge_expired(expiry + 2).unwrap();
        assert!(!Path::new(&result.local_path).exists() && !marker.exists());
        assert_eq!(fs::read(source).unwrap(), fixture.bytes, "only the Python chart owner may remove its registered source");
    }

    #[test]
    fn generated_chart_rejects_escaping_sources_false_png_facts_and_owner_reassignment_without_content_dedup() {
        let (fixture, request, source) = generated_chart_fixture();
        let store = fixture.store();
        for path in ["../sales.png", "outputs/../sales.png", "outputs/session/../sales.png", "I:/private/sales.png", "outputs/session\\elsewhere/sales.png"] {
            let mut invalid = request.clone(); invalid.source.relative_path = path.into();
            assert!(store.freeze_generated_chart(&fixture.person, &invalid, 100).is_err(), "{path}");
        }
        let mut invalid = request.clone(); invalid.source.scope = "f".repeat(64);
        assert!(store.freeze_generated_chart(&fixture.person, &invalid, 100).is_err());
        let mut invalid = request.clone(); invalid.media_ref.width += 1;
        assert!(store.freeze_generated_chart(&fixture.person, &invalid, 100).is_err(), "native decodes real PNG dimensions");
        let mut invalid = request.clone(); invalid.media_ref.sha256 = "f".repeat(64);
        assert!(store.freeze_generated_chart(&fixture.person, &invalid, 100).is_err());
        let mut invalid = request.clone(); invalid.media_ref.byte_length = 32 * 1024 * 1024 + 1;
        assert!(store.freeze_generated_chart(&fixture.person, &invalid, 100).is_err());
        let mut invalid = request.clone(); invalid.media_ref.width = 16_384; invalid.media_ref.height = 16_384;
        assert!(store.freeze_generated_chart(&fixture.person, &invalid, 100).is_err());
        assert_eq!(fs::read_dir(fixture.cache()).unwrap().count(), 0, "invalid bytes never register a producer");
        let first = store.freeze_generated_chart(&fixture.person, &request, 101).unwrap();
        let mut invalid = request.clone(); invalid.producer.tool_execution_id = Some("replacement-tool".into());
        assert!(store.freeze_generated_chart(&fixture.person, &invalid, 102).is_err());
        let mut duplicate_request = request.clone(); duplicate_request.attachment_id = format!("att_{}", "d".repeat(32));
        duplicate_request.media_ref.media_id = "d".repeat(32);
        assert!(store.freeze_generated_chart(&fixture.person, &duplicate_request, 102).is_err());
        let mut next = duplicate_request; next.request_id = "7".repeat(64);
        next.producer.tool_execution_id = Some("new-normal-tool".into());
        next.source.relative_path = "outputs/render-22345678-1234-4234-8234-123456789abc/sales.png".into();
        let new_source = source.parent().unwrap().parent().unwrap().join("render-22345678-1234-4234-8234-123456789abc/sales.png");
        fs::create_dir_all(new_source.parent().unwrap()).unwrap(); fs::write(new_source, &fixture.bytes).unwrap();
        let second = store.freeze_generated_chart(&fixture.person, &next, 103).unwrap();
        assert_ne!(first.generated_chart_ref.attachment_id, second.generated_chart_ref.attachment_id);
        assert_ne!(first.local_path, second.local_path, "a new tool output is not merged by its identical content");
        assert_eq!(store.submitted_media_run_holds(&fixture.person, 104).unwrap().len(), 2);
        let mut foreign = first.generated_chart_ref.clone(); foreign.person_id = "5".repeat(64);
        assert!(store.resolve_generated_chart(&fixture.person, &foreign, 104).is_err());
    }

    #[test]
    fn generated_chart_pending_freeze_resumes_only_while_its_original_producer_is_held() {
        let (fixture, request, _) = generated_chart_fixture();
        let store = fixture.store();
        let result = store.freeze_generated_chart(&fixture.person, &request, 100).unwrap();
        let marker = fixture.cache().join(format!("{}.json", request.attachment_id));
        let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        saved["materialization_complete"] = serde_json::json!(false);
        fs::write(&marker, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::remove_file(&result.local_path).unwrap();
        drop(store);
        let store = fixture.store();
        let resumed = store.resume_generated_chart(&fixture.person, &request, 101).unwrap().unwrap();
        assert_eq!(resumed.generated_chart_ref, result.generated_chart_ref);
        drop(store);
        fs::write(&marker, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::remove_file(&result.local_path).unwrap();
        let store = fixture.store();
        let hold = store.submitted_media_run_holds(&fixture.person, 102).unwrap().pop().unwrap();
        store.release_submitted_media_run(&fixture.person, &hold, 103).unwrap();
        assert!(store.resume_generated_chart(&fixture.person, &request, 104).is_err());
        assert!(!Path::new(&result.local_path).exists());
    }

    #[test]
    fn generated_chart_cache_v3_is_explicit_and_does_not_extend_meme_or_selected_v2_records() {
        let (fixture, request, _) = generated_chart_fixture();
        let store = fixture.store();
        store.freeze_generated_chart(&fixture.person, &request, 100).unwrap();
        let marker = fixture.cache().join(format!("{}.json", request.attachment_id));
        let original:serde_json::Value=serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        drop(store);
        for (version, with_kind) in [(2,true),(2,false),(3,false)] {
            let mut invalid=original.clone();invalid["version"]=serde_json::json!(version);
            if !with_kind {invalid.as_object_mut().unwrap().remove("kind");}
            fs::write(&marker,serde_json::to_vec(&invalid).unwrap()).unwrap();
            assert!(ConversationAttachmentStore::new(&fixture.beichen,Arc::new(ControlledFileRegistry::default())).is_err());
        }
        fs::write(&marker,serde_json::to_vec(&original).unwrap()).unwrap();
        assert!(fixture.store().resolve_generated_chart(&fixture.person,
            &serde_json::from_value(original["generated_chart"].clone()).unwrap(),101).is_ok());
        let meme=SnapshotFixture::new(true);let store=meme.store();
        let result=store.freeze_meme_snapshot(&meme.person,&meme.request,100).unwrap();
        let marker=meme.cache().join(format!("{}.json",meme.request.attachment_id));
        let original:serde_json::Value=serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        assert_eq!(original["version"],2);assert!(original.get("kind").is_none());
        drop(store);
        assert!(meme.store().resolve_meme_snapshot(&meme.person,&result.snapshot_ref,101).is_ok());
        let mut invalid=original;invalid["generated_chart"]=serde_json::Value::Null;
        fs::write(&marker,serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(ConversationAttachmentStore::new(&meme.beichen,Arc::new(ControlledFileRegistry::default())).is_err(),
            "even null chart fields are not a V2 extension");
    }

    #[test]
    fn owner_retention_configuration_preserves_already_persisted_deadlines() {
        let fixture = SnapshotFixture::new(false);
        let policy = ConversationAttachmentCacheRetention { submitted_media_ttl_ms: 10, received_media_ttl_ms: 20 };
        let store = ConversationAttachmentStore::new_with_cache_retention(&fixture.beichen,
            Arc::new(ControlledFileRegistry::default()), policy).unwrap();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        let marker = fixture.cache().join(format!("{}.json", fixture.request.attachment_id));
        let original = fs::read(&marker).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&original).unwrap();
        assert_eq!(saved["expires_at_unix_ms"], 110);
        drop(store);
        let store = fixture.store();
        store.resume_meme_snapshot(&fixture.person, &fixture.request, 109).unwrap().unwrap();
        assert_eq!(fs::read(&marker).unwrap(), original, "switching policy is not a migration of existing records");
        store.purge_expired(110).unwrap();
        assert!(!Path::new(&result.local_path).exists());
        assert!(ConversationAttachmentStore::new_with_cache_retention(&fixture.beichen,
            Arc::new(ControlledFileRegistry::default()), ConversationAttachmentCacheRetention {
                submitted_media_ttl_ms: 0, ..policy }).is_err());
        assert_eq!(ConversationAttachmentCacheRetention::default().received_media_ttl_ms, 604_800_000);
    }

    #[test]
    fn meme_snapshot_ui_prepare_has_no_permanent_outgoing_and_uses_seven_day_owner_ttl() {
        let fixture = SnapshotFixture::new(false);
        let store = fixture.store();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        assert_eq!(fs::read(&result.local_path).unwrap(), fixture.bytes);
        assert!(store.resolve_meme_snapshot(&fixture.person, &result.snapshot_ref, 100).unwrap().temporary);
        assert!(!fixture.beichen.join(&fixture.person).join("meme_library/outgoing").exists());
        assert!(store.submitted_media_run_holds(&fixture.person, 101).unwrap().is_empty());
        store.discard(&fixture.person, &fixture.request.attachment_id, 101).unwrap();
        assert!(Path::new(&result.local_path).exists(), "UI discard does not bypass the cache owner TTL");
        assert!(store.resolve_meme_snapshot(&fixture.person, &result.snapshot_ref, 100 + CACHE_TTL_MS).is_err());
        assert_eq!(fs::read_dir(fixture.cache()).unwrap().count(), 0);
        assert_eq!(fs::read(&fixture.source).unwrap(), fixture.bytes, "cache retirement never deletes library bytes");
    }

    #[test]
    fn meme_snapshot_run_and_two_exact_publications_are_independent_holders_with_preview_protection() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        fs::remove_file(&fixture.source).unwrap();
        let mut first = fixture.request.media_ref.clone(); first.media_id = "b".repeat(32);
        let mut second = first.clone(); second.media_id = "c".repeat(32);
        let first_key = "3".repeat(64); let unknown_key = "4".repeat(64);
        for (media, key) in [(&first, &first_key), (&second, &unknown_key)] {
            store.hold_meme_snapshot_publication(&fixture.person, &result.snapshot_ref, media, &fixture.request.display_name, &fixture.request.metadata, key, 101).unwrap();
        }
        let hold = store.submitted_media_run_holds(&fixture.person, 102).unwrap().pop().unwrap();
        store.complete_media_publication(&fixture.person, &first, &fixture.request.metadata, &first_key, 110).unwrap();
        let mut unrelated = second.clone(); unrelated.media_id = "d".repeat(32);
        store.complete_media_publication(&fixture.person, &unrelated, &fixture.request.metadata, &unknown_key, 111).unwrap();
        store.complete_media_publication(&fixture.person, &second, &fixture.request.metadata, &"f".repeat(64), 111).unwrap();
        store.release_submitted_media_run(&fixture.person, &hold, 120).unwrap();
        drop(store);
        let store = fixture.store();
        let later = CACHE_TTL_MS * 3;
        assert_eq!(store.read_archived_media(&fixture.person, &fixture.request.attachment_id, &first, 0, fixture.bytes.len() as u32, later).unwrap(), fixture.bytes);
        assert!(store.submitted_media_run_holds(&fixture.person, later).unwrap().is_empty());
        assert_eq!(store.state.lock().unwrap().submitted_media[&fixture.request.attachment_id].publication_keys, BTreeSet::from([unknown_key.clone()]));
        store.complete_media_publication(&fixture.person, &second, &fixture.request.metadata, &unknown_key, later).unwrap();
        let preview = store.open_preview(&fixture.person, &fixture.request.attachment_id, later + CACHE_TTL_MS - 1).unwrap();
        assert_eq!(store.read_preview(&preview.preview_id, None, later + CACHE_TTL_MS + 1).unwrap().bytes, fixture.bytes);
        assert!(Path::new(&result.local_path).exists());
        store.purge_expired(later + CACHE_TTL_MS * 2 + 2).unwrap();
        assert!(!Path::new(&result.local_path).exists());
        assert_eq!(fs::read_dir(fixture.cache()).unwrap().count(), 0);
    }

    #[test]
    fn meme_snapshot_lost_ack_and_interrupted_bytes_resume_the_same_durable_request() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        let target = PathBuf::from(&result.local_path);
        let pending = target.with_file_name(format!("{}.{}.part", target.file_name().unwrap().to_str().unwrap(), "e".repeat(32)));
        fs::rename(&target, &pending).unwrap();
        let marker = fixture.cache().join(format!("{}.json", fixture.request.attachment_id));
        let mut wire: serde_json::Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        wire["materialization_complete"] = serde_json::json!(false);
        fs::write(&marker, serde_json::to_vec(&wire).unwrap()).unwrap();
        drop(store);
        let store = fixture.store();
        let holds = store.submitted_media_run_holds(&fixture.person, CACHE_TTL_MS * 4).unwrap();
        assert_eq!(holds.len(), 1, "incomplete bytes never count as a release proof");
        assert!(store.resolve_meme_snapshot(&fixture.person, &result.snapshot_ref, CACHE_TTL_MS * 4).is_err());
        let resumed = store.resume_meme_snapshot(&fixture.person, &fixture.request, CACHE_TTL_MS * 4).unwrap().unwrap();
        assert_eq!(resumed.snapshot_ref, result.snapshot_ref);
        assert_eq!(resumed.local_path, result.local_path);
        fs::remove_file(&fixture.source).unwrap();
        drop(store);
        let store = fixture.store();
        let replay = store.resume_meme_snapshot(&fixture.person, &fixture.request, CACHE_TTL_MS * 5).unwrap().unwrap();
        assert_eq!(replay.snapshot_ref, result.snapshot_ref, "lost ACK does not generate a replacement snapshot");
        assert_eq!(fs::read(&replay.local_path).unwrap(), fixture.bytes);
        store.release_submitted_media_run(&fixture.person, &holds[0], CACHE_TTL_MS * 5).unwrap();
        store.purge_expired(CACHE_TTL_MS * 6 + 1).unwrap();
        assert!(!pending.exists() && !target.exists());
    }

    #[test]
    fn meme_snapshot_interrupted_initial_marker_retries_same_identity_and_retires_owned_parts_only() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        let marker = fixture.cache().join(format!("{}.json", fixture.request.attachment_id));
        let part = marker.with_extension(format!("{}.part", "c".repeat(32)));
        fs::rename(&marker, &part).unwrap();
        fs::remove_file(&result.local_path).unwrap();
        drop(store);
        let store = fixture.store();
        let retry = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 101).unwrap();
        assert_eq!(result.snapshot_ref, retry.snapshot_ref, "native request identity is stable before and after marker commit");
        assert!(part.exists());
        let hold = store.submitted_media_run_holds(&fixture.person, 102).unwrap().pop().unwrap();
        store.release_submitted_media_run(&fixture.person, &hold, 103).unwrap();
        store.purge_expired(103 + CACHE_TTL_MS).unwrap();
        assert!(!part.exists() && !marker.exists());
        assert_eq!(fs::read(&fixture.source).unwrap(), fixture.bytes);
    }

    #[test]
    fn meme_snapshot_query_never_creates_or_resurrects_a_completed_released_or_expired_snapshot() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        assert!(store.resume_meme_snapshot(&fixture.person, &fixture.request, 99).unwrap().is_none());
        assert_eq!(fs::read_dir(fixture.cache()).unwrap().count(), 0);
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        let marker = fixture.cache().join(format!("{}.json", fixture.request.attachment_id));
        let original = fs::read(&marker).unwrap();
        let resumed = store.resume_meme_snapshot(&fixture.person, &fixture.request, 101).unwrap().unwrap();
        assert_eq!(resumed.snapshot_ref, result.snapshot_ref);
        assert_eq!(fs::read(&marker).unwrap(), original, "a completed query neither reholds nor resets a deadline");
        fs::remove_file(&result.local_path).unwrap();
        assert!(store.resume_meme_snapshot(&fixture.person, &fixture.request, 102).is_err());
        assert!(!Path::new(&result.local_path).exists(), "completed-but-deleted bytes are not an unfinished freeze");
        let hold = store.submitted_media_run_holds(&fixture.person, 102).unwrap().pop().unwrap();
        store.release_submitted_media_run(&fixture.person, &hold, 103).unwrap();
        assert!(store.resume_meme_snapshot(&fixture.person, &fixture.request, 104).is_err());
        assert!(store.resume_meme_snapshot(&fixture.person, &fixture.request, 103 + CACHE_TTL_MS).unwrap().is_none());
        assert!(!Path::new(&result.local_path).exists() && !marker.exists());
        assert_eq!(fs::read(&fixture.source).unwrap(), fixture.bytes);
    }

    #[test]
    fn meme_snapshot_query_does_not_finish_a_pending_marker_after_its_original_producer_releases() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        let marker = fixture.cache().join(format!("{}.json", fixture.request.attachment_id));
        let mut wire: serde_json::Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        wire["materialization_complete"] = serde_json::json!(false);
        fs::write(&marker, serde_json::to_vec(&wire).unwrap()).unwrap();
        fs::remove_file(&result.local_path).unwrap();
        drop(store);
        let store = fixture.store();
        let hold = store.submitted_media_run_holds(&fixture.person, 101).unwrap().pop().unwrap();
        store.release_submitted_media_run(&fixture.person, &hold, 102).unwrap();
        let released = fs::read(&marker).unwrap();
        assert!(store.resume_meme_snapshot(&fixture.person, &fixture.request, 103).is_err());
        assert_eq!(fs::read(&marker).unwrap(), released);
        assert!(!Path::new(&result.local_path).exists());
        assert!(store.resume_meme_snapshot(&fixture.person, &fixture.request, 102 + CACHE_TTL_MS).unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn meme_snapshot_rejects_a_library_junction_without_reading_or_deleting_its_target() {
        use std::os::windows::process::CommandExt;
        let fixture = SnapshotFixture::new(true);
        let small = fixture.source.parent().unwrap();
        let unrelated = fixture.root.join("unrelated-library");
        fs::rename(small, &unrelated).unwrap();
        let output = std::process::Command::new("cmd.exe").args(["/c", "mklink", "/J"])
            .arg(small.components().collect::<PathBuf>()).arg(unrelated.components().collect::<PathBuf>())
            .creation_flags(0x0800_0000).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let store = fixture.store();
        assert!(store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).is_err());
        fs::remove_dir(small).unwrap();
        assert_eq!(fs::read(unrelated.join(&fixture.request.media_ref.sha256)).unwrap(), fixture.bytes);
        assert_eq!(fs::read_dir(fixture.cache()).unwrap().count(), 0);
    }

    #[test]
    fn meme_snapshot_cold_byte_corruption_is_not_exposed_as_a_native_reference() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        let mut bad = fixture.bytes.clone(); bad[0] ^= 1;
        fs::write(&result.local_path, bad).unwrap();
        drop(store);
        let store = fixture.store();
        assert!(store.resolve_meme_snapshot(&fixture.person, &result.snapshot_ref, 101).is_err());
        assert!(fixture.cache().join(format!("{}.json", fixture.request.attachment_id)).exists());
        assert_eq!(fs::read(&fixture.source).unwrap(), fixture.bytes);
    }

    #[test]
    fn meme_snapshot_scope_descriptor_and_original_owner_cannot_be_substituted() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        let result = store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).unwrap();
        assert!(store.hold_meme_snapshot_publication(&fixture.person, &result.snapshot_ref, &fixture.request.media_ref,
            "renamed.png", &fixture.request.metadata, &"7".repeat(64), 101).is_err());
        assert!(store.state.lock().unwrap().submitted_media[&fixture.request.attachment_id].publication_keys.is_empty());
        for field in ["snapshot_id", "person_id", "request_id", "attachment_id", "sha256", "owner"] {
            let mut wire = serde_json::to_value(&result.snapshot_ref).unwrap();
            wire[field] = serde_json::json!("f".repeat(if field == "snapshot_id" {32}else{64}));
            let forged = serde_json::from_value(wire).unwrap();
            assert!(store.resolve_meme_snapshot(&fixture.person, &forged, 101).is_err(), "{field}");
        }
        assert!(store.resolve_meme_snapshot(&"5".repeat(64), &result.snapshot_ref, 101).is_err());
        let mut request = fixture.request.clone(); request.producer.as_mut().unwrap().run_id = "another-run".into();
        assert!(store.freeze_meme_snapshot(&fixture.person, &request, 101).is_err());
        request = fixture.request.clone(); request.variant = "../../other".into();
        assert!(store.freeze_meme_snapshot(&fixture.person, &request, 101).is_err());
        let mut wire = serde_json::to_value(&fixture.request).unwrap(); wire["local_path"] = serde_json::json!(fixture.source);
        assert!(serde_json::from_value::<ConversationMemeSnapshotRequestV2>(wire).is_err(), "private intake has no arbitrary path field");
        let mut hold = store.submitted_media_run_holds(&fixture.person, 101).unwrap().pop().unwrap();
        hold.tool_execution_id = Some("unrelated-tool".into());
        assert!(store.release_submitted_media_run(&fixture.person, &hold, 102).is_err());
        assert_eq!(store.submitted_media_run_holds(&fixture.person, CACHE_TTL_MS * 9).unwrap().len(), 1);
    }

    #[test]
    fn meme_snapshot_new_byte_integrity_and_capacity_fail_closed_without_outgoing_fallback() {
        let fixture = SnapshotFixture::new(true);
        fs::write(&fixture.source, b"wrong bytes").unwrap();
        let store = fixture.store();
        assert!(store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).is_err());
        assert_eq!(fs::read_dir(fixture.cache()).unwrap().count(), 0, "invalid sources do not issue a marker or reference");
        fs::write(&fixture.source, &fixture.bytes).unwrap();
        for index in 0..MAX_TEMPORARY_CACHE_ATTACHMENTS {
            let mut request = fixture.request.clone();
            request.request_id = format!("{index:064x}");
            request.attachment_id = format!("att_{index:032x}");
            request.media_ref.media_id = format!("{index:032x}");
            store.freeze_meme_snapshot(&fixture.person, &request, 100).unwrap();
        }
        assert!(store.freeze_meme_snapshot(&fixture.person, &fixture.request, 100).is_err());
        assert!(!fixture.beichen.join(&fixture.person).join("meme_library/outgoing").exists());
    }

    #[test]
    fn submitted_v1_markers_remain_readable_and_convert_only_on_an_original_owner_write() {
        let fixture = SnapshotFixture::new(true);
        let store = fixture.store();
        let first = "3".repeat(64); let second = "4".repeat(64);
        store.freeze_sidecar_media_source(&fixture.person, &fixture.source, &fixture.request.attachment_id,
            "legacy.png", &fixture.request.media_ref, Some(fixture.request.metadata.clone()), &first, 100).unwrap();
        store.hold_media_publication(&fixture.person, &fixture.request.media_ref, &fixture.request.metadata, &second, 101).unwrap();
        let marker = fixture.cache().join(format!("{}.json", fixture.request.attachment_id));
        let mut wire: serde_json::Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        assert_eq!(wire["version"], 2);
        wire["version"] = serde_json::json!(1);
        let legacy = serde_json::to_vec(&wire).unwrap();
        fs::write(&marker, &legacy).unwrap();
        drop(store);
        let store = fixture.store();
        assert_eq!(store.read_archived_media(&fixture.person, &fixture.request.attachment_id, &fixture.request.media_ref, 0, fixture.bytes.len() as u32, CACHE_TTL_MS * 4).unwrap(), fixture.bytes);
        assert_eq!(fs::read(&marker).unwrap(), legacy, "recovery is read-only");
        store.complete_media_publication(&fixture.person, &fixture.request.media_ref, &fixture.request.metadata, &first, CACHE_TTL_MS * 4).unwrap();
        let converted: serde_json::Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        assert_eq!(converted["version"], 2);
        assert_eq!(converted["publication_keys"], serde_json::json!([second]));
        assert!(converted.get("snapshot").is_none());
        assert_eq!(crate::CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION, 1, "borrowed V1 is not silently bumped");
        assert_eq!(serde_json::to_value(&fixture.request.media_ref).unwrap().as_object().unwrap().len(), 8, "public MediaRefV1 is unchanged");
    }

    #[test]
    fn same_image_submitted_owners_release_only_the_original_matching_publication_key() {
        let root = std::env::temp_dir().join(format!(
            "yichen-submitted-publication-test-{}-{}",
            std::process::id(),
            random_hex().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let person = "1".repeat(64);
        let beichen = root.join("beichen");
        let source = beichen.join(&person).join("artifacts/source.png");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 3)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let bytes = encoded.into_inner();
        fs::write(&source, &bytes).unwrap();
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
        let unknown = "e".repeat(64);
        let known = "d".repeat(64);
        let store =
            ConversationAttachmentStore::new(&beichen, Arc::new(ControlledFileRegistry::default()))
                .unwrap();
        for token in ["b", "c"] {
            store
                .freeze_sidecar_media_source(
                    &person,
                    &source,
                    &format!("att_{}", token.repeat(32)),
                    "image.png",
                    &media,
                    Some(metadata.clone()),
                    &unknown,
                    100,
                )
                .unwrap();
        }
        let (other, original) = {
            let state = store.state.lock().unwrap();
            let mut values = state.submitted_media.keys();
            (
                values.next().unwrap().clone(),
                values.next().unwrap().clone(),
            )
        };
        {
            let mut state = store.state.lock().unwrap();
            let mut saved = state.submitted_media[&original].clone();
            saved.publication_keys = BTreeSet::from([known.clone()]);
            write_record(&state.roots[&person].submitted_media_path, &saved).unwrap();
            state.submitted_media.insert(original.clone(), saved);
        }
        store
            .complete_media_publication(&person, &media, &metadata, &known, 101)
            .unwrap();
        let state = store.state.lock().unwrap();
        assert!(state.submitted_media[&original].publication_keys.is_empty());
        assert_eq!(
            state.submitted_media[&other].publication_keys,
            BTreeSet::from([unknown])
        );
        drop(state);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
}
