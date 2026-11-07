//! Native read projection of the existing journal. It admits no transfer, owns
//! no worker or task cache, and never substitutes the personal source for a host.
use super::*;

enum NativeTaskScope {
    Personal(AuthenticatedTransferContext),
    Hosted(ServerLicense),
}

pub(crate) struct CapturedNativeTransferSource {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    journal: Arc<PostgresTransferStore>,
    task_scope: NativeTaskScope,
}

impl NativeTaskScope {
    fn project_file_move(
        &self,
        task: &CanonicalTransferTask,
    ) -> Result<WorkspaceTransferTaskView, &'static str> {
        self.qualify(task)?;
        if task.descriptor.direction != TransferDirection::LocalCopy
            || task.descriptor.source.domain != "system.local_file_manager"
            || task.descriptor.sink.domain != "system.local_file_manager"
            || task.purpose.is_some()
            || task.receiver_intent.is_some()
            || task.receiver_acceptance.is_some()
            || task.accepted_sequence == 0
            || task.revision == 0
            || matches!(self, Self::Hosted(_))
                && !matches!(task.actor, TransferActor::ServerMember { .. })
        {
            return Err("transfer.denied");
        }
        self.project(task)
    }

    fn source_id(&self) -> &str {
        match self {
            Self::Personal(context) => &context.source_id,
            Self::Hosted(license) => &license.claims.workspace_id,
        }
    }

    fn qualify(&self, task: &CanonicalTransferTask) -> Result<(), &'static str> {
        if task.descriptor.identity.source_id != self.source_id() {
            return Err("transfer.denied");
        }
        let allowed = match self {
            Self::Personal(context) => {
                task.visibility == TaskVisibility::Private && task.actor == context.actor
            }
            Self::Hosted(_) => task.visibility == TaskVisibility::Shared,
        };
        if !allowed {
            return Err("transfer.denied");
        }
        Ok(())
    }

    fn project(
        &self,
        task: &CanonicalTransferTask,
    ) -> Result<WorkspaceTransferTaskView, &'static str> {
        self.qualify(task)?;
        task.descriptor
            .validate()
            .map_err(|_| "transfer.invalid_request")?;
        task.progress
            .validate(&task.descriptor)
            .map_err(control_error)?;
        let category = if task.descriptor.source.domain == "pixel.appearance"
            || task.descriptor.sink.domain == "pixel.appearance"
        {
            TransferTaskCategory::Appearance
        } else {
            TransferTaskCategory::File
        };
        let status = TransferTaskStatus {
            identity: task.descriptor.identity.clone(),
            category,
            direction: task.descriptor.direction,
            state: task.progress.state,
            total_bytes: task.descriptor.total_bytes,
            verified_bytes: task.progress.verified_bytes,
            sent_bytes: task.sent_bytes,
            accepted_sequence: task.accepted_sequence,
            revision: task.revision,
            display_name: task.display_name.clone(),
            owner: None,
            can_cancel: false,
            error: None,
        };
        let mut view = yichen_interconnect::client::transfer_task_view(
            self.source_id(),
            TransferManagementResponse::Task {
                task: status,
                acceptance: None,
                receipt: task.receipt.clone(),
            },
        )?;
        // The remote decoder keeps Download-only cancellation. This capability
        // belongs only to the already-qualified original personal native task.
        view.task.can_cancel = matches!(self, Self::Personal(context)
            if super::super::file_transfer_client::personal_task_can_cancel(context, task));
        Ok(view)
    }
}

impl CapturedNativeTransferSource {
    pub(crate) fn capture_owner_move_sources(
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<Vec<Self>, &'static str> {
        let personal = Self::capture(app, scope, &scope.native.personal_workspace_id)?
            .ok_or("transfer.source_unavailable")?;
        let mut sources = vec![personal];
        match app
            .state::<DesktopPostgresState>()
            .primary_server_public_license()
        {
            Ok(license) => sources.push(
                Self::capture(app, scope, &license.claims.workspace_id)?
                    .ok_or("transfer.source_unavailable")?,
            ),
            Err("server.runtime_material_unavailable") => {}
            Err(code) => return Err(code),
        }
        Ok(sources)
    }

    pub(crate) fn source_id(&self) -> &str {
        self.task_scope.source_id()
    }

    /// This reads the original rows only. Standard status/report must not use
    /// the recoverable query that can reconcile, settle or start a runner.
    pub(crate) fn owner_file_moves(
        &self,
        limit: u32,
    ) -> Result<Vec<WorkspaceTransferTaskView>, &'static str> {
        self.check_current()?;
        let rows = match &self.task_scope {
            NativeTaskScope::Personal(context) => self
                .journal
                .local_caller_private_file_local_copy_tasks(context, limit),
            NativeTaskScope::Hosted(_) => self
                .journal
                .shared_file_local_copy_tasks(self.task_scope.source_id(), limit),
        }
        .map_err(control_error)?;
        let views = rows
            .iter()
            .map(|task| self.task_scope.project_file_move(task))
            .collect::<Result<_, _>>()?;
        self.check_current()?;
        Ok(views)
    }

    pub(crate) fn owner_file_move(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<WorkspaceTransferTaskView, &'static str> {
        if identity.source_id != self.task_scope.source_id() {
            return Err("transfer.denied");
        }
        self.check_current()?;
        let task = self
            .journal
            .canonical_task(identity)
            .map_err(control_error)?
            .ok_or("transfer.conflict")?;
        let view = self.task_scope.project_file_move(&task)?;
        self.check_current()?;
        Ok(view)
    }

    pub(crate) fn capture(
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        source_id: &str,
    ) -> Result<Option<Self>, &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(scope)?;
        let postgres = app.state::<DesktopPostgresState>();
        let task_scope = if source_id == scope.native.personal_workspace_id {
            NativeTaskScope::Personal(personal_context(scope).map_err(control_error)?)
        } else {
            let license = match postgres.primary_server_public_license() {
                Ok(license) if license.claims.workspace_id == source_id => license,
                _ => return Ok(None),
            };
            // The existing preflight verifies the actual owner/license binding.
            // It neither starts PostgreSQL nor applies migrations for a read.
            identity.check_interconnect_scope(scope)?;
            let verified = postgres
                .try_connect_primary_server_database_if_running_with_license(&identity, &license)?
                .ok_or("transfer.source_unavailable")?;
            drop(verified);
            identity.check_interconnect_scope(scope)?;
            NativeTaskScope::Hosted(license)
        };
        let journal = postgres.transfers_for_workspace(scope.profile.workspace_database_key())?;
        let captured = Self {
            app: app.clone(),
            scope: scope.clone(),
            journal,
            task_scope,
        };
        captured.check_current()?;
        Ok(Some(captured))
    }

    fn check_current(&self) -> Result<(), &'static str> {
        let identity = self.app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&self.scope)?;
        let postgres = self.app.state::<DesktopPostgresState>();
        let current =
            postgres.transfers_for_workspace(self.scope.profile.workspace_database_key())?;
        if !Arc::ptr_eq(&current, &self.journal) {
            return Err("remote.request_context_changed");
        }
        if let NativeTaskScope::Hosted(license) = &self.task_scope {
            if postgres.primary_server_public_license()?.ne(license) {
                return Err("remote.request_context_changed");
            }
        }
        identity.check_interconnect_scope(&self.scope)
    }

    pub(crate) fn queue(
        &self,
        request: &WorkspaceTransferQueueRequest,
    ) -> Result<WorkspaceTransferQueuePage, &'static str> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        if request.workspace_id != self.task_scope.source_id() {
            return Err("transfer.denied");
        }
        self.check_current()?;
        let rows = match &self.task_scope {
            NativeTaskScope::Personal(context) => {
                self.journal.local_caller_private_canonical_tasks(
                    context,
                    request.after_sequence,
                    request.limit,
                )
            }
            NativeTaskScope::Hosted(_) => self.journal.shared_canonical_tasks(
                self.task_scope.source_id(),
                request.after_sequence,
                request.limit,
            ),
        }
        .map_err(control_error)?;
        let next_sequence = (rows.len() == request.limit as usize).then(|| {
            rows.last()
                .expect("bounded nonempty page")
                .accepted_sequence
        });
        let mut views = rows
            .iter()
            .map(|row| self.task_scope.project(row))
            .collect::<Result<Vec<_>, _>>()?;
        if let NativeTaskScope::Personal(context) = &self.task_scope {
            super::super::file_transfer_client::retain_personal_cancel_controls(&self.app, &self.scope, context, &rows, &mut views)?;
        }
        let tasks = views.into_iter().map(|view| view.task).collect();
        self.check_current()?;
        Ok(WorkspaceTransferQueuePage {
            workspace_id: request.workspace_id.clone(),
            tasks,
            next_sequence,
        })
    }

    pub(crate) fn query(
        &self,
        request: &WorkspaceTransferTaskRequest,
    ) -> Result<WorkspaceTransferTaskView, &'static str> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        if request.workspace_id != self.task_scope.source_id() {
            return Err("transfer.denied");
        }
        self.check_current()?;
        let task = self
            .journal
            .canonical_task(&request.identity)
            .map_err(control_error)?
            .ok_or("transfer.conflict")?;
        if let NativeTaskScope::Personal(context) = &self.task_scope {
            let domain = captured_owner_domain(&self.app, &self.scope)
                .map_err(|error| control_error(file_error(error)))?;
            if domain
                .manager
                .is_cross_volume_file_move_task(&domain.actor, context, &task)
                .map_err(|error| control_error(file_error(error)))?
            {
                let response = self
                    .app
                    .state::<DesktopTransferHostState>()
                    .local_copy_for_captured(&self.app, &self.scope, domain, context.clone())
                    .and_then(|runtime| {
                        runtime.manage(
                            TransferManagementRequest::Query {
                                identity: request.identity.clone(),
                            },
                            unix_ms(),
                        )
                    })
                    .map_err(control_error)?;
                self.check_current()?;
                return yichen_interconnect::client::transfer_task_view(
                    &request.workspace_id,
                    response,
                );
            }
        }
        let mut view = self.task_scope.project(&task)?;
        if let NativeTaskScope::Personal(context) = &self.task_scope {
            super::super::file_transfer_client::retain_personal_cancel_controls(&self.app, &self.scope, context,
                std::slice::from_ref(&task), std::slice::from_mut(&mut view))?;
        }
        self.check_current()?;
        Ok(view)
    }
}

fn personal_context(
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

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_transfer::core::TransferSessionProgress;

    fn personal() -> NativeTaskScope {
        NativeTaskScope::Personal(AuthenticatedTransferContext {
            source_id: "personal-source".into(),
            actor: TransferActor::LocalCaller {
                caller_id: "native-owner".into(),
                device_id: "native-device".into(),
            },
            session_binding: "captured-epoch".into(),
            connection_epoch: 1,
        })
    }

    fn hosted() -> NativeTaskScope {
        NativeTaskScope::Hosted(ServerLicense {
            claims: ServerLicenseClaims {
                schema_version: SERVER_LICENSE_SCHEMA_VERSION,
                server_id: "c".repeat(32),
                workspace_id: "d".repeat(32),
                display_name: "Owned host".into(),
                server_public_key: "b".repeat(64),
                tls_server_name: format!("{}.yichen.local", "c".repeat(32)),
                tls_certificate_der_base64: "certificate".into(),
                tls_certificate_sha256: "a".repeat(64),
                candidate_addresses: vec!["https://127.0.0.1:443".into()],
                registration_path: SERVER_REGISTRATION_PATH.into(),
                created_at_unix_ms: 1,
                expires_at_unix_ms: None,
            },
            signature: "e".repeat(128),
        })
    }

    fn task(source: &NativeTaskScope) -> CanonicalTransferTask {
        let actor = match source {
            NativeTaskScope::Personal(context) => context.actor.clone(),
            NativeTaskScope::Hosted(_) => TransferActor::ServerMember {
                member_id: "remote-member".into(),
                device_id: "remote-device".into(),
            },
        };
        CanonicalTransferTask {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity {
                    protocol_version: 1,
                    source_id: source.source_id().into(),
                    transfer_id: "same-short-id".into(),
                    idempotency_key: "original-operation".into(),
                },
                direction: TransferDirection::Download,
                source: TransferObjectRef {
                    domain: "system.local_file_manager".into(),
                    object_id: "private-source-ref".into(),
                    version: "1".into(),
                    binding_generation: 1,
                },
                sink: TransferObjectRef {
                    domain: "system.local_file_manager".into(),
                    object_id: "private-sink-ref".into(),
                    version: "1".into(),
                    binding_generation: 1,
                },
                total_bytes: 8,
                chunk_bytes: 4,
                checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                expected_sha256: None,
            },
            actor,
            request_sha256: "a".repeat(64),
            purpose: None,
            receiver_intent: None,
            receiver_acceptance: None,
            staging_id: "private-staging-id".into(),
            expires_at_unix_ms: 1000,
            progress: TransferSessionProgress {
                state: UnifiedTransferState::Transferring,
                verified_bytes: 0,
                verified_chunk_count: 0,
                verified_sha256: None,
            },
            visibility: if matches!(source, NativeTaskScope::Personal(_)) {
                TaskVisibility::Private
            } else {
                TaskVisibility::Shared
            },
            display_name: Some("accepted-name.bin".into()),
            accepted_sequence: 1,
            revision: 2,
            sent_bytes: 8,
            receipt: None,
            userdata_finalization: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
            disconnected_at_unix_ms: None,
            terminal_reason: None,
            cache_retired_at_unix_ms: None,
            last_activity_at_unix_ms: 2,
        }
    }

    #[test]
    fn native_owner_projection_keeps_exact_sources_and_never_claims_shared_cancellation() {
        let personal = personal();
        let hosted = hosted();
        let private = task(&personal);
        let shared = task(&hosted);
        let private_view = personal.project(&private).unwrap();
        let shared_view = hosted.project(&shared).unwrap();
        assert_ne!(private_view.task.identity, shared_view.task.identity);
        assert_eq!(
            private_view.task.identity.transfer_id,
            shared_view.task.identity.transfer_id
        );
        assert!(private_view.task.can_cancel);
        assert!(!shared_view.task.can_cancel);
        for view in [private_view, shared_view] {
            assert_eq!(view.workspace_id, view.task.identity.source_id);
            let json = serde_json::to_string(&view).unwrap();
            for private in [
                "native-owner",
                "native-device",
                "remote-member",
                "remote-device",
                "private-source-ref",
                "private-sink-ref",
                "private-staging-id",
                "captured-epoch",
                "request_sha256",
            ] {
                assert!(!json.contains(private), "not projected: {private}");
            }
        }
        assert_eq!(personal.project(&shared).unwrap_err(), "transfer.denied");
        assert_eq!(hosted.project(&private).unwrap_err(), "transfer.denied");
        let mut wrong_visibility = private.clone();
        wrong_visibility.visibility = TaskVisibility::Shared;
        assert_eq!(
            personal.project(&wrong_visibility).unwrap_err(),
            "transfer.denied"
        );
        let mut wrong_visibility = shared.clone();
        wrong_visibility.visibility = TaskVisibility::Private;
        assert_eq!(
            hosted.project(&wrong_visibility).unwrap_err(),
            "transfer.denied"
        );
        for actor in [
            TransferActor::LocalCaller {
                caller_id: "other-owner".into(),
                device_id: "native-device".into(),
            },
            TransferActor::LocalCaller {
                caller_id: "native-owner".into(),
                device_id: "other-device".into(),
            },
            TransferActor::ServerMember {
                member_id: "native-owner".into(),
                device_id: "native-device".into(),
            },
        ] {
            let mut foreign = private.clone();
            foreign.actor = actor;
            assert_eq!(personal.project(&foreign).unwrap_err(), "transfer.denied");
        }
    }

    #[test]
    fn file_move_read_keeps_private_owner_and_shared_member_actors_and_has_no_execution_path() {
        for source in [personal(), hosted()] {
            let mut original = task(&source);
            original.descriptor.direction = TransferDirection::LocalCopy;
            let before = original.clone();
            let view = source.project_file_move(&original).unwrap();
            assert_eq!(view.task.state, original.progress.state);
            assert_eq!(view.task.identity, original.descriptor.identity);
            assert!(!view.task.can_cancel);
            assert_eq!(original, before);
            let mut foreign = original.clone();
            foreign.visibility = if original.visibility == TaskVisibility::Private {
                TaskVisibility::Shared
            } else {
                TaskVisibility::Private
            };
            assert_eq!(
                source.project_file_move(&foreign).unwrap_err(),
                "transfer.denied"
            );
            foreign = original.clone();
            foreign.actor = TransferActor::TrustedDevice {
                owner_id: "native-owner".into(),
                device_id: "native-device".into(),
            };
            assert_eq!(
                source.project_file_move(&foreign).unwrap_err(),
                "transfer.denied"
            );
        }
    }

    #[test]
    fn personal_file_cancel_projection_uses_one_pre_effect_capability_without_enabling_hosted_tasks() {
        for source in [personal(), hosted()] {
            for direction in [TransferDirection::Upload, TransferDirection::Download] {
                let mut original = task(&source); original.descriptor.direction = direction;
                for state in [UnifiedTransferState::Queued, UnifiedTransferState::Admitted, UnifiedTransferState::Transferring,
                    UnifiedTransferState::Verifying, UnifiedTransferState::Paused, UnifiedTransferState::Disconnected] {
                    original.progress.state = state;
                    let view = source.project(&original).unwrap();
                    assert_eq!(view.task.can_cancel, matches!(&source, NativeTaskScope::Personal(_)), "{direction:?}/{state:?}");
                    if direction == TransferDirection::Upload && view.task.can_cancel {
                        assert_eq!(yichen_interconnect::client::transfer_task_view(source.source_id(),
                            TransferManagementResponse::Task { task: view.task, acceptance: None, receipt: None }).unwrap_err(),
                            "remote.response_invalid", "native capability is never remote upload-cancel authority");
                    }
                }
                for state in [UnifiedTransferState::Cancelled, UnifiedTransferState::Failed, UnifiedTransferState::Revoked,
                    UnifiedTransferState::Committing, UnifiedTransferState::EffectUncertain] {
                    original.progress.state = state;
                    original.progress.verified_bytes = original.descriptor.total_bytes;
                    original.progress.verified_chunk_count = 2;
                    original.progress.verified_sha256 = Some("b".repeat(64));
                    assert!(!source.project(&original).unwrap().task.can_cancel);
                }
                let mut bad_progress = original.clone();
                bad_progress.sent_bytes = bad_progress.descriptor.total_bytes + 1;
                assert_eq!(source.project(&bad_progress).unwrap_err(), "remote.response_invalid");
                let mut bad_receipt = original.clone();
                bad_receipt.progress.state = UnifiedTransferState::Completed;
                assert_eq!(source.project(&bad_receipt).unwrap_err(), "remote.response_binding_invalid");
                bad_receipt.receipt = Some(TransferCommitReceipt {
                    identity: bad_receipt.descriptor.identity.clone(), status: TransferCommitStatus::Committed,
                    object: bad_receipt.descriptor.sink.clone(), storage_owner: "native-storage-owner".into(),
                    actor: bad_receipt.actor.clone(), size_bytes: bad_receipt.descriptor.total_bytes,
                    sha256: "b".repeat(64), receipt_id: "original-receipt".into(),
                });
                bad_receipt.receipt.as_mut().unwrap().identity.idempotency_key = "another-operation".into();
                assert_eq!(source.project(&bad_receipt).unwrap_err(), "remote.response_binding_invalid");
            }
        }
    }

    #[test]
    fn native_owner_projection_requires_original_completed_receipt_and_preserves_transport_only_progress()
     {
        let source = personal();
        let mut task = task(&source);
        let view = source.project(&task).unwrap();
        assert_eq!(view.task.sent_bytes, 8);
        assert_eq!(view.task.verified_bytes, 0);
        assert_eq!(view.task.state, UnifiedTransferState::Transferring);
        task.progress.state = UnifiedTransferState::Completed;
        task.progress.verified_bytes = 8;
        task.progress.verified_chunk_count = 2;
        task.progress.verified_sha256 = Some("b".repeat(64));
        assert!(source.project(&task).is_err());
        task.receipt = Some(TransferCommitReceipt {
            identity: task.descriptor.identity.clone(),
            status: TransferCommitStatus::Committed,
            object: task.descriptor.sink.clone(),
            storage_owner: "native-storage-owner".into(),
            actor: task.actor.clone(),
            size_bytes: 8,
            sha256: "b".repeat(64),
            receipt_id: "private-receipt-id".into(),
        });
        let view = source.project(&task).unwrap();
        assert_eq!(
            view.receipt.unwrap(),
            WorkspaceTransferReceipt {
                size_bytes: 8,
                sha256: "b".repeat(64)
            }
        );
        task.receipt.as_mut().unwrap().identity.idempotency_key = "different-operation".into();
        assert!(source.project(&task).is_err());
    }
}
