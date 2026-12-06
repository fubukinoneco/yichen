use super::*;
use crate::storage::{db, operation_namespace_lock};

pub(super) struct PhaseRecord {
    pub intent: StoredIntent,
    pub phase: String,
    pub evidence: Option<Value>,
}
impl PhaseRecord {
    pub(super) fn applied(&self) -> bool {
        self.intent.state == LocalFileEffectState::Applied
            && self.phase == "destination_applied"
            && self
                .intent
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.state == LocalFileEffectState::Applied)
    }
    pub(super) fn uncertain(&self) -> bool {
        if self.intent.state == LocalFileEffectState::Prepared
            && self.intent.accepted_sequence.is_none()
            && self.intent.receipt.is_none()
            && self.phase == "planned"
        {
            return false;
        }
        !matches!(
            self.intent.state,
            LocalFileEffectState::Applied
                | LocalFileEffectState::Rejected
                | LocalFileEffectState::Restored
        )
    }
}

fn item(plan: &DirectoryMovePlan, ordinal: usize) -> Result<Value, FileError> {
    let phase = plan
        .phases
        .get(ordinal)
        .ok_or(FileError::StorageIntegrity)?;
    Ok(
        json!({"version":1,"kind":"cross_volume_tree_phase","role":phase.role,"node":phase.node,"manifest_digest":plan.digest()?}),
    )
}
fn owner(plan: &DirectoryMovePlan, ordinal: usize, intent: &StoredIntent) -> Result<(), FileError> {
    let phase = plan
        .phases
        .get(ordinal)
        .ok_or(FileError::StorageIntegrity)?;
    if intent.actor_binding != plan.actor_binding
        || intent.operation_id != phase.operation
        || (ordinal == 0 && intent.payload != json!({"cross_volume_directory_move":plan}))
        || (ordinal > 0
            && (intent.payload["move_operation"] != plan.operation_id
                || intent.payload["move_manifest_digest"] != plan.digest()?
                || intent.payload["move_phase"] != ordinal))
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}

impl PostgresLocalFileStore {
    pub(in crate::domain) fn tree_move_exclusions(
        &self,
        own: Option<(&str, &str)>,
    ) -> Result<Vec<PrivateControlExclusion>, FileError> {
        let mut exclusions = Vec::new();
        let rows=self.client()?.query("SELECT e.actor_binding,e.operation_id,e.intent_json,e.request_digest,d.manifest_json,d.manifest_digest,e.state FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE d.manifest_json->>'kind'='cross_volume_directory_move' AND e.state IN ('prepared','effect_started','reconcile_required') AND EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=e.actor_binding AND i.operation_id=e.operation_id AND i.ordinal=0 AND i.phase<>'planned')",&[]).map_err(db)?;
        for row in rows {
            let actor: String = row.get(0);
            let operation: String = row.get(1);
            if own.is_some_and(|(a, op)| a == actor && op == operation) {
                continue;
            }
            let plan: DirectoryMovePlan =
                serde_json::from_value(row.get(4)).map_err(|_| FileError::StorageIntegrity)?;
            plan.validate()?;
            if plan.actor_binding != actor
                || plan.operation_id != operation
                || plan.request_digest != row.get::<_, String>(3)
                || json!({"cross_volume_directory_move":plan}) != row.get::<_, Value>(2)
                || plan.digest()? != row.get::<_, String>(5)
            {
                return Err(FileError::StorageIntegrity);
            }
            let leaf = plan.source.path.last().ok_or(FileError::StorageIntegrity)?;
            exclusions.push(PrivateControlExclusion {
                parent: plan.source_parent.snapshot.identity,
                parent_birth: Some(plan.source_parent.snapshot.creation_time),
                name_utf16: leaf.name.clone(),
                identity: Some(plan.source.snapshot.identity),
                entity_birth: Some(plan.source.snapshot.creation_time),
            });
            let applied = self.tree_applied(&plan, plan.role("destination", 0)?)?;
            let actual: Option<StoredSnapshot> = applied
                .map(|value| serde_json::from_value(value["actual"].clone()))
                .transpose()
                .map_err(|_| FileError::StorageIntegrity)?;
            exclusions.push(PrivateControlExclusion {
                parent: plan.parent.snapshot.identity,
                parent_birth: Some(plan.parent.snapshot.creation_time),
                name_utf16: plan.name.encode_utf16().collect(),
                identity: actual.map(|value| value.identity),
                entity_birth: actual.map(|value| value.creation_time),
            });
        }
        Ok(exclusions)
    }
    pub(super) fn mark_tree_bytes_ready(&self, plan: &DirectoryMovePlan) -> Result<(), FileError> {
        if self.client()?.execute("UPDATE yichen_local_files.directory_effects d SET phase='ready' WHERE actor_binding=$1 AND operation_id=$2 AND manifest_digest=$3 AND phase IN ('ready','committing') AND NOT EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=d.actor_binding AND i.operation_id=d.operation_id AND i.item_json->>'role' IN ('prepare_dir','prepare_file') AND i.phase<>'destination_applied')",&[&plan.actor_binding,&plan.operation_id,&plan.digest()?]).map_err(db)?!=1{return Err(FileError::EffectUncertain)}
        Ok(())
    }
    pub(super) fn check_tree_bytes_ready(&self, plan: &DirectoryMovePlan) -> Result<(), FileError> {
        let ready:bool=self.client()?.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) JOIN yichen_local_files.staging s ON s.actor_binding=e.actor_binding AND s.staging_id=$4 AND s.operation_id=e.operation_id WHERE e.actor_binding=$1 AND e.operation_id=$2 AND d.manifest_digest=$3 AND d.phase='ready' AND e.state='prepared' AND e.receipt_json->>'state'='prepared' AND s.preparation_state='bound' AND NOT s.preparation_completed AND s.descriptor_json=$5 AND NOT EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=e.actor_binding AND i.operation_id=e.operation_id AND i.item_json->>'role' NOT IN ('prepare_root','prepare_dir','prepare_file') AND i.phase<>'planned'))",&[&plan.actor_binding,&plan.operation_id,&plan.digest()?,&plan.staging_id,&json!(plan.descriptor)]).map_err(db)?.get(0);
        if !ready {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }
    pub(in crate::domain) fn tree_move_plan(
        &self,
        actor: &str,
        operation: &str,
    ) -> Result<(StoredIntent, DirectoryMovePlan), FileError> {
        let intent = self.load(actor, operation)?.ok_or(FileError::Unavailable)?;
        let plan: DirectoryMovePlan = serde_json::from_value(
            intent
                .payload
                .get("cross_volume_directory_move")
                .cloned()
                .ok_or(FileError::Conflict)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        plan.validate()?;
        if plan.actor_binding != actor
            || plan.operation_id != operation
            || plan.request_digest != intent.request_digest
        {
            return Err(FileError::StorageIntegrity);
        }
        Ok((intent, plan))
    }

    pub(super) fn reserve_tree_move(
        &self,
        intent: &StoredIntent,
        plan: &DirectoryMovePlan,
        now: u64,
    ) -> Result<(), FileError> {
        owner(plan, 0, intent)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        operation_namespace_lock(&mut tx, &plan.actor_binding)?;
        let row = tx.query_one("SELECT state,receipt_json,intent_json,request_digest FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
            &[&plan.actor_binding, &plan.operation_id]).map_err(db)?;
        if row.get::<_, String>(0) != "prepared"
            || row.get::<_, Option<Value>>(1).is_some()
            || row.get::<_, Value>(2) != intent.payload
            || row.get::<_, String>(3) != plan.request_digest
        {
            return Err(FileError::Conflict);
        }
        for phase in plan.phases.iter().skip(1) {
            if tx.query_opt("SELECT 1 FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2 UNION ALL SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND (operation_id=$2 OR retirement_effect_id=$2) UNION ALL SELECT 1 FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND phase_operation_id=$2 LIMIT 1",
                &[&plan.actor_binding, &phase.operation]).map_err(db)?.is_some() { return Err(FileError::Conflict); }
        }
        let live: i64 = tx.query_one("SELECT count(*) FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_state IS NOT NULL AND NOT preparation_completed", &[&plan.actor_binding]).map_err(db)?.get(0);
        if live >= crate::receiver_preparation::PREPARATION_LIMIT {
            return Err(FileError::LimitExceeded);
        }
        tx.execute(
            "INSERT INTO yichen_local_files.directory_effects VALUES($1,$2,$3,$4,'planning')",
            &[
                &plan.actor_binding,
                &plan.operation_id,
                &plan.digest()?,
                &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?,
            ],
        )
        .map_err(db)?;
        for (ordinal, phase) in plan.phases.iter().enumerate() {
            tx.execute("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id) VALUES($1,$2,$3,$4,'planned',$5)",
                &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32), &item(plan, ordinal)?, &phase.operation]).map_err(db)?;
        }
        tx.execute("INSERT INTO yichen_local_files.staging(staging_id,actor_binding,root_id,operation_id,preparation_json,preparation_state,preparation_updated_at,location_kind) VALUES($1,$2,$3,$4,$5,'preparing',$6,'bound_root')",
            &[&plan.staging_id, &plan.actor_binding, &plan.destination_root.root_id, &plan.operation_id,
                &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?, &(now as i64)]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }

    pub(in crate::domain) fn check_reserved_tree_phase(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
    ) -> Result<(), FileError> {
        let rows = tx.query("SELECT d.manifest_json,d.manifest_digest,i.ordinal,i.item_json FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE i.actor_binding=$1 AND i.phase_operation_id=$2 AND i.operation_id<>$2 AND d.manifest_json->>'kind'='cross_volume_directory_move'",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        if rows.len() > 1 {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(row) = rows.first() {
            let plan: DirectoryMovePlan =
                serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity)?;
            plan.validate()?;
            let ordinal =
                usize::try_from(row.get::<_, i32>(2)).map_err(|_| FileError::StorageIntegrity)?;
            if row.get::<_, String>(1) != plan.digest()?
                || row.get::<_, Value>(3) != item(&plan, ordinal)?
            {
                return Err(FileError::StorageIntegrity);
            }
            owner(&plan, ordinal, intent).map_err(|_| FileError::Conflict)?;
        }
        Ok(())
    }

    pub(super) fn tree_phase(
        &self,
        plan: &DirectoryMovePlan,
        ordinal: usize,
    ) -> Result<Option<PhaseRecord>, FileError> {
        let phase = plan
            .phases
            .get(ordinal)
            .ok_or(FileError::StorageIntegrity)?;
        let Some(intent) = self.load(&plan.actor_binding, &phase.operation)? else {
            return Ok(None);
        };
        owner(plan, ordinal, &intent)?;
        let row = self.client()?.query_one("SELECT i.item_json,i.phase,i.accepted_sequence,i.evidence_json,q.sequence FROM yichen_local_files.directory_effect_items i LEFT JOIN yichen_local_files.effect_queue q ON q.actor_binding=i.actor_binding AND q.operation_id=i.phase_operation_id WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.ordinal=$3",
            &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32)]).map_err(db)?;
        let sequence = row
            .get::<_, Option<i64>>(4)
            .map(u64::try_from)
            .transpose()
            .map_err(|_| FileError::StorageIntegrity)?;
        let item_sequence = row
            .get::<_, Option<i64>>(2)
            .map(u64::try_from)
            .transpose()
            .map_err(|_| FileError::StorageIntegrity)?;
        if row.get::<_, Value>(0) != item(plan, ordinal)?
            || sequence != intent.accepted_sequence
            || item_sequence.is_some() && item_sequence != sequence
            || intent.receipt.as_ref().is_some_and(|receipt| {
                receipt.operation_id != phase.operation
                    || receipt.state != intent.state
                    || receipt.accepted_sequence != sequence
                    || receipt.state == LocalFileEffectState::Applied
                        && (sequence.is_none() || receipt.failure.is_some())
                    || matches!(
                        receipt.state,
                        LocalFileEffectState::Rejected
                            | LocalFileEffectState::Partial
                            | LocalFileEffectState::Restored
                    ) && receipt.failure.is_none()
            })
        {
            return Err(FileError::StorageIntegrity);
        }
        Ok(Some(PhaseRecord {
            intent,
            phase: row.get(1),
            evidence: row.get(3),
        }))
    }

    pub(super) fn tree_applied(
        &self,
        plan: &DirectoryMovePlan,
        ordinal: usize,
    ) -> Result<Option<Value>, FileError> {
        self.tree_phase(plan, ordinal)?
            .filter(PhaseRecord::applied)
            .map(|record| record.evidence.ok_or(FileError::StorageIntegrity))
            .transpose()
    }

    pub(super) fn start_tree_phase(
        &self,
        intent: &StoredIntent,
        plan: &DirectoryMovePlan,
        ordinal: usize,
    ) -> Result<(), FileError> {
        owner(plan, ordinal, intent)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let catalog =
            plan.phases[ordinal].role == "source" || plan.phases[ordinal].role == "restore";
        let started_catalog: bool = catalog && tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.state='effect_started' AND e.receipt_json IS NULL AND e.request_digest=$3 AND e.intent_json=$4 AND e.evidence_json=d.manifest_json AND d.phase='committing')",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &intent.payload]).map_err(db)?.get(0);
        if !started_catalog && tx.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared' AND receipt_json IS NULL", &[&intent.actor_binding,&intent.operation_id,&intent.request_digest,&intent.payload]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase='destination_started',accepted_sequence=$4 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase='planned' AND phase_operation_id=$5 AND item_json=$6",
            &[&plan.actor_binding,&plan.operation_id,&(ordinal as i32),&(intent.accepted_sequence.ok_or(FileError::StorageIntegrity)? as i64),&intent.operation_id,&item(plan,ordinal)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        tx.execute("UPDATE yichen_local_files.directory_effects SET phase='committing' WHERE actor_binding=$1 AND operation_id=$2", &[&plan.actor_binding,&plan.operation_id]).map_err(db)?;
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(super) fn refuse_tree_phase(
        &self,
        intent: &StoredIntent,
        plan: &DirectoryMovePlan,
        ordinal: usize,
        error: FileError,
    ) -> Result<(), FileError> {
        owner(plan, ordinal, intent)?;
        self.reject_native_refusal(intent, error)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase='refused',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase='destination_started' AND phase_operation_id=$5",&[&plan.actor_binding,&plan.operation_id,&(ordinal as i32),&json!({"known_refusal":crate::storage::error_failure(error)}),&intent.operation_id]).map_err(db)?!=1{return Err(FileError::EffectUncertain)}
        if ordinal == 0 {
            tx.execute("UPDATE yichen_local_files.staging SET preparation_completed=true,lifecycle_revision=lifecycle_revision+1 WHERE actor_binding=$1 AND staging_id=$2 AND operation_id=$3 AND staging_json IS NULL AND NOT preparation_completed",&[&plan.actor_binding,&plan.staging_id,&plan.operation_id]).map_err(db)?;
        }
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(super) fn finish_tree_phase(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
        plan: &DirectoryMovePlan,
        ordinal: usize,
        evidence: &Value,
        receipt: &LocalFileEffectReceipt,
    ) -> Result<(), FileError> {
        owner(plan, ordinal, intent)?;
        let phase = if receipt.state == LocalFileEffectState::Rejected {
            "refused"
        } else {
            "destination_applied"
        };
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase=$4,evidence_json=$5 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase='destination_started' AND accepted_sequence=$6 AND phase_operation_id=$7 AND item_json=$8",
            &[&plan.actor_binding,&plan.operation_id,&(ordinal as i32),&phase,evidence,&(intent.accepted_sequence.ok_or(FileError::StorageIntegrity)? as i64),&intent.operation_id,&item(plan,ordinal)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        if ordinal == 0 && receipt.state == LocalFileEffectState::Prepared {
            let snapshot: StoredSnapshot = serde_json::from_value(evidence["snapshot"].clone())
                .map_err(|_| FileError::StorageIntegrity)?;
            if !snapshot.directory
                || snapshot.identity.volume() != plan.destination_root.identity.volume()
                || snapshot.identity == plan.source.snapshot.identity
                || snapshot.creation_time <= 0
            {
                return Err(FileError::StorageIntegrity);
            }
            if tx.execute("UPDATE yichen_local_files.staging SET descriptor_json=$3,staging_json=$4,preparation_state='bound',lifecycle_revision=lifecycle_revision+1 WHERE actor_binding=$1 AND staging_id=$2 AND operation_id=$5 AND preparation_state='preparing' AND preparation_json=$6",
                &[&plan.actor_binding,&plan.staging_id,&serde_json::to_value(&plan.descriptor).map_err(|_| FileError::StorageIntegrity)?,evidence,&plan.operation_id,&serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
            tx.execute("UPDATE yichen_local_files.directory_effects SET phase='ready' WHERE actor_binding=$1 AND operation_id=$2", &[&plan.actor_binding,&plan.operation_id]).map_err(db)?;
        }
        Self::finish(tx, intent, receipt, evidence)
    }

    pub(in crate::domain) fn tree_prepared_link(
        &self,
        plan: &DirectoryMovePlan,
    ) -> Result<u64, FileError> {
        let record = self
            .tree_phase(plan, 0)?
            .ok_or(FileError::EffectUncertain)?;
        let sequence = record
            .intent
            .accepted_sequence
            .filter(|value| *value > 0)
            .ok_or(FileError::StorageIntegrity)?;
        if record.phase != "destination_applied" {
            return Err(FileError::EffectUncertain);
        }
        let row = self.client()?.query_one("SELECT descriptor_json,staging_json,preparation_json,root_id,operation_id FROM yichen_local_files.staging WHERE actor_binding=$1 AND staging_id=$2", &[&plan.actor_binding,&plan.staging_id]).map_err(db)?;
        if row.get::<_, Option<Value>>(0) != Some(json!(plan.descriptor))
            || row.get::<_, Option<Value>>(1) != record.evidence
            || row.get::<_, Option<Value>>(2) != Some(json!(plan))
            || row.get::<_, String>(3) != plan.destination_root.root_id
            || row.get::<_, String>(4) != plan.operation_id
        {
            return Err(FileError::StorageIntegrity);
        }
        let snapshot: StoredSnapshot = serde_json::from_value(
            record.evidence.ok_or(FileError::StorageIntegrity)?["snapshot"].clone(),
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        if !snapshot.directory
            || snapshot.creation_time <= 0
            || snapshot.identity.volume() != plan.destination_root.identity.volume()
        {
            return Err(FileError::StorageIntegrity);
        }
        Ok(sequence)
    }
}
