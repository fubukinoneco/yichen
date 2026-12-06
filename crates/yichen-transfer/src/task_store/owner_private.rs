//! Bounded owner projection of the existing canonical task rows. The native
//! composition supplies the captured LocalCaller context; this is not a route.
use super::*;

impl PostgresTransferStore {
    /// Recent native-owner Move projections only. The original ascending
    /// private queue and its actor boundary remain unchanged.
    pub fn local_caller_private_file_local_copy_tasks(
        &self,
        context: &AuthenticatedTransferContext,
        limit: u32,
    ) -> Result<Vec<CanonicalTransferTask>, CoreError> {
        validate_owner_page(context, 0, limit)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let rows = client
            .query(
                "SELECT * FROM yichen_transfer.canonical_tasks WHERE source_id=$1
             AND visibility='private' AND actor_json=$2 AND purpose_json IS NULL
             AND descriptor_json->>'direction'='local_copy'
             AND descriptor_json->'source'->>'domain'='system.local_file_manager'
             AND descriptor_json->'sink'->>'domain'='system.local_file_manager'
             ORDER BY accepted_sequence DESC LIMIT $3",
                &[
                    &context.source_id,
                    &json(&context.actor)?,
                    &i64::from(limit),
                ],
            )
            .map_err(storage_error)?;
        rows.into_iter()
            .map(|row| {
                let task = parse_task(row)?;
                if task.visibility != TaskVisibility::Private || task.actor != context.actor {
                    return Err(CoreError::AuthorizationDenied);
                }
                validate_file_local_copy_projection(&task, &context.source_id)?;
                Ok(task)
            })
            .collect()
    }

    /// The existing captured host-owner/license read composition supplies the
    /// source. This is not a remote query or permission to execute a task.
    pub fn shared_file_local_copy_tasks(
        &self,
        source_id: &str,
        limit: u32,
    ) -> Result<Vec<CanonicalTransferTask>, CoreError> {
        validate_id(source_id)?;
        if limit == 0 || limit > 128 {
            return Err(CoreError::LimitExceeded);
        }
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let rows = client
            .query(
                "SELECT * FROM yichen_transfer.canonical_tasks WHERE source_id=$1
             AND visibility='shared' AND actor_json->>'kind'='server_member'
             AND purpose_json IS NULL AND descriptor_json->>'direction'='local_copy'
             AND descriptor_json->'source'->>'domain'='system.local_file_manager'
             AND descriptor_json->'sink'->>'domain'='system.local_file_manager'
             ORDER BY accepted_sequence DESC LIMIT $2",
                &[&source_id, &i64::from(limit)],
            )
            .map_err(storage_error)?;
        rows.into_iter()
            .map(|row| {
                let task = parse_task(row)?;
                if task.visibility != TaskVisibility::Shared
                    || !matches!(task.actor, TransferActor::ServerMember { .. })
                {
                    return Err(CoreError::AuthorizationDenied);
                }
                validate_file_local_copy_projection(&task, source_id)?;
                Ok(task)
            })
            .collect()
    }

    pub fn local_caller_private_canonical_tasks(
        &self,
        context: &AuthenticatedTransferContext,
        after_sequence: u64,
        limit: u32,
    ) -> Result<Vec<CanonicalTransferTask>, CoreError> {
        validate_owner_page(context, after_sequence, limit)?;
        let after = i64::try_from(after_sequence).map_err(|_| CoreError::InvalidContract)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let rows = client
            .query(
                "SELECT * FROM yichen_transfer.canonical_tasks WHERE source_id=$1
             AND visibility='private' AND actor_json=$2 AND accepted_sequence>$3
             ORDER BY accepted_sequence LIMIT $4",
                &[
                    &context.source_id,
                    &json(&context.actor)?,
                    &after,
                    &i64::from(limit),
                ],
            )
            .map_err(storage_error)?;
        rows.into_iter()
            .map(|row| {
                let task = parse_task(row)?;
                if task.visibility != TaskVisibility::Private
                    || task.actor != context.actor
                    || task.descriptor.identity.source_id != context.source_id
                {
                    return Err(CoreError::InvalidContract);
                }
                Ok(task)
            })
            .collect()
    }

    /// Only the captured native composition may supply this proof callback.
    /// It must validate the original whole-move Prepared manifest, all known
    /// phase receipts and the exact task/request/stage binding. It performs no
    /// native effect. A wire receipt or a stopped byte loop is not this proof.
    pub fn settle_owner_local_copy_known_failure(
        &self,
        context: &AuthenticatedTransferContext,
        identity: &UnifiedTransferIdentity,
        expected_revision: u64,
        now_unix_ms: u64,
        lease: &mut CanonicalTransferWorkerLease,
        verify_original_failure: impl FnOnce(&CanonicalTransferTask) -> Result<(), CoreError>,
    ) -> Result<CanonicalTransferTask, CoreError> {
        local_copy_visibility(context)?;
        if identity.source_id != context.source_id {
            return Err(CoreError::AuthorizationDenied);
        }
        lease.check_original_identity(identity)?;
        let now = database_u64(now_unix_ms)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let task = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        validate_failure_task(&task, context, expected_revision)?;
        let claim = tx
            .query_opt(
                "SELECT transfer_id,actor_json,request_sha256,purpose_json FROM
             yichen_transfer.canonical_intakes WHERE source_id=$1 AND idempotency_key=$2",
                &[&identity.source_id, &identity.idempotency_key],
            )
            .map_err(storage_error)?
            .ok_or(CoreError::Conflict)?;
        if claim.get::<_, String>(0) != identity.transfer_id
            || claim.get::<_, serde_json::Value>(1) != json(&context.actor)?
            || claim.get::<_, String>(2) != task.request_sha256
            || claim.get::<_, Option<serde_json::Value>>(3).is_some()
        {
            return Err(CoreError::Conflict);
        }
        verify_original_failure(&task)?;
        lease.check_original_identity(identity)?;
        if matches!(
            task.progress.state,
            UnifiedTransferState::Failed
                | UnifiedTransferState::Cancelled
                | UnifiedTransferState::Revoked
        ) {
            return Ok(task);
        }
        let mut progress = task.progress.clone();
        progress.state = UnifiedTransferState::Failed;
        progress.validate(&task.descriptor)?;
        let revision = database_u64(
            task.revision
                .checked_add(1)
                .ok_or(CoreError::LimitExceeded)?,
        )?;
        if tx
            .execute(
                "UPDATE yichen_transfer.canonical_tasks SET progress_json=$4,revision=$5,
             updated_at_unix_ms=$6 WHERE source_id=$1 AND transfer_id=$2 AND revision=$3
             AND receipt_json IS NULL AND receiver_acceptance_json IS NULL",
                &[
                    &identity.source_id,
                    &identity.transfer_id,
                    &database_u64(expected_revision)?,
                    &json(&progress)?,
                    &revision,
                    &now,
                ],
            )
            .map_err(storage_error)?
            != 1
        {
            return Err(CoreError::Conflict);
        }
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        // A lost save ACK is still this task. The caller re-reads it and its
        // immutable domain terminal fact; it never retries native commit.
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(updated)
    }
}

fn validate_file_local_copy_projection(
    task: &CanonicalTransferTask,
    source_id: &str,
) -> Result<(), CoreError> {
    if task.descriptor.identity.source_id != source_id
        || task.accepted_sequence == 0
        || task.revision == 0
        || task.purpose.is_some()
        || task.receiver_intent.is_some()
        || task.receiver_acceptance.is_some()
        || task.descriptor.direction != yichen_contracts::TransferDirection::LocalCopy
        || task.descriptor.source.domain != "system.local_file_manager"
        || task.descriptor.sink.domain != "system.local_file_manager"
    {
        return Err(CoreError::InvalidContract);
    }
    Ok(())
}

impl CanonicalTransferWorkerLease {
    pub fn check_original_identity(
        &mut self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<(), CoreError> {
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        let digest = sha256(
            &serde_json::to_vec(&("yichen.transfer.worker.v1", identity))
                .map_err(|_| CoreError::InvalidContract)?,
        );
        let key = i64::from_str_radix(&digest[..15], 16).map_err(|_| CoreError::InvalidContract)?;
        if key != self.key {
            return Err(CoreError::Conflict);
        }
        self.check_connection()
    }
}

fn validate_failure_task(
    task: &CanonicalTransferTask,
    context: &AuthenticatedTransferContext,
    expected_revision: u64,
) -> Result<(), CoreError> {
    if task.actor != context.actor
        || task.descriptor.identity.source_id != context.source_id
        || task.visibility != local_copy_visibility(context)?
        || task.purpose.is_some()
        || task.descriptor.direction != yichen_contracts::TransferDirection::LocalCopy
        || task.descriptor.source.domain != "system.local_file_manager"
        || task.descriptor.sink.domain != "system.local_file_manager"
        || task.receiver_intent.is_some()
        || task.receiver_acceptance.is_some()
        || task.receipt.is_some()
        || task.progress.state == UnifiedTransferState::Completed
        || task.accepted_sequence == 0
        || task.revision != expected_revision
    {
        return Err(CoreError::Conflict);
    }
    Ok(())
}

fn local_copy_visibility(
    context: &AuthenticatedTransferContext,
) -> Result<TaskVisibility, CoreError> {
    context.validate().map_err(|_| CoreError::InvalidContract)?;
    match context.actor {
        TransferActor::LocalCaller { .. } => Ok(TaskVisibility::Private),
        TransferActor::ServerMember { .. } => Ok(TaskVisibility::Shared),
        _ => Err(CoreError::AuthorizationDenied),
    }
}

fn validate_owner_page(
    context: &AuthenticatedTransferContext,
    after: u64,
    limit: u32,
) -> Result<(), CoreError> {
    context.validate().map_err(|_| CoreError::InvalidContract)?;
    if !matches!(context.actor, TransferActor::LocalCaller { .. }) {
        return Err(CoreError::AuthorizationDenied);
    }
    if limit == 0 || limit > 128 {
        return Err(CoreError::LimitExceeded);
    }
    i64::try_from(after).map_err(|_| CoreError::InvalidContract)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(member: bool) -> AuthenticatedTransferContext {
        AuthenticatedTransferContext {
            source_id: "personal-workspace".into(),
            actor: if member {
                TransferActor::ServerMember {
                    member_id: "owner".into(),
                    device_id: "device".into(),
                }
            } else {
                TransferActor::LocalCaller {
                    caller_id: "owner".into(),
                    device_id: "device".into(),
                }
            },
            session_binding: "captured-scope".into(),
            connection_epoch: 1,
        }
    }

    fn task(context: &AuthenticatedTransferContext) -> CanonicalTransferTask {
        use yichen_contracts::{TransferChecksumAlgorithm, TransferDirection, TransferObjectRef};
        let object = TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: "original".into(),
            version: "snapshot".into(),
            binding_generation: 1,
        };
        CanonicalTransferTask {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity {
                    protocol_version: 1,
                    source_id: context.source_id.clone(),
                    transfer_id: "task".into(),
                    idempotency_key: "operation".into(),
                },
                direction: TransferDirection::LocalCopy,
                source: object.clone(),
                sink: object,
                total_bytes: 20,
                chunk_bytes: 4,
                checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                expected_sha256: None,
            },
            actor: context.actor.clone(),
            request_sha256: "a".repeat(64),
            purpose: None,
            receiver_intent: None,
            receiver_acceptance: None,
            staging_id: "original-stage".into(),
            expires_at_unix_ms: 1000,
            progress: TransferSessionProgress {
                state: UnifiedTransferState::Paused,
                verified_bytes: 8,
                verified_chunk_count: 2,
                verified_sha256: None,
            },
            visibility: local_copy_visibility(context).unwrap(),
            display_name: None,
            accepted_sequence: 1,
            revision: 4,
            sent_bytes: 0,
            receipt: None,
            userdata_finalization: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
            disconnected_at_unix_ms: None,
            terminal_reason: None,
            cache_retired_at_unix_ms: None,
            last_activity_at_unix_ms: 1,
        }
    }

    #[test]
    fn known_failure_context_is_exact_and_member_does_not_become_local_owner() {
        for member in [false, true] {
            let context = context(member);
            let task = task(&context);
            assert_eq!(validate_failure_task(&task, &context, 4), Ok(()));
            let mut other = context.clone();
            other.source_id = "other-workspace".into();
            assert_eq!(
                validate_failure_task(&task, &other, 4),
                Err(CoreError::Conflict)
            );
            other = context.clone();
            other.actor = if member {
                TransferActor::LocalCaller {
                    caller_id: "owner".into(),
                    device_id: "device".into(),
                }
            } else {
                TransferActor::ServerMember {
                    member_id: "owner".into(),
                    device_id: "device".into(),
                }
            };
            assert_eq!(
                validate_failure_task(&task, &other, 4),
                Err(CoreError::Conflict)
            );
            other = context.clone();
            other.actor = if member {
                TransferActor::ServerMember {
                    member_id: "owner".into(),
                    device_id: "other-device".into(),
                }
            } else {
                TransferActor::LocalCaller {
                    caller_id: "owner".into(),
                    device_id: "other-device".into(),
                }
            };
            assert_eq!(
                validate_failure_task(&task, &other, 4),
                Err(CoreError::Conflict)
            );
            assert_eq!(
                validate_failure_task(&task, &context, 3),
                Err(CoreError::Conflict)
            );
            let mut private = task.clone();
            private.visibility = if member {
                TaskVisibility::Private
            } else {
                TaskVisibility::Shared
            };
            assert_eq!(
                validate_failure_task(&private, &context, 4),
                Err(CoreError::Conflict)
            );
            let mut wrong = task.clone();
            wrong.descriptor.direction = yichen_contracts::TransferDirection::Download;
            assert_eq!(
                validate_failure_task(&wrong, &context, 4),
                Err(CoreError::Conflict)
            );
            wrong = task.clone();
            wrong.descriptor.source.domain = "system.component_userdata".into();
            assert_eq!(
                validate_failure_task(&wrong, &context, 4),
                Err(CoreError::Conflict)
            );
            wrong = task.clone();
            wrong.progress.state = UnifiedTransferState::Completed;
            assert_eq!(
                validate_failure_task(&wrong, &context, 4),
                Err(CoreError::Conflict)
            );
            wrong = task.clone();
            wrong.accepted_sequence = 0;
            assert_eq!(
                validate_failure_task(&wrong, &context, 4),
                Err(CoreError::Conflict)
            );
            wrong = task.clone();
            wrong.purpose = Some(CanonicalTransferPurpose::ComponentAssetUpload(
                ComponentAssetBinding {
                    contract_version: 1,
                    host_owner_person_id: "owner".into(),
                    host_personal_workspace_id: "personal".into(),
                    component_id: "example.component".into(),
                    originating_instance_id: "instance".into(),
                    asset_id: "asset".into(),
                },
            ));
            assert_eq!(
                validate_failure_task(&wrong, &context, 4),
                Err(CoreError::Conflict)
            );
        }
        let mut trusted = context(false);
        trusted.actor = TransferActor::TrustedDevice {
            owner_id: "owner".into(),
            device_id: "device".into(),
        };
        assert_eq!(
            local_copy_visibility(&trusted),
            Err(CoreError::AuthorizationDenied)
        );
        assert_eq!(
            validate_owner_page(&context(true), 0, 1),
            Err(CoreError::AuthorizationDenied)
        );
    }

    #[test]
    fn owner_page_requires_local_context_and_original_finite_page_budget() {
        let mut context = AuthenticatedTransferContext {
            source_id: "personal-workspace".into(),
            actor: TransferActor::LocalCaller {
                caller_id: "owner".into(),
                device_id: "device".into(),
            },
            session_binding: "captured-scope".into(),
            connection_epoch: 1,
        };
        assert_eq!(validate_owner_page(&context, 0, 128), Ok(()));
        assert_eq!(
            validate_owner_page(&context, 0, 0),
            Err(CoreError::LimitExceeded)
        );
        assert_eq!(
            validate_owner_page(&context, 0, 129),
            Err(CoreError::LimitExceeded)
        );
        assert_eq!(
            validate_owner_page(&context, u64::MAX, 1),
            Err(CoreError::InvalidContract)
        );
        context.actor = TransferActor::ServerMember {
            member_id: "owner".into(),
            device_id: "device".into(),
        };
        assert_eq!(
            validate_owner_page(&context, 0, 1),
            Err(CoreError::AuthorizationDenied)
        );
        context.actor = TransferActor::TrustedDevice {
            owner_id: "owner".into(),
            device_id: "device".into(),
        };
        assert_eq!(
            validate_owner_page(&context, 0, 1),
            Err(CoreError::AuthorizationDenied)
        );
    }
}
