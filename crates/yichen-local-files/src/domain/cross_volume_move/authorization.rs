//! Immutable original-manifest binding for one held canonical runner. It
//! avoids reloading a whole directory manifest at every byte quantum, while
//! current scope, task state and both A1 targets are still checked each time.
use super::*;

enum OriginalPlan {
    File(CrossVolumeMovePlan),
    Directory(directory::DirectoryMovePlan),
}
pub struct LocalFileMoveAuthorization {
    original: OriginalPlan,
    context: AuthenticatedTransferContext,
}

impl LocalFileMoveAuthorization {
    pub(super) fn destination_root(&self) -> &RootBinding {
        match &self.original {
            OriginalPlan::File(plan) => &plan.destination_root,
            OriginalPlan::Directory(plan) => directory::destination_root(plan),
        }
    }
}

fn check_bound_context(
    original: &AuthenticatedTransferContext,
    current: &AuthenticatedTransferContext,
) -> Result<(), FileError> {
    if original != current {
        return Err(FileError::Denied);
    }
    Ok(())
}

impl LocalFileManager {
    pub fn capture_cross_volume_move_authorization(
        &self,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<LocalFileMoveAuthorization, FileError> {
        self.check_transfer_context(actor, context)?;
        let operation = &descriptor.identity.idempotency_key;
        let original = if directory::is_operation(self, actor, operation)? {
            let (_, plan) = self.store.tree_move_plan(&actor.task_owner(), operation)?;
            directory::check_bound_identity(self, actor, &plan, descriptor, context)?;
            self.store.tree_prepared_link(&plan)?;
            OriginalPlan::Directory(plan)
        } else {
            let (_, plan) = self
                .store
                .cross_volume_plan(&actor.task_owner(), operation)?;
            self.check_move_descriptor_identity(actor, &plan, descriptor, context)?;
            self.store.cross_volume_prepared_link(&plan)?;
            OriginalPlan::File(plan)
        };
        Ok(LocalFileMoveAuthorization {
            original,
            context: context.clone(),
        })
    }

    pub fn authorize_bound_cross_volume_move(
        &self,
        actor: &TrustedFileActor,
        binding: &LocalFileMoveAuthorization,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
        task: Option<&yichen_transfer::CanonicalTransferTask>,
        point: AuthorizationPoint,
    ) -> Result<(), FileError> {
        check_bound_context(&binding.context, context)?;
        match &binding.original {
            OriginalPlan::Directory(plan) => {
                directory::authorize_bound(self, actor, plan, descriptor, context, task, point)
            }
            OriginalPlan::File(plan) => {
                self.check_move_descriptor_identity(actor, plan, descriptor, context)?;
                if let Some(task) = task {
                    check_task(
                        actor,
                        context,
                        task,
                        &plan.descriptor,
                        &plan.request_digest,
                        &plan.staging_id,
                    )?;
                } else if point != AuthorizationPoint::Enqueue {
                    return Err(FileError::StorageIntegrity);
                }
                if point != AuthorizationPoint::RecoverReceipt {
                    self.check_cross_volume_move(actor, plan)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_runner_context_cannot_switch_actor_device_source_or_connection() {
        let original = AuthenticatedTransferContext {
            source_id: "workspace".into(),
            actor: TransferActor::ServerMember {
                member_id: "owner".into(),
                device_id: "device".into(),
            },
            session_binding: "captured".into(),
            connection_epoch: 1,
        };
        assert_eq!(check_bound_context(&original, &original), Ok(()));
        for change in 0..5 {
            let mut current = original.clone();
            match change {
                0 => current.source_id = "other-source".into(),
                1 => current.session_binding = "other-session".into(),
                2 => current.connection_epoch += 1,
                3 => {
                    current.actor = TransferActor::LocalCaller {
                        caller_id: "owner".into(),
                        device_id: "device".into(),
                    }
                }
                _ => {
                    current.actor = TransferActor::ServerMember {
                        member_id: "owner".into(),
                        device_id: "other-device".into(),
                    }
                }
            }
            assert_eq!(
                check_bound_context(&original, &current),
                Err(FileError::Denied),
                "change {change}"
            );
        }
    }
}

pub(super) fn check_task(
    actor: &TrustedFileActor,
    context: &AuthenticatedTransferContext,
    task: &yichen_transfer::CanonicalTransferTask,
    descriptor: &UnifiedTransferDescriptor,
    request_digest: &str,
    staging_id: &str,
) -> Result<(), FileError> {
    let visibility = if actor.is_local_owner() {
        yichen_transfer::TaskVisibility::Private
    } else {
        yichen_transfer::TaskVisibility::Shared
    };
    if task.descriptor != *descriptor
        || task.actor != context.actor
        || task.visibility != visibility
        || task.purpose.is_some()
        || task.request_sha256 != request_digest
        || task.staging_id != staging_id
        || task.accepted_sequence == 0
        || task.receiver_intent.is_some()
        || task.receiver_acceptance.is_some()
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}
