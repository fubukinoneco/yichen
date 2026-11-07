//! State and trusted-context checks for one Workbench run bound to Stage 1.

use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceStage1RunBinding, ResourceStage1RunBindingStage, ResourceStage1RunBindingState,
    ResourceStage1Session, ResourceStage1SessionStatus, ResourceStage1ToolContext,
    ResourceStage1ToolReceipt, ResourceStage1TrustedToolCall,
};

use super::errors::{Stage1DirectError, Stage1DirectErrorKind, error, error_at};

pub type Stage1BindingSnapshot = ResourceStage1RunBinding;
pub type Stage1BindingStage = ResourceStage1RunBindingStage;
pub type Stage1BindingState = ResourceStage1RunBindingState;
/// This is injected only by the trusted Rust host. It is deliberately distinct
/// from the model-owned `ResourceStage1ToolRequest` contract.
pub type Stage1ToolAuthorization = ResourceStage1ToolContext;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1WorkbenchTerminalState {
    Succeeded,
    Failed,
    Cancelled,
}

impl Stage1WorkbenchTerminalState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage1BindingCommand {
    Submit,
    BeginRunning,
    AgentFinalize {
        finalize_sha256: String,
    },
    /// Records the terminal state observed from the public Workbench run.
    /// `error_code` is retained only for an actual Workbench failure, never
    /// supplied by a model response.
    RecordWorkbenchTerminal {
        terminal: Stage1WorkbenchTerminalState,
        error_code: Option<String>,
    },
    /// A Workbench run can report success without the required typed-tool
    /// finalization. Keep the actual Workbench result for diagnosis, but fail
    /// the binding so an ordinary text reply can never unlock downstream work.
    RejectWorkbenchSuccess {
        error_code: String,
    },
    ConfirmByOrchestrator,
    RequestCancel,
    /// Closes a binding that was persisted but never submitted to the
    /// Workbench. It intentionally records no remote terminal receipt.
    AbandonPrepared,
    Supersede,
}

#[derive(Clone, Debug)]
pub struct Stage1BindingLifecycle {
    snapshot: ResourceStage1RunBinding,
}

impl Stage1BindingLifecycle {
    pub fn new(snapshot: ResourceStage1RunBinding) -> Result<Self, Stage1DirectError> {
        snapshot
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
        Ok(Self { snapshot })
    }

    #[must_use]
    pub fn snapshot(&self) -> &ResourceStage1RunBinding {
        &self.snapshot
    }

    #[must_use]
    pub fn into_snapshot(self) -> ResourceStage1RunBinding {
        self.snapshot
    }

    /// Applies a compare-and-swap-compatible binding transition. The storage
    /// adapter compares the expected state in the same transaction used to
    /// persist the returned row.
    pub fn apply(
        &mut self,
        expected_state: ResourceStage1RunBindingState,
        updated_at_unix_ms: u64,
        command: Stage1BindingCommand,
    ) -> Result<(), Stage1DirectError> {
        if self.snapshot.state != expected_state {
            return Err(error(Stage1DirectErrorKind::RevisionConflict));
        }
        if updated_at_unix_ms < self.snapshot.updated_at_unix_ms {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidBinding,
                "updated_at_unix_ms",
            ));
        }
        let next = match command {
            Stage1BindingCommand::Submit => match self.snapshot.state {
                ResourceStage1RunBindingState::Prepared => ResourceStage1RunBindingState::Submitted,
                _ => return Err(error(Stage1DirectErrorKind::InvalidTransition)),
            },
            Stage1BindingCommand::BeginRunning => match self.snapshot.state {
                ResourceStage1RunBindingState::Submitted => ResourceStage1RunBindingState::Running,
                _ => return Err(error(Stage1DirectErrorKind::InvalidTransition)),
            },
            Stage1BindingCommand::AgentFinalize { finalize_sha256 } => {
                validate_sha256(&finalize_sha256, "finalize_sha256")?;
                match self.snapshot.state {
                    ResourceStage1RunBindingState::Submitted
                    | ResourceStage1RunBindingState::Running => {
                        self.snapshot.agent_finalize_sha256 = Some(finalize_sha256);
                        ResourceStage1RunBindingState::AgentFinalized
                    }
                    _ => return Err(error(Stage1DirectErrorKind::InvalidTransition)),
                }
            }
            Stage1BindingCommand::RecordWorkbenchTerminal {
                terminal,
                error_code,
            } => match terminal {
                Stage1WorkbenchTerminalState::Succeeded => {
                    if error_code.is_some() {
                        return Err(error_at(
                            Stage1DirectErrorKind::InvalidBinding,
                            "workbench_error_code",
                        ));
                    }
                    if self.snapshot.state != ResourceStage1RunBindingState::AgentFinalized {
                        return Err(error(Stage1DirectErrorKind::MissingAgentFinalize));
                    }
                    self.snapshot.workbench_terminal_state = Some(terminal.as_str().to_owned());
                    self.snapshot.workbench_error_code = None;
                    // The durable binding remains AgentFinalized until the
                    // resource orchestrator validates the success and moves it
                    // to Confirmed. This is the A/B/C terminal gate.
                    ResourceStage1RunBindingState::AgentFinalized
                }
                Stage1WorkbenchTerminalState::Failed => {
                    if !is_cancellable_or_running(self.snapshot.state) {
                        return Err(error(Stage1DirectErrorKind::InvalidTransition));
                    }
                    self.snapshot.workbench_terminal_state = Some(terminal.as_str().to_owned());
                    self.snapshot.workbench_error_code = error_code;
                    ResourceStage1RunBindingState::Failed
                }
                Stage1WorkbenchTerminalState::Cancelled => {
                    if error_code.is_some() {
                        return Err(error_at(
                            Stage1DirectErrorKind::InvalidBinding,
                            "workbench_error_code",
                        ));
                    }
                    if self.snapshot.state != ResourceStage1RunBindingState::Cancelling {
                        return Err(error(Stage1DirectErrorKind::InvalidTransition));
                    }
                    self.snapshot.workbench_terminal_state = Some(terminal.as_str().to_owned());
                    self.snapshot.workbench_error_code = None;
                    ResourceStage1RunBindingState::Cancelled
                }
            },
            Stage1BindingCommand::RejectWorkbenchSuccess { error_code } => {
                if error_code.trim().is_empty() {
                    return Err(error_at(
                        Stage1DirectErrorKind::InvalidBinding,
                        "workbench_error_code",
                    ));
                }
                if !matches!(
                    self.snapshot.state,
                    ResourceStage1RunBindingState::Submitted
                        | ResourceStage1RunBindingState::Running
                ) {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                }
                self.snapshot.workbench_terminal_state = Some("succeeded".to_owned());
                self.snapshot.workbench_error_code = Some(error_code);
                ResourceStage1RunBindingState::Failed
            }
            Stage1BindingCommand::ConfirmByOrchestrator => {
                if self.snapshot.state != ResourceStage1RunBindingState::AgentFinalized
                    || self.snapshot.workbench_terminal_state.as_deref() != Some("succeeded")
                    || self.snapshot.agent_finalize_sha256.is_none()
                {
                    return Err(error(Stage1DirectErrorKind::MissingWorkbenchSuccess));
                }
                ResourceStage1RunBindingState::Confirmed
            }
            Stage1BindingCommand::RequestCancel => match self.snapshot.state {
                ResourceStage1RunBindingState::Prepared
                | ResourceStage1RunBindingState::Submitted
                | ResourceStage1RunBindingState::Running
                | ResourceStage1RunBindingState::AgentFinalized => {
                    ResourceStage1RunBindingState::Cancelling
                }
                ResourceStage1RunBindingState::Cancelling => {
                    return Err(error(Stage1DirectErrorKind::Cancelled));
                }
                _ => return Err(error(Stage1DirectErrorKind::Terminal)),
            },
            Stage1BindingCommand::AbandonPrepared => {
                if self.snapshot.state != ResourceStage1RunBindingState::Prepared {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                }
                if self.snapshot.workbench_terminal_state.is_some()
                    || self.snapshot.workbench_error_code.is_some()
                    || self.snapshot.agent_finalize_sha256.is_some()
                {
                    return Err(error(Stage1DirectErrorKind::InvalidBinding));
                }
                ResourceStage1RunBindingState::Cancelled
            }
            Stage1BindingCommand::Supersede => {
                // Host authority can disappear while a remote cancellation is
                // still pending.  That binding must no longer retain a
                // write-capable local context, so cancellation is superseded
                // without claiming that the Workbench itself confirmed it.
                if !matches!(
                    self.snapshot.state,
                    ResourceStage1RunBindingState::Prepared
                        | ResourceStage1RunBindingState::Submitted
                        | ResourceStage1RunBindingState::Running
                        | ResourceStage1RunBindingState::AgentFinalized
                        | ResourceStage1RunBindingState::Cancelling
                ) {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                }
                ResourceStage1RunBindingState::Superseded
            }
        };
        self.snapshot.state = next;
        self.snapshot.updated_at_unix_ms = updated_at_unix_ms;
        self.snapshot
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))
    }
}

/// Prepares the durable binding transition caused by a successful terminal
/// tool write. The caller persists this replacement in the *same* transaction
/// as the matching tool receipt and business rows. Keeping the receipt and
/// binding together prevents a crash from turning a completed A/B/C task into
/// an apparent text-only Workbench success during recovery.
pub(crate) fn finalize_binding_from_tool_receipt(
    binding: &ResourceStage1RunBinding,
    receipt: &ResourceStage1ToolReceipt,
    updated_at_unix_ms: u64,
) -> Result<Option<ResourceStage1RunBinding>, Stage1DirectError> {
    receipt
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
    if !receipt.agent_finalized {
        return Ok(None);
    }
    let mut lifecycle = Stage1BindingLifecycle::new(binding.clone())?;
    lifecycle.apply(
        binding.state,
        updated_at_unix_ms,
        Stage1BindingCommand::AgentFinalize {
            finalize_sha256: receipt.receipt_sha256.clone(),
        },
    )?;
    Ok(Some(lifecycle.into_snapshot()))
}

/// Revalidates a trusted context immediately before a typed write. The model
/// never supplies this context: its request contains only the fixed action and
/// business data. There is intentionally no SQL, database table, file path, or
/// caller-selected owner field in either side of this check.
pub fn authorize_tool_context(
    context: &ResourceStage1ToolContext,
    session: &ResourceStage1Session,
    binding: &ResourceStage1RunBinding,
    now_unix_ms: u64,
) -> Result<(), Stage1DirectError> {
    context
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::UnauthorizedToolContext))?;
    session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    binding
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
    if context.owner_id != session.owner_id {
        return Err(error(Stage1DirectErrorKind::OwnerMismatch));
    }
    if context.session_id != session.session_id || context.session_id != binding.session_id {
        return Err(error(Stage1DirectErrorKind::SessionMismatch));
    }
    if context.binding_id != binding.binding_id {
        return Err(error(Stage1DirectErrorKind::InvalidBinding));
    }
    if context.public_run_id != binding.public_run_id {
        return Err(error(Stage1DirectErrorKind::InvalidBinding));
    }
    if context.target_id != binding.target_id {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    if context.stage != binding.stage {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    }
    if context.generation != session.generation {
        return Err(error(Stage1DirectErrorKind::GenerationMismatch));
    }
    if context.source_fence_sha256 != session.source_fence_sha256 {
        return Err(error(Stage1DirectErrorKind::SourceFenceMismatch));
    }
    if now_unix_ms > context.expires_at_unix_ms || now_unix_ms > binding.expires_at_unix_ms {
        return Err(error(Stage1DirectErrorKind::UnauthorizedToolContext));
    }
    if sha256_hex(&context.private_token) != binding.private_token_sha256 {
        return Err(error(Stage1DirectErrorKind::UnauthorizedToolContext));
    }
    if !matches!(
        binding.state,
        ResourceStage1RunBindingState::Submitted | ResourceStage1RunBindingState::Running
    ) {
        return Err(error(Stage1DirectErrorKind::Terminal));
    }
    if matches!(
        session.status,
        ResourceStage1SessionStatus::Cancelling
            | ResourceStage1SessionStatus::Cancelled
            | ResourceStage1SessionStatus::Failed
            | ResourceStage1SessionStatus::SourceChanged
            | ResourceStage1SessionStatus::Published
    ) {
        return Err(error(Stage1DirectErrorKind::Cancelled));
    }
    Ok(())
}

/// Validates the complete protected gateway envelope, including that the
/// fixed model action belongs to the binding stage, before checking its
/// injected context against persisted state.
pub fn authorize_trusted_tool_call(
    call: &ResourceStage1TrustedToolCall,
    session: &ResourceStage1Session,
    binding: &ResourceStage1RunBinding,
    now_unix_ms: u64,
) -> Result<(), Stage1DirectError> {
    call.validate()
        .map_err(|_| error(Stage1DirectErrorKind::UnauthorizedToolContext))?;
    authorize_tool_context(&call.context, session, binding, now_unix_ms)
}

/// Persistence stays behind a narrow compare-and-swap boundary. The concrete
/// PostgreSQL adapter supplies the transaction and does not leak query strings
/// into this pure state machine.
pub trait Stage1RunBindingStore {
    type Error;

    fn load_binding(
        &self,
        binding_id: &str,
    ) -> Result<Option<ResourceStage1RunBinding>, Self::Error>;

    fn compare_and_swap_binding(
        &self,
        binding: &ResourceStage1RunBinding,
        expected_state: ResourceStage1RunBindingState,
    ) -> Result<bool, Self::Error>;
}

fn is_cancellable_or_running(state: ResourceStage1RunBindingState) -> bool {
    matches!(
        state,
        ResourceStage1RunBindingState::Prepared
            | ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized
    )
}

pub(crate) fn validate_sha256(value: &str, field: &str) -> Result<(), Stage1DirectError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(error_at(Stage1DirectErrorKind::InvalidBinding, field));
    }
    Ok(())
}

fn sha256_hex(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        ResourceStage1ReviewAtomicity, ResourceStage1Session, ResourceStage1SessionStage,
        ResourceStage1ToolContext, default_resource_index_classification_definitions,
    };

    use super::*;

    fn digest(letter: char) -> String {
        std::iter::repeat_n(letter, 64).collect()
    }

    fn session() -> ResourceStage1Session {
        let direct_prompt_catalog =
            yichen_contracts::default_resource_stage1_direct_prompt_catalog();
        let prompt_catalog_sha256 =
            yichen_contracts::resource_stage1_direct_prompt_catalog_sha256(&direct_prompt_catalog)
                .expect("fixed prompt catalog digest");
        ResourceStage1Session {
            session_id: "session_1".to_owned(),
            owner_id: "owner_1".to_owned(),
            batch_id: "batch_1".to_owned(),
            resource_id: 1,
            generation: 1,
            engine_id: "resource.stage1_direct.v1".to_owned(),
            stage: ResourceStage1SessionStage::Boundary,
            status: ResourceStage1SessionStatus::Running,
            paused_from_status: None,
            state_revision: 1,
            root_binding_sha256: digest('a'),
            source_fence_sha256: digest('b'),
            itemization_policy: json!({"version": 1}),
            itemization_policy_sha256: digest('c'),
            field_catalog: Vec::new(),
            field_catalog_sha256: digest('d'),
            classification_catalog_generation: 1,
            scheme_revision: 1,
            classification_definitions: default_resource_index_classification_definitions(),
            classification_catalog_sha256: digest('e'),
            direct_prompt_catalog,
            prompt_catalog_sha256,
            review_atomicity:
                ResourceStage1ReviewAtomicity::PerItemWithGroupSummaryAfterAllComplete,
            confirmed_draft_revision: None,
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    fn binding() -> ResourceStage1RunBinding {
        ResourceStage1RunBinding {
            binding_id: "binding_1".to_owned(),
            session_id: "session_1".to_owned(),
            target_id: "root_target".to_owned(),
            stage: ResourceStage1RunBindingStage::Boundary,
            semantic_revision: 1,
            public_run_id: "run_1".to_owned(),
            internal_job_id: "job_1".to_owned(),
            input_sha256: digest('1'),
            prompt_sha256: digest('2'),
            private_token_sha256: sha256_hex("opaque_token"),
            expires_at_unix_ms: 100,
            state: ResourceStage1RunBindingState::Prepared,
            agent_finalize_sha256: None,
            workbench_terminal_state: None,
            workbench_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    #[test]
    fn terminal_success_requires_agent_finalize_then_orchestrator_confirmation() {
        let mut lifecycle = Stage1BindingLifecycle::new(binding()).expect("binding");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Prepared,
                2,
                Stage1BindingCommand::Submit,
            )
            .expect("submit");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Submitted,
                3,
                Stage1BindingCommand::BeginRunning,
            )
            .expect("running");
        assert_eq!(
            lifecycle
                .apply(
                    ResourceStage1RunBindingState::Running,
                    4,
                    Stage1BindingCommand::RecordWorkbenchTerminal {
                        terminal: Stage1WorkbenchTerminalState::Succeeded,
                        error_code: None,
                    },
                )
                .expect_err("success without a direct-write finalize is invalid")
                .kind(),
            Stage1DirectErrorKind::MissingAgentFinalize
        );
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Running,
                4,
                Stage1BindingCommand::AgentFinalize {
                    finalize_sha256: digest('9'),
                },
            )
            .expect("finalize");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::AgentFinalized,
                5,
                Stage1BindingCommand::RecordWorkbenchTerminal {
                    terminal: Stage1WorkbenchTerminalState::Succeeded,
                    error_code: None,
                },
            )
            .expect("terminal success");
        assert_eq!(
            lifecycle.snapshot().state,
            ResourceStage1RunBindingState::AgentFinalized
        );
        lifecycle
            .apply(
                ResourceStage1RunBindingState::AgentFinalized,
                6,
                Stage1BindingCommand::ConfirmByOrchestrator,
            )
            .expect("orchestrator confirms successful finalized row");
        assert_eq!(
            lifecycle.snapshot().state,
            ResourceStage1RunBindingState::Confirmed
        );
    }

    #[test]
    fn final_tool_receipt_prepares_the_only_recoverable_agent_finalize_transition() {
        let mut active = binding();
        active.state = ResourceStage1RunBindingState::Running;
        let receipt = ResourceStage1ToolReceipt {
            receipt_sha256: digest('f'),
            current_revision: 2,
            written_row_count: 1,
            agent_finalized: true,
        };

        let finalized = finalize_binding_from_tool_receipt(&active, &receipt, 2)
            .expect("final receipt transition")
            .expect("final receipts must change the binding");
        assert_eq!(
            finalized.state,
            ResourceStage1RunBindingState::AgentFinalized
        );
        assert_eq!(finalized.agent_finalize_sha256, Some(digest('f')));
        assert!(
            finalize_binding_from_tool_receipt(
                &active,
                &ResourceStage1ToolReceipt {
                    agent_finalized: false,
                    ..receipt
                },
                2,
            )
            .expect("non-final receipt")
            .is_none()
        );
    }

    #[test]
    fn cancellation_stops_writes_and_requires_the_terminal_receipt() {
        let mut lifecycle = Stage1BindingLifecycle::new(binding()).expect("binding");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Prepared,
                2,
                Stage1BindingCommand::Submit,
            )
            .expect("submitted");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Submitted,
                3,
                Stage1BindingCommand::RequestCancel,
            )
            .expect("cancel requested once");
        assert_eq!(
            lifecycle
                .apply(
                    ResourceStage1RunBindingState::Cancelling,
                    4,
                    Stage1BindingCommand::ConfirmByOrchestrator,
                )
                .expect_err("cancel is not successful completion")
                .kind(),
            Stage1DirectErrorKind::MissingWorkbenchSuccess
        );
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Cancelling,
                4,
                Stage1BindingCommand::RecordWorkbenchTerminal {
                    terminal: Stage1WorkbenchTerminalState::Cancelled,
                    error_code: None,
                },
            )
            .expect("terminal cancellation");
        assert_eq!(
            lifecycle.snapshot().state,
            ResourceStage1RunBindingState::Cancelled
        );
    }

    #[test]
    fn abandoning_prepared_binding_records_no_remote_terminal_receipt() {
        let mut lifecycle = Stage1BindingLifecycle::new(binding()).expect("binding");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Prepared,
                2,
                Stage1BindingCommand::AbandonPrepared,
            )
            .expect("unsubmitted binding is cancelled locally");
        assert_eq!(
            lifecycle.snapshot().state,
            ResourceStage1RunBindingState::Cancelled
        );
        assert!(lifecycle.snapshot().workbench_terminal_state.is_none());
        assert!(lifecycle.snapshot().workbench_error_code.is_none());
        assert!(lifecycle.snapshot().agent_finalize_sha256.is_none());
    }

    #[test]
    fn authority_loss_supersedes_a_pending_remote_cancellation() {
        let mut lifecycle = Stage1BindingLifecycle::new(binding()).expect("binding");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Prepared,
                2,
                Stage1BindingCommand::Submit,
            )
            .expect("submitted");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Submitted,
                3,
                Stage1BindingCommand::RequestCancel,
            )
            .expect("cancelling");
        lifecycle
            .apply(
                ResourceStage1RunBindingState::Cancelling,
                4,
                Stage1BindingCommand::Supersede,
            )
            .expect("lost host authority closes the local write capability");
        assert_eq!(
            lifecycle.snapshot().state,
            ResourceStage1RunBindingState::Superseded
        );
    }

    #[test]
    fn trusted_context_rejects_a_stale_source_fence_before_any_write() {
        let mut binding = binding();
        binding.state = ResourceStage1RunBindingState::Running;
        let session = session();
        let mut context = ResourceStage1ToolContext {
            owner_id: "owner_1".to_owned(),
            session_id: "session_1".to_owned(),
            generation: 1,
            binding_id: "binding_1".to_owned(),
            public_run_id: "run_1".to_owned(),
            target_id: "root_target".to_owned(),
            stage: ResourceStage1RunBindingStage::Boundary,
            private_token: "opaque_token".to_owned(),
            source_fence_sha256: digest('b'),
            idempotency_key: "idem_1".to_owned(),
            expires_at_unix_ms: 50,
        };
        authorize_tool_context(&context, &session, &binding, 10).expect("valid context");
        context.source_fence_sha256 = digest('c');
        assert_eq!(
            authorize_tool_context(&context, &session, &binding, 10)
                .expect_err("source fence changed")
                .kind(),
            Stage1DirectErrorKind::SourceFenceMismatch
        );
    }

    #[test]
    fn trusted_context_rejects_a_recovered_wrong_private_token_before_any_write() {
        let mut binding = binding();
        binding.state = ResourceStage1RunBindingState::Running;
        let session = session();
        let context = ResourceStage1ToolContext {
            owner_id: "owner_1".to_owned(),
            session_id: "session_1".to_owned(),
            generation: 1,
            binding_id: "binding_1".to_owned(),
            public_run_id: "run_1".to_owned(),
            target_id: "root_target".to_owned(),
            stage: ResourceStage1RunBindingStage::Boundary,
            private_token: "wrong_recovered_token".to_owned(),
            source_fence_sha256: digest('b'),
            idempotency_key: "idem_1".to_owned(),
            expires_at_unix_ms: 50,
        };

        assert_eq!(
            authorize_tool_context(&context, &session, &binding, 10)
                .expect_err("a wrong recovered token must not authorize storage")
                .kind(),
            Stage1DirectErrorKind::UnauthorizedToolContext
        );
    }
}
