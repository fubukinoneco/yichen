use super::*;

impl LocalFileManager {
    fn check_cache_root(
        &self,
        actor: &TrustedFileActor,
        plan: &CacheRetirement,
    ) -> Result<(), FileError> {
        self.check_transfer_context(actor, &plan.context)?;
        if actor.task_owner() != plan.actor {
            return Err(FileError::Denied);
        }
        let current = self.root(&plan.root.root_id)?;
        if current.security_generation != plan.root.security_generation
            || current.identity != plan.root.identity
            || current.network
            || current.source_kind != plan.root.source_kind
            || current.host_path_utf16 != plan.root.host_path_utf16
            || current.trusted_source_utf16 != plan.root.trusted_source_utf16
            || current.private_control != plan.root.private_control
            || current.continuity != plan.root.continuity
        {
            return Err(FileError::StaleReference);
        }
        self.open_private(&current)?;
        Ok(())
    }

    pub(super) fn dispatch_cache_retirement(
        &self,
        actor: &TrustedFileActor,
        plan: &CacheRetirement,
        lease: &mut yichen_transfer::CanonicalTransferWorkerLease,
    ) -> Result<(), FileError> {
        for (index, entry) in plan.entries.iter().enumerate() {
            lease
                .check_original_identity(&plan.descriptor.identity)
                .map_err(|_| FileError::EffectUncertain)?;
            self.check_cache_root(actor, plan)?;
            let intent = self.store.prepare(&plan.child(index)?)?;
            if let Some(receipt) = &intent.receipt {
                if receipt.state == LocalFileEffectState::Applied {
                    continue;
                }
                return Err(FileError::EffectUncertain);
            }
            if intent.state != LocalFileEffectState::Prepared || intent.accepted_sequence.is_some()
            {
                return Err(FileError::EffectUncertain);
            }
            self.with_ordered_file_effect(actor,&intent,|admitted|self.authorization.fenced_effect(actor,&[],&mut ||self.store.with_effect_transaction(|tx|{
                root_lock(tx,&plan.root.root_id)?;let _effect=self.effect.lock().map_err(|_|FileError::Unavailable)?;
                self.check_cache_root(actor,plan)?;
                let private=self.open_private(&plan.root)?;
                let relative:Vec<_>=entry.relative.iter().map(|part|NativePurgeEntry{name:OsString::from_wide(&part.name),snapshot:part.snapshot.into(),reparse_tag:0}).collect();
                self.store.start_effect(admitted,&json!({"cache":entry}))?;
                match private.purge_recycle_entry(OsStr::new(&entry.name),entry.root.into(),&relative){
                    Ok(NativePurgeRemoval::Removed{..})=>{
                        let receipt=LocalFileEffectReceipt{operation_id:admitted.operation_id.clone(),state:LocalFileEffectState::Applied,accepted_sequence:admitted.accepted_sequence,failure:None,entry:None,recycle_id:None};
                        PostgresLocalFileStore::finish(tx,admitted,&receipt,&json!({"cache":entry,"removed":true}))?;
                        tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase='source_purged',accepted_sequence=$4,evidence_json=$5 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase='planned'",&[&plan.actor,&plan.operation,&(index as i32),&admitted.accepted_sequence.map(|value|value as i64),&json!({"removed":true})]).map_err(db)?;
                        Ok(receipt)
                    }
                    Ok(NativePurgeRemoval::Refused{..})=>{self.store.reject_native_refusal(admitted,FileError::Conflict)?;Err(FileError::Conflict)}
                    Err(error)=>{if let Some(refusal)=native_refusal(error){self.store.reject_native_refusal(admitted,refusal)?;Err(refusal)}else{Err(FileError::EffectUncertain)}}
                }
            })))?;
        }
        let intent = self.store.prepare(&plan.intent()?)?;
        if intent.receipt.is_some() {
            return Ok(());
        }
        if intent.state != LocalFileEffectState::Prepared || intent.accepted_sequence.is_some() {
            return Err(FileError::EffectUncertain);
        }
        self.with_ordered_file_effect(actor,&intent,|admitted|self.store.with_effect_transaction(|tx|{
            root_lock(tx,&plan.root.root_id)?;
            self.check_cache_root(actor,plan)?;
            let complete:bool=tx.query_one("SELECT NOT EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND phase<>'source_purged')",&[&plan.actor,&plan.operation]).map_err(db)?.get(0);
            if !complete{return Err(FileError::EffectUncertain)}
            let receipt=LocalFileEffectReceipt{operation_id:admitted.operation_id.clone(),state:LocalFileEffectState::Applied,accepted_sequence:admitted.accepted_sequence,failure:None,entry:None,recycle_id:None};
            self.store.start_effect(admitted,&json!({"cache_retired":true,"manifest_digest":plan.digest()?}))?;
            if tx.execute("UPDATE yichen_local_files.staging SET preparation_completed=true,lifecycle_revision=lifecycle_revision+1 WHERE actor_binding=$1 AND staging_id=$2 AND retirement_effect_id=$3 AND retirement_intent_json=$4 AND preparation_state='retired' AND NOT preparation_completed",&[&plan.actor,&plan.staging,&plan.operation,&plan.payload()]).map_err(db)?!=1{return Err(FileError::EffectUncertain)}
            PostgresLocalFileStore::finish(tx,admitted,&receipt,&json!({"cache_retired":true,"manifest_digest":plan.digest()?}))?;
            Ok(receipt)
        }))?;
        Ok(())
    }
}
