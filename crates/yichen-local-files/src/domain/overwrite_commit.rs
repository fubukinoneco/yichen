use super::*;
use crate::native_backend::Overwrite;
use yichen_file_native::{OverwriteInfo, OverwritePhase as P, OverwriteStep as S};

fn digest(value: &str) -> Result<[u8; 32], FileError> {
    validate_transfer_sha256(value).map_err(|_| FileError::InvalidRequest)?;
    let mut bytes = [0; 32];
    for (slot, chunk) in bytes.iter_mut().zip(value.as_bytes().chunks_exact(2)) {
        let text = std::str::from_utf8(chunk).map_err(|_| FileError::InvalidRequest)?;
        *slot = u8::from_str_radix(text, 16).map_err(|_| FileError::InvalidRequest)?;
    }
    Ok(bytes)
}
fn evidence(binding: &StagingBinding, sha256: &str, info: OverwriteInfo) -> serde_json::Value {
    serde_json::json!({"version":1,"original":selected_overwrite::overwrite_proof(&binding.destination).ok().map(|(snapshot,_)|snapshot),
        "stage_identity":binding.stage_identity,"sha256":sha256,"total_bytes":binding.total_bytes,
        "actual":StoredSnapshot::from(info.target),"backup":info.backup.map(StoredSnapshot::from),
        "phase":format!("{:?}",info.phase),"offset":info.offset,"write_started":info.write_started})
}
fn progress(intent: &StoredIntent) -> LocalFileEffectReceipt {
    LocalFileEffectReceipt { operation_id: intent.operation_id.clone(), state: LocalFileEffectState::EffectStarted,
        accepted_sequence: intent.accepted_sequence, failure: None, entry: None, recycle_id: None }
}
fn terminal(intent: &StoredIntent, state: LocalFileEffectState, error: Option<FileError>) -> LocalFileEffectReceipt {
    LocalFileEffectReceipt { state, failure: error.map(crate::storage::error_failure), ..progress(intent) }
}
fn next(phase: P) -> Option<S> {
    Some(match phase {
        P::BackupCopy => S::BackupCopy, P::BackupSync => S::BackupSync, P::BackupVerify => S::BackupVerify,
        P::Ready | P::Write => S::Write, P::Eof => S::Eof, P::Sync => S::Sync, P::Verify => S::Verify,
        P::RestoreCopy => S::RestoreCopy, P::RestoreEof => S::RestoreEof,
        P::RestoreSync => S::RestoreSync, P::RestoreVerify => S::RestoreVerify,
        P::Applied | P::Restored => return None,
    })
}

impl LocalFileTransferSink {
    fn qualify_overwrite_phase(&self, descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext, guard: &dyn AuthorizationGuard)
        -> Result<Vec<(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)>, FileError> {
        // All current time/qualification is captured after the previous RPC or
        // FIFO wait, not carried from request intake. Never call the guard from
        // inside an A1 callback: it can acquire the same authority again.
        guard.authorize(context, descriptor, AuthorizationPoint::Commit).map_err(file_error_from_core)?;
        self.check_context(context)?;
        self.check_source(descriptor, AuthorizationPoint::Commit)?;
        self.manager.check_actor(&self.actor)?;
        if let Some(destination) = self.binding.destination.selected() {
            if !self.receiving_download || !self.actor.is_local_owner()
                || self.binding.preparation_source.is_none() || self.binding.upload_preparation.is_some()
                || destination.target.is_none() { return Err(FileError::Denied); }
            self.manager.check_selected_destination_held(&self.actor, destination,
                self.selected_destination.as_ref().ok_or(FileError::StorageIntegrity)?, Some(&self.binding.name))?;
            return Ok(Vec::new());
        }
        let bound = self.binding.bound()?;
        let root = self.manager.root(&bound.root.root_id)?;
        if root.security_generation != bound.root.security_generation || root.identity != bound.root.identity {
            return Err(FileError::StaleReference);
        }
        self.manager.check_published(&self.actor, &root)?;
        self.manager.check_directory_bindings(&self.actor, bound.target.as_ref().ok_or(FileError::Conflict)?)?;
        let target = self.manager.target(&root, bound.target.as_ref().ok_or(FileError::Conflict)?);
        let stamp = self.manager.authorization.authorize(&self.actor, &target, ServerFileAction::ModifyExisting)?;
        Ok(vec![(target, ServerFileAction::ModifyExisting, stamp)])
    }

    fn current_overwrite_parent(&self) -> Result<NativeDirectory, FileError> {
        if let Some(destination) = self.binding.destination.selected() {
            let held = self.selected_destination.as_ref().ok_or(FileError::StorageIntegrity)?;
            self.manager.check_selected_destination_held(&self.actor, destination, held, Some(&self.binding.name))?;
            return Ok(held.parent.clone());
        }
        let bound = self.binding.bound()?;
        let root = self.manager.root(&bound.root.root_id)?;
        if root.security_generation != bound.root.security_generation || root.identity != bound.root.identity {
            return Err(FileError::StaleReference);
        }
        self.manager.check_published(&self.actor, &root)?;
        let (parent, _) = self.manager.open_directory_checked(&self.actor, &root, &bound.parent,
            None, false, DirectoryChecks::OverwritePath, None)?;
        // Re-read the slot exclusions after reopening the parent; recycled
        // item rows have no names and need no identity lookup here.
        LocalFileManager::assert_public_name(&self.manager.private_exclusions_with_move(None, Some(&[]))?, parent.snapshot()?.into(),
            &self.binding.name.encode_utf16().collect::<Vec<_>>())?;
        Ok(parent)
    }

    pub(super) fn commit_overwrite(&mut self, descriptor: &UnifiedTransferDescriptor, sha256: &str,
        context: &AuthenticatedTransferContext, guard: &dyn AuthorizationGuard, intent: &StoredIntent)
        -> Result<TransferCommitReceipt, FileError> {
        let manager = self.manager.clone();
        let actor = self.actor.clone();
        let binding = self.binding.clone();
        selected_overwrite::validate_download_destination(&binding.destination, &binding.name)?;
        let (expected, original_sha256) = selected_overwrite::overwrite_proof(&binding.destination)?;
        let original_hash = digest(original_sha256)?;
        let new_hash = digest(sha256)?;
        let stage = self.file.snapshot()?;
        if stage.length != binding.total_bytes || StoredIdentity::from(stage.identity) != binding.stage_identity {
            return Err(FileError::Conflict);
        }
        let result = manager.with_ordered_file_effect(&actor, intent, |admitted| {
            let checks = self.qualify_overwrite_phase(descriptor, context, guard)?;
            let mut cap = None;
            let mut reserved = false;
            let began = manager.authorization.fenced_effect(&actor, &checks, &mut || {
                // Only acquisition holds this short host metadata lock. The
                // original FIFO turn, not this mutex/transaction, spans bytes.
                manager.store.with_effect_transaction(|tx| {
                    if let Some(destination) = binding.destination.selected() {
                        let held = self.selected_destination.as_ref().ok_or(FileError::StorageIntegrity)?;
                        if let crate::private_control::PrivateControlLocation::BoundRoot { root_id, .. } = &held.reservation.location {
                            root_lock(tx, root_id)?;
                        }
                        let _effect = manager.effect.lock().map_err(|_| FileError::Unavailable)?;
                        manager.check_selected_overwrite_target(&actor, destination, held)?;
                        manager.store.require_live_receiver(&self.staging_id, &binding.owner_binding)?;
                        let target = destination.target.as_ref().ok_or(FileError::Conflict)?;
                        let backup_name = format!("overwrite-{}", token()?);
                        let backup = serde_json::json!({"version":1,"selected_destination":destination,
                            "private_identity":StoredIdentity::from(held.private.snapshot()?.identity),
                            "name_utf16":backup_name.encode_utf16().collect::<Vec<_>>(),"bytes":expected.length});
                        manager.store.reserve_selected_overwrite(admitted, &expected,
                            &serde_json::to_value(destination).map_err(|_| FileError::StorageIntegrity)?, &backup)?;
                        reserved = true;
                        manager.store.start_effect(admitted, &serde_json::json!({"overwrite":backup,"original":expected}))?;
                        cap = Some(held.private.begin_overwrite(&held.parent, &self.file,
                            &OsString::from_wide(&target.name_utf16), expected.into(), original_hash,
                            stage, new_hash, &backup_name, expected.length)?);
                        return Ok(progress(admitted));
                    }
                    let bound = binding.bound()?;
                    root_lock(tx, &bound.root.root_id)?;
                    let _effect = manager.effect.lock().map_err(|_| FileError::Unavailable)?;
                    let root = PostgresLocalFileStore::load_root(tx, &bound.root.root_id)?;
                    if root.security_generation != bound.root.security_generation || root.identity != bound.root.identity {
                        return Err(FileError::StaleReference);
                    }
                    let parent = self.current_overwrite_parent()?;
                    let private = manager.open_private(&root)?;
                    let entry = bound.target.as_ref().ok_or(FileError::Conflict)?;
                    let component = entry.path.last().ok_or(FileError::Conflict)?;
                    let key = publications::physical_key(component).ok_or(FileError::Unavailable)?;
                    let backup_name = format!("overwrite-{}", token()?);
                    let backup = serde_json::json!({"version":1,"root":root.root_id,
                        "root_generation":root.security_generation,"private_identity":StoredIdentity::from(private.snapshot()?.identity),
                        "name_utf16":backup_name.encode_utf16().collect::<Vec<_>>(),"bytes":expected.length});
                    manager.store.reserve_overwrite(admitted, &root, &key, expected,
                        &serde_json::to_value(entry).map_err(|_| FileError::StorageIntegrity)?, &backup)?;
                    reserved = true;
                    manager.store.start_effect(admitted, &serde_json::json!({"overwrite":backup,"original":expected}))?;
                    cap = Some(private.begin_overwrite(&parent, &self.file, &OsString::from_wide(&component.name),
                        expected.into(), original_hash, stage, new_hash, &backup_name, expected.length)?);
                    Ok(progress(admitted))
                })
            });
            let mut cap = match cap {
                Some(cap) => cap,
                None => {
                    if reserved {
                        if let Err(error) = began {
                            // A returned refusal before an overwrite capability
                            // exists cannot have changed original content.
                            if !matches!(error, FileError::EffectUncertain | FileError::IntakeUncertain | FileError::StorageUnavailable) {
                                let receipt = terminal(admitted, LocalFileEffectState::Rejected, Some(error));
                                manager.store.overwrite_terminal(admitted, &receipt, &serde_json::json!({"original":expected,"write_started":false}))?;
                                manager.store.retire_overwrite_reservation(admitted)?;
                            }
                            return Err(error);
                        }
                    }
                    return Err(began.err().unwrap_or(FileError::EffectUncertain));
                }
            };
            // A metadata ACK or post-fence failure with a still held capability
            // can only reject safely when this actual cap proves zero writes.
            if let Err(error) = began {
                return self.overwrite_failed(admitted, &mut cap, sha256, error);
            }
            loop {
                let info = cap.info().map_err(|_| FileError::EffectUncertain)?;
                if info.phase == P::Applied {
                    // The final verification/receipt is committed in the same
                    // current A1 phase below, never by this unfenced branch.
                    return Err(FileError::EffectUncertain);
                }
                let step = next(info.phase).ok_or(FileError::EffectUncertain)?;
                let qualified = self.qualify_overwrite_phase(descriptor, context, guard);
                let phase_result = match qualified {
                    Err(error) => Err(error),
                    Ok(checks) => manager.authorization.fenced_effect(&actor,
                        &checks, &mut || {
                            self.current_overwrite_parent()?;
                            if info.phase == P::Ready {
                                manager.store.overwrite_checkpoint(admitted, "backup_verified", &evidence(&binding, sha256, info), false)?;
                            }
                            if matches!(info.phase, P::Ready | P::Write | P::Eof | P::Sync | P::Verify) {
                                manager.store.overwrite_checkpoint(admitted, "write_started", &evidence(&binding, sha256, info), true)?;
                            }
                            let after = cap.step(step, &mut self.file)?;
                            if after.phase == P::Applied {
                                let receipt = terminal(admitted, LocalFileEffectState::Applied, None);
                                manager.store.overwrite_terminal(admitted, &receipt, &evidence(&binding, sha256, after))?;
                                Ok(receipt)
                            } else { Ok(progress(admitted)) }
                        }),
                };
                match phase_result {
                    Ok(receipt) if receipt.state == LocalFileEffectState::Applied => {
                        // Cleanup cannot erase a successful original receipt.
                        if cap.retire_backup().is_ok() { let _ = manager.store.retire_overwrite_reservation(admitted); }
                        return Ok(receipt);
                    }
                    Ok(_) => {}
                    Err(error) => return self.overwrite_failed(admitted, &mut cap, sha256, error),
                }
            }
        })?;
        if result.state != LocalFileEffectState::Applied { return Err(FileError::Conflict); }
        let stored = manager.store.load(&actor.task_owner(), &intent.operation_id)?.ok_or(FileError::EffectUncertain)?;
        let receipt = self.transfer_receipt(descriptor, context, sha256, &stored)?;
        let actual: StoredSnapshot = serde_json::from_value(manager.store.evidence(&actor.task_owner(), &intent.operation_id)?
            .get("actual").cloned().ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)?;
        if let SinkDestination::BoundRoot(bound) = binding.destination {
            let mut entry = bound.target.ok_or(FileError::Conflict)?;
            entry.snapshot = actual;
            self.published_entry = Some(entry);
        }
        Ok(receipt)
    }

    fn overwrite_failed(&mut self, intent: &StoredIntent, cap: &mut Overwrite,
        sha256: &str, error: FileError) -> Result<LocalFileEffectReceipt, FileError> {
        let info = cap.info().map_err(|_| FileError::EffectUncertain)?;
        if info.phase == P::Applied {
            // Native completion + receipt loss is unknown, not authority to
            // undo a possibly committed successful original operation.
            return Err(FileError::EffectUncertain);
        }
        if !info.write_started {
            let receipt = terminal(intent, LocalFileEffectState::Rejected, Some(error));
            self.manager.store.overwrite_terminal(intent, &receipt, &evidence(&self.binding, sha256, info))?;
            if cap.retire_backup().is_ok() { let _ = self.manager.store.retire_overwrite_reservation(intent); }
            return Err(error);
        }
        // This is compensation by the original exclusive capability, not a new
        // actor permission. Do not re-enter A1 after revocation or reopen a path.
        let _ = self.manager.store.overwrite_checkpoint(intent, "restore_started", &evidence(&self.binding, sha256, info), true);
        let mut info = cap.step(S::StartRestore, &mut self.file).map_err(|_| FileError::EffectUncertain)?;
        while info.phase != P::Restored {
            info = cap.step(next(info.phase).ok_or(FileError::EffectUncertain)?, &mut self.file)
                .map_err(|_| FileError::EffectUncertain)?;
        }
        let receipt = terminal(intent, LocalFileEffectState::Restored, Some(error));
        self.manager.store.overwrite_terminal(intent, &receipt, &evidence(&self.binding, sha256, info))?;
        if cap.retire_backup().is_ok() { let _ = self.manager.store.retire_overwrite_reservation(intent); }
        Err(error)
    }
}
