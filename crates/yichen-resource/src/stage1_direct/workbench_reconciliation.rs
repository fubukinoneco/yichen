//! Reconciles one persisted Stage 1 binding with the public Workbench run.
//!
//! The Workbench remains the sole authority for its task state.  This module
//! deliberately reads only its public run snapshot and emits guarded binding
//! replacements for a storage adapter to persist.  It never consumes normal
//! model text, schedules a retry, or submits another task.

use yichen_contracts::{
    LlmWorkbenchRunSnapshot, LlmWorkbenchRunState, ResourceStage1RunBinding,
    ResourceStage1RunBindingState,
};

use super::errors::{error, error_at};
use super::{
    Stage1BindingCommand, Stage1BindingLifecycle, Stage1DirectError, Stage1DirectErrorKind,
    Stage1WorkbenchTerminalState,
};

pub const RESOURCE_STAGE1_WORKBENCH_FAILED_CODE: &str = "resource.stage1_workbench_failed";
pub const RESOURCE_STAGE1_WORKBENCH_FINALIZE_MISSING_CODE: &str =
    "resource.stage1_workbench_finalize_missing";

/// The resource-side view of a public Workbench snapshot.  `Active` covers
/// planning, running and reviewing: those are normal long-task states and
/// must not be surfaced as a retry or a failed checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1WorkbenchRunDisposition {
    Active,
    Cancelling,
    Confirmed,
    Failed,
    Cancelled,
    RejectedMissingFinalize,
}

/// One compare-and-swap transition.  The storage adapter applies the steps in
/// order and can safely re-plan from a freshly loaded binding after a conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1BindingReconciliationTransition {
    pub expected_state: ResourceStage1RunBindingState,
    pub binding: ResourceStage1RunBinding,
}

/// A pure reconciliation plan for one `llm.run.get` snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1WorkbenchRunReconciliation {
    pub disposition: Stage1WorkbenchRunDisposition,
    pub transitions: Vec<Stage1BindingReconciliationTransition>,
}

/// The bounded Workbench fields that own Stage 1 reconciliation. Both a full
/// run detail response and a validated run-list summary can provide them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stage1WorkbenchRunObservation<'a> {
    pub run_id: &'a str,
    pub state: LlmWorkbenchRunState,
    pub cancel_requested: bool,
    pub error_code: Option<&'a str>,
}

/// Builds guarded binding transitions from one public Workbench snapshot.
///
/// The caller must use the returned `expected_state` for every write.  If a
/// process crashes after an intermediate transition, the next poll produces a
/// shorter idempotent plan from the durable binding rather than re-submitting
/// the task.  A successful Workbench run is accepted only after a typed-tool
/// finalization digest has already been stored by the gateway.
pub fn reconcile_stage1_workbench_run(
    binding: &ResourceStage1RunBinding,
    snapshot: &LlmWorkbenchRunSnapshot,
    now_unix_ms: u64,
) -> Result<Stage1WorkbenchRunReconciliation, Stage1DirectError> {
    snapshot
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
    reconcile_stage1_workbench_run_observation(
        binding,
        Stage1WorkbenchRunObservation {
            run_id: &snapshot.run_id,
            state: snapshot.state,
            cancel_requested: snapshot.cancel_requested,
            error_code: snapshot
                .error
                .as_ref()
                .and_then(|error| error.get("code"))
                .and_then(|code| code.as_str()),
        },
        now_unix_ms,
    )
}

/// Builds the same guarded transitions from a validated bounded observation.
/// This keeps terminal reconciliation available when an oversized or otherwise
/// invalid detail payload cannot be decoded but its list summary remains valid.
pub fn reconcile_stage1_workbench_run_observation(
    binding: &ResourceStage1RunBinding,
    observation: Stage1WorkbenchRunObservation<'_>,
    now_unix_ms: u64,
) -> Result<Stage1WorkbenchRunReconciliation, Stage1DirectError> {
    binding
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
    if observation.run_id != binding.public_run_id {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidBinding,
            "public_run_id",
        ));
    }
    if now_unix_ms < binding.updated_at_unix_ms {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidBinding,
            "updated_at_unix_ms",
        ));
    }

    let mut lifecycle = Stage1BindingLifecycle::new(binding.clone())?;
    let mut transitions = Vec::new();
    macro_rules! apply_transition {
        ($command:expr) => {
            apply_reconciliation_transition(
                &mut lifecycle,
                &mut transitions,
                now_unix_ms,
                $command,
            )?
        };
    }

    let disposition = match observation.state {
        LlmWorkbenchRunState::Planning
        | LlmWorkbenchRunState::Running
        | LlmWorkbenchRunState::Reviewing
            if !observation.cancel_requested =>
        {
            match lifecycle.snapshot().state {
                ResourceStage1RunBindingState::Submitted => {
                    apply_transition!(Stage1BindingCommand::BeginRunning);
                    Stage1WorkbenchRunDisposition::Active
                }
                ResourceStage1RunBindingState::Running
                | ResourceStage1RunBindingState::AgentFinalized => {
                    Stage1WorkbenchRunDisposition::Active
                }
                ResourceStage1RunBindingState::Confirmed => {
                    Stage1WorkbenchRunDisposition::Confirmed
                }
                ResourceStage1RunBindingState::Failed => Stage1WorkbenchRunDisposition::Failed,
                ResourceStage1RunBindingState::Cancelled => {
                    Stage1WorkbenchRunDisposition::Cancelled
                }
                ResourceStage1RunBindingState::Cancelling => {
                    Stage1WorkbenchRunDisposition::Cancelling
                }
                ResourceStage1RunBindingState::Prepared
                | ResourceStage1RunBindingState::Superseded => {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                }
            }
        }
        LlmWorkbenchRunState::Cancelling
        | LlmWorkbenchRunState::Planning
        | LlmWorkbenchRunState::Running
        | LlmWorkbenchRunState::Reviewing => match lifecycle.snapshot().state {
            ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized => {
                apply_transition!(Stage1BindingCommand::RequestCancel);
                Stage1WorkbenchRunDisposition::Cancelling
            }
            ResourceStage1RunBindingState::Cancelling => Stage1WorkbenchRunDisposition::Cancelling,
            ResourceStage1RunBindingState::Confirmed => Stage1WorkbenchRunDisposition::Confirmed,
            ResourceStage1RunBindingState::Failed => Stage1WorkbenchRunDisposition::Failed,
            ResourceStage1RunBindingState::Cancelled => Stage1WorkbenchRunDisposition::Cancelled,
            ResourceStage1RunBindingState::Prepared | ResourceStage1RunBindingState::Superseded => {
                return Err(error(Stage1DirectErrorKind::InvalidTransition));
            }
        },
        LlmWorkbenchRunState::Succeeded => match lifecycle.snapshot().state {
            ResourceStage1RunBindingState::AgentFinalized => {
                if lifecycle.snapshot().workbench_terminal_state.is_none() {
                    apply_transition!(Stage1BindingCommand::RecordWorkbenchTerminal {
                        terminal: Stage1WorkbenchTerminalState::Succeeded,
                        error_code: None,
                    });
                }
                if lifecycle.snapshot().state == ResourceStage1RunBindingState::AgentFinalized
                    && lifecycle.snapshot().workbench_terminal_state.as_deref() == Some("succeeded")
                {
                    apply_transition!(Stage1BindingCommand::ConfirmByOrchestrator);
                }
                Stage1WorkbenchRunDisposition::Confirmed
            }
            ResourceStage1RunBindingState::Confirmed => Stage1WorkbenchRunDisposition::Confirmed,
            ResourceStage1RunBindingState::Submitted | ResourceStage1RunBindingState::Running => {
                apply_transition!(Stage1BindingCommand::RejectWorkbenchSuccess {
                    error_code: RESOURCE_STAGE1_WORKBENCH_FINALIZE_MISSING_CODE.to_owned(),
                });
                Stage1WorkbenchRunDisposition::RejectedMissingFinalize
            }
            ResourceStage1RunBindingState::Cancelling => {
                apply_transition!(Stage1BindingCommand::RecordWorkbenchTerminal {
                    terminal: Stage1WorkbenchTerminalState::Cancelled,
                    error_code: None,
                });
                Stage1WorkbenchRunDisposition::Cancelled
            }
            ResourceStage1RunBindingState::Failed => Stage1WorkbenchRunDisposition::Failed,
            ResourceStage1RunBindingState::Cancelled => Stage1WorkbenchRunDisposition::Cancelled,
            ResourceStage1RunBindingState::Prepared | ResourceStage1RunBindingState::Superseded => {
                return Err(error(Stage1DirectErrorKind::InvalidTransition));
            }
        },
        LlmWorkbenchRunState::Failed => match lifecycle.snapshot().state {
            ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized => {
                apply_transition!(Stage1BindingCommand::RecordWorkbenchTerminal {
                    terminal: Stage1WorkbenchTerminalState::Failed,
                    error_code: Some(workbench_error_code(observation.error_code)),
                });
                Stage1WorkbenchRunDisposition::Failed
            }
            ResourceStage1RunBindingState::Cancelling => {
                apply_transition!(Stage1BindingCommand::RecordWorkbenchTerminal {
                    terminal: Stage1WorkbenchTerminalState::Cancelled,
                    error_code: None,
                });
                Stage1WorkbenchRunDisposition::Cancelled
            }
            ResourceStage1RunBindingState::Confirmed => Stage1WorkbenchRunDisposition::Confirmed,
            ResourceStage1RunBindingState::Failed => Stage1WorkbenchRunDisposition::Failed,
            ResourceStage1RunBindingState::Cancelled => Stage1WorkbenchRunDisposition::Cancelled,
            ResourceStage1RunBindingState::Prepared | ResourceStage1RunBindingState::Superseded => {
                return Err(error(Stage1DirectErrorKind::InvalidTransition));
            }
        },
        LlmWorkbenchRunState::Cancelled => match lifecycle.snapshot().state {
            ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized => {
                apply_transition!(Stage1BindingCommand::RequestCancel);
                apply_transition!(Stage1BindingCommand::RecordWorkbenchTerminal {
                    terminal: Stage1WorkbenchTerminalState::Cancelled,
                    error_code: None,
                });
                Stage1WorkbenchRunDisposition::Cancelled
            }
            ResourceStage1RunBindingState::Cancelling => {
                apply_transition!(Stage1BindingCommand::RecordWorkbenchTerminal {
                    terminal: Stage1WorkbenchTerminalState::Cancelled,
                    error_code: None,
                });
                Stage1WorkbenchRunDisposition::Cancelled
            }
            ResourceStage1RunBindingState::Confirmed => Stage1WorkbenchRunDisposition::Confirmed,
            ResourceStage1RunBindingState::Failed => Stage1WorkbenchRunDisposition::Failed,
            ResourceStage1RunBindingState::Cancelled => Stage1WorkbenchRunDisposition::Cancelled,
            ResourceStage1RunBindingState::Prepared | ResourceStage1RunBindingState::Superseded => {
                return Err(error(Stage1DirectErrorKind::InvalidTransition));
            }
        },
    };

    Ok(Stage1WorkbenchRunReconciliation {
        disposition,
        transitions,
    })
}

fn apply_reconciliation_transition(
    lifecycle: &mut Stage1BindingLifecycle,
    transitions: &mut Vec<Stage1BindingReconciliationTransition>,
    now_unix_ms: u64,
    command: Stage1BindingCommand,
) -> Result<(), Stage1DirectError> {
    let expected_state = lifecycle.snapshot().state;
    lifecycle.apply(expected_state, now_unix_ms, command)?;
    transitions.push(Stage1BindingReconciliationTransition {
        expected_state,
        binding: lifecycle.snapshot().clone(),
    });
    Ok(())
}

fn workbench_error_code(error_code: Option<&str>) -> String {
    error_code
        .filter(|code| is_safe_error_code(code))
        .unwrap_or(RESOURCE_STAGE1_WORKBENCH_FAILED_CODE)
        .to_owned()
}

fn is_safe_error_code(value: &str) -> bool {
    let mut segments = value.split('.');
    let Some(first) = segments.next() else {
        return false;
    };
    let Some(second) = segments.next() else {
        return false;
    };
    value.len() <= 128
        && value.is_ascii()
        && is_safe_error_code_segment(first)
        && is_safe_error_code_segment(second)
        && segments.all(is_safe_error_code_segment)
}

fn is_safe_error_code_segment(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        LlmToolboxRoute, LlmWorkbenchRunAttempt, LlmWorkbenchRunAttemptState,
        LlmWorkbenchRunSnapshot, LlmWorkbenchRunTaskSnapshot, LlmWorkbenchRunTaskState,
        ResourceStage1RunBindingStage,
    };

    use super::*;
    use crate::stage1_direct::test_fixtures;

    fn snapshot(state: LlmWorkbenchRunState) -> LlmWorkbenchRunSnapshot {
        LlmWorkbenchRunSnapshot {
            schema_version: "1.0".to_owned(),
            run_id: "run_boundary".to_owned(),
            agent_name: "资源索引智能体".to_owned(),
            origin: yichen_contracts::LlmWorkbenchRunOrigin {
                kind: "resource_stage".to_owned(),
                source_id: "resource_stage1".to_owned(),
                display_label: "资源管理器：第一阶段索引".to_owned(),
            },
            state,
            phase: None,
            goal: "index a resource".to_owned(),
            planned_by_controller: true,
            resolved_route: LlmToolboxRoute {
                channel_id: "openai".to_owned(),
                model_id: "model_1".to_owned(),
                definition_fingerprint: "a".repeat(64),
            },
            cancel_requested: false,
            active_deadline_at_unix_ms: None,
            tool_calls_used: None,
            protocol_corrections: None,
            usage: None,
            compaction_count: None,
            event_cursor: None,
            planner_attempts: vec![LlmWorkbenchRunAttempt {
                attempt_id: "planner_1".to_owned(),
                state: LlmWorkbenchRunAttemptState::Succeeded,
                llm_task_id: None,
                created_at_unix_ms: 1,
                updated_at_unix_ms: 2,
                error: None,
                usage: None,
                tool_calls: None,
                protocol_corrections: None,
                compaction_count: None,
                deadline_at_unix_ms: None,
                execution_transcript: Some(Vec::new()),
            }],
            tasks: vec![LlmWorkbenchRunTaskSnapshot {
                task_id: "task_1".to_owned(),
                title: "resource stage".to_owned(),
                depends_on: Vec::new(),
                state: LlmWorkbenchRunTaskState::Submitted,
                attempts: Vec::new(),
                error: None,
            }],
            reviewer_attempts: Vec::new(),
            final_output: None,
            artifacts: Vec::new(),
            error: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
            revision: 1,
        }
    }

    fn submitted_binding() -> ResourceStage1RunBinding {
        let mut binding = test_fixtures::binding(ResourceStage1RunBindingStage::Boundary, "root");
        binding.state = ResourceStage1RunBindingState::Submitted;
        binding
    }

    fn finalized_binding() -> ResourceStage1RunBinding {
        let mut binding = submitted_binding();
        binding.state = ResourceStage1RunBindingState::AgentFinalized;
        binding.agent_finalize_sha256 = Some(test_fixtures::digest('9'));
        binding
    }

    #[test]
    fn planning_running_and_reviewing_are_normal_active_wait_states() {
        for state in [
            LlmWorkbenchRunState::Planning,
            LlmWorkbenchRunState::Running,
            LlmWorkbenchRunState::Reviewing,
        ] {
            let plan = reconcile_stage1_workbench_run(&submitted_binding(), &snapshot(state), 3)
                .expect("normal workbench wait state");
            assert_eq!(plan.disposition, Stage1WorkbenchRunDisposition::Active);
            assert_eq!(plan.transitions.len(), 1);
            assert_eq!(
                plan.transitions[0].binding.state,
                ResourceStage1RunBindingState::Running
            );
        }
    }

    #[test]
    fn successful_finalized_run_requires_no_text_parse_and_confirms_in_order() {
        let plan = reconcile_stage1_workbench_run(
            &finalized_binding(),
            &snapshot(LlmWorkbenchRunState::Succeeded),
            3,
        )
        .expect("direct-write finalization is enough");

        assert_eq!(plan.disposition, Stage1WorkbenchRunDisposition::Confirmed);
        assert_eq!(plan.transitions.len(), 2);
        assert_eq!(
            plan.transitions[0]
                .binding
                .workbench_terminal_state
                .as_deref(),
            Some("succeeded")
        );
        assert_eq!(
            plan.transitions[1].binding.state,
            ResourceStage1RunBindingState::Confirmed
        );
        assert!(
            snapshot(LlmWorkbenchRunState::Succeeded)
                .final_output
                .is_none()
        );
    }

    #[test]
    fn successful_run_without_final_tool_receipt_is_rejected_not_parsed() {
        let mut binding = submitted_binding();
        binding.state = ResourceStage1RunBindingState::Running;
        let mut run = snapshot(LlmWorkbenchRunState::Succeeded);
        run.final_output = Some(json!({"looks": "like structured model text"}));

        let plan = reconcile_stage1_workbench_run(&binding, &run, 3)
            .expect("missing finalization produces an explicit binding failure");
        assert_eq!(
            plan.disposition,
            Stage1WorkbenchRunDisposition::RejectedMissingFinalize
        );
        assert_eq!(plan.transitions.len(), 1);
        assert_eq!(
            plan.transitions[0].binding.state,
            ResourceStage1RunBindingState::Failed
        );
        assert_eq!(
            plan.transitions[0]
                .binding
                .workbench_terminal_state
                .as_deref(),
            Some("succeeded")
        );
        assert_eq!(
            plan.transitions[0].binding.workbench_error_code.as_deref(),
            Some(RESOURCE_STAGE1_WORKBENCH_FINALIZE_MISSING_CODE)
        );
    }

    #[test]
    fn cancelled_run_is_not_resubmitted_and_maps_to_terminal_cancel() {
        let plan = reconcile_stage1_workbench_run(
            &submitted_binding(),
            &snapshot(LlmWorkbenchRunState::Cancelled),
            3,
        )
        .expect("cancelled run has a deterministic terminal binding");
        assert_eq!(plan.disposition, Stage1WorkbenchRunDisposition::Cancelled);
        assert_eq!(plan.transitions.len(), 2);
        assert_eq!(
            plan.transitions
                .last()
                .expect("terminal transition")
                .binding
                .state,
            ResourceStage1RunBindingState::Cancelled
        );
    }

    #[test]
    fn workbench_failure_preserves_safe_terminal_error_codes() {
        for code in [
            "llm.provider_rate_limited",
            "llm.agent_progress_exhausted",
            "llm.protocol_corrections_exhausted",
            "llm.terminal_tool_required",
            "llm.tool_no_progress",
        ] {
            let mut run = snapshot(LlmWorkbenchRunState::Failed);
            run.error = Some(json!({"code": code}));
            let plan = reconcile_stage1_workbench_run(&submitted_binding(), &run, 3)
                .expect("failed workbench run");
            assert_eq!(plan.disposition, Stage1WorkbenchRunDisposition::Failed);
            assert_eq!(
                plan.transitions[0].binding.workbench_error_code.as_deref(),
                Some(code),
                "{code}"
            );
        }
    }

    #[test]
    fn failed_summary_observation_preserves_the_terminal_error_code() {
        let plan = reconcile_stage1_workbench_run_observation(
            &submitted_binding(),
            Stage1WorkbenchRunObservation {
                run_id: "run_boundary",
                state: LlmWorkbenchRunState::Failed,
                cancel_requested: false,
                error_code: Some("llm.tool_package_host_failed"),
            },
            3,
        )
        .expect("a validated failed summary is sufficient for terminal reconciliation");

        assert_eq!(plan.disposition, Stage1WorkbenchRunDisposition::Failed);
        assert_eq!(plan.transitions.len(), 1);
        assert_eq!(
            plan.transitions[0].binding.state,
            ResourceStage1RunBindingState::Failed
        );
        assert_eq!(
            plan.transitions[0].binding.workbench_error_code.as_deref(),
            Some("llm.tool_package_host_failed")
        );
    }

    #[test]
    fn public_snapshot_must_match_the_bound_run() {
        let mut run = snapshot(LlmWorkbenchRunState::Running);
        run.run_id = "different_run".to_owned();
        assert_eq!(
            reconcile_stage1_workbench_run(&submitted_binding(), &run, 3)
                .expect_err("wrong public run is never reconciled")
                .kind(),
            Stage1DirectErrorKind::InvalidBinding
        );
    }
}
