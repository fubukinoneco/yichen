//! Only the original personal transfer may pair one immutable source proof
//! with its receiver and FIFO commit. Other operation namespaces stay exclusive.
use super::*;
use crate::native_source_preparation::StoredNativeSourcePreparation;
use crate::receiver_preparation::{DownloadPreparationState, StoredDownloadPreparation};

fn personal_owner(actor_binding: &str, source_id: &str, actor: &TransferActor)
    -> Result<TrustedFileActor, FileError> {
    actor.validate().map_err(|_| FileError::InvalidRequest)?;
    validate_operation(source_id)?;
    let TransferActor::LocalCaller { caller_id, device_id } = actor else { return Err(FileError::Conflict); };
    let owner = TrustedFileActor::LocalOwner { owner_id: caller_id.clone(),
        personal_workspace_id: source_id.into(), device_id: device_id.clone() };
    if owner.task_owner() != actor_binding { return Err(FileError::Conflict); }
    Ok(owner)
}

pub(crate) fn check_personal_upload_pair(actor: &str, operation: &str, plan: &serde_json::Value,
    source: &StoredNativeSourcePreparation) -> Result<(), FileError> {
    let plan: upload_preparation::PreparationPlan = serde_json::from_value(plan.clone())
        .map_err(|_| FileError::Conflict)?;
    plan.source.validate()?;
    let owner = personal_owner(actor, &plan.source.identity.source_id, &plan.source.actor)?;
    qualify_writable_root(&plan.root)?;
    if plan.kind != "upload" || plan.source.identity.idempotency_key != operation {
        return Err(FileError::Conflict);
    }
    selected_source::check_personal_receiver_source(source, &owner, operation, &plan.source)
}

fn check_download_pair(actor: &str, operation: &str, receiver: &StoredDownloadPreparation,
    source: &StoredNativeSourcePreparation, descriptor: &UnifiedTransferDescriptor)
    -> Result<TrustedFileActor, FileError> {
    let (plan, binding) = download_preparation::decode(receiver)?;
    let binding = binding.ok_or(FileError::Conflict)?;
    let owner = personal_owner(actor, &plan.source.source_id, &plan.source.actor)?;
    if binding.owner_binding != actor || binding.operation_id != operation
        || binding.sink_object != descriptor.sink || descriptor.identity.idempotency_key != operation {
        return Err(FileError::Conflict);
    }
    source_checkpoint::check_personal_receiver_source(source, &owner, operation, &plan.source, descriptor)?;
    Ok(owner)
}

pub(crate) fn check_personal_download_pair(actor: &str, operation: &str,
    receiver: &StoredDownloadPreparation, source: &StoredNativeSourcePreparation)
    -> Result<(), FileError> {
    if receiver.state != DownloadPreparationState::Prepared || receiver.descriptor.is_some() {
        return Err(FileError::Conflict);
    }
    let descriptor: UnifiedTransferDescriptor = serde_json::from_value(source.proof.get("descriptor")
        .ok_or(FileError::Conflict)?.clone()).map_err(|_| FileError::Conflict)?;
    check_download_pair(actor, operation, receiver, source, &descriptor).map(|_| ())
}

pub(crate) fn check_personal_transfer_effect(intent: &StoredIntent, receiver: &StoredDownloadPreparation,
    source: &StoredNativeSourcePreparation) -> Result<(), FileError> {
    if receiver.state != DownloadPreparationState::Bound
        || receiver.binding.as_ref() != intent.payload.get("binding")
        || receiver.descriptor.as_ref() != intent.payload.get("descriptor") {
        return Err(FileError::Conflict);
    }
    let descriptor: UnifiedTransferDescriptor = serde_json::from_value(receiver.descriptor.clone()
        .ok_or(FileError::Conflict)?).map_err(|_| FileError::StorageIntegrity)?;
    let (owner, binding, actor) = match descriptor.direction {
        TransferDirection::Upload => {
            check_personal_upload_pair(&intent.actor_binding, &intent.operation_id, &receiver.plan, source)?;
            let (plan, binding) = upload_preparation::decode(receiver)?;
            plan.source.check_descriptor(&descriptor)?;
            let owner = personal_owner(&intent.actor_binding, &plan.source.identity.source_id, &plan.source.actor)?;
            (owner, binding.ok_or(FileError::Conflict)?, plan.source.actor)
        }
        TransferDirection::Download => {
            let owner = check_download_pair(&intent.actor_binding, &intent.operation_id, receiver, source, &descriptor)?;
            let (plan, binding) = download_preparation::decode(receiver)?;
            let binding = binding.ok_or(FileError::Conflict)?;
            if binding.download_receiver.as_ref() != Some(&DownloadReceiverBinding {
                source_id: plan.source.source_id, actor: plan.source.actor.clone() }) {
                return Err(FileError::Conflict);
            }
            (owner, binding, plan.source.actor)
        }
        _ => return Err(FileError::Conflict),
    };
    let TrustedFileActor::LocalOwner { owner_id, .. } = owner else { return Err(FileError::Conflict); };
    if binding.sink_object != descriptor.sink || binding.sink_object.object_id != receiver.staging_id {
        return Err(FileError::Conflict);
    }
    receiver_commit::reservation(intent, &binding, &descriptor, &owner_id, &actor)?;
    Ok(())
}
