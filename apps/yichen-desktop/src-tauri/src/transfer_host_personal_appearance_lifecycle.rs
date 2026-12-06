//! Only technical activity lives here. The original canonical journal owns
//! progress, continuous-loss timestamps, five-day expiry and retirement facts.
use super::*;
use std::sync::atomic::{AtomicBool,Ordering};

pub(super) struct PersonalTaskActivity {
    descriptor:UnifiedTransferDescriptor,
    context:Mutex<AuthenticatedTransferContext>,
    pub(super) ranges:Arc<activity::TaskRangeCounter>,
    release_requested:AtomicBool,
}

impl PersonalAppearanceTransferService {
    pub(super) fn activity_by_id(&self,id:&str)->Result<Arc<PersonalTaskActivity>,CoreError>{
        self.activity.lock().map_err(|_|CoreError::StorageUnavailable)?.get(id).cloned().ok_or(CoreError::SourceUnavailable)
    }
    pub(super) fn activity(&self,identity:&UnifiedTransferIdentity)->Result<Arc<PersonalTaskActivity>,CoreError>{
        let entry=self.activity_by_id(&identity.transfer_id)?;
        if entry.descriptor.identity!=*identity{return Err(CoreError::Conflict);}Ok(entry)
    }
    pub(super) fn bind_activity(&self,task:&CanonicalTransferTask,context:&AuthenticatedTransferContext)->Result<(),CoreError>{
        self.binding(task)?;
        let entry={
            let mut entries=self.activity.lock().map_err(|_|CoreError::StorageUnavailable)?;
            if let Some(entry)=entries.get(&task.descriptor.identity.transfer_id){entry.clone()}else{
                if entries.len()>=TASK_LIMIT{return Err(CoreError::LimitExceeded);}
                let entry=Arc::new(PersonalTaskActivity {descriptor:task.descriptor.clone(),context:Mutex::new(context.clone()),
                    ranges:Arc::new(activity::TaskRangeCounter::for_context(context,&self.maintenance)),release_requested:AtomicBool::new(false)});
                entries.insert(task.descriptor.identity.transfer_id.clone(),entry.clone());entry
            }
        };
        if entry.descriptor!=task.descriptor{return Err(CoreError::Conflict);}
        if *entry.context.lock().map_err(|_|CoreError::StorageUnavailable)?==*context{return Ok(());}
        self.consume_observed_loss(&task.descriptor.identity,unix_ms())?;
        let mut idle=entry.ranges.try_idle()?.ok_or(CoreError::Conflict)?;
        let mut original=entry.context.lock().map_err(|_|CoreError::StorageUnavailable)?;
        idle.bind_context(context)?;*original=context.clone();Ok(())
    }
    pub(super) fn release_activity(&self,identity:&UnifiedTransferIdentity){
        if let Ok(entry)=self.activity(identity){entry.release_requested.store(true,Ordering::Release);self.maintenance.note_returned_io();}
    }
    pub(super) fn consume_observed_loss(&self,identity:&UnifiedTransferIdentity,now:u64)->Result<(),CoreError>{
        let entry=match self.activity(identity){Ok(entry)=>entry,Err(CoreError::SourceUnavailable)=>return Ok(()),Err(error)=>return Err(error)};
        let Some(mut idle)=entry.ranges.try_idle()? else{return Ok(());};
        let Some(loss)=idle.pending_loss().cloned() else{return Ok(());};
        let context=entry.context.lock().map_err(|_|CoreError::StorageUnavailable)?;
        let current=self.journal.canonical_task(identity)?.ok_or(CoreError::Conflict)?;
        self.binding(&current)?;
        if *context!=loss.context||current.actor!=loss.context.actor||current.descriptor!=loss.descriptor
            ||current.receiver_acceptance.is_some()||current.receipt.is_some()||current.terminal_reason.is_some()
            ||!matches!(current.progress.state,UnifiedTransferState::Admitted|UnifiedTransferState::Transferring|UnifiedTransferState::Disconnected){
            idle.discard_loss(loss.event_sequence);return Ok(());
        }
        match idle.consume_loss_after(&loss,||self.journal.disconnect_canonical_task_after_range(identity,&loss.context,
            current.revision,loss.observed_at_unix_ms,now)){
            Ok(_)=>Ok(()),Err(CoreError::Conflict)=>Ok(()),Err(error)=>Err(error),
        }
    }
    fn local_worker_lease(&self,identity:&UnifiedTransferIdentity)->Result<CanonicalTransferWorkerLease,CoreError>{
        self.check_scope()?;
        let client=self.app.state::<DesktopPostgresState>().connect_local_conversation_owner_for_scope(&self.scope)
            .map_err(|_|CoreError::StorageUnavailable)?;
        CanonicalTransferWorkerLease::try_acquire(client,identity)?.ok_or(CoreError::Conflict)
    }
    pub(in crate::interconnect_runtime::transfer_host_runtime) fn maintenance_due(&self,now:u64)->bool{
        self.maintenance.due_kind(now).is_some()
    }
    pub(in crate::interconnect_runtime::transfer_host_runtime) fn maintain_connections(&self,now:u64)->Result<(),CoreError>{
        self.check_scope()?;
        let Some(turn)=self.maintenance.begin(now)? else{return Ok(());};
        let entries=self.activity.lock().map_err(|_|CoreError::StorageUnavailable)?.iter().map(|(id,entry)|(id.clone(),entry.clone()))
            .collect::<Vec<_>>();
        let pending=entries.into_iter().filter(|(_,entry)|entry.release_requested.load(Ordering::Acquire)||entry.ranges.has_pending_loss()).collect::<Vec<_>>();
        let split=turn.release_after.as_deref().map_or(0,|after|pending.partition_point(|(id,_)|id.as_str()<=after));
        let page=pending[split..].iter().chain(pending[..split].iter()).take(4).cloned().collect::<Vec<_>>();
        let after=page.last().map(|(id,_)|id.clone()).or_else(||turn.release_after.clone());
        let mut first_error=None;
        for (_,entry) in &page{
            if let Err(error)=self.consume_observed_loss(&entry.descriptor.identity,now){first_error.get_or_insert(error);}
            if entry.release_requested.load(Ordering::Acquire){
                let Some(mut idle)=entry.ranges.try_idle()? else{continue;};
                let current=self.journal.canonical_task(&entry.descriptor.identity)?.ok_or(CoreError::Conflict)?;
                self.binding(&current)?;
                if terminal(current.progress.state)||current.receiver_acceptance.is_some(){
                    idle.retire();
                    self.activity.lock().map_err(|_|CoreError::StorageUnavailable)?.remove(&entry.descriptor.identity.transfer_id);
                }
            }
        }
        let limit=lifecycle::MAINTENANCE_PAGE-page.len() as u32;
        let candidates=if turn.connections_due {
            self.journal.personal_appearance_connection_candidates(&self.host,turn.after,limit)?
        }else{Vec::new()};
        for task in &candidates{
            if !task.interruption_expired_at(now)&&!retirement::retirement_pending(task){continue;}
            if let Err(error)=self.expire_original(task,now) {if error!=CoreError::Conflict{first_error.get_or_insert(error);}}
        }
        let pending=self.activity.lock().map_err(|_|CoreError::StorageUnavailable)?.values().any(|entry|
            entry.release_requested.load(Ordering::Acquire)||entry.ranges.has_pending_loss());
        turn.finish(&candidates,if turn.connections_due {limit}else{0},after,pending)?;
        first_error.map_or(Ok(()),Err)
    }
    fn expire_original(&self,expected:&CanonicalTransferTask,now:u64)->Result<(),CoreError>{
        self.binding(expected)?;
        let mut lease=self.local_worker_lease(&expected.descriptor.identity)?;
        lease.check_connection()?;
        let entry=match self.activity(&expected.descriptor.identity){Ok(entry)=>Some(entry),Err(CoreError::SourceUnavailable)=>None,Err(error)=>return Err(error)};
        let mut idle=entry.as_ref().map(|entry|entry.ranges.try_idle()?.ok_or(CoreError::Conflict)).transpose()?;
        if let Some(idle)=&idle {idle.require_no_pending_loss()?;}
        let identity=self.app.state::<DesktopIdentityState>();
        let _native=identity.enter_interconnect_commit(&self.scope).map_err(|_|CoreError::Revoked)?;
        let current=self.journal.canonical_task(&expected.descriptor.identity)?.ok_or(CoreError::Conflict)?;
        self.binding(&current)?;
        if current.revision!=expected.revision||current.descriptor!=expected.descriptor||current.actor!=expected.actor
            ||current.staging_id!=expected.staging_id||current.request_sha256!=expected.request_sha256{return Err(CoreError::Conflict);}
        let expired=if retirement::retirement_pending(&current){current}else{
            self.journal.expire_disconnected_canonical_task(&current.descriptor.identity,&current.actor,current.revision,now)?};
        if !retirement::retirement_pending(&expired){return Err(CoreError::InvalidState);}
        if let Some(idle)=&mut idle {idle.retire();}
        lease.check_connection()?;
        if expired.descriptor.direction==TransferDirection::Upload{
            let evidence=crate::pixel_ai_appearance_cache::AppearanceExpiredTaskEvidence::from_trusted_expired_task(&expired)?;
            self.cache.retire_expired_appearance_upload(&evidence,&self.scope.native.device_id,&self.scope.native.personal_workspace_id,now)?;
        }
        lease.check_connection()?;
        self.journal.mark_canonical_cache_retired(&expired.descriptor.identity,expired.revision,now)?;
        self.activity.lock().map_err(|_|CoreError::StorageUnavailable)?.remove(&expired.descriptor.identity.transfer_id);
        Ok(())
    }
}
