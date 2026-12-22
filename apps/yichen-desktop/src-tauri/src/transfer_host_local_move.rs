//! Host-executed LocalCopy for a captured owner or authenticated A1 member.
//! Journal, registry, scheduler and worker tail are the original host services.
use super::*;
use yichen_local_files::{
    LocalFileMoveAdmission, LocalFileMoveResult, LocalFileMoveTransferSink,
    LocalFileMoveTransferSource,
};

pub(crate) struct OwnerLocalCopyRuntime {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    domain: CapturedLocalFileDomain,
    context: AuthenticatedTransferContext,
    journal: Arc<PostgresTransferStore>,
    storage_generation: WorkspaceStorageGeneration,
    scheduler: SharedTransferScheduler,
    tasks: Arc<intake::HostTaskRegistry>,
    maintenance: Arc<lifecycle::MaintenanceState>,
}

pub(super) struct OwnerLocalCopyIo {
    session: PersistedTransferSession,
    source: LocalFileMoveTransferSource,
    sink: LocalFileMoveTransferSink,
}

struct OwnerGuard {
    runtime: Weak<OwnerLocalCopyRuntime>,
    descriptor: UnifiedTransferDescriptor,
    lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
    authorization: yichen_local_files::LocalFileMoveAuthorization,
}

pub(super) fn source_key(
    scope: &AuthenticatedInterconnectScope,
    context: &AuthenticatedTransferContext,
) -> Result<String, CoreError> {
    fingerprint(&(
        "native-file-move",
        scope.epoch.as_str(),
        scope.profile.workspace_database_key(),
        context,
    ))
}

#[path = "transfer_host_local_move/control.rs"]
mod control;
#[path = "transfer_host_local_move/execution.rs"]
mod execution;
#[path = "transfer_host_local_move/feedback.rs"]
mod feedback;
#[path = "transfer_host_local_move/submission.rs"]
mod submission;

impl OwnerLocalCopyRuntime {
    pub(super) fn new(
        app: &AppHandle,
        scope: AuthenticatedInterconnectScope,
        domain: CapturedLocalFileDomain,
        context: AuthenticatedTransferContext,
        scheduler: SharedTransferScheduler,
        (journal, storage_generation): (Arc<PostgresTransferStore>, WorkspaceStorageGeneration),
    ) -> Result<Arc<Self>, CoreError> {
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)
            .map_err(|_| CoreError::Revoked)?;
        domain.validate_current_scope().map_err(file_error)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if domain.actor.is_local_owner()
            != matches!(context.actor, TransferActor::LocalCaller { .. })
        {
            return Err(CoreError::AuthorizationDenied);
        }
        let runtime = Arc::new(Self {
            app: app.clone(),
            scope,
            domain,
            context,
            journal,
            storage_generation,
            scheduler,
            tasks: Arc::new(intake::HostTaskRegistry::default()),
            maintenance: Arc::new(lifecycle::MaintenanceState::default()),
        });
        runtime.check_scope()?;
        Ok(runtime)
    }

    pub(super) fn check_scope(&self) -> Result<(), CoreError> {
        self.app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(&self.scope)
            .map_err(|_| CoreError::Revoked)?;
        if !self.storage_generation.is_current() { return Err(CoreError::StorageUnavailable); }
        self.domain.validate_current_scope().map_err(file_error)
    }

    fn register_work(&self) -> Result<RegisteredSourceWork, CoreError> {
        self.app
            .state::<DesktopInterconnectState>()
            .register_owned_source_work()
            .map_err(|code| {
                if code == "interconnect.runtime_stopped" {
                    CoreError::Revoked
                } else {
                    CoreError::StorageUnavailable
                }
            })
    }

    fn worker_lease(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<CanonicalTransferWorkerLease>, CoreError> {
        self.check_scope()?;
        let (client, unused) = self
            .app
            .state::<DesktopPostgresState>()
            .connect_local_file_owner_clients_for_scope(&self.scope)
            .map_err(|_| CoreError::StorageUnavailable)?;
        drop(unused);
        let lease = CanonicalTransferWorkerLease::try_acquire(client, identity)?;
        self.check_scope()?;
        Ok(lease)
    }

    fn task(&self, identity: &UnifiedTransferIdentity) -> Result<CanonicalTransferTask, CoreError> {
        self.check_scope()?;
        let task = self
            .journal
            .canonical_task(identity)?
            .ok_or(CoreError::Conflict)?;
        if task.actor != self.context.actor
            || task.visibility != self.visibility()
            || identity.source_id != self.context.source_id
        {
            return Err(CoreError::AuthorizationDenied);
        }
        self.domain
            .manager
            .validate_cross_volume_file_move_task(&self.domain.actor, &self.context, &task)
            .map_err(file_error)?;
        self.check_scope()?;
        Ok(task)
    }

    fn visibility(&self) -> TaskVisibility {
        if self.domain.actor.is_local_owner() {
            TaskVisibility::Private
        } else {
            TaskVisibility::Shared
        }
    }

    fn reap_terminal_handles(&self) -> Result<(), CoreError> {
        for (key, handle) in self.tasks.snapshot()? {
            let identity = match handle.try_lock() {
                Ok(hosted) if !hosted.finish_running => hosted.identity.clone(),
                _ => continue,
            };
            let Some(task) = self.journal.canonical_task(&identity)? else {
                continue;
            };
            if !terminal(task.progress.state) || !handle.ranges.is_retired()? {
                if terminal(task.progress.state)
                    && let Some(mut idle) = handle.ranges.try_idle()?
                {
                    idle.retire();
                } else {
                    continue;
                }
            }
            self.tasks.remove_if_idle(&key, &handle)?;
        }
        Ok(())
    }
}

impl AuthorizationGuard for OwnerGuard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        self.lease
            .lock()
            .map_err(|_| CoreError::EffectUncertain)?
            .check_original_identity(&descriptor.identity)?;
        let runtime = self.runtime.upgrade().ok_or(CoreError::Revoked)?;
        runtime.check_scope()?;
        if runtime.context != *context || self.descriptor != *descriptor {
            return Err(CoreError::Conflict);
        }
        // Stop rejects new RegisteredSourceWork. The original registry token
        // survives this accepted runner through its actual join, as in the
        // shared host. Current scope, task cancellation and authority remain
        // mandatory at every quantum and native commit phase.
        let task = runtime.journal.canonical_task(&descriptor.identity)?;
        if let Some(task) = &task {
            if point != AuthorizationPoint::RecoverReceipt {
                if unix_ms() >= task.expires_at_unix_ms {
                    return Err(CoreError::Expired);
                }
                if terminal(task.progress.state)
                    || task.progress.state == UnifiedTransferState::EffectUncertain
                    || matches!(
                        task.progress.state,
                        UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
                    ) && point != AuthorizationPoint::Resume
                    || task.progress.state == UnifiedTransferState::Committing
                        && point != AuthorizationPoint::Commit
                {
                    return Err(CoreError::InvalidState);
                }
            }
        } else if point != AuthorizationPoint::Enqueue {
            return Err(CoreError::Conflict);
        }
        runtime
            .domain
            .manager
            .authorize_bound_cross_volume_move(
                &runtime.domain.actor,
                &self.authorization,
                descriptor,
                context,
                task.as_ref(),
                point,
            )
            .map_err(file_error)?;
        runtime.check_scope()
    }
}

pub(super) fn owner_context(
    scope: &AuthenticatedInterconnectScope,
) -> Result<AuthenticatedTransferContext, CoreError> {
    let epoch = sha2::Sha256::digest(scope.epoch.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&epoch[..8]);
    let context = AuthenticatedTransferContext {
        source_id: scope.native.personal_workspace_id.clone(),
        actor: TransferActor::LocalCaller {
            caller_id: scope.native.owner_person_id.clone(),
            device_id: scope.native.device_id.clone(),
        },
        session_binding: scope.epoch.clone(),
        connection_epoch: u64::from_be_bytes(bytes).max(1),
    };
    context.validate().map_err(|_| CoreError::InvalidContract)?;
    Ok(context)
}

fn mutation_display_name(request: &LocalFileMutationRequest) -> Option<&str> {
    match &request.mutation {
        LocalFileMutation::MoveRename { name, .. } => Some(name),
        _ => None,
    }
}

fn byte_resume_state(state: UnifiedTransferState) -> bool {
    matches!(
        state,
        UnifiedTransferState::Queued
            | UnifiedTransferState::Admitted
            | UnifiedTransferState::Transferring
            | UnifiedTransferState::Verifying
            | UnifiedTransferState::Paused
            | UnifiedTransferState::Disconnected
    )
}

fn idle_disconnect_state(state: UnifiedTransferState) -> bool {
    matches!(
        state,
        UnifiedTransferState::Queued
            | UnifiedTransferState::Admitted
            | UnifiedTransferState::Transferring
    )
}

pub(crate) fn move_file_error(error: CoreError) -> FileError {
    match error {
        CoreError::EffectUncertain | CoreError::StorageUnavailable => FileError::EffectUncertain,
        CoreError::AuthorizationDenied | CoreError::Revoked => FileError::Denied,
        CoreError::InvalidContract | CoreError::UnsupportedVersion => FileError::InvalidRequest,
        CoreError::Integrity | CoreError::ReceiptMismatch => FileError::StorageIntegrity,
        CoreError::LimitExceeded => FileError::LimitExceeded,
        CoreError::SourceUnavailable => FileError::Unavailable,
        _ => FileError::Conflict,
    }
}

fn move_outcome_error(outcome: &LocalFileMoveResult) -> Result<Option<ErrorEnvelope>, CoreError> {
    let code = match outcome.effect.state {
        LocalFileEffectState::Partial => "file_manager.move_partial",
        LocalFileEffectState::Rejected => "file_manager.move_incomplete",
        LocalFileEffectState::ReconcileRequired => "file_manager.effect_uncertain",
        _ => return Ok(None),
    };
    let mut error = ErrorEnvelope::new(
        code,
        ErrorCategory::Conflict,
        format!("error.{code}"),
        Retryability::Manual,
        ErrorSeverity::Warning,
        crate::ipc::random_hex(16).map_err(|_| CoreError::StorageUnavailable)?,
    )
    .map_err(|_| CoreError::InvalidContract)?;
    error.safe_params.insert(
        "destination_applied".into(),
        SafeValue::Boolean(outcome.destination_applied),
    );
    error.safe_params.insert(
        "source_recycled".into(),
        SafeValue::Boolean(outcome.source_recycled),
    );
    error.safe_params.insert(
        "source_restorable".into(),
        SafeValue::Boolean(outcome.source_restorable),
    );
    error.validate().map_err(|_| CoreError::InvalidContract)?;
    Ok(Some(error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_uses_only_original_byte_states_never_commit_or_terminal_replay() {
        use UnifiedTransferState::*;
        for state in [
            Queued,
            Admitted,
            Transferring,
            Verifying,
            Paused,
            Disconnected,
        ] {
            assert!(byte_resume_state(state));
        }
        for state in [
            Committing,
            EffectUncertain,
            Completed,
            Failed,
            Cancelled,
            Revoked,
        ] {
            assert!(!byte_resume_state(state));
        }
        for state in [Queued, Admitted, Transferring] {
            assert!(idle_disconnect_state(state));
        }
        for state in [
            Verifying,
            Paused,
            Disconnected,
            Committing,
            EffectUncertain,
            Completed,
            Failed,
            Cancelled,
            Revoked,
        ] {
            assert!(!idle_disconnect_state(state));
        }
    }

    #[test]
    fn partial_projection_preserves_known_locations_without_private_recycle_capability() {
        let outcome = LocalFileMoveResult {
            effect: LocalFileEffectReceipt {
                operation_id: "original".into(),
                state: LocalFileEffectState::Partial,
                accepted_sequence: Some(19),
                failure: None,
                entry: None,
                recycle_id: None,
            },
            destination_applied: true,
            source_recycled: true,
            source_restorable: true,
        };
        let error = move_outcome_error(&outcome).unwrap().unwrap();
        assert_eq!(error.code, "file_manager.move_partial");
        assert_eq!(
            error.safe_params.get("destination_applied"),
            Some(&SafeValue::Boolean(true))
        );
        assert_eq!(
            error.safe_params.get("source_restorable"),
            Some(&SafeValue::Boolean(true))
        );
        assert!(
            !serde_json::to_value(error)
                .unwrap()
                .to_string()
                .contains("recycle_id")
        );
    }
}
