use super::*;
use crate::private_control::PrivateControlExclusion;
use crate::storage::{db, operation_namespace_lock};
use serde_json::{Value, json};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MoveStageBinding {
    version: u16,
    kind: String,
    owner_binding: String,
    operation_id: String,
    staging_id: String,
    stage_name: String,
    initial: StoredSnapshot,
    metadata_proof: Option<StoredMetadataProof>,
    verified_sha256: Option<String>,
}
impl MoveStageBinding {
    pub(super) fn validate(&self, plan: &CrossVolumeMovePlan) -> Result<(), FileError> {
        if self.version != 1
            || self.kind != "cross_volume_file_stage"
            || self.owner_binding != plan.actor_binding
            || self.operation_id != plan.operation_id
            || self.staging_id != plan.staging_id
            || self.stage_name != plan.stage_name
            || self.initial.directory
            || self.initial.creation_time <= 0
            || self.initial.identity.volume() != plan.destination_root.identity.volume()
            || self.metadata_proof.is_some() != self.verified_sha256.is_some()
        {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(proof) = self.metadata_proof {
            if proof.before.identity != self.initial.identity
                || proof.before.creation_time != self.initial.creation_time
                || proof.after.identity != self.initial.identity
                || proof.after.directory
                || proof.after.creation_time != plan.metadata.source.creation_time
                || proof.after.length != plan.metadata.source.length
                || proof.after.last_write_time != plan.metadata.source.last_write_time
                || proof.after.attributes != plan.metadata.source.attributes
                || proof.digest != plan.metadata_digest
            {
                return Err(FileError::StorageIntegrity);
            }
            validate_transfer_sha256(
                self.verified_sha256
                    .as_deref()
                    .ok_or(FileError::StorageIntegrity)?,
            )
            .map_err(|_| FileError::StorageIntegrity)?;
        }
        Ok(())
    }
    pub(super) fn initial(&self) -> StoredSnapshot {
        self.initial
    }
    pub(super) fn metadata(&self) -> Option<StoredMetadataProof> {
        self.metadata_proof
    }
    pub(super) fn sha256(&self) -> Option<&str> {
        self.verified_sha256.as_deref()
    }
}

pub(super) struct MovePhaseRecord {
    pub intent: StoredIntent,
    pub phase: String,
    pub evidence: Option<Value>,
}

struct PhaseFact {
    state: Option<String>,
    phase: String,
    sequence: Option<u64>,
    receipt: Option<LocalFileEffectReceipt>,
    evidence: Option<Value>,
}
impl PhaseFact {
    fn applied(&self) -> bool {
        self.state.as_deref() == Some("applied")
            && self.sequence.is_some_and(|value| value > 0)
            && self
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.state == LocalFileEffectState::Applied)
    }
    fn uncertain(&self) -> bool {
        if self.state.as_deref() == Some("prepared")
            && self.sequence.is_none()
            && self.receipt.is_none()
            && self.phase == "planned"
        {
            return false;
        }
        if self.receipt.as_ref().is_some_and(|receipt| {
            matches!(
                receipt.state,
                LocalFileEffectState::Applied
                    | LocalFileEffectState::Partial
                    | LocalFileEffectState::Rejected
                    | LocalFileEffectState::Restored
            )
        }) {
            return false;
        }
        matches!(
            self.state.as_deref(),
            Some("effect_started" | "backup_moved" | "reconcile_required")
        ) || self.state.as_deref() == Some("prepared")
            || matches!(
                self.phase.as_str(),
                "destination_started" | "source_started" | "reconcile_required"
            )
    }
}

fn phase_fact(
    tx: &mut Transaction<'_>,
    plan: &CrossVolumeMovePlan,
    ordinal: usize,
) -> Result<PhaseFact, FileError> {
    let row = tx.query_one("SELECT i.item_json,i.phase,i.phase_operation_id,i.accepted_sequence,i.evidence_json,e.state,e.receipt_json,q.sequence,e.intent_json FROM yichen_local_files.directory_effect_items i LEFT JOIN yichen_local_files.effects e ON e.actor_binding=i.actor_binding AND e.operation_id=i.phase_operation_id LEFT JOIN yichen_local_files.effect_queue q ON q.actor_binding=e.actor_binding AND q.operation_id=e.operation_id WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.ordinal=$3 FOR UPDATE OF i",
        &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32)]).map_err(db)?;
    if row.get::<_, Value>(0) != item(plan, ordinal)?
        || row.get::<_, String>(2) != plan.phase_operation(ordinal)?
    {
        return Err(FileError::StorageIntegrity);
    }
    let sequence = row
        .get::<_, Option<i64>>(7)
        .map(u64::try_from)
        .transpose()
        .map_err(|_| FileError::StorageIntegrity)?;
    let item_sequence = row
        .get::<_, Option<i64>>(3)
        .map(u64::try_from)
        .transpose()
        .map_err(|_| FileError::StorageIntegrity)?;
    let receipt: Option<LocalFileEffectReceipt> = row
        .get::<_, Option<Value>>(6)
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| FileError::StorageIntegrity)?;
    let state: Option<String> = row.get(5);
    let stored_state: Option<LocalFileEffectState> = state
        .as_ref()
        .map(|state| serde_json::from_value(json!(state)))
        .transpose()
        .map_err(|_| FileError::StorageIntegrity)?;
    if item_sequence.is_some() && item_sequence != sequence
        || receipt.as_ref().is_some_and(|receipt| {
            receipt.operation_id != plan.phase_operation(ordinal).unwrap_or_default()
                || receipt.accepted_sequence != sequence
                || stored_state != Some(receipt.state)
        })
    {
        return Err(FileError::StorageIntegrity);
    }
    if sequence == Some(0)
        || receipt.as_ref().is_some_and(|receipt| {
            receipt.state == LocalFileEffectState::Applied
                && (sequence.is_none() || receipt.failure.is_some())
        })
    {
        return Err(FileError::StorageIntegrity);
    }
    if let Some(payload) = row.get::<_, Option<Value>>(8) {
        if payload.get("move_manifest_digest").and_then(Value::as_str)
            != Some(plan.digest()?.as_str())
            || payload.get("move_operation").and_then(Value::as_str)
                != Some(plan.operation_id.as_str())
            || payload.get("move_phase").and_then(Value::as_u64) != Some(ordinal as u64)
        {
            return Err(FileError::StorageIntegrity);
        }
    }
    Ok(PhaseFact {
        state,
        phase: row.get(1),
        sequence,
        receipt,
        evidence: row.get(4),
    })
}

fn known_destination(
    fact: &PhaseFact,
    plan: &CrossVolumeMovePlan,
) -> Result<Option<KnownMoveDestination>, FileError> {
    if !fact.applied() {
        return Ok(None);
    }
    let value: KnownMoveDestination =
        serde_json::from_value(fact.evidence.clone().ok_or(FileError::StorageIntegrity)?)
            .map_err(|_| FileError::StorageIntegrity)?;
    if fact.phase != "destination_applied"
        || value.actual.directory
        || value.actual.creation_time != plan.source.snapshot.creation_time
        || value.actual.identity.volume() != plan.destination_root.identity.volume()
        || value.actual.length != plan.source.snapshot.length
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(Some(value))
}

fn known_source(
    fact: &PhaseFact,
    plan: &CrossVolumeMovePlan,
) -> Result<Option<KnownMoveSource>, FileError> {
    if !fact.applied() {
        return Ok(None);
    }
    let value: KnownMoveSource =
        serde_json::from_value(fact.evidence.clone().ok_or(FileError::StorageIntegrity)?)
            .map_err(|_| FileError::StorageIntegrity)?;
    if fact.phase != "source_recycled"
        || value.actual.directory
        || value.actual.identity != plan.source.snapshot.identity
        || value.actual.creation_time != plan.source.snapshot.creation_time
        || value.recycle_id != plan.recycle_id
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(Some(value))
}

fn receipt_value(
    row: &postgres::Row,
    index: usize,
) -> Result<Option<LocalFileEffectReceipt>, FileError> {
    row.get::<_, Option<Value>>(index)
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| FileError::StorageIntegrity)
}

pub(super) fn lock_roots(
    tx: &mut Transaction<'_>,
    plan: &CrossVolumeMovePlan,
) -> Result<(), FileError> {
    let mut roots = [
        plan.source_root.root_id.as_str(),
        plan.destination_root.root_id.as_str(),
    ];
    roots.sort_unstable();
    root_lock(tx, roots[0])?;
    if roots[0] != roots[1] {
        root_lock(tx, roots[1])?;
    }
    for expected in [&plan.source_root, &plan.destination_root] {
        let current = PostgresLocalFileStore::load_root(tx, &expected.root_id)?;
        if current.security_generation != expected.security_generation
            || current.identity != expected.identity
            || current.private_control != expected.private_control
            || current.continuity != expected.continuity
            || current.host_path_utf16 != expected.host_path_utf16
            || current.trusted_source_utf16 != expected.trusted_source_utf16
            || current.source_kind != expected.source_kind
            || current.network != expected.network
        {
            return Err(FileError::StaleReference);
        }
    }
    Ok(())
}

fn manifest(intent: &StoredIntent) -> Result<CrossVolumeMovePlan, FileError> {
    let plan: CrossVolumeMovePlan = serde_json::from_value(
        intent
            .payload
            .get("cross_volume_file_move")
            .cloned()
            .ok_or(FileError::Conflict)?,
    )
    .map_err(|_| FileError::StorageIntegrity)?;
    plan.validate().map_err(|_| FileError::StorageIntegrity)?;
    if plan.actor_binding != intent.actor_binding
        || plan.operation_id != intent.operation_id
        || plan.request_digest != intent.request_digest
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(plan)
}

fn roles(ordinal: usize) -> Result<&'static str, FileError> {
    match ordinal {
        0 => Ok("private_prepare"),
        1 => Ok("metadata"),
        2 => Ok("destination"),
        3 => Ok("source"),
        _ => Err(FileError::StorageIntegrity),
    }
}
fn item(plan: &CrossVolumeMovePlan, ordinal: usize) -> Result<Value, FileError> {
    Ok(json!({"version":1,"role":roles(ordinal)?,"manifest_digest":plan.digest()?}))
}
fn check_phase_owner(
    intent: &StoredIntent,
    plan: &CrossVolumeMovePlan,
    ordinal: usize,
) -> Result<(), FileError> {
    if intent.actor_binding != plan.actor_binding
        || intent.operation_id != plan.phase_operation(ordinal)?
        || (ordinal == 0 && manifest(intent)? != *plan)
        || (ordinal != 0
            && (intent
                .payload
                .get("move_manifest_digest")
                .and_then(Value::as_str)
                != Some(plan.digest()?.as_str())
                || intent.payload.get("move_operation").and_then(Value::as_str)
                    != Some(plan.operation_id.as_str())
                || intent.payload.get("move_phase").and_then(Value::as_u64)
                    != Some(ordinal as u64)))
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}

impl PostgresLocalFileStore {
    pub(crate) fn check_reserved_move_phase(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
    ) -> Result<(), FileError> {
        Self::check_reserved_cache_phase(tx, intent)?;
        Self::check_reserved_tree_phase(tx, intent)?;
        let rows = tx.query("SELECT d.manifest_json,d.manifest_digest,i.ordinal,i.item_json FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE i.actor_binding=$1 AND i.phase_operation_id=$2 AND i.operation_id<>$2 AND d.manifest_json->>'kind'='cross_volume_file_move'",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
        if rows.len() > 1 {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(row) = rows.first() {
            let plan: CrossVolumeMovePlan =
                serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity)?;
            plan.validate()?;
            let ordinal =
                usize::try_from(row.get::<_, i32>(2)).map_err(|_| FileError::StorageIntegrity)?;
            if row.get::<_, String>(1) != plan.digest()?
                || row.get::<_, Value>(3) != item(&plan, ordinal)?
            {
                return Err(FileError::StorageIntegrity);
            }
            check_phase_owner(intent, &plan, ordinal).map_err(|_| FileError::Conflict)?;
        }
        Ok(())
    }

    pub(crate) fn verify_cross_volume_prepared_receipt(
        &self,
        intent: &StoredIntent,
    ) -> Result<(), FileError> {
        if intent.payload.get("cross_volume_directory_move").is_some() {
            return directory::verify_prepared(self, intent);
        }
        let plan = manifest(intent)?;
        let receipt = intent.receipt.as_ref().ok_or(FileError::EffectUncertain)?;
        if intent.state != LocalFileEffectState::Prepared
            || receipt.state != intent.state
            || receipt.operation_id != intent.operation_id
            || receipt.accepted_sequence != intent.accepted_sequence
            || receipt.failure.is_some()
            || receipt.entry.is_some()
            || receipt.recycle_id.is_some()
            || Some(self.cross_volume_prepared_link(&plan)?) != intent.accepted_sequence
        {
            return Err(FileError::StorageIntegrity);
        }
        Ok(())
    }

    /// The original private preparation remains evidence after publication or
    /// retirement. This query never reopens its old name or replaces its proof.
    pub(super) fn cross_volume_prepared_link(
        &self,
        plan: &CrossVolumeMovePlan,
    ) -> Result<u64, FileError> {
        plan.validate()?;
        let row = self.client()?.query_opt(
            "SELECT i.item_json,i.phase,i.phase_operation_id,i.accepted_sequence,
             i.evidence_json,q.sequence,s.descriptor_json,s.staging_json,s.preparation_json,s.root_id
             FROM yichen_local_files.directory_effect_items i
             JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id)
             JOIN yichen_local_files.staging s ON s.actor_binding=i.actor_binding AND s.staging_id=$3
             WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.ordinal=0 AND s.operation_id=$4",
            &[&plan.actor_binding, &plan.operation_id, &plan.staging_id, &plan.staging_operation],
        ).map_err(db)?.ok_or(FileError::EffectUncertain)?;
        let sequence =
            u64::try_from(row.get::<_, i64>(5)).map_err(|_| FileError::StorageIntegrity)?;
        if sequence == 0
            || row.get::<_, Value>(0) != item(plan, 0)?
            || row.get::<_, String>(1) != "destination_applied"
            || row.get::<_, String>(2) != plan.operation_id
            || row.get::<_, Option<i64>>(3)
                != Some(i64::try_from(sequence).map_err(|_| FileError::StorageIntegrity)?)
            || row.get::<_, Option<Value>>(6)
                != Some(
                    serde_json::to_value(&plan.descriptor)
                        .map_err(|_| FileError::StorageIntegrity)?,
                )
            || row.get::<_, Option<Value>>(8)
                != Some(serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?)
            || row.get::<_, String>(9) != plan.destination_root.root_id
        {
            return Err(FileError::StorageIntegrity);
        }
        let binding: MoveStageBinding = serde_json::from_value(
            row.get::<_, Option<Value>>(7)
                .ok_or(FileError::EffectUncertain)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        binding.validate(plan)?;
        let evidence = row
            .get::<_, Option<Value>>(4)
            .ok_or(FileError::StorageIntegrity)?;
        let initial: StoredSnapshot = serde_json::from_value(
            evidence
                .get("initial")
                .cloned()
                .ok_or(FileError::StorageIntegrity)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        let actual: StoredSnapshot = serde_json::from_value(
            evidence
                .get("actual")
                .cloned()
                .ok_or(FileError::StorageIntegrity)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        if initial != binding.initial
            || initial.directory
            || actual.directory
            || initial.length != 0
            || actual.length != 0
            || actual.identity != initial.identity
            || actual.creation_time != initial.creation_time
        {
            return Err(FileError::StorageIntegrity);
        }
        Ok(sequence)
    }

    pub(super) fn cross_volume_result(
        &self,
        plan: &CrossVolumeMovePlan,
    ) -> Result<LocalFileMoveResult, FileError> {
        let (intent, stored) = self.cross_volume_plan(&plan.actor_binding, &plan.operation_id)?;
        if stored != *plan {
            return Err(FileError::StorageIntegrity);
        }
        let receipt = intent.receipt.ok_or(FileError::EffectUncertain)?;
        if receipt.operation_id != plan.operation_id
            || receipt.accepted_sequence != intent.accepted_sequence
            || receipt.state != intent.state
        {
            return Err(FileError::StorageIntegrity);
        }
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let destination = known_destination(&phase_fact(&mut tx, plan, 2)?, plan)?;
        let source = known_source(&phase_fact(&mut tx, plan, 3)?, plan)?;
        Ok(LocalFileMoveResult {
            effect: receipt,
            destination_applied: destination.is_some(),
            source_recycled: source.is_some(),
            source_restorable: source.is_some(),
        })
    }

    pub(super) fn verify_cross_volume_known_failure(
        &self,
        plan: &CrossVolumeMovePlan,
        task: &yichen_transfer::CanonicalTransferTask,
    ) -> Result<(), FileError> {
        self.cross_volume_prepared_link(plan)?;
        let (intent, original) = self.cross_volume_plan(&plan.actor_binding, &plan.operation_id)?;
        if original != *plan
            || task.descriptor != plan.descriptor
            || task.staging_id != plan.staging_id
            || task.request_sha256 != plan.request_digest
            || task.accepted_sequence == 0
            || task.receipt.is_some()
            || task.progress.state == UnifiedTransferState::Completed
            || !matches!(
                intent.state,
                LocalFileEffectState::Partial | LocalFileEffectState::Rejected
            )
        {
            return Err(FileError::EffectUncertain);
        }
        let receipt = intent.receipt.ok_or(FileError::StorageIntegrity)?;
        if receipt.operation_id != plan.operation_id
            || receipt.state != intent.state
            || receipt.failure.is_none()
            || receipt.accepted_sequence != intent.accepted_sequence
            || receipt.accepted_sequence.is_none()
        {
            return Err(FileError::StorageIntegrity);
        }
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let metadata = phase_fact(&mut tx, plan, 1)?;
        let destination = phase_fact(&mut tx, plan, 2)?;
        let source = phase_fact(&mut tx, plan, 3)?;
        if metadata.uncertain() || destination.uncertain() || source.uncertain() {
            return Err(FileError::EffectUncertain);
        }
        for phase in [&metadata, &destination, &source] {
            if phase.state.as_deref() == Some("prepared")
                && phase.sequence.is_none()
                && phase.receipt.is_none()
                && phase.phase == "planned"
            {
                continue;
            }
            if phase.state.is_some()
                && (!matches!(phase.state.as_deref(), Some("applied" | "rejected"))
                    || phase.receipt.is_none()
                    || phase.sequence.is_none()
                        && !(phase.state.as_deref() == Some("rejected")
                            && phase.phase == "planned"
                            && phase
                                .receipt
                                .as_ref()
                                .is_some_and(|receipt| receipt.failure.is_some())))
            {
                return Err(FileError::EffectUncertain);
            }
        }
        let known_destination = known_destination(&destination, plan)?;
        let known_source = known_source(&source, plan)?;
        if receipt.state == LocalFileEffectState::Partial {
            if known_destination.is_none()
                || !metadata.applied()
                || known_destination
                    .as_ref()
                    .is_some_and(|value| value.metadata_check == StoredMetadataCheck::Matched)
                    && known_source
                        .as_ref()
                        .is_some_and(|value| value.metadata_check == StoredMetadataCheck::Matched)
            {
                return Err(FileError::StorageIntegrity);
            }
            let row = tx.query_one("SELECT staging_json FROM yichen_local_files.staging WHERE actor_binding=$1 AND staging_id=$2",
                &[&plan.actor_binding, &plan.staging_id]).map_err(db)?;
            let binding: MoveStageBinding = serde_json::from_value(
                row.get::<_, Option<Value>>(0)
                    .ok_or(FileError::StorageIntegrity)?,
            )
            .map_err(|_| FileError::StorageIntegrity)?;
            binding.validate(plan)?;
            if binding.metadata().is_none()
                || task.progress.verified_bytes != plan.metadata.total_bytes
                || task.progress.verified_sha256.as_deref() != binding.sha256()
            {
                return Err(FileError::StorageIntegrity);
            }
        } else if known_destination.is_some() || known_source.is_some() {
            return Err(FileError::StorageIntegrity);
        }
        Ok(())
    }

    pub(super) fn cross_volume_plan(
        &self,
        actor: &str,
        operation: &str,
    ) -> Result<(StoredIntent, CrossVolumeMovePlan), FileError> {
        let intent = self.load(actor, operation)?.ok_or(FileError::NotFound)?;
        let plan = manifest(&intent)?;
        let row = self.client()?.query_opt("SELECT manifest_digest,manifest_json FROM yichen_local_files.directory_effects WHERE actor_binding=$1 AND operation_id=$2",
            &[&actor, &operation]).map_err(db)?.ok_or(FileError::StorageIntegrity)?;
        if row.get::<_, String>(0) != plan.digest()?
            || row.get::<_, Value>(1)
                != serde_json::to_value(&plan).map_err(|_| FileError::StorageIntegrity)?
        {
            return Err(FileError::StorageIntegrity);
        }
        Ok((intent, plan))
    }

    pub(super) fn reserve_cross_volume_move(
        &self,
        intent: &StoredIntent,
        plan: &CrossVolumeMovePlan,
        now: u64,
    ) -> Result<(), FileError> {
        check_phase_owner(intent, plan, 0)?;
        let value = serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?;
        let digest = plan.digest()?;
        let now = i64::try_from(now).map_err(|_| FileError::InvalidRequest)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        operation_namespace_lock(&mut tx, &plan.actor_binding)?;
        let parent = tx.query_opt("SELECT request_digest,intent_json,state,receipt_json FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
            &[&plan.actor_binding, &plan.operation_id]).map_err(db)?.ok_or(FileError::StorageIntegrity)?;
        if parent.get::<_, String>(0) != plan.request_digest
            || parent.get::<_, Value>(1) != intent.payload
            || parent.get::<_, String>(2) != "prepared"
            || parent.get::<_, Option<Value>>(3).is_some()
        {
            return Err(FileError::Conflict);
        }
        if let Some(row) = tx.query_opt("SELECT manifest_digest,manifest_json FROM yichen_local_files.directory_effects WHERE actor_binding=$1 AND operation_id=$2",
            &[&plan.actor_binding, &plan.operation_id]).map_err(db)? {
            return if row.get::<_, String>(0) == digest && row.get::<_, Value>(1) == value {
                Err(FileError::IntakeUncertain)
            } else { Err(FileError::Conflict) };
        }
        for operation in [
            &plan.staging_operation,
            &plan.metadata_operation,
            &plan.destination_operation,
            &plan.source_operation,
        ] {
            if tx.query_opt("SELECT 1 FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2 UNION ALL SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND (operation_id=$2 OR retirement_effect_id=$2) UNION ALL SELECT 1 FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2 UNION ALL SELECT 1 FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND phase_operation_id=$2 LIMIT 1",
                &[&plan.actor_binding, operation]).map_err(db)?.is_some() { return Err(FileError::Conflict); }
        }
        let live: i64 = tx.query_one("SELECT count(*) FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_state IS NOT NULL AND NOT preparation_completed",
            &[&plan.actor_binding]).map_err(db)?.get(0);
        if live >= crate::receiver_preparation::PREPARATION_LIMIT {
            return Err(FileError::LimitExceeded);
        }
        tx.execute(
            "INSERT INTO yichen_local_files.directory_effects VALUES($1,$2,$3,$4,'planning')",
            &[&plan.actor_binding, &plan.operation_id, &digest, &value],
        )
        .map_err(db)?;
        for ordinal in 0..4usize {
            tx.execute("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id) VALUES($1,$2,$3,$4,'planned',$5)",
                &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32), &item(plan, ordinal)?,
                    &plan.phase_operation(ordinal)?]).map_err(db)?;
        }
        tx.execute("INSERT INTO yichen_local_files.staging(staging_id,actor_binding,root_id,operation_id,preparation_json,preparation_state,preparation_updated_at,location_kind) VALUES($1,$2,$3,$4,$5,'preparing',$6,'bound_root')",
            &[&plan.staging_id, &plan.actor_binding, &plan.destination_root.root_id, &plan.staging_operation, &value, &now]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }

    pub(super) fn start_cross_volume_phase(
        &self,
        intent: &StoredIntent,
        plan: &CrossVolumeMovePlan,
        ordinal: usize,
        evidence: &Value,
    ) -> Result<(), FileError> {
        check_phase_owner(intent, plan, ordinal)?;
        let sequence = i64::try_from(
            intent
                .accepted_sequence
                .ok_or(FileError::StorageIntegrity)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let row = tx.query_one("SELECT manifest_digest,manifest_json,phase FROM yichen_local_files.directory_effects WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
            &[&plan.actor_binding, &plan.operation_id]).map_err(db)?;
        if row.get::<_, String>(0) != plan.digest()?
            || row.get::<_, Value>(1)
                != serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?
            || !matches!(
                row.get::<_, String>(2).as_str(),
                "planning" | "ready" | "committing"
            )
        {
            return Err(FileError::EffectUncertain);
        }
        let source_catalog_started = ordinal == 3 && tx.query_one(
            "SELECT EXISTS(SELECT 1 FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.request_digest=$3 AND e.state='effect_started' AND e.receipt_json IS NULL AND e.evidence_json=d.manifest_json AND d.phase='committing' AND d.manifest_json->>'kind'='file_recycle_set' AND d.manifest_json->'source'=$4 AND d.manifest_json->>'recycle_id'=$5)",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest,
                &serde_json::to_value(&plan.source).map_err(|_| FileError::StorageIntegrity)?, &plan.recycle_id]).map_err(db)?.get::<_, bool>(0);
        if !source_catalog_started && tx.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared' AND receipt_json IS NULL",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, evidence]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        let started = if ordinal == 3 {
            "source_started"
        } else {
            "destination_started"
        };
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase=$4,accepted_sequence=$5,evidence_json=$6 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase IN ('planned','copy_verified') AND phase_operation_id=$7 AND item_json=$8",
            &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32), &started, &sequence, evidence,
                &intent.operation_id, &item(plan, ordinal)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        tx.execute("UPDATE yichen_local_files.directory_effects SET phase='committing' WHERE actor_binding=$1 AND operation_id=$2",
            &[&plan.actor_binding, &plan.operation_id]).map_err(db)?;
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(super) fn finish_cross_volume_preparation(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
        plan: &CrossVolumeMovePlan,
        original: StoredSnapshot,
        actual: StoredSnapshot,
        receipt: &LocalFileEffectReceipt,
        now: u64,
    ) -> Result<(), FileError> {
        if receipt.state != LocalFileEffectState::Prepared
            || original.identity != actual.identity
            || original.creation_time != actual.creation_time
        {
            return Err(FileError::StorageIntegrity);
        }
        let binding = MoveStageBinding {
            version: 1,
            kind: "cross_volume_file_stage".into(),
            owner_binding: plan.actor_binding.clone(),
            operation_id: plan.operation_id.clone(),
            staging_id: plan.staging_id.clone(),
            stage_name: plan.stage_name.clone(),
            initial: original,
            metadata_proof: None,
            verified_sha256: None,
        };
        binding.validate(plan)?;
        let now = i64::try_from(now).map_err(|_| FileError::InvalidRequest)?;
        if tx.execute("UPDATE yichen_local_files.staging SET descriptor_json=$3,staging_json=$4,preparation_state='bound',preparation_updated_at=GREATEST(preparation_updated_at,$5),lifecycle_revision=lifecycle_revision+1 WHERE staging_id=$1 AND actor_binding=$2 AND preparation_state='preparing' AND operation_id=$6 AND preparation_json=$7",
            &[&plan.staging_id, &plan.actor_binding, &serde_json::to_value(&plan.descriptor).map_err(|_| FileError::StorageIntegrity)?,
                &serde_json::to_value(&binding).map_err(|_| FileError::StorageIntegrity)?, &now, &plan.staging_operation,
                &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        let evidence = json!({"initial":original,"actual":actual});
        Self::finish_move_item(tx, intent, plan, 0, "destination_applied", &evidence)?;
        tx.execute("UPDATE yichen_local_files.directory_effects SET phase='ready' WHERE actor_binding=$1 AND operation_id=$2 AND phase='committing'",
            &[&plan.actor_binding, &plan.operation_id]).map_err(db)?;
        Self::finish(
            tx,
            intent,
            receipt,
            &json!({"cross_volume_file_move":plan,"preparation":evidence}),
        )
    }

    fn finish_move_item(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
        plan: &CrossVolumeMovePlan,
        ordinal: usize,
        phase: &str,
        evidence: &Value,
    ) -> Result<(), FileError> {
        check_phase_owner(intent, plan, ordinal)?;
        let sequence = i64::try_from(
            intent
                .accepted_sequence
                .ok_or(FileError::StorageIntegrity)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        let started = if ordinal == 3 {
            "source_started"
        } else {
            "destination_started"
        };
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase=$4,evidence_json=$5 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase=$6 AND accepted_sequence=$7 AND phase_operation_id=$8 AND item_json=$9",
            &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32), &phase, evidence, &started, &sequence,
                &intent.operation_id, &item(plan, ordinal)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        Ok(())
    }

    pub(super) fn cross_volume_stage(
        &self,
        plan: &CrossVolumeMovePlan,
    ) -> Result<MoveStageBinding, FileError> {
        let row = self.client()?.query_opt("SELECT staging_json,descriptor_json,preparation_state,preparation_completed,retirement_effect_id FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2 AND operation_id=$3 AND preparation_json=$4",
            &[&plan.staging_id, &plan.actor_binding, &plan.staging_operation,
                &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)?.ok_or(FileError::StorageIntegrity)?;
        if row.get::<_, Option<String>>(2).as_deref() != Some("bound")
            || row.get::<_, bool>(3)
            || row.get::<_, Option<String>>(4).is_some()
            || row.get::<_, Option<Value>>(1)
                != Some(
                    serde_json::to_value(&plan.descriptor)
                        .map_err(|_| FileError::StorageIntegrity)?,
                )
        {
            return Err(FileError::Conflict);
        }
        let binding: MoveStageBinding = serde_json::from_value(
            row.get::<_, Option<Value>>(0)
                .ok_or(FileError::EffectUncertain)?,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        binding.validate(plan)?;
        Ok(binding)
    }

    pub(super) fn cross_volume_phase(
        &self,
        plan: &CrossVolumeMovePlan,
        ordinal: usize,
    ) -> Result<Option<MovePhaseRecord>, FileError> {
        let Some(intent) = self.load(&plan.actor_binding, plan.phase_operation(ordinal)?)? else {
            return Ok(None);
        };
        check_phase_owner(&intent, plan, ordinal)?;
        let row = self.client()?.query_one("SELECT phase,evidence_json,item_json FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase_operation_id=$4",
            &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32), &intent.operation_id]).map_err(db)?;
        if row.get::<_, Value>(2) != item(plan, ordinal)? {
            return Err(FileError::StorageIntegrity);
        }
        Ok(Some(MovePhaseRecord {
            intent,
            phase: row.get(0),
            evidence: row.get(1),
        }))
    }

    pub(super) fn finish_cross_volume_phase(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
        plan: &CrossVolumeMovePlan,
        ordinal: usize,
        evidence: &Value,
        receipt: &LocalFileEffectReceipt,
    ) -> Result<(), FileError> {
        if receipt.state == LocalFileEffectState::Rejected
            && ordinal == 3
            && receipt.failure.is_some()
            && evidence.get("known_refusal") == Some(&json!(receipt.failure))
        {
            Self::finish_move_item(tx, intent, plan, ordinal, "refused", evidence)?;
            return Self::finish(tx, intent, receipt, evidence);
        }
        if receipt.state != LocalFileEffectState::Applied {
            return Err(FileError::StorageIntegrity);
        }
        if ordinal == 1 {
            let proof: StoredMetadataProof = serde_json::from_value(
                evidence
                    .get("metadata_proof")
                    .cloned()
                    .ok_or(FileError::StorageIntegrity)?,
            )
            .map_err(|_| FileError::StorageIntegrity)?;
            let sha256 = evidence
                .get("sha256")
                .and_then(Value::as_str)
                .ok_or(FileError::StorageIntegrity)?;
            validate_transfer_sha256(sha256).map_err(|_| FileError::StorageIntegrity)?;
            let row = tx.query_one("SELECT staging_json FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2 FOR UPDATE",
                &[&plan.staging_id, &plan.actor_binding]).map_err(db)?;
            let old: MoveStageBinding = serde_json::from_value(
                row.get::<_, Option<Value>>(0)
                    .ok_or(FileError::StorageIntegrity)?,
            )
            .map_err(|_| FileError::StorageIntegrity)?;
            old.validate(plan)?;
            if old.metadata_proof.is_some() || old.verified_sha256.is_some() {
                return Err(FileError::EffectUncertain);
            }
            let mut next = old.clone();
            next.metadata_proof = Some(proof);
            next.verified_sha256 = Some(sha256.into());
            next.validate(plan)?;
            if tx.execute("UPDATE yichen_local_files.staging SET staging_json=$3,lifecycle_revision=lifecycle_revision+1 WHERE staging_id=$1 AND actor_binding=$2 AND staging_json=$4 AND preparation_state='bound' AND NOT preparation_completed AND retirement_effect_id IS NULL",
                &[&plan.staging_id, &plan.actor_binding, &serde_json::to_value(next).map_err(|_| FileError::StorageIntegrity)?,
                    &serde_json::to_value(old).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        }
        Self::finish_move_item(
            tx,
            intent,
            plan,
            ordinal,
            if ordinal == 3 {
                "source_recycled"
            } else {
                "destination_applied"
            },
            evidence,
        )?;
        Self::finish(tx, intent, receipt, evidence)
    }

    pub(super) fn refuse_cross_volume_phase(
        &self,
        intent: &StoredIntent,
        plan: &CrossVolumeMovePlan,
        ordinal: usize,
        error: FileError,
    ) -> Result<(), FileError> {
        check_phase_owner(intent, plan, ordinal)?;
        self.reject_native_refusal(intent, error)?;
        let receipt = self
            .load(&intent.actor_binding, &intent.operation_id)?
            .and_then(|intent| intent.receipt)
            .ok_or(FileError::EffectUncertain)?;
        if self.client()?.execute("UPDATE yichen_local_files.directory_effect_items SET phase='refused',evidence_json=$4,accepted_sequence=$6 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase_operation_id=$5 AND phase IN ('planned','copy_verified','destination_started','source_started') AND item_json=$7",
            &[&plan.actor_binding, &plan.operation_id, &(ordinal as i32), &json!({"refusal":receipt}), &intent.operation_id,
                &intent.accepted_sequence.map(i64::try_from).transpose().map_err(|_| FileError::StorageIntegrity)?,
                &item(plan, ordinal)?]).map_err(|_| FileError::EffectUncertain)? != 1 { return Err(FileError::EffectUncertain); }
        if ordinal == 0 {
            self.client()?.execute("UPDATE yichen_local_files.staging SET preparation_completed=true,lifecycle_revision=lifecycle_revision+1 WHERE actor_binding=$1 AND staging_id=$2 AND operation_id=$3 AND staging_json IS NULL AND NOT preparation_completed", &[&plan.actor_binding,&plan.staging_id,&plan.staging_operation]).map_err(|_|FileError::EffectUncertain)?;
        }
        Ok(())
    }

    /// Call after the canonical commit returns or its owned runner is stopped.
    /// This records existing facts only; it never admits or dispatches a phase.
    pub(super) fn finish_cross_volume_move(
        &self,
        plan: &CrossVolumeMovePlan,
        host: &LocalFileHostBinding,
        context: &AuthenticatedTransferContext,
        error: Option<FileError>,
    ) -> Result<LocalFileMoveResult, FileError> {
        plan.validate()?;
        self.cross_volume_prepared_link(plan)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let directory = tx.query_one("SELECT manifest_digest,manifest_json FROM yichen_local_files.directory_effects WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
            &[&plan.actor_binding, &plan.operation_id]).map_err(db)?;
        if directory.get::<_, String>(0) != plan.digest()?
            || directory.get::<_, Value>(1)
                != serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?
        {
            return Err(FileError::StorageIntegrity);
        }
        let parent = tx.query_one("SELECT e.state,e.receipt_json,q.sequence,e.evidence_json FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.request_digest=$3 FOR UPDATE OF e",
            &[&plan.actor_binding, &plan.operation_id, &plan.request_digest]).map_err(db)?;
        let previous = receipt_value(&parent, 1)?;
        let sequence = parent
            .get::<_, Option<i64>>(2)
            .map(u64::try_from)
            .transpose()
            .map_err(|_| FileError::StorageIntegrity)?;
        let metadata = phase_fact(&mut tx, plan, 1)?;
        let destination = phase_fact(&mut tx, plan, 2)?;
        let source = phase_fact(&mut tx, plan, 3)?;
        let known_destination = known_destination(&destination, plan)?;
        let known_source = known_source(&source, plan)?;
        let result = |effect| LocalFileMoveResult {
            effect,
            destination_applied: known_destination.is_some(),
            source_recycled: known_source.is_some(),
            source_restorable: known_source.is_some(),
        };
        if matches!(
            parent.get::<_, String>(0).as_str(),
            "applied" | "partial" | "rejected"
        ) {
            let receipt = previous.ok_or(FileError::StorageIntegrity)?;
            if receipt.operation_id != plan.operation_id || receipt.accepted_sequence != sequence {
                return Err(FileError::StorageIntegrity);
            }
            return Ok(result(receipt));
        }
        let known_complete = metadata.applied()
            && known_destination
                .as_ref()
                .is_some_and(|value| value.metadata_check == StoredMetadataCheck::Matched)
            && known_source
                .as_ref()
                .is_some_and(|value| value.metadata_check == StoredMetadataCheck::Matched);
        // Every metadata/publication/source effect must first have its durable
        // phase intent. Once the sole runner stopped, a generic journal/byte
        // ACK error cannot invent an unknown public effect when all such
        // phases are absent or have their original definitive receipts.
        let uncertain = metadata.uncertain() || destination.uncertain() || source.uncertain();
        let completed = !uncertain && known_complete;
        let state = if uncertain {
            LocalFileEffectState::ReconcileRequired
        } else if completed {
            LocalFileEffectState::Applied
        } else if known_destination.is_some() {
            LocalFileEffectState::Partial
        } else {
            LocalFileEffectState::Rejected
        };
        let receipt = LocalFileEffectReceipt {
            operation_id: plan.operation_id.clone(),
            state,
            accepted_sequence: sequence,
            failure: (!matches!(
                state,
                LocalFileEffectState::Applied | LocalFileEffectState::ReconcileRequired
            ))
            .then(|| crate::storage::error_failure(error.unwrap_or(FileError::Conflict))),
            entry: None,
            recycle_id: None,
        };
        let transfer = if completed {
            let row = tx.query_one("SELECT staging_json FROM yichen_local_files.staging WHERE staging_id=$1 AND actor_binding=$2",
                &[&plan.staging_id, &plan.actor_binding]).map_err(db)?;
            let binding: MoveStageBinding = serde_json::from_value(
                row.get::<_, Option<Value>>(0)
                    .ok_or(FileError::StorageIntegrity)?,
            )
            .map_err(|_| FileError::StorageIntegrity)?;
            binding.validate(plan)?;
            let actual = known_destination
                .as_ref()
                .ok_or(FileError::StorageIntegrity)?
                .actual;
            let proof = binding.metadata().ok_or(FileError::StorageIntegrity)?;
            if proof.after.identity != actual.identity || !metadata.applied() {
                return Err(FileError::StorageIntegrity);
            }
            let mut object = plan.descriptor.sink.clone();
            object.version = object_revision(actual);
            Some(TransferCommitReceipt {
                identity: plan.descriptor.identity.clone(),
                status: TransferCommitStatus::Committed,
                object,
                storage_owner: host.owner_person_id.clone(),
                actor: context.actor.clone(),
                size_bytes: plan.metadata.total_bytes,
                sha256: binding.sha256().ok_or(FileError::StorageIntegrity)?.into(),
                receipt_id: plan.operation_id.clone(),
            })
        } else {
            None
        };
        // Child receipts are immutable facts. A parent lost ACK may be resolved
        // from them, but never by observing a coincidental filesystem name.
        let evidence = json!({"cross_volume_file_move":plan,"destination":known_destination,"source":known_source,
            "metadata":metadata.evidence,"transfer_receipt":transfer});
        let sql_state = match state {
            LocalFileEffectState::Applied => "applied",
            LocalFileEffectState::Partial => "partial",
            LocalFileEffectState::Rejected => "rejected",
            LocalFileEffectState::ReconcileRequired => "reconcile_required",
            _ => return Err(FileError::StorageIntegrity),
        };
        if tx.execute("UPDATE yichen_local_files.effects SET state=$4,receipt_json=$5,evidence_json=$6 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state IN ('prepared','effect_started','reconcile_required') AND receipt_json IS NOT DISTINCT FROM $7",
            &[&plan.actor_binding, &plan.operation_id, &plan.request_digest, &sql_state,
                &serde_json::to_value(&receipt).map_err(|_| FileError::StorageIntegrity)?, &evidence,
                &previous.map(serde_json::to_value).transpose().map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        let directory_state = match state {
            LocalFileEffectState::Applied => "applied",
            LocalFileEffectState::ReconcileRequired => "reconcile_required",
            _ => "partial",
        };
        tx.execute("UPDATE yichen_local_files.directory_effects SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2",
            &[&plan.actor_binding, &plan.operation_id, &directory_state]).map_err(db)?;
        // A rejected copy can still own an unpublished stage. Retain its
        // original lifecycle until exact private retirement has a receipt.
        if known_destination.is_some() {
            tx.execute("UPDATE yichen_local_files.staging SET preparation_completed=true,lifecycle_revision=lifecycle_revision+1 WHERE staging_id=$1 AND actor_binding=$2 AND operation_id=$3 AND NOT preparation_completed",
                &[&plan.staging_id, &plan.actor_binding, &plan.staging_operation]).map_err(db)?;
        }
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(result(receipt))
    }

    pub(super) fn cross_volume_transfer_receipt(
        &self,
        plan: &CrossVolumeMovePlan,
    ) -> Result<Option<TransferCommitReceipt>, FileError> {
        let (intent, stored) = self.cross_volume_plan(&plan.actor_binding, &plan.operation_id)?;
        if stored != *plan {
            return Err(FileError::StorageIntegrity);
        }
        match intent.state {
            LocalFileEffectState::Prepared => Ok(None),
            LocalFileEffectState::Applied => {
                let receipt: TransferCommitReceipt = serde_json::from_value(
                    self.evidence(&plan.actor_binding, &plan.operation_id)?
                        .get("transfer_receipt")
                        .cloned()
                        .ok_or(FileError::StorageIntegrity)?,
                )
                .map_err(|_| FileError::StorageIntegrity)?;
                if receipt.identity != plan.descriptor.identity
                    || receipt.size_bytes != plan.metadata.total_bytes
                    || receipt.receipt_id != plan.operation_id
                {
                    return Err(FileError::StorageIntegrity);
                }
                Ok(Some(receipt))
            }
            LocalFileEffectState::Partial
            | LocalFileEffectState::Rejected
            | LocalFileEffectState::Restored => Err(FileError::Conflict),
            _ => Err(FileError::EffectUncertain),
        }
    }

    pub(in crate::domain) fn cross_volume_exclusions(
        &self,
        own: Option<(&str, &str)>,
    ) -> Result<Vec<PrivateControlExclusion>, FileError> {
        let rows = self.client()?.query("SELECT e.actor_binding,e.operation_id,e.request_digest,e.intent_json,e.state,e.receipt_json,q.sequence,d.manifest_json,d.manifest_digest FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE d.manifest_json->>'kind'='cross_volume_file_move' AND e.state IN ('prepared','effect_started','reconcile_required','partial') AND EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=e.actor_binding AND i.operation_id=e.operation_id AND i.ordinal=0 AND i.phase<>'planned')", &[]).map_err(db)?;
        let mut exclusions = Vec::with_capacity(rows.len() * 2);
        for row in rows {
            let actor: String = row.get(0);
            let operation: String = row.get(1);
            if own.is_some_and(|(a, op)| a == actor && op == operation) {
                continue;
            }
            let plan: CrossVolumeMovePlan =
                serde_json::from_value(row.get(7)).map_err(|_| FileError::StorageIntegrity)?;
            plan.validate().map_err(|_| FileError::StorageIntegrity)?;
            if plan.actor_binding != actor
                || plan.operation_id != operation
                || plan.request_digest != row.get::<_, String>(2)
                || plan.digest()? != row.get::<_, String>(8)
                || row.get::<_, Value>(3) != json!({"cross_volume_file_move":plan})
            {
                return Err(FileError::StorageIntegrity);
            }
            if row.get::<_, String>(4) == "partial" {
                continue;
            }
            let leaf = plan.source.path.last().ok_or(FileError::StorageIntegrity)?;
            exclusions.push(PrivateControlExclusion {
                parent: plan.source_parent.snapshot.identity,
                parent_birth: Some(plan.source_parent.snapshot.creation_time),
                name_utf16: leaf.name.clone(),
                identity: Some(plan.source.snapshot.identity),
                entity_birth: Some(plan.source.snapshot.creation_time),
            });
            exclusions.push(PrivateControlExclusion {
                parent: plan.parent.snapshot.identity,
                parent_birth: Some(plan.parent.snapshot.creation_time),
                name_utf16: plan.name.encode_utf16().collect(),
                identity: None,
                entity_birth: None,
            });
        }
        Ok(exclusions)
    }
}
