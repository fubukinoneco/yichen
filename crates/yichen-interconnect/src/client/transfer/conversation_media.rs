//! Exact client-side correlation for the new byte resource; old transfer/text
//! codecs and authentication capabilities retain their original contracts.
use yichen_contracts::*;

#[derive(Clone)]
pub struct ConversationMediaTransferExpectation {
    pub context: AuthenticatedTransferContext,
    pub binding: ConversationMediaTransferBindingV1,
    pub descriptor: UnifiedTransferDescriptor,
}
impl ConversationMediaTransferExpectation {
    pub fn from_enqueue(
        context: AuthenticatedTransferContext,
        binding: ConversationMediaTransferBindingV1,
        request: &TransferEnqueueRequest,
    ) -> Result<Self, &'static str> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        let object = binding.object().map_err(|_| "transfer.invalid_request")?;
        let (source, sink, direction) = match (&binding, &request.resource) {
            (
                ConversationMediaTransferBindingV1::Upload { binding: expected },
                TransferResourceRequest::ConversationMediaUpload { binding, source },
            ) if binding == expected => (source.clone(), object, TransferDirection::Upload),
            (
                ConversationMediaTransferBindingV1::Download { binding: expected },
                TransferResourceRequest::ConversationMediaDownload { binding, receiver },
            ) if binding == expected => (
                object,
                receiver.destination.clone(),
                TransferDirection::Download,
            ),
            (
                ConversationMediaTransferBindingV1::FrameworkDownload { binding: expected },
                TransferResourceRequest::FrameworkConversationMediaDownload { binding, receiver },
            ) if binding == expected => (
                object,
                receiver.destination.clone(),
                TransferDirection::Download,
            ),
            (
                ConversationMediaTransferBindingV1::FileUpload { binding: expected },
                TransferResourceRequest::ConversationFileUpload { binding, source },
            ) if binding == expected => (source.clone(), object, TransferDirection::Upload),
            (
                ConversationMediaTransferBindingV1::FileDownload { binding: expected },
                TransferResourceRequest::ConversationFileDownload { binding, receiver },
            ) if binding == expected => (
                object,
                receiver.destination.clone(),
                TransferDirection::Download,
            ),
            _ => return Err("transfer.invalid_request"),
        };
        let descriptor = UnifiedTransferDescriptor {
            identity: canonical_transfer_identity(
                &context.source_id,
                &context.actor,
                &request.operation_id,
            )
            .map_err(|_| "transfer.invalid_request")?,
            direction,
            source,
            sink,
            total_bytes: binding.blob_ref().byte_length(),
            chunk_bytes: request.chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(binding.blob_ref().sha256().to_owned()),
        };
        let expected = Self {
            context,
            binding,
            descriptor,
        };
        expected.validate()?;
        Ok(expected)
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        self.context
            .validate()
            .map_err(|_| "remote.response_binding_invalid")?;
        self.binding
            .validate_task(&self.descriptor, &self.context.actor)
            .map_err(|_| "remote.response_binding_invalid")?;
        if self.context.source_id != self.descriptor.identity.source_id {
            return Err("remote.response_binding_invalid");
        }
        Ok(())
    }
}

pub fn decode_conversation_media_transfer_response(
    data: serde_json::Value,
    action: &TransferManagementRequest,
    expected: &ConversationMediaTransferExpectation,
    now: u64,
) -> Result<TransferManagementResponse, &'static str> {
    let response = serde_json::from_value(data).map_err(|_| "remote.response_invalid")?;
    validate_conversation_media_transfer_response(&response, action, expected, now)?;
    Ok(response)
}
pub fn validate_conversation_media_transfer_response(
    response: &TransferManagementResponse,
    action: &TransferManagementRequest,
    expected: &ConversationMediaTransferExpectation,
    now: u64,
) -> Result<(), &'static str> {
    use TransferManagementRequest as A;
    use TransferManagementResponse as R;
    let invalid = "remote.response_binding_invalid";
    expected.validate()?;
    action.validate().map_err(|_| invalid)?;
    let descriptor = &expected.descriptor;
    let check_identity = |identity: &UnifiedTransferIdentity| -> Result<(), &'static str> {
        identity.validate().map_err(|_| invalid)?;
        if identity.source_id != expected.context.source_id
            || !matches!(action, A::Queue { .. }) && identity != &descriptor.identity
        {
            return Err(invalid);
        }
        Ok(())
    };
    let check_task = |task: &TransferTaskStatus| -> Result<(), &'static str> {
        check_identity(&task.identity)?;
        if task.category!=TransferTaskCategory::File||task.revision==0||task.accepted_sequence==0
            ||task.total_bytes>CONVERSATION_MEDIA_MAX_BYTES||task.verified_bytes>task.total_bytes||task.sent_bytes>task.total_bytes
            ||!matches!(action,A::Queue {..})&&(task.total_bytes!=descriptor.total_bytes||task.direction!=descriptor.direction)
            ||task.owner.as_ref().is_some_and(|owner|!matches!(&expected.context.actor,TransferActor::ServerMember {member_id,..} if member_id==&owner.member_id)){return Err(invalid);}
        if task.state == UnifiedTransferState::Completed && task.verified_bytes != task.total_bytes {
            return Err(invalid);
        }
        if let Some(error) = &task.error {
            error.validate().map_err(|_| invalid)?;
        }
        Ok(())
    };
    let check_acceptance =
        |acceptance: &TransferReceiverCommitAcceptance| -> Result<(), &'static str> {
            acceptance.validate().map_err(|_| invalid)?;
            if acceptance.claims.descriptor != *descriptor
                || acceptance.claims.context.actor != expected.context.actor
                || acceptance.claims.context.source_id != expected.context.source_id
                || matches!(action, A::PrepareReceiverCommit { .. })
                    && acceptance.claims.context != expected.context
            {
                return Err(invalid);
            }
            Ok(())
        };
    let identity = match action {
        A::Enqueue { request } => {
            let original = ConversationMediaTransferExpectation::from_enqueue(
                expected.context.clone(),
                expected.binding.clone(),
                request,
            )?;
            if original.descriptor != expected.descriptor {
                return Err(invalid);
            }
            None
        }
        A::Queue { .. } => None,
        A::Query { identity }
        | A::RenewTicket { identity }
        | A::Pause { identity, .. }
        | A::Resume { identity, .. }
        | A::Cancel { identity, .. }
        | A::FinishUpload { identity, .. }
        | A::VerifiedRanges { identity, .. } => Some(identity),
        A::PrepareReceiverCommit { proof } => Some(&proof.claims.descriptor.identity),
        A::ReceiverReceipt { proof } => Some(&proof.claims.receipt.identity),
    };
    if let Some(identity) = identity {
        check_identity(identity)?;
    }
    let kind = match action {
        A::Enqueue { .. } => matches!(response, R::Enqueued { .. } | R::Task { .. }),
        A::RenewTicket { .. } | A::Resume { .. } => {
            matches!(response, R::Ticket { .. } | R::Task { .. })
        }
        A::PrepareReceiverCommit { .. } => matches!(response, R::ReceiverCommitAccepted { .. }),
        A::Queue { .. } => matches!(response, R::Queue { .. }),
        A::VerifiedRanges { .. } => matches!(response, R::VerifiedRanges { .. }),
        _ => matches!(response, R::Task { .. }),
    };
    if !kind {
        return Err(invalid);
    }
    match response {
        R::Enqueued {
            binding, ticket, ..
        }
        | R::Ticket { binding, ticket } => {
            if binding.descriptor != *descriptor
                || binding.context != expected.context
                || binding.expires_at_unix_ms <= now
                || ticket.ticket_id.is_empty()
                || ticket.ticket_id.len() > 128
                || !ticket.ticket_id.is_ascii()
                || ticket.expires_at_unix_ms <= now
                || ticket.expires_at_unix_ms > binding.expires_at_unix_ms
            {
                return Err(invalid);
            }
            ticket.bearer.validate().map_err(|_| invalid)?;
            if let R::Enqueued { task, .. } = response {
                check_task(task)?;
            }
        }
        R::Task {
            task,
            acceptance,
            receipt,
        } => {
            check_task(task)?;
            if let Some(acceptance) = acceptance {
                check_acceptance(acceptance)?;
            }
            if let Some(receipt) = receipt {
                receipt.validate().map_err(|_| invalid)?;
                if receipt.identity != descriptor.identity
                    || receipt.actor != expected.context.actor
                    || receipt.object != descriptor.sink
                    || receipt.size_bytes != descriptor.total_bytes
                    || Some(&receipt.sha256) != descriptor.expected_sha256.as_ref()
                    || task.state != UnifiedTransferState::Completed
                {
                    return Err(invalid);
                }
            }
            if task.state == UnifiedTransferState::Completed && receipt.is_none() {
                return Err(invalid);
            }
        }
        R::ReceiverCommitAccepted { acceptance, task } => {
            check_task(task)?;
            check_acceptance(acceptance)?;
            let A::PrepareReceiverCommit { proof } = action else {
                return Err(invalid);
            };
            if acceptance.claims != proof.claims {
                return Err(invalid);
            }
        }
        R::VerifiedRanges { page } => {
            page.validate().map_err(|_| invalid)?;
            check_identity(&page.identity)?;
            let A::VerifiedRanges {
                expected_revision,
                after_offset,
                limit,
                ..
            } = action
            else {
                return Err(invalid);
            };
            if page.revision != *expected_revision
                || page.chunks.len() > *limit as usize
                || page.chunks.iter().any(|chunk| {
                    after_offset.is_some_and(|offset| chunk.offset <= offset)
                        || descriptor.chunk_length(chunk.offset).ok() != Some(chunk.length)
                })
                || page.next_after_offset.is_some() && page.chunks.len() != *limit as usize
            {
                return Err(invalid);
            }
        }
        R::Queue {
            tasks,
            next_sequence,
        } => {
            let A::Queue {
                after_sequence,
                limit,
            } = action
            else {
                return Err(invalid);
            };
            if tasks.len() > *limit as usize
                || next_sequence.is_some_and(|next| next <= *after_sequence)
            {
                return Err(invalid);
            }
            let mut previous = *after_sequence;
            for task in tasks {
                check_task(task)?;
                if task.accepted_sequence <= previous
                    || next_sequence.is_some_and(|next| task.accepted_sequence > next)
                {
                    return Err(invalid);
                }
                previous = task.accepted_sequence;
            }
        }
        R::ComponentUserDataPrepared { .. } => return Err(invalid),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload() -> (
        TransferManagementRequest,
        ConversationMediaTransferExpectation,
        TransferManagementResponse,
    ) {
        let context = AuthenticatedTransferContext {
            source_id: "native-personal-media-source".into(),
            actor: TransferActor::TrustedDevice {
                owner_id: "owner".into(),
                device_id: "device".into(),
            },
            session_binding: "native-session".into(),
            connection_epoch: 3,
        };
        let binding = ConversationMediaTransferBindingV1::Upload {
            binding: ConversationMediaUploadBindingV1 {
                version: 1,
                scope: PdiRelayScopeV1::Personal {
                    workspace_id: "workspace".into(),
                },
                conversation_id: "a".repeat(32),
                publication: ConversationMediaPublicationV1::Human {
                    mutation_id: "b".repeat(32),
                },
                media_ref: ConversationMediaRefV1 {
                    version: 1,
                    media_id: "c".repeat(32),
                    sha256: "d".repeat(64),
                    byte_length: 65_537,
                    mime_type: "image/png".into(),
                    width: 2,
                    height: 3,
                    animated: false,
                },
            },
        };
        let request = TransferEnqueueRequest {
            operation_id: "e".repeat(64),
            resource: TransferResourceRequest::ConversationMediaUpload {
                binding: match &binding {
                    ConversationMediaTransferBindingV1::Upload { binding } => binding.clone(),
                    _ => unreachable!(),
                },
                source: binding.object().unwrap(),
            },
            chunk_bytes: 65_536,
        };
        let expected =
            ConversationMediaTransferExpectation::from_enqueue(context, binding, &request).unwrap();
        let task = TransferTaskStatus {
            identity: expected.descriptor.identity.clone(),
            category: TransferTaskCategory::File,
            direction: TransferDirection::Upload,
            state: UnifiedTransferState::Admitted,
            total_bytes: expected.descriptor.total_bytes,
            verified_bytes: 0,
            sent_bytes: 0,
            accepted_sequence: 1,
            revision: 1,
            display_name: None,
            owner: None,
            can_cancel: true,
            error: None,
        };
        let response = TransferManagementResponse::Enqueued {
            binding: TransferTaskBinding {
                descriptor: expected.descriptor.clone(),
                context: expected.context.clone(),
                expires_at_unix_ms: 1_000,
            },
            ticket: TransferTaskTicket {
                ticket_id: "native-ticket".into(),
                bearer: RemoteRegistrationSecret::new("f".repeat(64)).unwrap(),
                expires_at_unix_ms: 500,
            },
            task,
        };
        (
            TransferManagementRequest::Enqueue { request },
            expected,
            response,
        )
    }

    #[test]
    fn file_expectations_require_the_exact_file_variant_and_original_resource() {
        let (image_action, image_expected, image_response) = upload();
        let ConversationMediaTransferBindingV1::Upload { binding: image_upload } = &image_expected.binding else { unreachable!() };
        for (download, byte_length) in [(false, 0), (true, 0), (false, 123), (true, 123)] {
            let file = ConversationFileRefV1 {
                version: 1, file_id: "1".repeat(32), sha256: if byte_length == 0 {
                    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()
                } else { "2".repeat(64) },
                byte_length, mime_type: "application/octet-stream".into(),
            };
            let binding = if download {
                ConversationMediaTransferBindingV1::FileDownload {
                    binding: ConversationFileDownloadBindingV1 {
                        version: 1, scope: image_upload.scope.clone(),
                        conversation_id: image_upload.conversation_id.clone(), message_id: "3".repeat(32),
                        file_ref: file.clone(),
                    },
                }
            } else {
                ConversationMediaTransferBindingV1::FileUpload {
                    binding: ConversationFileUploadBindingV1 {
                        version: 1, scope: image_upload.scope.clone(),
                        conversation_id: image_upload.conversation_id.clone(),
                        publication: image_upload.publication.clone(), file_ref: file.clone(),
                    },
                }
            };
            let object = binding.object().unwrap();
            let resource = match &binding {
                ConversationMediaTransferBindingV1::FileUpload { binding } => TransferResourceRequest::ConversationFileUpload {
                    binding: binding.clone(), source: object,
                },
                ConversationMediaTransferBindingV1::FileDownload { binding } => TransferResourceRequest::ConversationFileDownload {
                    binding: binding.clone(), receiver: TransferReceiverIntent {
                        preparation_id: "native-stage".into(), device_id: "device".into(),
                        storage_owner: "local-receiver".into(), destination: object,
                    },
                },
                _ => unreachable!(),
            };
            let request = TransferEnqueueRequest { operation_id: "file-operation".into(), resource, chunk_bytes: 65_536 };
            let expected = ConversationMediaTransferExpectation::from_enqueue(image_expected.context.clone(), binding.clone(), &request).unwrap();
            assert_eq!(expected.descriptor.total_bytes, file.byte_length);
            assert_eq!(expected.descriptor.expected_sha256.as_ref(), Some(&file.sha256));
            assert_eq!(expected.descriptor.direction == TransferDirection::Download, download);
            let mut response = image_response.clone();
            let TransferManagementResponse::Enqueued { binding: grant, task, .. } = &mut response else { unreachable!() };
            grant.descriptor = expected.descriptor.clone();
            grant.context = expected.context.clone();
            task.identity = expected.descriptor.identity.clone();
            task.direction = expected.descriptor.direction;
            task.total_bytes = expected.descriptor.total_bytes;
            assert!(decode_conversation_media_transfer_response(
                serde_json::to_value(response).unwrap(),
                &TransferManagementRequest::Enqueue { request: request.clone() }, &expected, 10,
            ).is_ok());
            let TransferManagementRequest::Enqueue { request: original } = &image_action else { unreachable!() };
            assert!(ConversationMediaTransferExpectation::from_enqueue(image_expected.context.clone(), binding, original).is_err());
            assert!(ConversationMediaTransferExpectation::from_enqueue(image_expected.context.clone(), image_expected.binding.clone(), &request).is_err());
        }
    }

    #[test]
    fn image_binding_still_rejects_zero_before_status_projection() {
        let (_, mut expected, _) = upload();
        let ConversationMediaTransferBindingV1::Upload { binding } = &mut expected.binding else { unreachable!() };
        binding.media_ref.byte_length = 0;
        expected.descriptor.total_bytes = 0;
        assert!(expected.validate().is_err());
    }

    #[test]
    fn media_task_decoder_freezes_original_source_actor_descriptor_ticket_and_publication() {
        let (action, expected, response) = upload();
        assert!(
            validate_conversation_media_transfer_response(&response, &action, &expected, 10)
                .is_ok()
        );
        for change in 0..8 {
            let mut changed = response.clone();
            let TransferManagementResponse::Enqueued {
                binding,
                ticket,
                task,
            } = &mut changed
            else {
                unreachable!()
            };
            match change {
                0 => binding.context.connection_epoch += 1,
                1 => binding.context.session_binding = "another-session".into(),
                2 => binding.descriptor.source.version = "1".repeat(64),
                3 => binding.descriptor.sink.object_id = "another-media".into(),
                4 => binding.descriptor.direction = TransferDirection::Download,
                5 => ticket.expires_at_unix_ms = 1_001,
                6 => task.total_bytes += 1,
                _ => {
                    binding.context.actor = TransferActor::TrustedDevice {
                        owner_id: "another-owner".into(),
                        device_id: "device".into(),
                    }
                }
            }
            assert!(
                validate_conversation_media_transfer_response(&changed, &action, &expected, 10)
                    .is_err(),
                "mutation {change}"
            );
        }
        let mut different = expected.clone();
        let ConversationMediaTransferBindingV1::Upload { binding } = &mut different.binding else {
            unreachable!()
        };
        binding.publication = ConversationMediaPublicationV1::Human {
            mutation_id: "0".repeat(32),
        };
        assert!(
            validate_conversation_media_transfer_response(&response, &action, &different, 10)
                .is_err()
        );
    }

    #[test]
    fn media_completed_task_requires_all_verified_bytes_and_exact_receipt() {
        let (_, expected, response) = upload();
        let TransferManagementResponse::Enqueued { mut task, .. } = response else { unreachable!(); };
        task.state = UnifiedTransferState::Completed;
        task.verified_bytes = task.total_bytes;
        let action = TransferManagementRequest::Query {identity:task.identity.clone()};
        let response = TransferManagementResponse::Task {task,acceptance:None,receipt:Some(TransferCommitReceipt {
            identity:expected.descriptor.identity.clone(),status:TransferCommitStatus::Committed,
            object:expected.descriptor.sink.clone(),storage_owner:"original-storage-owner".into(),actor:expected.context.actor.clone(),
            size_bytes:expected.descriptor.total_bytes,sha256:expected.binding.blob_ref().sha256().to_owned(),receipt_id:"original-receipt".into(),
        })};
        validate_conversation_media_transfer_response(&response,&action,&expected,10).unwrap();
        for change in 0..3 {
            let mut wrong = response.clone();
            let TransferManagementResponse::Task {task,receipt,..} = &mut wrong else { unreachable!(); };
            match change {
                0 => task.verified_bytes -= 1,
                1 => *receipt = None,
                _ => receipt.as_mut().unwrap().sha256 = "0".repeat(64),
            }
            assert!(validate_conversation_media_transfer_response(&wrong,&action,&expected,10).is_err());
        }
    }

    #[test]
    fn media_control_retains_original_effect_and_canonical_operation_fingerprint() {
        let (action, expected, _) = upload();
        let original =
            super::super::request::transfer_request("workspace", "session", &action, 10).unwrap();
        let personal = super::super::request::personal_conversation_media_transfer_request(
            "workspace",
            "session",
            &action,
            10,
        )
        .unwrap();
        assert_eq!(personal.payload, original.payload);
        assert_eq!(personal.effect, original.effect);
        assert_eq!(
            personal.idempotency.as_ref().unwrap().key,
            original.idempotency.as_ref().unwrap().key
        );
        assert_eq!(
            personal.idempotency.as_ref().unwrap().request_fingerprint,
            original.idempotency.as_ref().unwrap().request_fingerprint
        );
        assert_eq!(personal.operation, "pdi.conversation_media.transfer");
        let query = super::super::request::personal_conversation_media_transfer_request(
            "workspace",
            "session",
            &TransferManagementRequest::Query {
                identity: expected.descriptor.identity,
            },
            10,
        )
        .unwrap();
        assert_eq!(query.effect, RemoteRequestEffect::ReadOnly);
        assert!(query.idempotency.is_none());
    }

    #[test]
    fn framework64_namespace_is_explicit_and_does_not_relax_pdi_same_person() {
        let host = PdiHostSourceRefV1 {
            person_id: "1".repeat(64),
            device_id: "2".repeat(32),
            source_workspace_id: "3".repeat(32),
        };
        let source = PdiSoftwareSourceRefV1 {
            person_id: "4".repeat(64),
            device_id: "5".repeat(32),
            source_workspace_id: "legacy.framework".into(),
            software_id: "beichen".into(),
        };
        let media = ConversationMediaRefV1 {
            version: 1,
            media_id: "a".repeat(32),
            sha256: "b".repeat(64),
            byte_length: 3,
            mime_type: "image/png".into(),
            width: 1,
            height: 1,
            animated: false,
        };
        let binding = ConversationMediaTransferBindingV1::FrameworkDownload {
            binding: FrameworkConversationMediaDownloadBindingV1 {
                version: 1,
                scope: PdiRelayScopeV1::Personal {
                    workspace_id: host.source_workspace_id.clone(),
                },
                conversation_id: "c".repeat(64),
                message_id: "original-python-row".into(),
                media_ref: media,
            },
        };
        assert!(ConversationMediaTransferBindingV1::source_namespace(&host, &source).is_err());
        let namespace = binding
            .source_namespace_for_binding(&host, &source)
            .unwrap();
        let mut no_proof_workspace = source.clone();
        no_proof_workspace.source_workspace_id = "other-unproved-workspace".into();
        assert_eq!(
            binding
                .source_namespace_for_binding(&host, &no_proof_workspace)
                .unwrap(),
            namespace
        );
        let mut changed = source;
        changed.device_id = "6".repeat(32);
        assert_ne!(
            binding
                .source_namespace_for_binding(&host, &changed)
                .unwrap(),
            namespace
        );
    }
}
