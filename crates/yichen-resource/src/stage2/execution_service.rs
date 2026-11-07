use std::collections::BTreeMap;

use serde_json::Value;
use yichen_contracts::{
    ResourceIndexPipelineFieldContract, ResourceStage2NodeStatus, ResourceStage2PipelineNode,
    ResourceStage2PipelineNodeConfig, ResourceStage2PipelineVersion, ResourceStage2Session,
    ResourceStage2SessionState, ResourceStage2Stage1SourceRef, ResourceStage2ToolBindingMode,
    ResourceStage2ToolTrustedContext,
};

use super::runtime::{STAGE2_RESTART_FROZEN_CODE, STAGE2_SUBMIT_OUTCOME_UNKNOWN_CODE};
use super::{
    Stage2DomainError, Stage2DomainErrorKind, Stage2InternalNodeResult,
    Stage2InternalOperationContext, Stage2InternalOperationRegistry, Stage2PolicyEvaluator,
    Stage2PromptCompileInput, Stage2PromptSection, Stage2RunOutcome, Stage2RunWriteStore,
    Stage2RuntimeAction, commit_stage2_ready_for_review, compile_stage2_prompt,
    execute_stage2_internal_node, finish_stage2_cancellation, freeze_stage2_session_after_restart,
    freeze_stage2_session_for_source_change, mark_stage2_node_started, next_stage2_runtime_action,
    pause_stage2_session, reconcile_stage2_run, reset_failed_stage2_node, resume_stage2_session,
    start_stage2_session, validate_stage2_runtime_capabilities, validate_stage2_session_snapshot,
};

pub const RESOURCE_STAGE2_WORKBENCH_BINDING_TTL_MS: u64 = 86_400_000;
pub const RESOURCE_STAGE2_MAX_WRITER_RUN_ID_BYTES: usize = 128;

const INTERNAL_RUN_FAILED_CODE: &str = "resource.stage2.internal_operation_failed";
const POLICY_GATE_REJECTED_CODE: &str = "resource.stage2.policy_gate_rejected";
const WORKBENCH_SUBMIT_FAILED_CODE: &str = "resource.stage2.workbench_submit_failed";

/// The one-based node ordinal is frozen by the session snapshot. It keeps the
/// writer ID short while still identifying the exact node without a hash or a
/// separate allocation table.
pub(crate) fn plain_writer_run_id(
    session: &ResourceStage2Session,
    node_id: &str,
) -> Result<String, Stage2DomainError> {
    session
        .validate()
        .map_err(|_| Stage2DomainError::validation("invalid Stage 2 session snapshot"))?;
    let (node_ordinal, node) = session
        .nodes
        .iter()
        .enumerate()
        .find(|(_, node)| node.node_id == node_id)
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 node is missing"))?;
    let next_attempt = node
        .attempt_count
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::conflict("Stage 2 node attempt count overflow"))?;
    plain_writer_run_id_for_attempt(session, node_ordinal, next_attempt)
}

pub(crate) fn bound_writer_run_id(
    session: &ResourceStage2Session,
    node_id: &str,
) -> Result<String, Stage2DomainError> {
    session
        .validate()
        .map_err(|_| Stage2DomainError::validation("invalid Stage 2 session snapshot"))?;
    let (node_ordinal, node) = session
        .nodes
        .iter()
        .enumerate()
        .find(|(_, node)| node.node_id == node_id)
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 node is missing"))?;
    if node.attempt_count == 0 {
        return Err(Stage2DomainError::conflict(
            "Stage 2 bound writer requires a positive attempt",
        ));
    }
    plain_writer_run_id_for_attempt(session, node_ordinal, node.attempt_count)
}

fn plain_writer_run_id_for_attempt(
    session: &ResourceStage2Session,
    node_ordinal: usize,
    attempt: u32,
) -> Result<String, Stage2DomainError> {
    let writer_run_id = format!(
        "stage2-s{}-g{}-n{}-a{}",
        session.session_id,
        session.generation,
        node_ordinal + 1,
        attempt
    );
    if writer_run_id.len() > RESOURCE_STAGE2_MAX_WRITER_RUN_ID_BYTES
        || !writer_run_id.is_ascii()
        || writer_run_id.chars().any(char::is_whitespace)
    {
        return Err(Stage2DomainError::validation(
            "derived Stage 2 writer run ID is not a bounded ASCII identifier",
        ));
    }
    Ok(writer_run_id)
}

/// The review implementation must persist the supplied session snapshot and
/// create the unified Information Pending review unit in one transaction.
pub trait Stage2ReviewCommitPort {
    fn commit_ready_for_review(
        &mut self,
        expected_session_revision: u64,
        next_session: &ResourceStage2Session,
        observed_current_source: &ResourceStage2Stage1SourceRef,
    ) -> Result<(), Stage2DomainError>;
}

/// Minimal persistence boundary for the execution coordinator. Writer IDs are
/// derived from the frozen session, generation, node and next attempt. No hash,
/// checkpoint identity or auxiliary identity table is required.
pub trait Stage2ExecutionStore: Stage2ReviewCommitPort + Stage2RunWriteStore {
    fn load_session(
        &mut self,
        session_id: &str,
    ) -> Result<ResourceStage2Session, Stage2DomainError>;

    fn load_frozen_pipeline(
        &mut self,
        session: &ResourceStage2Session,
    ) -> Result<ResourceStage2PipelineVersion, Stage2DomainError>;

    fn load_additional_prompt(&mut self) -> Result<String, Stage2DomainError>;

    fn allocate_writer_run_id(
        &mut self,
        session: &ResourceStage2Session,
        node_id: &str,
    ) -> Result<String, Stage2DomainError>;

    fn compare_and_swap_session(
        &mut self,
        expected_session_revision: u64,
        next_session: &ResourceStage2Session,
    ) -> Result<(), Stage2DomainError>;

    /// Writes the internal node fields/audit decision and the completed session
    /// snapshot atomically. Operations must be deterministic and must not make
    /// irreversible external side effects because a failed transaction can be
    /// retried with the same writer run.
    fn commit_internal_node(
        &mut self,
        expected_session_revision: u64,
        next_session: &ResourceStage2Session,
        node_id: &str,
        writer_run_id: &str,
        result: &Stage2InternalNodeResult,
    ) -> Result<(), Stage2DomainError>;
}

/// Supplies live candidate values and time. Stage 1 facts are not supplied by
/// a mutable port: they are read from the digest-bound session snapshot.
pub trait Stage2ExecutionContextPort {
    /// Resolves the exact current Stage 1 publication head immediately before
    /// completion. A missing source is distinct from a transient port error.
    fn current_stage1_source(
        &mut self,
        session: &ResourceStage2Session,
    ) -> Result<Option<ResourceStage2Stage1SourceRef>, Stage2DomainError>;

    fn upstream_visible_values(
        &mut self,
        session: &ResourceStage2Session,
        pipeline: &ResourceStage2PipelineVersion,
        node_id: &str,
    ) -> Result<BTreeMap<String, Vec<Value>>, Stage2DomainError>;

    fn now_unix_ms(&mut self) -> Result<u64, Stage2DomainError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2WorkbenchSubmission {
    pub trusted_context: ResourceStage2ToolTrustedContext,
    pub pipeline_id: String,
    pub pipeline_version: u64,
    pub output_schema_manifest_sha256: String,
    pub required_features: Vec<String>,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage2WorkbenchRunState {
    Queued,
    Running,
    Cancelling,
    Succeeded,
    Failed { error_code: String },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2WorkbenchRunSnapshot {
    pub run_id: String,
    pub state: Stage2WorkbenchRunState,
    /// Compatibility telemetry only. The persisted node fence is authoritative
    /// for the fixed-tool side of the completion gate.
    pub tool_finalized: bool,
}

/// `submit` must create exactly one fresh Workbench agent-chain run for the
/// supplied writer ID. It must not resume a prior Stage 1/2 run or checkpoint.
pub trait Stage2WorkbenchPort {
    fn submit(&mut self, request: Stage2WorkbenchSubmission) -> Result<(), Stage2DomainError>;

    fn get_run(&mut self, run_id: &str) -> Result<Stage2WorkbenchRunSnapshot, Stage2DomainError>;

    /// Cancellation is idempotent. A later `get_run` call remains authoritative
    /// for deciding when the run actually became terminal.
    fn cancel(&mut self, run_id: &str) -> Result<(), Stage2DomainError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2TickTrigger {
    Scheduled,
    HostRestart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage2TickOutcome {
    Waiting {
        state: ResourceStage2SessionState,
        revision: u64,
    },
    Progressed {
        state: ResourceStage2SessionState,
        revision: u64,
    },
    WorkbenchSubmitted {
        node_id: String,
        run_id: String,
        revision: u64,
    },
    ReadyForReview {
        revision: u64,
    },
    Cancelled {
        revision: u64,
    },
    Frozen {
        revision: u64,
    },
}

pub struct Stage2ExecutionService<S, W, C, P> {
    store: S,
    workbench: W,
    context: C,
    internal_operations: Stage2InternalOperationRegistry,
    policy_evaluator: P,
}

impl<S, W, C, P> Stage2ExecutionService<S, W, C, P>
where
    S: Stage2ExecutionStore,
    W: Stage2WorkbenchPort,
    C: Stage2ExecutionContextPort,
    P: Stage2PolicyEvaluator,
{
    #[must_use]
    pub fn new(
        store: S,
        workbench: W,
        context: C,
        internal_operations: Stage2InternalOperationRegistry,
        policy_evaluator: P,
    ) -> Self {
        Self {
            store,
            workbench,
            context,
            internal_operations,
            policy_evaluator,
        }
    }

    #[must_use]
    pub fn into_parts(self) -> (S, W, C, Stage2InternalOperationRegistry, P) {
        (
            self.store,
            self.workbench,
            self.context,
            self.internal_operations,
            self.policy_evaluator,
        )
    }

    /// Records the user's cancellation request with a revision CAS. The next
    /// scheduled tick performs idempotent Workbench cancellation and only then
    /// closes the generation as Cancelled.
    pub fn request_cancellation(
        &mut self,
        session_id: &str,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        let expected_revision = self.store.load_session(session_id)?.revision;
        self.request_cancellation_at_revision(session_id, expected_revision)
    }

    /// Mutation-control variant that refuses to reinterpret a newer session
    /// snapshot as the one approved by an earlier impact plan.
    pub fn request_cancellation_at_revision(
        &mut self,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        let session = self.store.load_session(session_id)?;
        if session.revision != expected_revision {
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 session revision changed after mutation planning",
            ));
        }
        let pipeline = self.store.load_frozen_pipeline(&session)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;
        match session.state {
            ResourceStage2SessionState::Prepared
            | ResourceStage2SessionState::Running
            | ResourceStage2SessionState::Paused => {
                let mut cancelling = session;
                cancelling.state = ResourceStage2SessionState::Cancelling;
                cancelling.revision = cancelling.revision.checked_add(1).ok_or_else(|| {
                    Stage2DomainError::new(
                        Stage2DomainErrorKind::Conflict,
                        "Stage 2 session revision overflow",
                    )
                })?;
                validate_stage2_session_snapshot(&cancelling, &pipeline)?;
                self.store
                    .compare_and_swap_session(expected_revision, &cancelling)?;
                Ok(Stage2TickOutcome::Progressed {
                    state: cancelling.state,
                    revision: cancelling.revision,
                })
            }
            ResourceStage2SessionState::Cancelling => Ok(waiting(&session)),
            ResourceStage2SessionState::Cancelled => Ok(Stage2TickOutcome::Cancelled {
                revision: session.revision,
            }),
            ResourceStage2SessionState::Frozen => Ok(Stage2TickOutcome::Frozen {
                revision: session.revision,
            }),
            ResourceStage2SessionState::ReadyForReview | ResourceStage2SessionState::Failed => {
                Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::InvalidState,
                    "this Stage 2 session can no longer be cancelled",
                ))
            }
        }
    }

    pub fn pause_at_revision(
        &mut self,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        let mut session = self.load_control_snapshot(session_id, expected_revision)?;
        let pipeline = self.store.load_frozen_pipeline(&session)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;
        pause_stage2_session(&mut session)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;
        self.store
            .compare_and_swap_session(expected_revision, &session)?;
        Ok(Stage2TickOutcome::Progressed {
            state: session.state,
            revision: session.revision,
        })
    }

    pub fn resume_at_revision(
        &mut self,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        let mut session = self.load_control_snapshot(session_id, expected_revision)?;
        let pipeline = self.store.load_frozen_pipeline(&session)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;
        resume_stage2_session(&mut session)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;
        self.store
            .compare_and_swap_session(expected_revision, &session)?;
        Ok(Stage2TickOutcome::Progressed {
            state: session.state,
            revision: session.revision,
        })
    }

    pub fn retry_failed_node_at_revision(
        &mut self,
        session_id: &str,
        expected_revision: u64,
        node_id: &str,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        let mut session = self.load_control_snapshot(session_id, expected_revision)?;
        let pipeline = self.store.load_frozen_pipeline(&session)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;
        reset_failed_stage2_node(&mut session, &pipeline, node_id, &mut self.store)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;
        self.store
            .compare_and_swap_session(expected_revision, &session)?;
        Ok(Stage2TickOutcome::Progressed {
            state: session.state,
            revision: session.revision,
        })
    }

    fn load_control_snapshot(
        &mut self,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<ResourceStage2Session, Stage2DomainError> {
        let session = self.store.load_session(session_id)?;
        if session.revision != expected_revision {
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 session revision changed before task control",
            ));
        }
        Ok(session)
    }

    /// Advances one session through any immediately available local work. A
    /// single tick may start the session and finish several local nodes, but it
    /// stops after dispatching one Workbench run or reaching a durable wait.
    pub fn tick(
        &mut self,
        session_id: &str,
        trigger: Stage2TickTrigger,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        let mut session = self.store.load_session(session_id)?;
        let pipeline = self.store.load_frozen_pipeline(&session)?;
        validate_stage2_session_snapshot(&session, &pipeline)?;

        if trigger == Stage2TickTrigger::HostRestart {
            return self.freeze_after_restart(session, &pipeline);
        }
        validate_stage2_runtime_capabilities(
            &pipeline,
            &self.internal_operations,
            &self.policy_evaluator,
        )?;

        let transition_budget = pipeline.nodes.len().saturating_mul(3).saturating_add(4);
        for _ in 0..transition_budget {
            match session.state {
                ResourceStage2SessionState::Prepared => {
                    let expected_revision = session.revision;
                    let mut next = session.clone();
                    start_stage2_session(&mut next, &pipeline)?;
                    self.store
                        .compare_and_swap_session(expected_revision, &next)?;
                    session = next;
                }
                ResourceStage2SessionState::Cancelling => {
                    if let Some((node_id, writer_run_id)) = active_run(&session)? {
                        let mut next = session.clone();
                        // The persisted cancellation transition is the local durability
                        // boundary. Production storage enqueues the remote Workbench
                        // cancellation atomically; never let a sidecar round trip hold
                        // this scheduler tick or delay the terminal local state.
                        reconcile_stage2_run(
                            &mut next,
                            &node_id,
                            &writer_run_id,
                            Stage2RunOutcome::Cancelled,
                        )?;
                        let expected_revision = session.revision;
                        self.store
                            .compare_and_swap_session(expected_revision, &next)?;
                        session = next;
                    } else {
                        let expected_revision = session.revision;
                        let mut next = session.clone();
                        finish_stage2_cancellation(&mut next)?;
                        self.store
                            .compare_and_swap_session(expected_revision, &next)?;
                        return Ok(Stage2TickOutcome::Cancelled {
                            revision: next.revision,
                        });
                    }
                }
                ResourceStage2SessionState::Running | ResourceStage2SessionState::Paused => {
                    if let Some((node_id, writer_run_id)) = active_run(&session)? {
                        let node = pipeline_node(&pipeline, &node_id)?;
                        if is_workbench_node(node) {
                            if session.nodes.iter().any(|state| {
                                state.node_id == node_id
                                    && state.error_code.as_deref()
                                        == Some(STAGE2_SUBMIT_OUTCOME_UNKNOWN_CODE)
                            }) {
                                return self.reconcile_uncertain_submission(
                                    session,
                                    &node_id,
                                    &writer_run_id,
                                );
                            }
                            let snapshot = self.workbench.get_run(&writer_run_id)?;
                            validate_run_snapshot(&snapshot, &writer_run_id)?;
                            let tool_finalized =
                                persisted_tool_finalize_fence(&session, &node_id, &writer_run_id)?;
                            let Some(outcome) =
                                terminal_workbench_outcome(&snapshot, tool_finalized)
                            else {
                                return Ok(waiting(&session));
                            };
                            let expected_revision = session.revision;
                            let mut next = session.clone();
                            reconcile_stage2_run(&mut next, &node_id, &writer_run_id, outcome)?;
                            self.store
                                .compare_and_swap_session(expected_revision, &next)?;
                            session = next;
                        } else {
                            session = self.execute_active_internal(
                                session,
                                &pipeline,
                                node,
                                &writer_run_id,
                            )?;
                        }

                        if session.state != ResourceStage2SessionState::Running {
                            return Ok(Stage2TickOutcome::Progressed {
                                state: session.state,
                                revision: session.revision,
                            });
                        }
                        continue;
                    }

                    if session.state == ResourceStage2SessionState::Paused {
                        return Ok(waiting(&session));
                    }

                    match next_stage2_runtime_action(&session, &pipeline)? {
                        Stage2RuntimeAction::Wait => return Ok(waiting(&session)),
                        Stage2RuntimeAction::ExecuteInternal { node_id } => {
                            let writer_run_id =
                                self.store.allocate_writer_run_id(&session, &node_id)?;
                            let expected_revision = session.revision;
                            let mut next = session.clone();
                            mark_stage2_node_started(
                                &mut next,
                                &pipeline,
                                &node_id,
                                &writer_run_id,
                            )?;
                            self.store
                                .compare_and_swap_session(expected_revision, &next)?;
                            session = next;
                        }
                        Stage2RuntimeAction::SubmitWorkbench { node_id, mode } => {
                            return self.submit_workbench(session, &pipeline, &node_id, mode);
                        }
                        Stage2RuntimeAction::CommitReadyForReview { completion_node_id } => {
                            let observed_current_source =
                                self.context.current_stage1_source(&session)?;
                            if observed_current_source.as_ref() != Some(&session.source) {
                                let expected_revision = session.revision;
                                let mut frozen = session.clone();
                                freeze_stage2_session_for_source_change(&mut frozen)?;
                                validate_stage2_session_snapshot(&frozen, &pipeline)?;
                                self.store
                                    .compare_and_swap_session(expected_revision, &frozen)?;
                                return Ok(Stage2TickOutcome::Frozen {
                                    revision: frozen.revision,
                                });
                            }
                            let observed_current_source = observed_current_source
                                .expect("matching Stage 1 source is present");
                            let writer_run_id = self
                                .store
                                .allocate_writer_run_id(&session, &completion_node_id)?;
                            let expected_revision = session.revision;
                            let mut next = session.clone();
                            commit_stage2_ready_for_review(&mut next, &pipeline, &writer_run_id)?;
                            self.store.commit_ready_for_review(
                                expected_revision,
                                &next,
                                &observed_current_source,
                            )?;
                            return Ok(Stage2TickOutcome::ReadyForReview {
                                revision: next.revision,
                            });
                        }
                    }
                }
                ResourceStage2SessionState::ReadyForReview => {
                    return Ok(Stage2TickOutcome::ReadyForReview {
                        revision: session.revision,
                    });
                }
                ResourceStage2SessionState::Cancelled => {
                    return Ok(Stage2TickOutcome::Cancelled {
                        revision: session.revision,
                    });
                }
                ResourceStage2SessionState::Frozen => {
                    return Ok(Stage2TickOutcome::Frozen {
                        revision: session.revision,
                    });
                }
                ResourceStage2SessionState::Failed => {
                    return Ok(waiting(&session));
                }
            }
        }

        Err(Stage2DomainError::new(
            Stage2DomainErrorKind::InvalidState,
            "Stage 2 tick exceeded its bounded local transition budget",
        ))
    }

    fn execute_active_internal(
        &mut self,
        session: ResourceStage2Session,
        pipeline: &ResourceStage2PipelineVersion,
        node: &ResourceStage2PipelineNode,
        writer_run_id: &str,
    ) -> Result<ResourceStage2Session, Stage2DomainError> {
        let restricted_resource_view = serde_json::to_value(&session.stage1_fact_context)
            .map_err(|_| Stage2DomainError::validation("frozen Stage 1 facts are invalid"))?;
        let upstream_visible_values =
            self.context
                .upstream_visible_values(&session, pipeline, &node.node_id)?;
        let field_contracts = field_contracts(pipeline);
        let context = Stage2InternalOperationContext {
            session: &session,
            node,
            restricted_resource_view: Some(&restricted_resource_view),
            upstream_visible_values: &upstream_visible_values,
        };
        let result = execute_stage2_internal_node(
            &self.internal_operations,
            &self.policy_evaluator,
            &context,
            &field_contracts,
        );
        let expected_revision = session.revision;
        let mut next = session.clone();
        match result {
            Ok(result) => {
                let outcome = stage2_internal_node_outcome(node, &result);
                reconcile_stage2_run(&mut next, &node.node_id, writer_run_id, outcome)?;
                self.store.commit_internal_node(
                    expected_revision,
                    &next,
                    &node.node_id,
                    writer_run_id,
                    &result,
                )?;
                Ok(next)
            }
            Err(error) => {
                reconcile_stage2_run(
                    &mut next,
                    &node.node_id,
                    writer_run_id,
                    Stage2RunOutcome::Failed {
                        error_code: INTERNAL_RUN_FAILED_CODE.to_owned(),
                    },
                )?;
                self.store
                    .compare_and_swap_session(expected_revision, &next)?;
                Err(error)
            }
        }
    }

    fn submit_workbench(
        &mut self,
        session: ResourceStage2Session,
        pipeline: &ResourceStage2PipelineVersion,
        node_id: &str,
        mode: ResourceStage2ToolBindingMode,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        let additional_prompt = self.store.load_additional_prompt()?;
        let prompt =
            Stage2PromptSection::render_all(&compile_stage2_prompt(Stage2PromptCompileInput {
                pipeline,
                node_id,
                stage1_fact_context: &session.stage1_fact_context,
                additional_prompt: &additional_prompt,
            })?);
        let writer_run_id = self.store.allocate_writer_run_id(&session, node_id)?;
        let expires_at_unix_ms = self
            .context
            .now_unix_ms()?
            .checked_add(RESOURCE_STAGE2_WORKBENCH_BINDING_TTL_MS)
            .ok_or_else(|| {
                Stage2DomainError::new(
                    Stage2DomainErrorKind::Validation,
                    "Workbench binding expiry overflow",
                )
            })?;
        let trusted_context = ResourceStage2ToolTrustedContext {
            owner_id: session.owner_id.clone(),
            run_id: writer_run_id.clone(),
            mode,
            session_id: Some(session.session_id.clone()),
            node_id: Some(node_id.to_owned()),
            authoring_target: None,
            authoring_target_id: None,
            generation: Some(session.generation),
            expires_at_unix_ms,
        };
        let required_features = pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == node_id)
            .ok_or_else(|| Stage2DomainError::not_found("pipeline node not found"))?
            .required_features
            .clone();
        let submission = Stage2WorkbenchSubmission {
            trusted_context,
            pipeline_id: session.pipeline_id.clone(),
            pipeline_version: session.pipeline_version,
            output_schema_manifest_sha256: session.output_schema_manifest_sha256.clone(),
            required_features,
            prompt,
        };

        let expected_revision = session.revision;
        let mut started = session.clone();
        mark_stage2_node_started(&mut started, pipeline, node_id, &writer_run_id)?;
        self.store
            .compare_and_swap_session(expected_revision, &started)?;

        if let Err(error) = self.workbench.submit(submission) {
            let uncertain_revision = started.revision;
            mark_submission_outcome_unknown(&mut started, node_id, &writer_run_id)?;
            self.store
                .compare_and_swap_session(uncertain_revision, &started)?;
            // Submit errors may be lost responses after Workbench accepted the
            // run. Later ticks retry cancellation from the durable marker.
            let _ = self.workbench.cancel(&writer_run_id);
            return Err(error);
        }

        Ok(Stage2TickOutcome::WorkbenchSubmitted {
            node_id: node_id.to_owned(),
            run_id: writer_run_id,
            revision: started.revision,
        })
    }

    fn reconcile_uncertain_submission(
        &mut self,
        session: ResourceStage2Session,
        node_id: &str,
        writer_run_id: &str,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        match self.workbench.get_run(writer_run_id) {
            Ok(snapshot) => {
                validate_run_snapshot(&snapshot, writer_run_id)?;
                if matches!(
                    snapshot.state,
                    Stage2WorkbenchRunState::Queued | Stage2WorkbenchRunState::Running
                ) {
                    self.workbench.cancel(writer_run_id)?;
                    return Ok(waiting(&session));
                }
            }
            Err(error) if error.kind() == Stage2DomainErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let expected_revision = session.revision;
        let mut failed = session;
        reconcile_stage2_run(
            &mut failed,
            node_id,
            writer_run_id,
            Stage2RunOutcome::Failed {
                error_code: WORKBENCH_SUBMIT_FAILED_CODE.to_owned(),
            },
        )?;
        self.store
            .compare_and_swap_session(expected_revision, &failed)?;
        Ok(Stage2TickOutcome::Progressed {
            state: failed.state,
            revision: failed.revision,
        })
    }

    fn freeze_after_restart(
        &mut self,
        session: ResourceStage2Session,
        pipeline: &ResourceStage2PipelineVersion,
    ) -> Result<Stage2TickOutcome, Stage2DomainError> {
        match session.state {
            ResourceStage2SessionState::ReadyForReview => {
                return Ok(Stage2TickOutcome::ReadyForReview {
                    revision: session.revision,
                });
            }
            ResourceStage2SessionState::Cancelled => {
                return Ok(Stage2TickOutcome::Cancelled {
                    revision: session.revision,
                });
            }
            ResourceStage2SessionState::Frozen => {
                for run_id in restart_frozen_workbench_run_ids(&session, pipeline) {
                    self.workbench.cancel(&run_id)?;
                }
                return Ok(Stage2TickOutcome::Frozen {
                    revision: session.revision,
                });
            }
            ResourceStage2SessionState::Prepared
            | ResourceStage2SessionState::Running
            | ResourceStage2SessionState::Paused
            | ResourceStage2SessionState::Cancelling
            | ResourceStage2SessionState::Failed => {}
        }

        let workbench_run_ids = session
            .nodes
            .iter()
            .filter(|state| state.status == ResourceStage2NodeStatus::Running)
            .filter_map(|state| {
                pipeline
                    .nodes
                    .iter()
                    .find(|node| node.node_id == state.node_id)
                    .filter(|node| is_workbench_node(node))
                    .and_then(|_| state.writer_run_id.clone())
            })
            .collect::<Vec<_>>();
        let expected_revision = session.revision;
        let mut frozen = session;
        freeze_stage2_session_after_restart(&mut frozen)?;
        self.store
            .compare_and_swap_session(expected_revision, &frozen)?;

        let mut cancellation_error = None;
        for run_id in workbench_run_ids {
            if let Err(error) = self.workbench.cancel(&run_id) {
                cancellation_error.get_or_insert(error);
            }
        }
        if let Some(error) = cancellation_error {
            return Err(error);
        }
        Ok(Stage2TickOutcome::Frozen {
            revision: frozen.revision,
        })
    }
}

pub(super) fn stage2_internal_node_outcome(
    node: &ResourceStage2PipelineNode,
    result: &Stage2InternalNodeResult,
) -> Stage2RunOutcome {
    if matches!(
        node.config,
        ResourceStage2PipelineNodeConfig::PolicyGate { .. }
    ) && result.policy_gate_approved == Some(false)
    {
        Stage2RunOutcome::Failed {
            error_code: POLICY_GATE_REJECTED_CODE.to_owned(),
        }
    } else {
        Stage2RunOutcome::Succeeded {
            tool_finalized: true,
        }
    }
}

fn restart_frozen_workbench_run_ids(
    session: &ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
) -> Vec<String> {
    session
        .nodes
        .iter()
        .filter(|state| {
            state.status == ResourceStage2NodeStatus::Failed
                && state.error_code.as_deref() == Some(STAGE2_RESTART_FROZEN_CODE)
        })
        .filter_map(|state| {
            pipeline
                .nodes
                .iter()
                .find(|node| node.node_id == state.node_id)
                .filter(|node| is_workbench_node(node))
                .and_then(|_| state.writer_run_id.clone())
        })
        .collect()
}

fn active_run(
    session: &ResourceStage2Session,
) -> Result<Option<(String, String)>, Stage2DomainError> {
    let mut active = session
        .nodes
        .iter()
        .filter(|node| node.status == ResourceStage2NodeStatus::Running);
    let Some(node) = active.next() else {
        return Ok(None);
    };
    if active.next().is_some() {
        return Err(Stage2DomainError::new(
            Stage2DomainErrorKind::InvalidState,
            "Stage 2 executes at most one node at a time",
        ));
    }
    let writer_run_id = node.writer_run_id.clone().ok_or_else(|| {
        Stage2DomainError::new(
            Stage2DomainErrorKind::InvalidState,
            "active Stage 2 node has no writer run",
        )
    })?;
    Ok(Some((node.node_id.clone(), writer_run_id)))
}

fn mark_submission_outcome_unknown(
    session: &mut ResourceStage2Session,
    node_id: &str,
    writer_run_id: &str,
) -> Result<(), Stage2DomainError> {
    let node = session
        .nodes
        .iter_mut()
        .find(|node| {
            node.node_id == node_id
                && node.status == ResourceStage2NodeStatus::Running
                && node.writer_run_id.as_deref() == Some(writer_run_id)
        })
        .ok_or_else(|| Stage2DomainError::conflict("submitted Stage 2 run is no longer active"))?;
    if node.finalized {
        return Err(Stage2DomainError::conflict(
            "a finalized Stage 2 run cannot enter uncertain submission",
        ));
    }
    node.error_code = Some(STAGE2_SUBMIT_OUTCOME_UNKNOWN_CODE.to_owned());
    node.revision = node
        .revision
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::conflict("Stage 2 node revision overflow"))?;
    session.revision = session
        .revision
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::conflict("Stage 2 session revision overflow"))?;
    Ok(())
}

fn pipeline_node<'a>(
    pipeline: &'a ResourceStage2PipelineVersion,
    node_id: &str,
) -> Result<&'a ResourceStage2PipelineNode, Stage2DomainError> {
    pipeline
        .nodes
        .iter()
        .find(|node| node.node_id == node_id)
        .ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::NotFound,
                format!("Stage 2 pipeline node {node_id} is missing"),
            )
        })
}

fn is_workbench_node(node: &ResourceStage2PipelineNode) -> bool {
    matches!(
        &node.config,
        ResourceStage2PipelineNodeConfig::PromptStep { .. }
            | ResourceStage2PipelineNodeConfig::FinalVerification { .. }
    )
}

fn field_contracts(
    pipeline: &ResourceStage2PipelineVersion,
) -> BTreeMap<String, ResourceIndexPipelineFieldContract> {
    pipeline
        .output_manifest
        .field_definitions
        .iter()
        .cloned()
        .map(|field| (field.field_id.clone(), field))
        .collect()
}

fn validate_run_snapshot(
    snapshot: &Stage2WorkbenchRunSnapshot,
    expected_run_id: &str,
) -> Result<(), Stage2DomainError> {
    if snapshot.run_id != expected_run_id {
        return Err(Stage2DomainError::new(
            Stage2DomainErrorKind::InvalidState,
            "Workbench returned a snapshot for a different run",
        ));
    }
    Ok(())
}

fn terminal_workbench_outcome(
    snapshot: &Stage2WorkbenchRunSnapshot,
    persisted_tool_finalized: bool,
) -> Option<Stage2RunOutcome> {
    match &snapshot.state {
        Stage2WorkbenchRunState::Queued | Stage2WorkbenchRunState::Running => None,
        Stage2WorkbenchRunState::Cancelling => Some(Stage2RunOutcome::Cancelled),
        Stage2WorkbenchRunState::Succeeded => Some(Stage2RunOutcome::Succeeded {
            tool_finalized: persisted_tool_finalized,
        }),
        Stage2WorkbenchRunState::Failed { error_code } => Some(Stage2RunOutcome::Failed {
            error_code: if error_code.trim().is_empty() {
                "resource.stage2.workbench_failed".to_owned()
            } else {
                error_code.clone()
            },
        }),
        Stage2WorkbenchRunState::Cancelled => Some(Stage2RunOutcome::Cancelled),
    }
}

fn persisted_tool_finalize_fence(
    session: &ResourceStage2Session,
    node_id: &str,
    writer_run_id: &str,
) -> Result<bool, Stage2DomainError> {
    let node = session
        .nodes
        .iter()
        .find(|node| node.node_id == node_id)
        .ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::NotFound,
                "active Stage 2 node is missing",
            )
        })?;
    if node.status != ResourceStage2NodeStatus::Running
        || node.writer_run_id.as_deref() != Some(writer_run_id)
    {
        return Err(Stage2DomainError::new(
            Stage2DomainErrorKind::Conflict,
            "persisted Stage 2 tool fence belongs to a different run",
        ));
    }
    Ok(node.finalized)
}

fn waiting(session: &ResourceStage2Session) -> Stage2TickOutcome {
    Stage2TickOutcome::Waiting {
        state: session.state,
        revision: session.revision,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage2::{
        RESOURCE_STAGE1_PUBLICATION_STAGE_ID, RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        ResolvedStage2Pipeline, prepare_stage2_session, resolve_stage2_pipeline,
        seed_stage2_catalogs,
    };
    use yichen_contracts::{
        ResourceIndexPipelineFieldProducer, ResourceIndexPipelineNodeKind,
        ResourceStage2FieldWrite, ResourceStage2Stage1SourceRef,
    };

    #[derive(Debug)]
    struct MemoryStore {
        session: ResourceStage2Session,
        pipeline: ResourceStage2PipelineVersion,
        internal_commits: Vec<(String, String, Vec<ResourceStage2FieldWrite>)>,
        review_commits: usize,
        cleared_runs: Vec<(String, String)>,
    }

    impl Stage2RunWriteStore for MemoryStore {
        fn clear_exact_run_writes(
            &mut self,
            session_id: &str,
            writer_run_id: &str,
        ) -> Result<crate::stage2::Stage2CleanupCounts, Stage2DomainError> {
            self.cleared_runs
                .push((session_id.to_owned(), writer_run_id.to_owned()));
            Ok(crate::stage2::Stage2CleanupCounts::default())
        }
    }

    impl Stage2ReviewCommitPort for MemoryStore {
        fn commit_ready_for_review(
            &mut self,
            expected_session_revision: u64,
            next_session: &ResourceStage2Session,
            observed_current_source: &ResourceStage2Stage1SourceRef,
        ) -> Result<(), Stage2DomainError> {
            self.check_revision(expected_session_revision)?;
            if next_session.source != *observed_current_source {
                return Err(Stage2DomainError::conflict(
                    "observed Stage 1 source changed",
                ));
            }
            self.session = next_session.clone();
            self.review_commits += 1;
            Ok(())
        }
    }

    impl Stage2ExecutionStore for MemoryStore {
        fn load_session(
            &mut self,
            session_id: &str,
        ) -> Result<ResourceStage2Session, Stage2DomainError> {
            if self.session.session_id != session_id {
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::NotFound,
                    "session is missing",
                ));
            }
            Ok(self.session.clone())
        }

        fn load_frozen_pipeline(
            &mut self,
            session: &ResourceStage2Session,
        ) -> Result<ResourceStage2PipelineVersion, Stage2DomainError> {
            if session.pipeline_version != self.pipeline.version
                || session.output_schema_manifest_sha256
                    != self.pipeline.output_schema_manifest_sha256
            {
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Conflict,
                    "pipeline freeze mismatch",
                ));
            }
            Ok(self.pipeline.clone())
        }

        fn load_additional_prompt(&mut self) -> Result<String, Stage2DomainError> {
            Ok(String::new())
        }

        fn allocate_writer_run_id(
            &mut self,
            session: &ResourceStage2Session,
            node_id: &str,
        ) -> Result<String, Stage2DomainError> {
            super::plain_writer_run_id(session, node_id)
        }

        fn compare_and_swap_session(
            &mut self,
            expected_session_revision: u64,
            next_session: &ResourceStage2Session,
        ) -> Result<(), Stage2DomainError> {
            self.check_revision(expected_session_revision)?;
            self.session = next_session.clone();
            Ok(())
        }

        fn commit_internal_node(
            &mut self,
            expected_session_revision: u64,
            next_session: &ResourceStage2Session,
            node_id: &str,
            writer_run_id: &str,
            result: &Stage2InternalNodeResult,
        ) -> Result<(), Stage2DomainError> {
            self.check_revision(expected_session_revision)?;
            self.internal_commits.push((
                node_id.to_owned(),
                writer_run_id.to_owned(),
                result.fields.clone(),
            ));
            self.session = next_session.clone();
            Ok(())
        }
    }

    impl MemoryStore {
        fn check_revision(&self, expected: u64) -> Result<(), Stage2DomainError> {
            if self.session.revision != expected {
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Conflict,
                    "session revision changed",
                ));
            }
            Ok(())
        }

        fn persist_tool_finalize_fence(&mut self, writer_run_id: &str) {
            let node = self
                .session
                .nodes
                .iter_mut()
                .find(|node| {
                    node.status == ResourceStage2NodeStatus::Running
                        && node.writer_run_id.as_deref() == Some(writer_run_id)
                })
                .expect("active writer node");
            node.finalized = true;
            node.revision += 1;
            self.session.revision += 1;
        }
    }

    #[derive(Default)]
    struct MemoryWorkbench {
        submissions: Vec<Stage2WorkbenchSubmission>,
        runs: BTreeMap<String, Stage2WorkbenchRunSnapshot>,
        cancelled: Vec<String>,
        get_run_calls: Vec<String>,
        cancel_failures_remaining: usize,
        cancel_to_cancelling: bool,
        submit_failures_after_accept_remaining: usize,
    }

    impl MemoryWorkbench {
        fn finish(&mut self, run_id: &str, tool_finalized: bool) {
            self.runs.insert(
                run_id.to_owned(),
                Stage2WorkbenchRunSnapshot {
                    run_id: run_id.to_owned(),
                    state: Stage2WorkbenchRunState::Succeeded,
                    tool_finalized,
                },
            );
        }

        fn fail(&mut self, run_id: &str, error_code: &str) {
            self.runs.insert(
                run_id.to_owned(),
                Stage2WorkbenchRunSnapshot {
                    run_id: run_id.to_owned(),
                    state: Stage2WorkbenchRunState::Failed {
                        error_code: error_code.to_owned(),
                    },
                    tool_finalized: false,
                },
            );
        }
    }

    impl Stage2WorkbenchPort for MemoryWorkbench {
        fn submit(&mut self, request: Stage2WorkbenchSubmission) -> Result<(), Stage2DomainError> {
            let run_id = request.trusted_context.run_id.clone();
            if self.runs.contains_key(&run_id) {
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Conflict,
                    "run already exists",
                ));
            }
            self.runs.insert(
                run_id.clone(),
                Stage2WorkbenchRunSnapshot {
                    run_id,
                    state: Stage2WorkbenchRunState::Queued,
                    tool_finalized: false,
                },
            );
            self.submissions.push(request);
            if self.submit_failures_after_accept_remaining > 0 {
                self.submit_failures_after_accept_remaining -= 1;
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Gateway,
                    "injected lost submit response",
                ));
            }
            Ok(())
        }

        fn get_run(
            &mut self,
            run_id: &str,
        ) -> Result<Stage2WorkbenchRunSnapshot, Stage2DomainError> {
            self.get_run_calls.push(run_id.to_owned());
            self.runs.get(run_id).cloned().ok_or_else(|| {
                Stage2DomainError::new(Stage2DomainErrorKind::NotFound, "run is missing")
            })
        }

        fn cancel(&mut self, run_id: &str) -> Result<(), Stage2DomainError> {
            self.cancelled.push(run_id.to_owned());
            if self.cancel_failures_remaining > 0 {
                self.cancel_failures_remaining -= 1;
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Gateway,
                    "injected cancellation failure",
                ));
            }
            if let Some(run) = self.runs.get_mut(run_id) {
                if matches!(
                    &run.state,
                    Stage2WorkbenchRunState::Queued | Stage2WorkbenchRunState::Running
                ) {
                    run.state = if self.cancel_to_cancelling {
                        Stage2WorkbenchRunState::Cancelling
                    } else {
                        Stage2WorkbenchRunState::Cancelled
                    };
                }
            }
            Ok(())
        }
    }

    struct MemoryContext {
        current_source: Option<ResourceStage2Stage1SourceRef>,
    }

    impl Stage2ExecutionContextPort for MemoryContext {
        fn current_stage1_source(
            &mut self,
            _session: &ResourceStage2Session,
        ) -> Result<Option<ResourceStage2Stage1SourceRef>, Stage2DomainError> {
            Ok(self.current_source.clone())
        }

        fn upstream_visible_values(
            &mut self,
            _session: &ResourceStage2Session,
            _pipeline: &ResourceStage2PipelineVersion,
            _node_id: &str,
        ) -> Result<BTreeMap<String, Vec<Value>>, Stage2DomainError> {
            Ok(BTreeMap::new())
        }

        fn now_unix_ms(&mut self) -> Result<u64, Stage2DomainError> {
            Ok(1_000)
        }
    }

    struct NoPolicies;

    impl Stage2PolicyEvaluator for NoPolicies {
        fn supports(&self, _policy_id: &str) -> bool {
            false
        }

        fn evaluate(
            &self,
            _policy_id: &str,
            _context: &Stage2InternalOperationContext<'_>,
        ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
            Err(Stage2DomainError::new(
                Stage2DomainErrorKind::NotFound,
                "policy is not registered",
            ))
        }
    }

    type TestService =
        Stage2ExecutionService<MemoryStore, MemoryWorkbench, MemoryContext, NoPolicies>;

    fn fixture() -> TestService {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        build_service(resolved)
    }

    fn build_service(resolved: ResolvedStage2Pipeline) -> TestService {
        build_service_with_policy(resolved, NoPolicies)
    }

    fn build_service_with_policy<P: Stage2PolicyEvaluator>(
        resolved: ResolvedStage2Pipeline,
        policy_evaluator: P,
    ) -> Stage2ExecutionService<MemoryStore, MemoryWorkbench, MemoryContext, P> {
        let session = prepare_stage2_session(
            "session-1",
            "owner-1",
            1,
            "item-1",
            ResourceStage2Stage1SourceRef {
                record_id: "record-1".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            crate::stage2::test_stage2_fact_context(&resolved),
            &resolved,
        )
        .expect("prepare");
        let current_source = session.source.clone();
        Stage2ExecutionService::new(
            MemoryStore {
                session,
                pipeline: resolved.pipeline,
                internal_commits: Vec::new(),
                review_commits: 0,
                cleared_runs: Vec::new(),
            },
            MemoryWorkbench::default(),
            MemoryContext {
                current_source: Some(current_source),
            },
            Stage2InternalOperationRegistry::new(),
            policy_evaluator,
        )
    }

    fn refresh_test_pipeline_manifest(resolved: &mut ResolvedStage2Pipeline) {
        resolved.pipeline.output_manifest.schema_manifest_sha256 = "0".repeat(64);
        resolved.pipeline.output_manifest.schema_manifest_sha256 =
            yichen_contracts::resource_index_schema_manifest_sha256(
                &resolved.pipeline.output_manifest,
            )
            .expect("test pipeline manifest digest");
        resolved.pipeline.output_schema_manifest_sha256 = resolved
            .pipeline
            .output_manifest
            .schema_manifest_sha256
            .clone();
    }

    struct RejectingPolicy;

    impl Stage2PolicyEvaluator for RejectingPolicy {
        fn supports(&self, policy_id: &str) -> bool {
            policy_id == "policy.reject"
        }

        fn evaluate(
            &self,
            policy_id: &str,
            _context: &Stage2InternalOperationContext<'_>,
        ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
            if !self.supports(policy_id) {
                return Err(Stage2DomainError::not_found("policy is not registered"));
            }
            Ok(Stage2InternalNodeResult {
                fields: _context
                    .node
                    .output_field_ids
                    .iter()
                    .map(|field_id| ResourceStage2FieldWrite {
                        field_id: field_id.clone(),
                        status: yichen_contracts::ResourceStage2CandidateStatus::NotApplicable,
                        values: Vec::new(),
                        source_refs: Vec::new(),
                    })
                    .collect(),
                policy_gate_approved: Some(false),
                note: "rejected by the managed test policy".to_owned(),
            })
        }
    }

    #[test]
    fn default_fixed_input_completes_and_dispatches_the_first_prompt() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("tick");
        assert!(matches!(
            outcome,
            Stage2TickOutcome::WorkbenchSubmitted { ref node_id, .. }
                if node_id == "resource-definition"
        ));
        let input = service
            .store
            .session
            .nodes
            .iter()
            .find(|node| node.node_id == "input")
            .expect("input node");
        assert_eq!(input.status, ResourceStage2NodeStatus::Succeeded);
        assert!(input.finalized);
        assert_eq!(service.store.internal_commits.len(), 1);
        assert_eq!(service.workbench.submissions.len(), 1);
        let trusted = &service.workbench.submissions[0].trusted_context;
        assert_eq!(trusted.node_id.as_deref(), Some("resource-definition"));
        assert_eq!(trusted.generation, Some(1));
        assert_eq!(trusted.mode, ResourceStage2ToolBindingMode::Information);
        assert!(trusted.authoring_target.is_none());
        assert!(trusted.authoring_target_id.is_none());
    }

    #[test]
    fn missing_runtime_capability_fails_before_the_session_starts() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed");
        let mut resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let output_field_ids = {
            let input = resolved
                .pipeline
                .nodes
                .iter_mut()
                .find(|node| node.node_id == "resource-definition")
                .expect("prompt node");
            input.kind = ResourceIndexPipelineNodeKind::Script;
            input.config = ResourceStage2PipelineNodeConfig::InternalScript {
                operation_id: "missing.operation".to_owned(),
                operation_version: 1,
                parameters: serde_json::json!({}),
            };
            input.output_field_ids.clone()
        };
        for field in &mut resolved.pipeline.output_manifest.field_definitions {
            if output_field_ids.contains(&field.field_id) {
                field.producer = ResourceIndexPipelineFieldProducer::Script;
            }
        }
        refresh_test_pipeline_manifest(&mut resolved);
        let mut service = build_service(resolved);

        assert_eq!(
            service
                .tick("session-1", Stage2TickTrigger::Scheduled)
                .expect_err("unregistered operation must fail closed")
                .kind(),
            Stage2DomainErrorKind::NotFound,
        );
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Prepared
        );
        assert_eq!(service.store.session.revision, 1);
    }

    #[test]
    fn rejected_policy_gate_persists_a_failed_control_decision() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed");
        let mut resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let output_field_ids = {
            let input = resolved
                .pipeline
                .nodes
                .iter_mut()
                .find(|node| node.node_id == "resource-definition")
                .expect("prompt node");
            input.kind = ResourceIndexPipelineNodeKind::Policy;
            input.config = ResourceStage2PipelineNodeConfig::PolicyGate {
                policy_id: "policy.reject".to_owned(),
            };
            input.output_field_ids.clone()
        };
        for field in &mut resolved.pipeline.output_manifest.field_definitions {
            if output_field_ids.contains(&field.field_id) {
                field.producer = ResourceIndexPipelineFieldProducer::Policy;
            }
        }
        refresh_test_pipeline_manifest(&mut resolved);
        let mut service = build_service_with_policy(resolved, RejectingPolicy);

        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("policy decision is a durable runtime result");
        assert!(matches!(
            outcome,
            Stage2TickOutcome::Progressed {
                state: ResourceStage2SessionState::Failed,
                ..
            }
        ));
        let node = service
            .store
            .session
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .expect("policy node");
        assert_eq!(node.status, ResourceStage2NodeStatus::Failed);
        assert_eq!(node.error_code.as_deref(), Some(POLICY_GATE_REJECTED_CODE));
        assert_eq!(service.store.internal_commits.len(), 2);
        assert!(service.workbench.submissions.is_empty());
    }

    #[test]
    fn workbench_success_without_tool_finalize_fails_the_double_gate() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        let run_id = match outcome {
            Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => run_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        service.workbench.finish(&run_id, true);
        service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("reconcile");
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Failed
        );
        let node = service
            .store
            .session
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .expect("prompt node");
        assert_eq!(node.status, ResourceStage2NodeStatus::Failed);
        assert!(!node.finalized);
    }

    #[test]
    fn task_control_pause_and_resume_use_exact_revision_cas() {
        let mut service = fixture();
        service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("start session");
        let running_revision = service.store.session.revision;

        service
            .pause_at_revision("session-1", running_revision)
            .expect("pause at current revision");
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Paused
        );
        assert_eq!(service.store.session.revision, running_revision + 1);
        assert_eq!(
            service
                .resume_at_revision("session-1", running_revision)
                .expect_err("stale resume must lose CAS")
                .kind(),
            Stage2DomainErrorKind::Conflict
        );

        service
            .resume_at_revision("session-1", running_revision + 1)
            .expect("resume at current revision");
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Running
        );
        assert_eq!(service.store.session.revision, running_revision + 2);
    }

    #[test]
    fn task_control_retry_resets_only_the_exact_failed_node_and_writes() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        let run_id = match outcome {
            Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => run_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        service.workbench.finish(&run_id, true);
        service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("fail missing tool fence");
        let failed_revision = service.store.session.revision;

        assert_eq!(
            service
                .retry_failed_node_at_revision("session-1", failed_revision, "comment")
                .expect_err("a different node is not retryable")
                .kind(),
            Stage2DomainErrorKind::NotFound
        );
        assert!(service.store.cleared_runs.is_empty());

        service
            .retry_failed_node_at_revision("session-1", failed_revision, "resource-definition")
            .expect("retry exact failed node");
        let retried = service
            .store
            .session
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .expect("retried node");
        assert_eq!(retried.status, ResourceStage2NodeStatus::Pending);
        assert!(retried.writer_run_id.is_none());
        assert_eq!(
            service.store.cleared_runs,
            vec![("session-1".to_owned(), run_id)]
        );
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Running
        );
    }

    #[test]
    fn paused_session_reconciles_active_run_but_does_not_dispatch_another() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        let run_id = match outcome {
            Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => run_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let expected_revision = service.store.session.revision;
        let mut paused = service.store.session.clone();
        crate::stage2::pause_stage2_session(&mut paused).expect("pause");
        service
            .store
            .compare_and_swap_session(expected_revision, &paused)
            .expect("persist pause");
        service.store.persist_tool_finalize_fence(&run_id);
        service.workbench.finish(&run_id, false);
        service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("reconcile while paused");
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Paused
        );
        assert_eq!(service.workbench.submissions.len(), 1);
        assert_eq!(
            service
                .store
                .session
                .nodes
                .iter()
                .find(|node| node.node_id == "resource-definition")
                .expect("prompt node")
                .status,
            ResourceStage2NodeStatus::Succeeded
        );
    }

    #[test]
    fn host_restart_freezes_generation_before_cancelling_the_active_run() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        let run_id = match outcome {
            Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => run_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let outcome = service
            .tick("session-1", Stage2TickTrigger::HostRestart)
            .expect("freeze");
        assert!(matches!(outcome, Stage2TickOutcome::Frozen { .. }));
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Frozen
        );
        assert_eq!(service.workbench.cancelled, vec![run_id]);
    }

    #[test]
    fn frozen_restart_retries_a_failed_workbench_cancellation() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        let run_id = match outcome {
            Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => run_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        service.workbench.cancel_failures_remaining = 1;
        service
            .tick("session-1", Stage2TickTrigger::HostRestart)
            .expect_err("first cancellation is injected to fail");
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Frozen
        );

        let outcome = service
            .tick("session-1", Stage2TickTrigger::HostRestart)
            .expect("frozen generation retries cancellation");
        assert!(matches!(outcome, Stage2TickOutcome::Frozen { .. }));
        assert_eq!(service.workbench.cancelled, vec![run_id.clone(), run_id]);
    }

    #[test]
    fn lost_submit_response_retries_cancellation_before_failing_the_node() {
        let mut service = fixture();
        service.workbench.submit_failures_after_accept_remaining = 1;
        service.workbench.cancel_failures_remaining = 1;
        service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect_err("submit response is injected as lost");
        let node = service
            .store
            .session
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .expect("prompt node");
        assert_eq!(node.status, ResourceStage2NodeStatus::Running);
        assert_eq!(
            node.error_code.as_deref(),
            Some(STAGE2_SUBMIT_OUTCOME_UNKNOWN_CODE)
        );
        let run_id = node.writer_run_id.clone().expect("writer run");

        assert!(matches!(
            service
                .tick("session-1", Stage2TickTrigger::Scheduled)
                .expect("retry cancellation"),
            Stage2TickOutcome::Waiting { .. }
        ));
        assert!(matches!(
            service
                .tick("session-1", Stage2TickTrigger::Scheduled)
                .expect("close uncertain run"),
            Stage2TickOutcome::Progressed {
                state: ResourceStage2SessionState::Failed,
                ..
            }
        ));
        assert_eq!(service.workbench.cancelled, vec![run_id.clone(), run_id]);
    }

    #[test]
    fn cancellation_request_is_cas_persisted_and_tick_closes_the_generation() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        assert!(matches!(
            outcome,
            Stage2TickOutcome::WorkbenchSubmitted { .. }
        ));
        service
            .request_cancellation("session-1")
            .expect("request cancellation");
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("finish cancellation");
        assert!(matches!(outcome, Stage2TickOutcome::Cancelled { .. }));
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Cancelled
        );
        assert!(service.workbench.cancelled.is_empty());
        assert!(service.workbench.get_run_calls.is_empty());
    }

    #[test]
    fn cancellation_closes_without_waiting_for_a_workbench_cancellation_snapshot() {
        let mut service = fixture();
        service.workbench.cancel_failures_remaining = 1;
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        assert!(matches!(
            outcome,
            Stage2TickOutcome::WorkbenchSubmitted { .. }
        ));
        service
            .request_cancellation("session-1")
            .expect("request cancellation");
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("finish cancellation");
        assert!(matches!(outcome, Stage2TickOutcome::Cancelled { .. }));
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Cancelled
        );
        assert!(service.workbench.cancelled.is_empty());
        assert!(service.workbench.get_run_calls.is_empty());
    }

    #[test]
    fn cancellation_closes_when_the_active_workbench_run_already_failed() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        let run_id = match outcome {
            Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => run_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        service.workbench.fail(&run_id, "llm.provider_unreachable");
        service
            .request_cancellation("session-1")
            .expect("request cancellation");

        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("reconcile failed writer and finish cancellation");

        assert!(matches!(outcome, Stage2TickOutcome::Cancelled { .. }));
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Cancelled
        );
        assert!(service.workbench.cancelled.is_empty());
        assert!(service.workbench.get_run_calls.is_empty());
        assert_eq!(
            service.workbench.submissions.len(),
            1,
            "cancellation must not dispatch downstream nodes"
        );
    }

    #[test]
    fn cancellation_wins_over_a_succeeded_run_missing_tool_finalization() {
        let mut service = fixture();
        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("submit");
        let run_id = match outcome {
            Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => run_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        service.workbench.finish(&run_id, false);
        service
            .request_cancellation("session-1")
            .expect("request cancellation");

        let outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("finish cancellation locally");

        assert!(matches!(outcome, Stage2TickOutcome::Cancelled { .. }));
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Cancelled
        );
        let node = service
            .store
            .session
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .expect("active node");
        assert_eq!(node.status, ResourceStage2NodeStatus::Failed);
        assert_eq!(
            node.error_code.as_deref(),
            Some("resource.stage2.cancelled")
        );
        assert!(service.workbench.cancelled.is_empty());
        assert!(service.workbench.get_run_calls.is_empty());
    }

    #[test]
    fn completion_uses_the_atomic_review_commit_port() {
        let mut service = fixture();
        let mut outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("first dispatch");
        loop {
            match outcome {
                Stage2TickOutcome::WorkbenchSubmitted { run_id, .. } => {
                    service.store.persist_tool_finalize_fence(&run_id);
                    service.workbench.finish(&run_id, false);
                    outcome = service
                        .tick("session-1", Stage2TickTrigger::Scheduled)
                        .expect("advance");
                }
                Stage2TickOutcome::ReadyForReview { .. } => break,
                other => panic!("unexpected outcome: {other:?}"),
            }
        }
        assert_eq!(service.store.review_commits, 1);
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::ReadyForReview
        );
        assert_eq!(service.workbench.submissions.len(), 6);
        let final_task = &service
            .workbench
            .submissions
            .last()
            .expect("final task submission")
            .trusted_context;
        assert_eq!(final_task.node_id.as_deref(), Some("comment-review"));
        assert_eq!(final_task.generation, Some(1));
        assert_eq!(final_task.mode, ResourceStage2ToolBindingMode::Information);
    }

    #[test]
    fn completion_rechecks_the_exact_current_stage1_source() {
        let mut service = fixture();
        let mut outcome = service
            .tick("session-1", Stage2TickTrigger::Scheduled)
            .expect("first dispatch");
        loop {
            let Stage2TickOutcome::WorkbenchSubmitted {
                node_id, run_id, ..
            } = outcome
            else {
                panic!("unexpected outcome: {outcome:?}");
            };
            service.store.persist_tool_finalize_fence(&run_id);
            service.workbench.finish(&run_id, false);
            if node_id == "comment-review" {
                service
                    .context
                    .current_source
                    .as_mut()
                    .expect("current source")
                    .data_revision += 1;
                assert!(matches!(
                    service
                        .tick("session-1", Stage2TickTrigger::Scheduled)
                        .expect("changed source must close the generation"),
                    Stage2TickOutcome::Frozen { .. }
                ));
                assert_eq!(
                    service.store.session.state,
                    ResourceStage2SessionState::Frozen
                );
                break;
            }
            outcome = service
                .tick("session-1", Stage2TickTrigger::Scheduled)
                .expect("advance");
        }
        assert_eq!(service.store.review_commits, 0);
        assert_eq!(
            service.store.session.state,
            ResourceStage2SessionState::Frozen
        );
    }
}
