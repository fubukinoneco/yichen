//! Immutable original-operation admission, before any domain creates staging.
//! A claim is not a queued task or evidence that a native effect was accepted.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalTransferPreparation {
    pub descriptor: UnifiedTransferDescriptor,
    pub staging_id: String,
}

pub struct CanonicalTransferIntake {
    /// None means a claim exists but its native entity was never confirmed.
    pub preparation: Option<CanonicalTransferPreparation>,
}

impl CanonicalTransferPreparation {
    fn validate(&self, identity: &UnifiedTransferIdentity, actor: &TransferActor,
        purpose: &CanonicalTransferPurpose) -> Result<(), CoreError> {
        self.descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        purpose.validate_task(&self.descriptor, actor)?;
        if self.descriptor.identity != *identity || self.staging_id.is_empty()
            || self.staging_id.len() > 128
            || !self.staging_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')) {
            return Err(CoreError::InvalidContract);
        }
        if serde_json::to_vec(self).map_err(|_| CoreError::InvalidContract)?.len() > 16_384 {
            return Err(CoreError::LimitExceeded);
        }
        Ok(())
    }
}

impl PostgresTransferStore {
    /// Fail before entering a different native domain when this original
    /// operation already has a durable claim. Absence is not admission: the
    /// later confirmed claim transaction still decides every concurrent race.
    pub fn check_canonical_intake(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, request_sha256: &str) -> Result<(), CoreError> {
        self.check_canonical_intake_with_purpose(identity, actor, request_sha256, None)
    }

    pub fn check_canonical_intake_with_purpose(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, request_sha256: &str,
        purpose: Option<&CanonicalTransferPurpose>) -> Result<(), CoreError> {
        validate_claim(identity, actor, request_sha256)?;
        if let Some(purpose) = purpose { purpose.validate_actor(actor)?; }
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(row) = client.query_opt("SELECT transfer_id,actor_json,request_sha256,purpose_json
            FROM yichen_transfer.canonical_intakes WHERE source_id=$1 AND idempotency_key=$2",
            &[&identity.source_id, &identity.idempotency_key]).map_err(storage_error)? {
            let original = UnifiedTransferIdentity { transfer_id: row.get(0), ..identity.clone() };
            let original_actor: TransferActor = serde_json::from_value(row.get(1)).map_err(|_| CoreError::InvalidContract)?;
            let original_digest: String = row.get(2);
            check_claim(&original, &original_actor, &original_digest, identity, actor, request_sha256)?;
            let original_purpose = row.get::<_, Option<serde_json::Value>>(3)
                .map(purpose::decode).transpose()?;
            check_purpose(original_purpose.as_ref(), purpose, &original_actor)?;
        }
        Ok(())
    }

    /// The canonical uniqueness boundary is source + operation, not actor or
    /// a caller-derived transfer ID. The trusted caller must compare the actor
    /// and full request digest before revealing any returned task information.
    pub fn canonical_task_by_operation(&self, identity: &UnifiedTransferIdentity)
        -> Result<Option<CanonicalTransferTask>, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        load_by_operation(&mut *client, identity)
    }

    /// Called after current authority and bounded intake admission. Only a
    /// confirmed transaction permits a domain preparation; an unknown commit
    /// must be queried by this same immutable operation before proceeding.
    pub fn claim_canonical_intake(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, request_sha256: &str) -> Result<(), CoreError> {
        self.claim_canonical_intake_with_purpose(identity, actor, request_sha256, None)
    }

    pub fn claim_canonical_intake_with_purpose(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, request_sha256: &str,
        purpose: Option<&CanonicalTransferPurpose>) -> Result<(), CoreError> {
        validate_claim(identity, actor, request_sha256)?;
        if let Some(purpose) = purpose { purpose.validate_actor(actor)?; }
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        ensure_claim(&mut tx, identity, actor, request_sha256, purpose)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)
    }

    pub fn canonical_intake_preparation(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, request_sha256: &str, purpose: &CanonicalTransferPurpose)
        -> Result<Option<CanonicalTransferIntake>, CoreError> {
        validate_claim(identity, actor, request_sha256)?;
        purpose.validate_actor(actor)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        client.query_opt("SELECT transfer_id,actor_json,request_sha256,purpose_json,preparation_json
            FROM yichen_transfer.canonical_intakes WHERE source_id=$1 AND idempotency_key=$2",
            &[&identity.source_id, &identity.idempotency_key]).map_err(storage_error)?
            .map(|row| decode_preparation(&row, identity, actor, request_sha256, purpose)).transpose()
    }

    /// This commits an exact entity observation to the original intake. The
    /// native creation and this PG write are not an atomic unit.
    pub fn record_canonical_intake_preparation(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, request_sha256: &str, purpose: &CanonicalTransferPurpose,
        preparation: &CanonicalTransferPreparation) -> Result<(), CoreError> {
        preparation.validate(identity, actor, purpose)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        ensure_claim(&mut tx, identity, actor, request_sha256, Some(purpose))?;
        let row = tx.query_one("SELECT transfer_id,actor_json,request_sha256,purpose_json,preparation_json
            FROM yichen_transfer.canonical_intakes WHERE source_id=$1 AND idempotency_key=$2 FOR UPDATE",
            &[&identity.source_id, &identity.idempotency_key]).map_err(storage_error)?;
        let original = decode_preparation(&row, identity, actor, request_sha256, purpose)?;
        if let Some(original) = original.preparation {
            if original != *preparation { return Err(CoreError::Conflict); }
        } else {
            tx.execute("UPDATE yichen_transfer.canonical_intakes SET preparation_json=$3
                WHERE source_id=$1 AND idempotency_key=$2",
                &[&identity.source_id, &identity.idempotency_key, &json(preparation)?]).map_err(storage_error)?;
        }
        tx.commit().map_err(|_| CoreError::EffectUncertain)
    }
}

fn decode_preparation(row: &Row, identity: &UnifiedTransferIdentity, actor: &TransferActor,
    digest: &str, purpose: &CanonicalTransferPurpose) -> Result<CanonicalTransferIntake, CoreError> {
    let original = UnifiedTransferIdentity { transfer_id: row.get(0), ..identity.clone() };
    let original_actor: TransferActor = serde_json::from_value(row.get(1)).map_err(|_| CoreError::InvalidContract)?;
    check_claim(&original, &original_actor, &row.get::<_, String>(2), identity, actor, digest)?;
    let original_purpose = row.get::<_, Option<serde_json::Value>>(3).map(purpose::decode).transpose()?;
    check_purpose(original_purpose.as_ref(), Some(purpose), actor)?;
    let preparation = row.get::<_, Option<serde_json::Value>>(4).map(|value| {
        if serde_json::to_vec(&value).map_err(|_| CoreError::InvalidContract)?.len() > 16_384 {
            return Err(CoreError::LimitExceeded);
        }
        let preparation: CanonicalTransferPreparation = serde_json::from_value(value).map_err(|_| CoreError::InvalidContract)?;
        preparation.validate(identity, actor, purpose)?;
        Ok(preparation)
    }).transpose()?;
    Ok(CanonicalTransferIntake { preparation })
}

pub(super) fn check_prepared_task(client: &mut impl GenericClient, checkpoint: &TransferResumeState,
    digest: &str, purpose: &CanonicalTransferPurpose) -> Result<(), CoreError> {
    let identity = &checkpoint.descriptor.identity;
    let row = client.query_one("SELECT transfer_id,actor_json,request_sha256,purpose_json,preparation_json
        FROM yichen_transfer.canonical_intakes WHERE source_id=$1 AND idempotency_key=$2",
        &[&identity.source_id, &identity.idempotency_key]).map_err(storage_error)?;
    let facts = decode_preparation(&row, identity, &checkpoint.actor, digest, purpose)?;
    let preparation = facts.preparation.ok_or(CoreError::EffectUncertain)?;
    if preparation.descriptor != checkpoint.descriptor || preparation.staging_id != checkpoint.staging_id {
        return Err(CoreError::Conflict);
    }
    Ok(())
}

pub(super) fn ensure_claim(client: &mut impl GenericClient, identity: &UnifiedTransferIdentity,
    actor: &TransferActor, request_sha256: &str,
    purpose: Option<&CanonicalTransferPurpose>) -> Result<(), CoreError> {
    validate_claim(identity, actor, request_sha256)?;
    if let Some(purpose) = purpose { purpose.validate_actor(actor)?; }
    if let Some(task) = load_by_operation(client, identity)? {
        check_claim(&task.descriptor.identity, &task.actor, &task.request_sha256,
            identity, actor, request_sha256)?;
        check_purpose(task.purpose.as_ref(), purpose, &task.actor)?;
    }
    client.execute("INSERT INTO yichen_transfer.canonical_intakes
        (source_id,idempotency_key,transfer_id,actor_json,request_sha256,purpose_json)
        VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
        &[&identity.source_id, &identity.idempotency_key, &identity.transfer_id,
            &json(actor)?, &request_sha256, &purpose.map(json).transpose()?]).map_err(storage_error)?;
    let row = client.query_opt("SELECT transfer_id,actor_json,request_sha256,purpose_json
        FROM yichen_transfer.canonical_intakes
        WHERE source_id=$1 AND idempotency_key=$2 FOR UPDATE",
        &[&identity.source_id, &identity.idempotency_key]).map_err(storage_error)?
        .ok_or(CoreError::Conflict)?;
    let original = UnifiedTransferIdentity { transfer_id: row.get(0), ..identity.clone() };
    let original_actor: TransferActor = serde_json::from_value(row.get(1))
        .map_err(|_| CoreError::InvalidContract)?;
    let original_sha256: String = row.get(2);
    check_claim(&original, &original_actor, &original_sha256, identity, actor, request_sha256)?;
    let original_purpose = row.get::<_, Option<serde_json::Value>>(3)
        .map(purpose::decode).transpose()?;
    check_purpose(original_purpose.as_ref(), purpose, &original_actor)
}

fn check_purpose(original: Option<&CanonicalTransferPurpose>,
    requested: Option<&CanonicalTransferPurpose>, actor: &TransferActor) -> Result<(), CoreError> {
    if let Some(purpose) = original { purpose.validate_actor(actor)?; }
    if let Some(purpose) = requested { purpose.validate_actor(actor)?; }
    if original != requested { Err(CoreError::Conflict) } else { Ok(()) }
}

fn load_by_operation(client: &mut impl GenericClient, identity: &UnifiedTransferIdentity)
    -> Result<Option<CanonicalTransferTask>, CoreError> {
    client.query_opt("SELECT * FROM yichen_transfer.canonical_tasks
        WHERE source_id=$1 AND idempotency_key=$2",
        &[&identity.source_id, &identity.idempotency_key]).map_err(storage_error)?
        .map(parse_task).transpose()
}

fn validate_claim(identity: &UnifiedTransferIdentity, actor: &TransferActor, digest: &str)
    -> Result<(), CoreError> {
    identity.validate().map_err(|_| CoreError::InvalidContract)?;
    actor.validate().map_err(|_| CoreError::InvalidContract)?;
    validate_transfer_sha256(digest).map_err(|_| CoreError::InvalidContract)
}

fn check_claim(original: &UnifiedTransferIdentity, original_actor: &TransferActor,
    original_digest: &str, identity: &UnifiedTransferIdentity, actor: &TransferActor,
    digest: &str) -> Result<(), CoreError> {
    validate_claim(original, original_actor, original_digest)?;
    if original != identity || original_actor != actor || original_digest != digest {
        Err(CoreError::Conflict)
    } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_intake_binds_actor_and_payload_without_changing_the_existing_id() {
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
            transfer_id: "original-transfer".into(), idempotency_key: "original-operation".into() };
        let actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() };
        let digest = "a".repeat(64);
        assert_eq!(check_claim(&identity, &actor, &digest, &identity, &actor, &digest), Ok(()));
        let changed_actor = TransferActor::ServerMember { member_id: "other-member".into(), device_id: "device".into() };
        assert_eq!(check_claim(&identity, &actor, &digest, &identity, &changed_actor, &digest), Err(CoreError::Conflict));
        assert_eq!(check_claim(&identity, &actor, &digest, &identity, &actor, &"b".repeat(64)), Err(CoreError::Conflict));
        let mut changed_id = identity.clone();
        changed_id.transfer_id = "new-actor-derived-id".into();
        assert_eq!(check_claim(&identity, &actor, &digest, &changed_id, &actor, &digest), Err(CoreError::Conflict));
    }

    #[test]
    fn original_intake_purpose_cannot_be_added_removed_or_rebound_after_admission() {
        let actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() };
        let purpose = CanonicalTransferPurpose::ComponentAssetUpload(ComponentAssetBinding {
            contract_version: 1, host_owner_person_id: "host".into(),
            host_personal_workspace_id: "host-workspace".into(), component_id: "yichen.reader".into(),
            originating_instance_id: "instance".into(), asset_id: "asset".into(),
        });
        assert_eq!(check_purpose(Some(&purpose), Some(&purpose), &actor), Ok(()));
        assert_eq!(check_purpose(None, None, &actor), Ok(()));
        assert_eq!(check_purpose(None, Some(&purpose), &actor), Err(CoreError::Conflict));
        assert_eq!(check_purpose(Some(&purpose), None, &actor), Err(CoreError::Conflict));
        let mut changed = purpose.clone();
        let CanonicalTransferPurpose::ComponentAssetUpload(binding) = &mut changed else { unreachable!() };
        binding.host_owner_person_id = "another-host".into();
        assert_eq!(check_purpose(Some(&purpose), Some(&changed), &actor), Err(CoreError::Conflict));
    }
}
