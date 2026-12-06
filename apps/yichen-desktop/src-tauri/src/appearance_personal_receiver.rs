//! Personal receiver records in the original intake/stage/chunk tables. All
//! authority is supplied by the original native client, not these records.
use super::*;
use yichen_contracts::{TransferDirection,TransferReceiverIntent,TransferReceiverCommitAcceptance,
    TransferResumeState,UnifiedTransferState,VerifiedTransferChunk};
use super::super::unified_transfer::lifecycle::{ensure_no_accepted_effect,retire_stage_in};

#[derive(Clone)]
pub(crate) struct PersonalAppearanceReceiverIntake {
    pub binding:PersonalAppearanceTransferBinding,pub native_scope:String,pub operation_id:String,
    pub native_device:String,pub storage_owner:String,pub staging_id:String,pub object:TransferObjectRef,
    pub descriptor:UnifiedTransferDescriptor,pub context:AuthenticatedTransferContext,
    pub acceptance:Option<TransferReceiverCommitAcceptance>,pub commit_requested:bool,
    pub disconnected:Option<u64>,pub manual_pause:bool,pub retired:Option<u64>,
}
impl PersonalAppearanceReceiverIntake {
    pub(crate) fn receiver(&self)->TransferReceiverIntent {TransferReceiverIntent {preparation_id:self.staging_id.clone(),
        device_id:self.native_device.clone(),storage_owner:self.storage_owner.clone(),destination:self.object.clone()}}
}

impl AppearanceCache {
    pub(crate) fn personal_receiver_object(binding:&PersonalAppearanceTransferBinding,operation:&str,native_scope:&str,
        native_device:&str,storage_owner:&str)->Result<(String,TransferObjectRef),CoreError>{
        binding.validate().map_err(|_|CoreError::InvalidContract)?;
        let key=digest(&serde_json::to_vec(&("personal-appearance-receiver.v1",binding,operation,native_scope,native_device,storage_owner))
            .map_err(|_|CoreError::InvalidContract)?);
        Ok((format!("personal-receiver-{key}"),TransferObjectRef {domain:"pixel.appearance".into(),object_id:format!("personal-receiver-{key}"),
            version:binding.asset.sha256.clone(),binding_generation:1}))
    }
    pub(crate) fn personal_receiver_intake(&self,native_scope:&str,source:&str,operation:&str)
        ->Result<Option<PersonalAppearanceReceiverIntake>,CoreError>{receiver_in(&self.open().map_err(map_error)?,native_scope,source,operation)}

    pub(crate) fn prepare_personal_receiver(&self,binding:&PersonalAppearanceTransferBinding,descriptor:&UnifiedTransferDescriptor,
        context:&AuthenticatedTransferContext,native_scope:&str,native_device:&str,storage_owner:&str,now:u64)
        ->Result<PersonalAppearanceReceiverIntake,CoreError>{
        binding.validate_task(descriptor,&context.actor).map_err(|_|CoreError::Conflict)?;
        let (staging,object)=Self::personal_receiver_object(binding,&descriptor.identity.idempotency_key,native_scope,native_device,storage_owner)?;
        if descriptor.direction!=TransferDirection::Download||descriptor.sink!=object||context.source_id!=descriptor.identity.source_id
            ||!matches!(&context.actor,yichen_contracts::TransferActor::TrustedDevice {device_id,..}|yichen_contracts::TransferActor::ServerMember {device_id,..} if device_id==native_device)
            ||now==0{return Err(CoreError::Conflict);}
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        let manifest=personal_manifest_in(&tx,&binding.host_source_ref,&binding.source_ref,&binding.content_version).map_err(map_error)?;
        if !manifest.assets.contains(&binding.asset){return Err(CoreError::Conflict);}
        if let Some(original)=receiver_in(&tx,native_scope,&context.source_id,&descriptor.identity.idempotency_key)?{
            if original.binding!=*binding||original.staging_id!=staging||original.object!=object||original.descriptor!=*descriptor
                ||original.context.actor!=context.actor||original.native_device!=native_device||original.storage_owner!=storage_owner{return Err(CoreError::Conflict);}
            if original.retired.is_some(){return Err(CoreError::Expired);}return Ok(original);
        }
        let count:u32=tx.query_row("SELECT count(*) FROM unified_asset_staging WHERE retired_ms IS NULL",[],|row|row.get(0))
            .map_err(|_|CoreError::StorageUnavailable)?;
        if count>=128{return Err(CoreError::LimitExceeded);}
        tx.execute("INSERT INTO unified_asset_staging(staging_id,scope,member,version,asset_json,native_device,storage_owner,object_json,
            descriptor_json,context_json,created_ms) VALUES(?1,?2,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![staging,context.source_id,
                binding.content_version,encode(binding)?,native_device,storage_owner,encode(&object)?,encode(descriptor)?,encode(context)?,now])
            .map_err(|_|CoreError::Conflict)?;
        tx.execute("INSERT INTO unified_asset_receiver_intakes(native_scope,source_id,operation_id,member,version,asset_json,native_device,
            storage_owner,staging_id,object_json,descriptor_json,context_json,created_ms) VALUES(?1,?2,?3,?2,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![native_scope,context.source_id,descriptor.identity.idempotency_key,binding.content_version,encode(binding)?,native_device,
                storage_owner,staging,encode(&object)?,encode(descriptor)?,encode(context)?,now]).map_err(|_|CoreError::Conflict)?;
        let result=receiver_in(&tx,native_scope,&context.source_id,&descriptor.identity.idempotency_key)?.ok_or(CoreError::Conflict)?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)?;Ok(result)
    }

    /// A fresh, authenticated original task reply proved there is no accepted
    /// source intent. Only then may an old unanswered request change session.
    pub(crate) fn rebind_personal_receiver_after_query(&self,intake:&PersonalAppearanceReceiverIntake,
        context:&AuthenticatedTransferContext)->Result<PersonalAppearanceReceiverIntake,CoreError>{
        context.validate().map_err(|_|CoreError::InvalidContract)?;
        if context.actor!=intake.context.actor||context.source_id!=intake.context.source_id{return Err(CoreError::Conflict);}
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        let original=checked(&tx,intake)?;
        if original.acceptance.is_some()||original.retired.is_some(){return Err(CoreError::EffectUncertain);}
        tx.execute("UPDATE unified_asset_receiver_intakes SET context_json=?4,commit_requested_ms=NULL WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![intake.native_scope,intake.context.source_id,intake.operation_id,encode(context)?]).map_err(|_|CoreError::StorageUnavailable)?;
        tx.execute("UPDATE unified_asset_staging SET context_json=?2 WHERE staging_id=?1",params![intake.staging_id,encode(context)?])
            .map_err(|_|CoreError::StorageUnavailable)?;
        let result=receiver_in(&tx,&intake.native_scope,&context.source_id,&intake.operation_id)?.ok_or(CoreError::Conflict)?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)?;Ok(result)
    }

    pub(crate) fn personal_receiver_sink<'a>(self:&Arc<Self>,intake:&PersonalAppearanceReceiverIntake,
        guard:Arc<dyn AuthorizationGuard+Send+Sync+'a>,fence:Arc<dyn AppearanceCommitFence+'a>)->Result<PersonalAppearanceSink<'a>,CoreError>{
        checked(&self.open().map_err(map_error)?,intake)?;
        Ok(PersonalAppearanceSink {cache:self.clone(),staging_id:intake.staging_id.clone(),binding:intake.binding.clone(),
            descriptor:intake.descriptor.clone(),context:intake.context.clone(),native_device:intake.native_device.clone(),storage_owner:intake.storage_owner.clone(),guard,fence})
    }
    pub(crate) fn personal_receiver_checkpoint(&self,intake:&PersonalAppearanceReceiverIntake,expiry:u64)->Result<TransferResumeState,CoreError>{
        let connection=self.open().map_err(map_error)?;let original=checked(&connection,intake)?;
        if original.acceptance.is_some()||original.commit_requested{return Err(CoreError::EffectUncertain);}
        let mut statement=connection.prepare("SELECT offset,length,sha256,authenticated_sha256,bytes FROM unified_asset_chunks WHERE staging_id=?1 ORDER BY offset")
            .map_err(|_|CoreError::StorageUnavailable)?;
        let rows=statement.query_map([&intake.staging_id],|row|Ok((row.get::<_,u64>(0)?,row.get::<_,u32>(1)?,row.get::<_,String>(2)?,
            row.get::<_,Option<String>>(3)?,row.get::<_,Vec<u8>>(4)?))).map_err(|_|CoreError::StorageUnavailable)?;
        let mut chunks=Vec::new();
        for row in rows {let(offset,length,sha,authenticated,bytes)=row.map_err(|_|CoreError::StorageUnavailable)?;
            if let Some(authenticated)=authenticated {
                if authenticated!=sha||digest(&bytes)!=sha||bytes.len()!=length as usize
                    ||intake.descriptor.chunk_length(offset).ok()!=Some(length){return Err(CoreError::Integrity);}
                chunks.push(VerifiedTransferChunk {offset,length,sha256:sha});
            }
        }
        let state=TransferResumeState {descriptor:intake.descriptor.clone(),actor:intake.context.actor.clone(),staging_id:intake.staging_id.clone(),
            state:UnifiedTransferState::Admitted,verified_chunks:chunks,verified_sha256:None,expires_at_unix_ms:expiry};
        state.validate().map_err(|_|CoreError::Integrity)?;Ok(state)
    }
    pub(crate) fn record_personal_receiver_chunk(&self,intake:&PersonalAppearanceReceiverIntake,chunk:&VerifiedTransferChunk,now:u64)->Result<(),CoreError>{
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        let original=checked(&tx,intake)?;
        if original.acceptance.is_some()||original.commit_requested{return Err(CoreError::EffectUncertain);}
        let bytes:Vec<u8>=tx.query_row("SELECT bytes FROM unified_asset_chunks WHERE staging_id=?1 AND offset=?2",params![intake.staging_id,chunk.offset],|row|row.get(0))
            .map_err(|_|CoreError::Conflict)?;
        if intake.descriptor.chunk_length(chunk.offset).ok()!=Some(chunk.length)||bytes.len()!=chunk.length as usize||digest(&bytes)!=chunk.sha256{return Err(CoreError::Integrity);}
        tx.execute("UPDATE unified_asset_chunks SET authenticated_sha256=?3 WHERE staging_id=?1 AND offset=?2",params![intake.staging_id,chunk.offset,chunk.sha256])
            .map_err(|_|CoreError::StorageUnavailable)?;
        tx.execute("UPDATE unified_asset_receiver_intakes SET last_progress_ms=?4,disconnected_ms=NULL WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![intake.native_scope,intake.context.source_id,intake.operation_id,now]).map_err(|_|CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)
    }
    pub(crate) fn mark_personal_receiver_commit_requested(&self,intake:&PersonalAppearanceReceiverIntake,now:u64)->Result<(),CoreError>{
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        let original=checked(&tx,intake)?;
        if original.acceptance.is_some(){return Ok(());}
        tx.execute("UPDATE unified_asset_receiver_intakes SET commit_requested_ms=coalesce(commit_requested_ms,?4) WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![intake.native_scope,intake.context.source_id,intake.operation_id,now]).map_err(|_|CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)
    }
    pub(crate) fn record_personal_receiver_acceptance(&self,intake:&PersonalAppearanceReceiverIntake,acceptance:&TransferReceiverCommitAcceptance)->Result<(),CoreError>{
        acceptance.validate().map_err(|_|CoreError::ReceiptMismatch)?;
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        let original=checked(&tx,intake)?;let claims=&acceptance.claims;
        if claims.descriptor!=original.descriptor||claims.context!=original.context||claims.receiver!=original.receiver()
            ||original.acceptance.as_ref().is_some_and(|old|old!=acceptance){return Err(CoreError::ReceiptMismatch);}
        tx.execute("UPDATE unified_asset_receiver_intakes SET acceptance_json=?4,commit_requested_ms=coalesce(commit_requested_ms,?5)
            WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",params![intake.native_scope,intake.context.source_id,intake.operation_id,encode(acceptance)?,acceptance.accepted_at_unix_ms])
            .map_err(|_|CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)
    }
    pub(crate) fn observe_personal_receiver_loss(&self,intake:&PersonalAppearanceReceiverIntake,now:u64)->Result<(),CoreError>{
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        checked(&tx,intake)?;
        ensure_no_accepted_effect(&tx,&intake.staging_id,Some(&intake.descriptor))?;
        tx.execute("UPDATE unified_asset_receiver_intakes SET disconnected_ms=coalesce(disconnected_ms,?4) WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![intake.native_scope,intake.context.source_id,intake.operation_id,now]).map_err(|_|CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)
    }
    /// Caller holds the original TaskRangeCounter's actual-idle boundary.
    pub(crate) fn retire_disconnected_personal_receiver(&self,intake:&PersonalAppearanceReceiverIntake,now:u64)->Result<(),CoreError>{
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        let original=checked_including_retired(&tx,intake)?;
        if original.retired.is_some(){return Ok(());}
        if original.manual_pause||original.commit_requested||original.disconnected.is_none_or(|since|
            since.checked_add(yichen_transfer::core::DISCONNECTION_RETENTION_MS).is_none_or(|expiry|now<expiry)){return Err(CoreError::InvalidState);}
        ensure_no_accepted_effect(&tx,&intake.staging_id,Some(&intake.descriptor))?;
        retire_stage_in(&tx,&intake.staging_id,None,now)?;
        tx.execute("UPDATE unified_asset_receiver_intakes SET retired_ms=?4 WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![intake.native_scope,intake.context.source_id,intake.operation_id,now]).map_err(|_|CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)
    }
}

fn checked(connection:&Connection,expected:&PersonalAppearanceReceiverIntake)->Result<PersonalAppearanceReceiverIntake,CoreError>{
    let original=checked_including_retired(connection,expected)?;
    if original.retired.is_some(){return Err(CoreError::Expired);}Ok(original)
}
fn checked_including_retired(connection:&Connection,expected:&PersonalAppearanceReceiverIntake)->Result<PersonalAppearanceReceiverIntake,CoreError>{
    let original=receiver_in(connection,&expected.native_scope,&expected.context.source_id,&expected.operation_id)?.ok_or(CoreError::Conflict)?;
    if original.binding!=expected.binding||original.descriptor!=expected.descriptor||original.staging_id!=expected.staging_id
        ||original.native_device!=expected.native_device||original.storage_owner!=expected.storage_owner||original.object!=expected.object
        ||original.context!=expected.context{return Err(CoreError::Conflict);}Ok(original)
}
fn receiver_in(connection:&Connection,native_scope:&str,source:&str,operation:&str)->Result<Option<PersonalAppearanceReceiverIntake>,CoreError>{
    let row:Option<(String,String,String,String,String,String,String,String,Option<String>,Option<u64>,Option<u64>,bool,Option<u64>)>=connection.query_row(
        "SELECT asset_json,native_device,storage_owner,staging_id,object_json,descriptor_json,context_json,version,acceptance_json,
            commit_requested_ms,disconnected_ms,manual_pause,retired_ms FROM unified_asset_receiver_intakes WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
        params![native_scope,source,operation],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,
            row.get(7)?,row.get(8)?,row.get(9)?,row.get(10)?,row.get(11)?,row.get(12)?))).optional().map_err(|_|CoreError::StorageUnavailable)?;
    let Some((binding,device,owner,staging,object,descriptor,context,version,acceptance,requested,disconnected,paused,retired))=row else{return Ok(None);};
    let binding:PersonalAppearanceTransferBinding=decode(&binding)?;let descriptor:UnifiedTransferDescriptor=decode(&descriptor)?;
    let context:AuthenticatedTransferContext=decode(&context)?;binding.validate_task(&descriptor,&context.actor).map_err(|_|CoreError::Conflict)?;
    let object=decode(&object)?;
    if matches!(&context.actor,yichen_contracts::TransferActor::TrustedDevice {..})&&binding.source_id().map_err(|_|CoreError::Conflict)?!=source
        ||descriptor.identity.idempotency_key!=operation||descriptor.sink!=object
        ||context.source_id!=source||binding.content_version!=version||descriptor.direction!=TransferDirection::Download{return Err(CoreError::Conflict);}
    Ok(Some(PersonalAppearanceReceiverIntake {binding,native_scope:native_scope.into(),operation_id:operation.into(),native_device:device,
        storage_owner:owner,staging_id:staging,object,descriptor,context,acceptance:acceptance.as_deref().map(decode).transpose()?,
        commit_requested:requested.is_some(),disconnected,manual_pause:paused,retired}))
}
pub(super) fn require_accepted_receiver(connection:&Connection,sink:&PersonalAppearanceSink<'_>)->Result<(),CoreError>{
    let original=receiver_in(connection,&sink.storage_owner,&sink.context.source_id,&sink.descriptor.identity.idempotency_key)?.ok_or(CoreError::Conflict)?;
    let accepted=original.acceptance.as_ref().ok_or(CoreError::EffectUncertain)?;
    if !original.commit_requested||original.binding!=sink.binding||original.context!=sink.context||original.descriptor!=sink.descriptor
        ||accepted.claims.descriptor!=sink.descriptor||accepted.claims.context!=sink.context||accepted.claims.receiver!=original.receiver()
        ||original.staging_id!=sink.staging_id||original.native_device!=sink.native_device||original.storage_owner!=sink.storage_owner{return Err(CoreError::Conflict);}
    Ok(())
}
