use serde_json::Value;
use yichen_contracts::{ComponentUserDataPreparation, RemoteAuthenticatedSession,
    RemoteAuthenticatedSessionKind, RemoteRequestEffect, TransferActor, TransferDirection,
    TransferManagementRequest as Action, TransferManagementResponse as Response, UnifiedTransferIdentity,
    UnifiedTransferState, TransferResourceRequest, WorkspaceTransferReceipt, WorkspaceTransferTaskView};

/// Shape correlation captured by the native client after current PDI peer,
/// source-directory and selected-asset checks. This is not a wire credential.
#[derive(Clone)]
pub struct PersonalAppearanceTransferExpectation {
    pub context: yichen_contracts::AuthenticatedTransferContext,
    pub binding: yichen_contracts::PersonalAppearanceTransferBinding,
    pub descriptor: yichen_contracts::UnifiedTransferDescriptor,
}

impl PersonalAppearanceTransferExpectation {
    pub fn from_enqueue(context: yichen_contracts::AuthenticatedTransferContext,
        binding: yichen_contracts::PersonalAppearanceTransferBinding,
        request: &yichen_contracts::TransferEnqueueRequest) -> Result<Self, &'static str> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        let object=binding.object().map_err(|_| "transfer.invalid_request")?;
        let (source,sink,direction)=match &request.resource {
            TransferResourceRequest::PersonalAppearanceDownload {source_ref,content_version,asset_id,receiver}
                if source_ref==&binding.source_ref && content_version==&binding.content_version && asset_id==&binding.asset.asset_id =>
                (object,receiver.destination.clone(),TransferDirection::Download),
            TransferResourceRequest::PersonalAppearanceUpload {source_ref,content_version,asset_id,source}
                if source_ref==&binding.source_ref && content_version==&binding.content_version && asset_id==&binding.asset.asset_id =>
                (source.clone(),object,TransferDirection::Upload),
            _=>return Err("transfer.invalid_request"),
        };
        let descriptor=yichen_contracts::UnifiedTransferDescriptor {identity:yichen_contracts::canonical_transfer_identity(
            &context.source_id,&context.actor,&request.operation_id).map_err(|_|"transfer.invalid_request")?,direction,source,sink,
            total_bytes:binding.asset.byte_length,chunk_bytes:request.chunk_bytes,
            checksum_algorithm:yichen_contracts::TransferChecksumAlgorithm::Sha256,expected_sha256:Some(binding.asset.sha256.clone())};
        let expected=Self {context,binding,descriptor};expected.validate()?;Ok(expected)
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        self.context.validate().map_err(|_| "remote.response_binding_invalid")?;
        self.binding.validate_task(&self.descriptor, &self.context.actor).map_err(|_| "remote.response_binding_invalid")?;
        if self.context.source_id != self.descriptor.identity.source_id {
            return Err("remote.response_binding_invalid");
        }
        Ok(())
    }
}

pub fn decode_personal_appearance_transfer_response(data: Value, action: &Action,
    expected: &PersonalAppearanceTransferExpectation, now: u64) -> Result<Response, &'static str> {
    let response = serde_json::from_value(data).map_err(|_| "remote.response_invalid")?;
    validate_personal_appearance_transfer_response(&response, action, expected, now)?;
    Ok(response)
}

pub fn validate_personal_appearance_transfer_response(result: &Response, action: &Action,
    expected: &PersonalAppearanceTransferExpectation, now: u64) -> Result<(), &'static str> {
    expected.validate()?;
    action.validate().map_err(|_| "remote.response_binding_invalid")?;
    let descriptor = &expected.descriptor;
    let check_identity = |identity: &UnifiedTransferIdentity| -> Result<(), &'static str> {
        identity.validate().map_err(|_| "remote.response_invalid")?;
        if identity.source_id != expected.context.source_id
            || !matches!(action, Action::Queue { .. }) && identity != &descriptor.identity {
            return Err("remote.response_binding_invalid");
        }
        Ok(())
    };
    let check_task = |task: &yichen_contracts::TransferTaskStatus| -> Result<(), &'static str> {
        check_identity(&task.identity)?;
        let owner_invalid=task.owner.as_ref().is_some_and(|owner|!matches!(&expected.context.actor,
            TransferActor::ServerMember {member_id,..} if member_id==&owner.member_id));
        if task.category != yichen_contracts::TransferTaskCategory::Appearance || owner_invalid
            || task.revision == 0 || task.accepted_sequence == 0 || task.total_bytes == 0 || task.total_bytes > 1_400_000
            || task.verified_bytes > task.total_bytes || task.sent_bytes > task.total_bytes
            || task.can_cancel && task.direction != TransferDirection::Download
            || !matches!(action, Action::Queue { .. }) && (task.direction != descriptor.direction || task.total_bytes != descriptor.total_bytes) {
            return Err("remote.response_binding_invalid");
        }
        if let Some(error) = &task.error { error.validate().map_err(|_| "remote.response_invalid")?; }
        Ok(())
    };
    let check_acceptance = |acceptance: &yichen_contracts::TransferReceiverCommitAcceptance| -> Result<(), &'static str> {
        acceptance.validate().map_err(|_| "remote.response_invalid")?;
        let context = &acceptance.claims.context;
        if acceptance.claims.descriptor != *descriptor || context.actor != expected.context.actor
            || context.source_id != expected.context.source_id
            || matches!(action,Action::PrepareReceiverCommit {..}) && context != &expected.context {
            return Err("remote.response_binding_invalid");
        }
        Ok(())
    };
    let identity = match action {
        Action::Enqueue { request } => {
            if request.operation_id != descriptor.identity.idempotency_key || request.chunk_bytes != descriptor.chunk_bytes {
                return Err("remote.response_binding_invalid");
            }
            let (source, version, asset, upload) = match &request.resource {
                TransferResourceRequest::PersonalAppearanceDownload { source_ref, content_version, asset_id, receiver }
                    if matches!(&expected.context.actor, TransferActor::TrustedDevice { device_id, .. }|TransferActor::ServerMember {device_id,..} if device_id == &receiver.device_id)
                    && receiver.destination == descriptor.sink => (source_ref, content_version, asset_id, false),
                TransferResourceRequest::PersonalAppearanceUpload { source_ref, content_version, asset_id, source }
                    if source == &descriptor.source => (source_ref, content_version, asset_id, true),
                _ => return Err("remote.response_binding_invalid"),
            };
            if source != &expected.binding.source_ref || version != &expected.binding.content_version
                || asset != &expected.binding.asset.asset_id || upload != (descriptor.direction == TransferDirection::Upload) {
                return Err("remote.response_binding_invalid");
            }
            None
        }
        Action::Queue { .. } => None,
        Action::Query { identity } | Action::RenewTicket { identity } | Action::Pause { identity, .. }
            | Action::Resume { identity, .. } | Action::Cancel { identity, .. } | Action::FinishUpload { identity, .. }
            | Action::VerifiedRanges { identity, .. } => Some(identity),
        Action::PrepareReceiverCommit { proof } => Some(&proof.claims.descriptor.identity),
        Action::ReceiverReceipt { proof } => Some(&proof.claims.receipt.identity),
    };
    if let Some(identity) = identity { check_identity(identity)?; }
    let kind_matches = match action {
        Action::Enqueue { .. } => matches!(result, Response::Enqueued { .. } | Response::Task { .. }),
        Action::RenewTicket { .. } | Action::Resume { .. } => matches!(result, Response::Ticket { .. } | Response::Task { .. }),
        Action::PrepareReceiverCommit { .. } => matches!(result, Response::ReceiverCommitAccepted { .. }),
        Action::Queue { .. } => matches!(result, Response::Queue { .. }),
        Action::VerifiedRanges { .. } => matches!(result, Response::VerifiedRanges { .. }),
        _ => matches!(result, Response::Task { .. }),
    };
    if !kind_matches { return Err("remote.response_binding_invalid"); }
    match result {
        Response::Enqueued { binding, ticket, .. } | Response::Ticket { binding, ticket } => {
            if binding.descriptor != *descriptor || binding.context != expected.context || binding.expires_at_unix_ms == 0
                || ticket.ticket_id.is_empty() || ticket.ticket_id.len() > 128 || !ticket.ticket_id.is_ascii()
                || ticket.expires_at_unix_ms <= now || ticket.expires_at_unix_ms > binding.expires_at_unix_ms {
                return Err("remote.response_binding_invalid");
            }
            ticket.bearer.validate().map_err(|_| "remote.response_invalid")?;
            if let Response::Enqueued { task, .. } = result { check_task(task)?; }
        }
        Response::Task { task, acceptance, receipt } => {
            check_task(task)?;
            if let Some(acceptance) = acceptance { check_acceptance(acceptance)?; }
            if let Some(receipt) = receipt {
                receipt.validate().map_err(|_| "remote.response_invalid")?;
                if receipt.identity != descriptor.identity || receipt.actor != expected.context.actor
                    || receipt.object != descriptor.sink || receipt.size_bytes != descriptor.total_bytes
                    || descriptor.expected_sha256.as_ref() != Some(&receipt.sha256) || task.state != UnifiedTransferState::Completed {
                    return Err("remote.response_binding_invalid");
                }
            }
            if task.state == UnifiedTransferState::Completed && receipt.is_none() { return Err("remote.response_binding_invalid"); }
        }
        Response::ReceiverCommitAccepted { acceptance, task } => {
            check_task(task)?;
            check_acceptance(acceptance)?;
            let Action::PrepareReceiverCommit { proof } = action else { return Err("remote.response_binding_invalid"); };
            if acceptance.claims != proof.claims { return Err("remote.response_binding_invalid"); }
        }
        Response::Queue { tasks, next_sequence } => {
            let Action::Queue { after_sequence, limit } = action else { return Err("remote.response_binding_invalid"); };
            if tasks.len() > *limit as usize || next_sequence.is_some_and(|next| next <= *after_sequence) { return Err("remote.response_binding_invalid"); }
            let mut previous = *after_sequence;
            for task in tasks {
                check_task(task)?;
                if task.accepted_sequence <= previous || next_sequence.is_some_and(|next| task.accepted_sequence > next) { return Err("remote.response_binding_invalid"); }
                previous = task.accepted_sequence;
            }
        }
        Response::VerifiedRanges { page } => {
            page.validate().map_err(|_| "remote.response_invalid")?;
            check_identity(&page.identity)?;
            let Action::VerifiedRanges { expected_revision, after_offset, limit, .. } = action else { return Err("remote.response_binding_invalid"); };
            if page.revision != *expected_revision || page.chunks.len() > *limit as usize
                || page.chunks.iter().any(|chunk| after_offset.is_some_and(|after| chunk.offset <= after))
                || page.next_after_offset.is_some() && page.chunks.len() != *limit as usize { return Err("remote.response_binding_invalid"); }
        }
        Response::ComponentUserDataPrepared { .. } => return Err("remote.response_binding_invalid"),
    }
    Ok(())
}

/// Decode only after the caller has validated the correlated wire/session
/// response. The local device argument comes from that caller's native scope.
pub fn decode_transfer_response(data: Value, action: &Action, session: &RemoteAuthenticatedSession,
    local_device_id: &str, now: u64) -> Result<Response, &'static str> {
    let response = serde_json::from_value(data).map_err(|_| "remote.response_invalid")?;
    validate_transfer_response(&response, action, session, local_device_id, now)?;
    Ok(response)
}

pub fn validate_transfer_response(result: &Response, action: &Action, session: &RemoteAuthenticatedSession,
    local_device_id: &str, now: u64) -> Result<(), &'static str> {
    let kind_matches = match action {
        Action::Enqueue { request } => {
            if matches!(&request.resource, TransferResourceRequest::ComponentUserDataDownload { .. }
                | TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { .. }) {
                matches!(result, Response::ComponentUserDataPrepared { .. })
            } else {
                matches!(result, Response::Enqueued { .. } | Response::Task { .. })
            }
        }
        Action::RenewTicket { .. } | Action::Resume { .. } => matches!(result,
            Response::Ticket { .. } | Response::Task { .. } | Response::ComponentUserDataPrepared { .. }),
        Action::PrepareReceiverCommit { .. } => matches!(result, Response::ReceiverCommitAccepted { .. }),
        Action::Queue { .. } => matches!(result, Response::Queue { .. }),
        Action::VerifiedRanges { .. } => matches!(result, Response::VerifiedRanges { .. }),
        _ => matches!(result, Response::Task { .. }),
    };
    if !kind_matches { return Err("remote.response_binding_invalid"); }
    let check_actor = |actor: &TransferActor| -> Result<(), &'static str> {
        if !matches!(actor, TransferActor::ServerMember { member_id, device_id }
            if Some(member_id.as_str()) == session.member_id.as_deref() && device_id == local_device_id) {
            return Err("remote.response_binding_invalid");
        }
        Ok(())
    };
    let expected_identity = match action {
        Action::Query { identity } | Action::RenewTicket { identity } | Action::Pause { identity, .. }
            | Action::Resume { identity, .. } | Action::Cancel { identity, .. } | Action::FinishUpload { identity, .. }
            | Action::VerifiedRanges { identity, .. } => Some(identity),
        Action::PrepareReceiverCommit { proof } => Some(&proof.claims.descriptor.identity),
        Action::ReceiverReceipt { proof } => Some(&proof.claims.receipt.identity), _ => None,
    };
    let check_identity = |identity: &UnifiedTransferIdentity| -> Result<(), &'static str> {
        identity.validate().map_err(|_| "remote.response_invalid")?;
        if identity.source_id != session.workspace_id || expected_identity.is_some_and(|expected| expected != identity) {
            return Err("remote.response_binding_invalid");
        }
        if let Action::Enqueue { request } = action {
            if identity.idempotency_key != request.operation_id { return Err("remote.response_binding_invalid"); }
        }
        Ok(())
    };
    let check_task = |task: &yichen_contracts::TransferTaskStatus| -> Result<(), &'static str> {
        check_identity(&task.identity)?;
        if task.revision == 0 || task.accepted_sequence == 0 || task.verified_bytes > task.total_bytes
            || task.sent_bytes > task.total_bytes || (task.can_cancel && task.direction != TransferDirection::Download) {
            return Err("remote.response_invalid");
        }
        Ok(())
    };
    match result {
        Response::ComponentUserDataPrepared { preparation } => {
            match action {
                Action::Enqueue { request } => preparation.validate_for(request)
                    .map_err(|_| "remote.response_binding_invalid")?,
                Action::RenewTicket { .. } | Action::Resume { .. } => {
                    let ComponentUserDataPreparation::Ready { binding, task, request_fingerprint,
                        prepared_fingerprint, .. } = preparation else { return Err("remote.response_binding_invalid"); };
                    let descriptor = &binding.descriptor;
                    yichen_contracts::validate_transfer_sha256(request_fingerprint)
                        .map_err(|_| "remote.response_invalid")?;
                    yichen_contracts::validate_transfer_sha256(prepared_fingerprint)
                        .map_err(|_| "remote.response_invalid")?;
                    if descriptor.direction != TransferDirection::Download
                        || descriptor.source.domain != yichen_contracts::COMPONENT_USER_DATA_TRANSFER_DOMAIN
                        || descriptor.expected_sha256.as_deref() != Some(descriptor.source.version.as_str())
                        || matches!(task.state, UnifiedTransferState::Committing | UnifiedTransferState::Completed
                            | UnifiedTransferState::Cancelled | UnifiedTransferState::Failed | UnifiedTransferState::EffectUncertain) {
                        return Err("remote.response_binding_invalid");
                    }
                    // The receiver additionally validates these original fingerprints
                    // against its held request before binding any bytes or authority.
                }
                _ => return Err("remote.response_binding_invalid"),
            }
            session.validate().map_err(|_| "remote.response_invalid")?;
            if session.kind != RemoteAuthenticatedSessionKind::ServerMember
                || session.member_id.is_none() || session.device_id != local_device_id {
                return Err("remote.response_binding_invalid");
            }
            // Missing is the result of this authenticated read observation,
            // not a descriptor or permission that can authorize a later task.
            if let ComponentUserDataPreparation::Ready { binding, ticket, task, .. } = preparation {
                binding.descriptor.validate().map_err(|_| "remote.response_invalid")?;
                binding.context.validate().map_err(|_| "remote.response_invalid")?;
                ticket.bearer.validate().map_err(|_| "remote.response_invalid")?;
                check_identity(&binding.descriptor.identity)?;
                check_actor(&binding.context.actor)?;
                check_task(task)?;
                if binding.context.source_id != session.workspace_id
                    || binding.context.session_binding != session.session_id
                    || task.identity != binding.descriptor.identity || task.direction != binding.descriptor.direction
                    || task.total_bytes != binding.descriptor.total_bytes
                    || task.category != yichen_contracts::TransferTaskCategory::File
                    || ticket.ticket_id.is_empty() || ticket.ticket_id.len() > 128 || !ticket.ticket_id.is_ascii()
                    || binding.expires_at_unix_ms == 0
                    || ticket.expires_at_unix_ms > binding.expires_at_unix_ms
                    || ticket.expires_at_unix_ms <= now {
                    return Err("remote.response_binding_invalid");
                }
            }
        }
        Response::Enqueued { binding, ticket, .. } | Response::Ticket { binding, ticket } => {
            binding.descriptor.validate().map_err(|_| "remote.response_invalid")?;
            binding.context.validate().map_err(|_| "remote.response_invalid")?;
            ticket.bearer.validate().map_err(|_| "remote.response_invalid")?;
            check_identity(&binding.descriptor.identity)?;
            check_actor(&binding.context.actor)?;
            if binding.context.source_id != session.workspace_id
                || ticket.ticket_id.is_empty() || ticket.ticket_id.len() > 128 || !ticket.ticket_id.is_ascii()
                || ticket.expires_at_unix_ms > binding.expires_at_unix_ms || ticket.expires_at_unix_ms <= now {
                return Err("remote.response_binding_invalid");
            }
            if let Action::Enqueue { request } = action {
                let upload = matches!(request.resource, yichen_contracts::TransferResourceRequest::FileUpload { .. }
                    | yichen_contracts::TransferResourceRequest::ConversationMediaUpload { .. }
                    | yichen_contracts::TransferResourceRequest::ConversationFileUpload { .. }
                    | yichen_contracts::TransferResourceRequest::AppearanceUpload { .. }
                    | yichen_contracts::TransferResourceRequest::ComponentAssetUpload { .. });
                if (binding.descriptor.direction == TransferDirection::Upload) != upload { return Err("remote.response_binding_invalid"); }
            }
            if let Response::Enqueued { task, .. } = result {
                check_task(task)?;
                if task.identity != binding.descriptor.identity { return Err("remote.response_binding_invalid"); }
            }
        }
        Response::Task { task, acceptance, receipt } => {
            check_task(task)?;
            if let Some(acceptance) = acceptance {
                acceptance.validate().map_err(|_| "remote.response_invalid")?;
                check_actor(&acceptance.claims.context.actor)?;
                if acceptance.claims.descriptor.identity != task.identity { return Err("remote.response_binding_invalid"); }
            }
            if let Some(receipt) = receipt {
                receipt.validate().map_err(|_| "remote.response_invalid")?;
                check_actor(&receipt.actor)?;
                if receipt.identity != task.identity { return Err("remote.response_binding_invalid"); }
            }
        }
        Response::ReceiverCommitAccepted { acceptance, task } => {
            acceptance.validate().map_err(|_| "remote.response_invalid")?;
            check_task(task)?;
            check_actor(&acceptance.claims.context.actor)?;
            let Action::PrepareReceiverCommit { proof } = action else { return Err("remote.response_binding_invalid"); };
            if acceptance.claims != proof.claims { return Err("remote.response_binding_invalid"); }
        }
        Response::Queue { tasks, next_sequence } => {
            let Action::Queue { after_sequence, limit } = action else { return Err("remote.response_binding_invalid"); };
            if tasks.len() > *limit as usize || next_sequence.is_some_and(|next| next <= *after_sequence) {
                return Err("remote.response_binding_invalid");
            }
            let mut previous = *after_sequence;
            for task in tasks {
                check_task(task)?;
                if task.accepted_sequence <= previous || next_sequence.is_some_and(|next| task.accepted_sequence > next) {
                    return Err("remote.response_binding_invalid");
                }
                previous = task.accepted_sequence;
            }
        }
        Response::VerifiedRanges { page } => {
            let Action::VerifiedRanges { expected_revision, after_offset, limit, .. } = action
                else { return Err("remote.response_binding_invalid"); };
            page.validate().map_err(|_| "remote.response_invalid")?;
            check_identity(&page.identity)?;
            if page.revision != *expected_revision || page.chunks.len() > *limit as usize
                || page.chunks.iter().any(|chunk| after_offset.is_some_and(|after| chunk.offset <= after))
                || page.next_after_offset.is_some() && page.chunks.len() != *limit as usize {
                return Err("remote.response_binding_invalid");
            }
        }
    }
    Ok(())
}

pub fn transfer_task_view(workspace_id: &str, response: Response) -> Result<WorkspaceTransferTaskView, &'static str> {
    let Response::Task { task, receipt, .. } = response else { return Err("remote.response_binding_invalid"); };
    if task.identity.source_id != workspace_id { return Err("remote.response_binding_invalid"); }
    task.identity.validate().map_err(|_| "remote.response_invalid")?;
    if task.revision == 0 || task.accepted_sequence == 0 || task.verified_bytes > task.total_bytes
        || task.sent_bytes > task.total_bytes || task.can_cancel && task.direction != TransferDirection::Download {
        return Err("remote.response_invalid");
    }
    if let Some(error) = &task.error { error.validate().map_err(|_| "remote.response_invalid")?; }
    if task.state == UnifiedTransferState::Completed && (receipt.is_none() || task.verified_bytes != task.total_bytes) {
        return Err("remote.response_binding_invalid");
    }
    if receipt.is_some() && task.state != UnifiedTransferState::Completed { return Err("remote.response_binding_invalid"); }
    if receipt.as_ref().is_some_and(|receipt| receipt.identity != task.identity || receipt.size_bytes != task.total_bytes) {
        return Err("remote.response_binding_invalid");
    }
    let receipt = receipt.as_ref().map(WorkspaceTransferReceipt::from_native).transpose()
        .map_err(|_| "remote.response_invalid")?;
    Ok(WorkspaceTransferTaskView { workspace_id: workspace_id.into(), task, receipt })
}

/// Original Desktop transport failure contract; call only after physical send.
pub fn transfer_mutation_result<T>(result: Result<T, &'static str>, effect: RemoteRequestEffect)
    -> Result<T, &'static str> {
    match result {
        Err(code) if effect == RemoteRequestEffect::Mutation && matches!(code,
            "remote.request_send_failed" | "remote.response_receive_failed" | "remote.response_invalid"
            | "remote.response_binding_invalid") => Err("remote.mutation_effect_uncertain"),
        other => other,
    }
}
