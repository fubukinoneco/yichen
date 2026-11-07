use super::*;
use crate::storage::db;

fn complete_facts(
    uncertain: bool,
    destination: Option<&Value>,
    source: Option<&Value>,
    post: Option<&Value>,
    restored: bool,
    source_operation: &str,
) -> bool {
    if uncertain || restored {
        return false;
    }
    let (Some(destination), Some(source), Some(post)) = (destination, source, post) else {
        return false;
    };
    let Some(sha) = post["sha256"].as_str() else {
        return false;
    };
    validate_transfer_sha256(sha).is_ok()
        && post["matched"] == true
        && post["source_matched"] == true
        && post["destination_matched"] == true
        && post["source_receipt_operation"] == source_operation
        && destination["sha256"] == sha
        && source["sha256"] == sha
}

impl PostgresLocalFileStore {
    pub(super) fn tree_result(
        &self,
        plan: &DirectoryMovePlan,
    ) -> Result<LocalFileMoveResult, FileError> {
        let (intent, original) = self.tree_move_plan(&plan.actor_binding, &plan.operation_id)?;
        if original != *plan {
            return Err(FileError::StorageIntegrity);
        }
        let effect = intent.receipt.ok_or(FileError::EffectUncertain)?;
        if effect.state != intent.state
            || effect.operation_id != plan.operation_id
            || effect.accepted_sequence != intent.accepted_sequence
        {
            return Err(FileError::StorageIntegrity);
        }
        let destination = self
            .tree_applied(plan, plan.role("destination", 0)?)?
            .is_some();
        let source = self.tree_applied(plan, plan.role("source", 0)?)?.is_some();
        let restored = self.tree_applied(plan, plan.role("restore", 0)?)?.is_some();
        Ok(LocalFileMoveResult {
            effect,
            destination_applied: destination,
            source_recycled: source && !restored,
            source_restorable: source && !restored,
        })
    }

    pub(in crate::domain::cross_volume_move) fn finish_tree_move(
        &self,
        plan: &DirectoryMovePlan,
        host: &LocalFileHostBinding,
        c: &AuthenticatedTransferContext,
        error: Option<FileError>,
    ) -> Result<LocalFileMoveResult, FileError> {
        self.tree_prepared_link(plan)?;
        let original = self
            .tree_move_plan(&plan.actor_binding, &plan.operation_id)?
            .0;
        if matches!(
            original.state,
            LocalFileEffectState::Applied
                | LocalFileEffectState::Partial
                | LocalFileEffectState::Rejected
        ) {
            return self.tree_result(plan);
        }
        let mut uncertain = false;
        for ordinal in 1..plan.phases.len() {
            if let Some(record) = self.tree_phase(plan, ordinal)? {
                uncertain |= record.uncertain();
            }
        }
        let destination = self.tree_applied(plan, plan.role("destination", 0)?)?;
        let source = self.tree_applied(plan, plan.role("source", 0)?)?;
        let post = self.tree_applied(plan, plan.role("post_manifest", 0)?)?;
        let restored = self.tree_applied(plan, plan.role("restore", 0)?)?;
        let complete = complete_facts(
            uncertain,
            destination.as_ref(),
            source.as_ref(),
            post.as_ref(),
            restored.is_some(),
            &plan.phases[plan.role("source", 0)?].operation,
        );
        let state = if uncertain {
            LocalFileEffectState::ReconcileRequired
        } else if complete {
            LocalFileEffectState::Applied
        } else if destination.is_some() {
            LocalFileEffectState::Partial
        } else {
            LocalFileEffectState::Rejected
        };
        let effect = LocalFileEffectReceipt {
            operation_id: plan.operation_id.clone(),
            state,
            accepted_sequence: original.accepted_sequence,
            failure: matches!(
                state,
                LocalFileEffectState::Partial | LocalFileEffectState::Rejected
            )
            .then(|| crate::storage::error_failure(error.unwrap_or(FileError::Conflict))),
            entry: None,
            recycle_id: None,
        };
        let transfer = if complete {
            let actual: StoredSnapshot = serde_json::from_value(
                destination.as_ref().ok_or(FileError::StorageIntegrity)?["actual"].clone(),
            )
            .map_err(|_| FileError::StorageIntegrity)?;
            let sha = post
                .as_ref()
                .and_then(|value| value["sha256"].as_str())
                .ok_or(FileError::StorageIntegrity)?;
            validate_transfer_sha256(sha).map_err(|_| FileError::StorageIntegrity)?;
            if !actual.directory
                || actual.identity.volume() != plan.destination_root.identity.volume()
                || actual.creation_time != plan.source.snapshot.creation_time
            {
                return Err(FileError::StorageIntegrity);
            }
            let mut object = plan.descriptor.sink.clone();
            object.version = object_revision(actual);
            Some(TransferCommitReceipt {
                identity: plan.descriptor.identity.clone(),
                status: TransferCommitStatus::Committed,
                object,
                storage_owner: host.owner_person_id.clone(),
                actor: c.actor.clone(),
                size_bytes: plan.descriptor.total_bytes,
                sha256: sha.into(),
                receipt_id: plan.operation_id.clone(),
            })
        } else {
            None
        };
        let evidence = json!({"cross_volume_directory_move":plan,"destination":destination,"source":source,"post_manifest":post,"restore":restored,"transfer_receipt":transfer});
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let row=tx.query_one("SELECT e.state,e.receipt_json,q.sequence,d.manifest_digest,d.manifest_json FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.request_digest=$3 FOR UPDATE OF e,d",
            &[&plan.actor_binding,&plan.operation_id,&plan.request_digest]).map_err(db)?;
        if row.get::<_, String>(3) != plan.digest()?
            || row.get::<_, Value>(4) != json!(plan)
            || row.get::<_, Option<Value>>(1)
                != original.receipt.as_ref().map(|receipt| json!(receipt))
            || row.get::<_, Option<i64>>(2) != original.accepted_sequence.map(|value| value as i64)
        {
            return Err(FileError::EffectUncertain);
        }
        let sql = match state {
            LocalFileEffectState::Applied => "applied",
            LocalFileEffectState::Partial => "partial",
            LocalFileEffectState::Rejected => "rejected",
            _ => "reconcile_required",
        };
        if tx.execute("UPDATE yichen_local_files.effects SET state=$4,receipt_json=$5,evidence_json=$6 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state IN ('prepared','effect_started','reconcile_required')",&[&plan.actor_binding,&plan.operation_id,&plan.request_digest,&sql,&json!(effect),&evidence]).map_err(db)?!=1{return Err(FileError::EffectUncertain)}
        tx.execute("UPDATE yichen_local_files.directory_effects SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2",&[&plan.actor_binding,&plan.operation_id,&if state==LocalFileEffectState::Rejected{"partial"}else{sql}]).map_err(db)?;
        if destination.is_some() {
            tx.execute("UPDATE yichen_local_files.staging SET preparation_completed=true,lifecycle_revision=lifecycle_revision+1 WHERE actor_binding=$1 AND staging_id=$2 AND operation_id=$3 AND NOT preparation_completed",&[&plan.actor_binding,&plan.staging_id,&plan.operation_id]).map_err(db)?;
        }
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        drop(client);
        self.tree_result(plan)
    }

    pub(super) fn tree_transfer_receipt(
        &self,
        plan: &DirectoryMovePlan,
    ) -> Result<Option<TransferCommitReceipt>, FileError> {
        let (intent, original) = self.tree_move_plan(&plan.actor_binding, &plan.operation_id)?;
        if original != *plan {
            return Err(FileError::StorageIntegrity);
        }
        match intent.state {
            LocalFileEffectState::Prepared => Ok(None),
            LocalFileEffectState::Applied => {
                let receipt: TransferCommitReceipt = serde_json::from_value(
                    self.evidence(&plan.actor_binding, &plan.operation_id)?["transfer_receipt"]
                        .clone(),
                )
                .map_err(|_| FileError::StorageIntegrity)?;
                if receipt.identity != plan.descriptor.identity
                    || receipt.size_bytes != plan.descriptor.total_bytes
                    || receipt.receipt_id != plan.operation_id
                    || receipt.status != TransferCommitStatus::Committed
                {
                    return Err(FileError::StorageIntegrity);
                }
                Ok(Some(receipt))
            }
            LocalFileEffectState::Partial | LocalFileEffectState::Rejected => {
                Err(FileError::Conflict)
            }
            _ => Err(FileError::EffectUncertain),
        }
    }

    pub(super) fn tree_known_failure(
        &self,
        plan: &DirectoryMovePlan,
        task: &yichen_transfer::CanonicalTransferTask,
    ) -> Result<(), FileError> {
        self.tree_prepared_link(plan)?;
        let result = self.tree_result(plan)?;
        if !matches!(
            result.effect.state,
            LocalFileEffectState::Rejected | LocalFileEffectState::Partial
        ) || result.effect.failure.is_none()
            || task.descriptor != plan.descriptor
            || task.staging_id != plan.staging_id
            || task.request_sha256 != plan.request_digest
            || task.accepted_sequence == 0
            || task.receipt.is_some()
            || task.progress.state == UnifiedTransferState::Completed
        {
            return Err(FileError::EffectUncertain);
        }
        for ordinal in 1..plan.phases.len() {
            if self
                .tree_phase(plan, ordinal)?
                .is_some_and(|record| record.uncertain())
            {
                return Err(FileError::EffectUncertain);
            }
        }
        if result.effect.state == LocalFileEffectState::Partial {
            let destination = self
                .tree_applied(plan, plan.role("destination", 0)?)?
                .ok_or(FileError::StorageIntegrity)?;
            let sha = destination["sha256"]
                .as_str()
                .ok_or(FileError::StorageIntegrity)?;
            if task.progress.verified_bytes != plan.descriptor.total_bytes
                || task.progress.verified_sha256.as_deref() != Some(sha)
            {
                return Err(FileError::StorageIntegrity);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completion_requires_original_source_receipt_and_both_verified_manifests() {
        let sha = "a".repeat(64);
        let destination = json!({"sha256":sha});
        let source = json!({"sha256":sha});
        let post = json!({"matched":true,"source_matched":true,"destination_matched":true,
            "sha256":sha,"source_receipt_operation":"original-source-phase"});
        let complete = |post: &Value, uncertain, restored| {
            complete_facts(
                uncertain,
                Some(&destination),
                Some(&source),
                Some(post),
                restored,
                "original-source-phase",
            )
        };
        assert!(complete(&post, false, false));
        assert!(!complete(&post, true, false));
        assert!(!complete(&post, false, true));
        for (field, value) in [
            ("matched", json!(false)),
            ("source_matched", json!(false)),
            ("destination_matched", json!(false)),
            ("source_receipt_operation", json!("other-op")),
            ("sha256", json!("b".repeat(64))),
        ] {
            let mut changed = post.clone();
            changed[field] = value;
            assert!(!complete(&changed, false, false), "{field}");
        }
        assert!(!complete_facts(
            false,
            Some(&destination),
            None,
            Some(&post),
            false,
            "original-source-phase"
        ));
        assert!(!complete_facts(
            false,
            None,
            Some(&source),
            Some(&post),
            false,
            "original-source-phase"
        ));
    }
}
