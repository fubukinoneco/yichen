//! One business dispatch per completed userdata upload, in its original task row.
use super::*;

const MAX_FACT_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentUserDataFinalizationIntent {
    pub client_session_id: String,
    pub control_idempotency_key: String,
    pub invocation_fingerprint: String,
    pub mutation_sequence: u64,
}

impl ComponentUserDataFinalizationIntent {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.client_session_id.len() != 32
            || !self
                .client_session_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || self.mutation_sequence == 0
            || self.mutation_sequence > 9_007_199_254_740_991
        {
            return Err(CoreError::InvalidContract);
        }
        validate_id(&self.control_idempotency_key)?;
        validate_transfer_sha256(&self.invocation_fingerprint)
            .map_err(|_| CoreError::InvalidContract)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentUserDataFinalizationPhase {
    Dispatching,
    Applied,
    NotApplied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentUserDataFinalization {
    pub intent: ComponentUserDataFinalizationIntent,
    pub phase: ComponentUserDataFinalizationPhase,
}

/// Only a confirmed transaction can construct permission for the first dispatch.
/// This is a local journal capability, never an authentication or wire token.
pub struct ClaimedUserDataFinalization {
    task: CanonicalTransferTask,
}

impl ClaimedUserDataFinalization {
    pub fn task(&self) -> &CanonicalTransferTask {
        &self.task
    }
}

pub enum UserDataFinalizationClaimOutcome {
    Dispatch(ClaimedUserDataFinalization),
    Existing(ComponentUserDataFinalizationPhase),
}

impl PostgresTransferStore {
    /// Same-intent recovery does not reopen staging or admit a business effect.
    pub fn observe_canonical_user_data_finalization(
        &self,
        identity: &UnifiedTransferIdentity,
        intent: &ComponentUserDataFinalizationIntent,
    ) -> Result<Option<ComponentUserDataFinalizationPhase>, CoreError> {
        intent.validate()?;
        let task = self.canonical_task(identity)?.ok_or(CoreError::Conflict)?;
        validate_completed_task(&task)?;
        observe(task.userdata_finalization.as_ref(), intent)
    }

    pub fn claim_canonical_user_data_finalization(
        &self,
        identity: &UnifiedTransferIdentity,
        intent: &ComponentUserDataFinalizationIntent,
        expected_revision: u64,
        now_unix_ms: u64,
    ) -> Result<UserDataFinalizationClaimOutcome, CoreError> {
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        intent.validate()?;
        let now = database_u64(now_unix_ms)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let task = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        validate_completed_task(&task)?;
        if let Some(phase) = observe(task.userdata_finalization.as_ref(), intent)? {
            return Ok(UserDataFinalizationClaimOutcome::Existing(phase));
        }
        if task.revision != expected_revision {
            return Err(CoreError::Conflict);
        }
        let fact = ComponentUserDataFinalization {
            intent: intent.clone(),
            phase: ComponentUserDataFinalizationPhase::Dispatching,
        };
        write_fact(&mut tx, &task, &fact, now)?;
        let task = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        // A missing commit ACK may already have bound the intent. It must never
        // authorize an effect; a later observation resolves only durable facts.
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(UserDataFinalizationClaimOutcome::Dispatch(
            ClaimedUserDataFinalization { task },
        ))
    }

    /// Record a confirmed business result. Dropping a claim keeps Dispatching;
    /// it cannot reset admission after a crash, panic or uncertain filesystem IO.
    pub fn finish_canonical_user_data_finalization(
        &self,
        claim: &ClaimedUserDataFinalization,
        phase: ComponentUserDataFinalizationPhase,
        now_unix_ms: u64,
    ) -> Result<(), CoreError> {
        if phase == ComponentUserDataFinalizationPhase::Dispatching {
            return Err(CoreError::InvalidState);
        }
        let claimed = claim
            .task
            .userdata_finalization
            .as_ref()
            .ok_or(CoreError::InvalidState)?;
        let now = database_u64(now_unix_ms)?;
        let identity = &claim.task.descriptor.identity;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let task = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        validate_completed_task(&task)?;
        let observed = observe(task.userdata_finalization.as_ref(), &claimed.intent)?
            .ok_or(CoreError::Conflict)?;
        if observed == phase {
            return Ok(());
        }
        if observed != ComponentUserDataFinalizationPhase::Dispatching {
            return Err(CoreError::Conflict);
        }
        write_fact(
            &mut tx,
            &task,
            &ComponentUserDataFinalization {
                intent: claimed.intent.clone(),
                phase,
            },
            now,
        )?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)
    }
}

fn observe(
    fact: Option<&ComponentUserDataFinalization>,
    intent: &ComponentUserDataFinalizationIntent,
) -> Result<Option<ComponentUserDataFinalizationPhase>, CoreError> {
    match fact {
        Some(fact) if fact.intent != *intent => Err(CoreError::Conflict),
        Some(fact) => Ok(Some(fact.phase)),
        None => Ok(None),
    }
}

fn write_fact(
    client: &mut impl GenericClient,
    task: &CanonicalTransferTask,
    fact: &ComponentUserDataFinalization,
    now: i64,
) -> Result<(), CoreError> {
    let encoded = json(fact)?;
    if serde_json::to_vec(&encoded)
        .map_err(|_| CoreError::InvalidContract)?
        .len()
        > MAX_FACT_BYTES
    {
        return Err(CoreError::LimitExceeded);
    }
    let revision = database_u64(
        task.revision
            .checked_add(1)
            .ok_or(CoreError::LimitExceeded)?,
    )?;
    let identity = &task.descriptor.identity;
    if client
        .execute(
            "UPDATE yichen_transfer.canonical_tasks SET userdata_finalization_json=$3,
        revision=$4,updated_at_unix_ms=$5 WHERE source_id=$1 AND transfer_id=$2 AND revision=$6",
            &[
                &identity.source_id,
                &identity.transfer_id,
                &encoded,
                &revision,
                &now,
                &database_u64(task.revision)?,
            ],
        )
        .map_err(storage_error)?
        != 1
    {
        return Err(CoreError::Conflict);
    }
    Ok(())
}

pub(super) fn validate_completed_task(task: &CanonicalTransferTask) -> Result<(), CoreError> {
    let Some(purpose @ CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding)) =
        &task.purpose
    else {
        return Err(CoreError::Conflict);
    };
    purpose.validate_task(&task.descriptor, &task.actor)?;
    if task.progress.state != UnifiedTransferState::Completed
        || task.visibility != TaskVisibility::Shared
    {
        return Err(CoreError::InvalidState);
    }
    let receipt = task.receipt.as_ref().ok_or(CoreError::ReceiptMismatch)?;
    if receipt.storage_owner != binding.host_personal_workspace_id {
        return Err(CoreError::ReceiptMismatch);
    }
    validate_receipt(task, receipt)
}

pub(super) fn decode(value: serde_json::Value) -> Result<ComponentUserDataFinalization, CoreError> {
    if serde_json::to_vec(&value)
        .map_err(|_| CoreError::InvalidContract)?
        .len()
        > MAX_FACT_BYTES
    {
        return Err(CoreError::LimitExceeded);
    }
    let fact: ComponentUserDataFinalization =
        serde_json::from_value(value).map_err(|_| CoreError::InvalidContract)?;
    fact.intent.validate()?;
    Ok(fact)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn intent() -> ComponentUserDataFinalizationIntent {
        ComponentUserDataFinalizationIntent {
            client_session_id: "a".repeat(32),
            control_idempotency_key: "original-control-operation".into(),
            invocation_fingerprint: "b".repeat(64),
            mutation_sequence: 7,
        }
    }

    #[test]
    fn crash_before_claim_is_absent_and_claim_ack_loss_never_reauthorizes_dispatch() {
        let intent = intent();
        assert_eq!(observe(None, &intent), Ok(None));
        let fact = ComponentUserDataFinalization {
            intent: intent.clone(),
            phase: ComponentUserDataFinalizationPhase::Dispatching,
        };
        let recovered = decode(json(&fact).unwrap()).unwrap();
        assert_eq!(
            observe(Some(&recovered), &intent),
            Ok(Some(ComponentUserDataFinalizationPhase::Dispatching))
        );
        let mut changed = intent.clone();
        changed.control_idempotency_key = "fresh-control-operation".into();
        assert_eq!(
            observe(Some(&recovered), &changed),
            Err(CoreError::Conflict)
        );
    }

    #[test]
    fn business_effect_before_result_commit_stays_unknown_and_applied_ack_loss_is_read_only() {
        let intent = intent();
        for phase in [
            ComponentUserDataFinalizationPhase::Dispatching,
            ComponentUserDataFinalizationPhase::Applied,
            ComponentUserDataFinalizationPhase::NotApplied,
        ] {
            let fact = decode(
                json(&ComponentUserDataFinalization {
                    intent: intent.clone(),
                    phase,
                })
                .unwrap(),
            )
            .unwrap();
            assert_eq!(observe(Some(&fact), &intent), Ok(Some(phase)));
            let mut changed = intent.clone();
            changed.mutation_sequence += 1;
            assert_eq!(observe(Some(&fact), &changed), Err(CoreError::Conflict));
            changed = intent.clone();
            changed.client_session_id = "c".repeat(32);
            assert_eq!(observe(Some(&fact), &changed), Err(CoreError::Conflict));
            changed = intent.clone();
            changed.invocation_fingerprint = "c".repeat(64);
            assert_eq!(observe(Some(&fact), &changed), Err(CoreError::Conflict));
        }
    }

    #[test]
    fn fact_is_strict_finite_and_has_no_transfer_state_or_new_authority() {
        let fact = ComponentUserDataFinalization {
            intent: intent(),
            phase: ComponentUserDataFinalizationPhase::Applied,
        };
        let encoded = json(&fact).unwrap();
        assert_eq!(decode(encoded.clone()).unwrap(), fact);
        assert!(serde_json::to_vec(&encoded).unwrap().len() < MAX_FACT_BYTES);
        let mut invalid = encoded;
        invalid["actor"] = "new-grant".into();
        assert!(decode(invalid).is_err());
        let mut bad_intent = intent();
        bad_intent.mutation_sequence = 0;
        assert_eq!(bad_intent.validate(), Err(CoreError::InvalidContract));
    }
}
