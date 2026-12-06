//! Pure scheduling rules for the direct Stage 1 chain.
//!
//! A desktop adapter owns the actual submit/get/cancel calls.  This module
//! only selects the next safe operation from durable rows, so a poll that
//! observes normal Workbench latency never becomes a retry and a paused
//! session never schedules fresh B/C work.

use yichen_contracts::{
    ResourceStage1PendingFactField, ResourceStage1PendingFactTarget, ResourceStage1ResearchStatus,
    ResourceStage1RunBinding, ResourceStage1RunBindingStage, ResourceStage1RunBindingState,
    ResourceStage1Session, ResourceStage1SessionStage, ResourceStage1SessionStatus,
};

use super::errors::{error, error_at};
use super::{Stage1DirectError, Stage1DirectErrorKind, all_targets_ready_for_review};

/// Read-only durable input used by a resource-side scheduler pass.
#[derive(Clone, Copy, Debug)]
pub struct Stage1DirectScheduleSnapshot<'a> {
    pub session: &'a ResourceStage1Session,
    pub bindings: &'a [ResourceStage1RunBinding],
    pub targets: &'a [ResourceStage1PendingFactTarget],
    pub fields: &'a [ResourceStage1PendingFactField],
}

/// One action is returned at a time.  Repeating the scheduler after the action
/// has been durably applied makes recovery deterministic and prevents a burst
/// of duplicate long-running tasks after restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage1DirectScheduleAction {
    StartBoundarySession,
    CreateBoundaryBinding,
    BeginResearchSession,
    BeginVerificationWave,
    SubmitBinding {
        binding_id: String,
        public_run_id: String,
    },
    PollBinding {
        binding_id: String,
        public_run_id: String,
    },
    CancelBinding {
        binding_id: String,
        public_run_id: String,
    },
    /// A prepared binding has never been submitted to the Workbench, so it
    /// must be closed locally instead of issuing a fictitious remote cancel.
    AbandonPreparedBinding {
        binding_id: String,
    },
    /// All live bindings have reached a terminal state while the session is
    /// cancelling. The storage adapter performs the final guarded session
    /// transition atomically with its live-binding check.
    FinalizeCancellation,
    StartResearch {
        target_id: String,
    },
    StartVerification {
        target_id: String,
    },
    OpenReview,
    AwaitStructureReview,
    AwaitPaused,
    AwaitCancellation,
    AwaitReview,
    AwaitTerminal,
    AwaitHandoff,
}

/// Chooses the next safe resource action.  It does not infer model results,
/// fabricate a task, or interpret a normal LLM response.
pub fn next_stage1_direct_schedule_action(
    snapshot: Stage1DirectScheduleSnapshot<'_>,
) -> Result<Stage1DirectScheduleAction, Stage1DirectError> {
    validate_snapshot(snapshot)?;

    if is_terminal_session(snapshot.session.status) {
        return Ok(Stage1DirectScheduleAction::AwaitTerminal);
    }
    if snapshot.session.status == ResourceStage1SessionStatus::Cancelling {
        return next_cancelling_action(snapshot);
    }
    if snapshot.session.status == ResourceStage1SessionStatus::Paused {
        return next_paused_action(snapshot);
    }

    match snapshot.session.stage {
        ResourceStage1SessionStage::Boundary => next_boundary_action(snapshot),
        ResourceStage1SessionStage::StructureReview => {
            if snapshot.session.status == ResourceStage1SessionStatus::Waiting {
                Ok(Stage1DirectScheduleAction::AwaitStructureReview)
            } else {
                Err(error(Stage1DirectErrorKind::InvalidTransition))
            }
        }
        ResourceStage1SessionStage::Research | ResourceStage1SessionStage::Verification => {
            next_fact_chain_action(snapshot)
        }
        ResourceStage1SessionStage::Review => {
            if snapshot.session.status == ResourceStage1SessionStatus::ReviewReady {
                Ok(Stage1DirectScheduleAction::AwaitReview)
            } else {
                Err(error(Stage1DirectErrorKind::InvalidTransition))
            }
        }
        ResourceStage1SessionStage::Publishing => Ok(Stage1DirectScheduleAction::AwaitTerminal),
    }
}

fn next_boundary_action(
    snapshot: Stage1DirectScheduleSnapshot<'_>,
) -> Result<Stage1DirectScheduleAction, Stage1DirectError> {
    match snapshot.session.status {
        ResourceStage1SessionStatus::Queued => Ok(Stage1DirectScheduleAction::StartBoundarySession),
        ResourceStage1SessionStatus::Running => {
            let binding =
                only_live_binding(snapshot, ResourceStage1RunBindingStage::Boundary, None)?;
            match binding {
                Some(binding) => binding_action(binding),
                None => Ok(Stage1DirectScheduleAction::CreateBoundaryBinding),
            }
        }
        _ => Err(error(Stage1DirectErrorKind::InvalidTransition)),
    }
}

fn next_fact_chain_action(
    snapshot: Stage1DirectScheduleSnapshot<'_>,
) -> Result<Stage1DirectScheduleAction, Stage1DirectError> {
    if snapshot.session.stage == ResourceStage1SessionStage::Research
        && snapshot.session.status == ResourceStage1SessionStatus::Queued
    {
        return Ok(Stage1DirectScheduleAction::BeginResearchSession);
    }
    if snapshot.session.status != ResourceStage1SessionStatus::Running {
        return Err(error(Stage1DirectErrorKind::InvalidTransition));
    }

    if let Some(binding) = first_live_binding(snapshot)? {
        return binding_action(binding);
    }

    if let Some(target) = snapshot
        .targets
        .iter()
        .filter(|target| target.research_status == ResourceStage1ResearchStatus::Queued)
        .min_by(|left, right| left.target_id.cmp(&right.target_id))
    {
        return Ok(Stage1DirectScheduleAction::StartResearch {
            target_id: target.target_id.clone(),
        });
    }

    if all_targets_ready_for_review(snapshot.session, snapshot.targets, snapshot.fields) {
        return Ok(Stage1DirectScheduleAction::OpenReview);
    }

    Ok(Stage1DirectScheduleAction::AwaitHandoff)
}

fn next_paused_action(
    snapshot: Stage1DirectScheduleSnapshot<'_>,
) -> Result<Stage1DirectScheduleAction, Stage1DirectError> {
    if let Some(binding) = first_live_binding(snapshot)? {
        return match binding.state {
            ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized
            | ResourceStage1RunBindingState::Cancelling => {
                Ok(Stage1DirectScheduleAction::PollBinding {
                    binding_id: binding.binding_id.clone(),
                    public_run_id: binding.public_run_id.clone(),
                })
            }
            ResourceStage1RunBindingState::Prepared => Ok(Stage1DirectScheduleAction::AwaitPaused),
            _ => Err(error(Stage1DirectErrorKind::InvalidTransition)),
        };
    }
    Ok(Stage1DirectScheduleAction::AwaitPaused)
}

fn next_cancelling_action(
    snapshot: Stage1DirectScheduleSnapshot<'_>,
) -> Result<Stage1DirectScheduleAction, Stage1DirectError> {
    if let Some(binding) = first_live_binding(snapshot)? {
        return match binding.state {
            ResourceStage1RunBindingState::Prepared => {
                Ok(Stage1DirectScheduleAction::AbandonPreparedBinding {
                    binding_id: binding.binding_id.clone(),
                })
            }
            ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized => {
                Ok(Stage1DirectScheduleAction::CancelBinding {
                    binding_id: binding.binding_id.clone(),
                    public_run_id: binding.public_run_id.clone(),
                })
            }
            ResourceStage1RunBindingState::Cancelling => {
                Ok(Stage1DirectScheduleAction::PollBinding {
                    binding_id: binding.binding_id.clone(),
                    public_run_id: binding.public_run_id.clone(),
                })
            }
            _ => Err(error(Stage1DirectErrorKind::InvalidTransition)),
        };
    }
    Ok(Stage1DirectScheduleAction::FinalizeCancellation)
}

fn binding_action(
    binding: &ResourceStage1RunBinding,
) -> Result<Stage1DirectScheduleAction, Stage1DirectError> {
    match binding.state {
        ResourceStage1RunBindingState::Prepared => Ok(Stage1DirectScheduleAction::SubmitBinding {
            binding_id: binding.binding_id.clone(),
            public_run_id: binding.public_run_id.clone(),
        }),
        ResourceStage1RunBindingState::Submitted
        | ResourceStage1RunBindingState::Running
        | ResourceStage1RunBindingState::AgentFinalized
        | ResourceStage1RunBindingState::Cancelling => {
            Ok(Stage1DirectScheduleAction::PollBinding {
                binding_id: binding.binding_id.clone(),
                public_run_id: binding.public_run_id.clone(),
            })
        }
        _ => Err(error(Stage1DirectErrorKind::InvalidTransition)),
    }
}

fn first_live_binding(
    snapshot: Stage1DirectScheduleSnapshot<'_>,
) -> Result<Option<&ResourceStage1RunBinding>, Stage1DirectError> {
    let mut candidates = snapshot
        .bindings
        .iter()
        .filter(|binding| is_live_binding(binding.state))
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        (
            binding_stage_sort_key(left.stage),
            left.target_id.as_str(),
            left.binding_id.as_str(),
        )
            .cmp(&(
                binding_stage_sort_key(right.stage),
                right.target_id.as_str(),
                right.binding_id.as_str(),
            ))
    });
    ensure_no_duplicate_live_binding(&candidates)?;
    Ok(candidates.into_iter().next())
}

fn only_live_binding<'a>(
    snapshot: Stage1DirectScheduleSnapshot<'a>,
    stage: ResourceStage1RunBindingStage,
    target_id: Option<&str>,
) -> Result<Option<&'a ResourceStage1RunBinding>, Stage1DirectError> {
    let candidates = snapshot
        .bindings
        .iter()
        .filter(|binding| {
            binding.stage == stage
                && target_id.is_none_or(|target_id| binding.target_id == target_id)
                && is_live_binding(binding.state)
        })
        .collect::<Vec<_>>();
    if candidates.len() > 1 {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidBinding,
            "active_binding",
        ));
    }
    Ok(candidates.into_iter().next())
}

fn ensure_no_duplicate_live_binding(
    bindings: &[&ResourceStage1RunBinding],
) -> Result<(), Stage1DirectError> {
    let mut seen = std::collections::BTreeSet::new();
    for binding in bindings {
        let key = (
            binding_stage_sort_key(binding.stage),
            binding.target_id.as_str(),
        );
        if !seen.insert(key) {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidBinding,
                "active_binding",
            ));
        }
    }
    Ok(())
}

fn validate_snapshot(snapshot: Stage1DirectScheduleSnapshot<'_>) -> Result<(), Stage1DirectError> {
    snapshot
        .session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    for binding in snapshot.bindings {
        binding
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
        if binding.session_id != snapshot.session.session_id {
            return Err(error(Stage1DirectErrorKind::SessionMismatch));
        }
    }
    for target in snapshot.targets {
        target
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
        if target.session_id != snapshot.session.session_id
            || target.generation != snapshot.session.generation
        {
            return Err(error(Stage1DirectErrorKind::TargetMismatch));
        }
    }
    for field in snapshot.fields {
        field
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
        if field.session_id != snapshot.session.session_id
            || field.generation != snapshot.session.generation
        {
            return Err(error(Stage1DirectErrorKind::TargetMismatch));
        }
    }
    Ok(())
}

const fn is_live_binding(state: ResourceStage1RunBindingState) -> bool {
    matches!(
        state,
        ResourceStage1RunBindingState::Prepared
            | ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized
            | ResourceStage1RunBindingState::Cancelling
    )
}

const fn is_terminal_session(status: ResourceStage1SessionStatus) -> bool {
    matches!(
        status,
        ResourceStage1SessionStatus::Cancelled
            | ResourceStage1SessionStatus::Failed
            | ResourceStage1SessionStatus::SourceChanged
            | ResourceStage1SessionStatus::Published
    )
}

const fn binding_stage_sort_key(stage: ResourceStage1RunBindingStage) -> u8 {
    match stage {
        ResourceStage1RunBindingStage::Boundary => 0,
        ResourceStage1RunBindingStage::Research => 1,
        ResourceStage1RunBindingStage::Verification => 2,
    }
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        ResourceStage1ReviewKind, ResourceStage1ReviewState, ResourceStage1VerificationStatus,
    };

    use super::*;
    use crate::stage1_direct::test_fixtures;

    fn snapshot<'a>(
        session: &'a ResourceStage1Session,
        bindings: &'a [ResourceStage1RunBinding],
        targets: &'a [ResourceStage1PendingFactTarget],
        fields: &'a [ResourceStage1PendingFactField],
    ) -> Stage1DirectScheduleSnapshot<'a> {
        Stage1DirectScheduleSnapshot {
            session,
            bindings,
            targets,
            fields,
        }
    }

    fn confirmed_research_target(
        mut target: ResourceStage1PendingFactTarget,
    ) -> ResourceStage1PendingFactTarget {
        target.identity_research_revision_sha256 = Some(test_fixtures::digest('3'));
        target.classification_research_revision_sha256 = Some(test_fixtures::digest('4'));
        target.research_revision_sha256 = Some(test_fixtures::digest('5'));
        target
    }

    #[test]
    fn boundary_moves_from_session_start_to_one_prepared_binding_submission() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Boundary);
        session.status = ResourceStage1SessionStatus::Queued;
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[], &[], &[]))
                .expect("queued A session"),
            Stage1DirectScheduleAction::StartBoundarySession
        );

        session.status = ResourceStage1SessionStatus::Running;
        let mut binding = test_fixtures::binding(ResourceStage1RunBindingStage::Boundary, "root");
        binding.state = ResourceStage1RunBindingState::Prepared;
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[binding], &[], &[]))
                .expect("prepared A binding"),
            Stage1DirectScheduleAction::SubmitBinding {
                binding_id: "binding_boundary".to_owned(),
                public_run_id: "run_boundary".to_owned(),
            }
        );
    }

    #[test]
    fn normal_workbench_latency_polls_without_scheduling_another_target() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Running;
        let mut target = test_fixtures::target(
            ResourceStage1ResearchStatus::Queued,
            ResourceStage1VerificationStatus::NotStarted,
        );
        target.target_id = "target_b".to_owned();
        let mut binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_a");
        binding.state = ResourceStage1RunBindingState::Running;
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[binding], &[target], &[]))
                .expect("existing B task is normal work"),
            Stage1DirectScheduleAction::PollBinding {
                binding_id: "binding_research".to_owned(),
                public_run_id: "run_research".to_owned(),
            }
        );
    }

    #[test]
    fn pause_polls_already_submitted_task_but_never_starts_c() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Paused;
        session.paused_from_status = Some(ResourceStage1SessionStatus::Running);
        let mut target = confirmed_research_target(test_fixtures::target(
            ResourceStage1ResearchStatus::Confirmed,
            ResourceStage1VerificationStatus::NotStarted,
        ));
        target.writer_research_run_id = Some("run_research".to_owned());
        let mut binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        binding.state = ResourceStage1RunBindingState::AgentFinalized;
        binding.agent_finalize_sha256 = Some(test_fixtures::digest('9'));
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[binding], &[target], &[]))
                .expect("submitted work may reach its checkpoint"),
            Stage1DirectScheduleAction::PollBinding {
                binding_id: "binding_research".to_owned(),
                public_run_id: "run_research".to_owned(),
            }
        );
    }

    #[test]
    fn confirmed_research_moves_on_to_the_next_queued_target_without_verification() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Running;
        let mut target = confirmed_research_target(test_fixtures::target(
            ResourceStage1ResearchStatus::Confirmed,
            ResourceStage1VerificationStatus::NotApplicable,
        ));
        target.writer_research_run_id = Some("run_research".to_owned());
        target.review_state = ResourceStage1ReviewState::Pending;
        let mut queued = test_fixtures::target(
            ResourceStage1ResearchStatus::Queued,
            ResourceStage1VerificationStatus::NotStarted,
        );
        queued.target_id = "target_2".to_owned();
        let targets = [target, queued];
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[], &targets, &[]))
                .expect("confirmed research does not create a verification run"),
            Stage1DirectScheduleAction::StartResearch {
                target_id: "target_2".to_owned(),
            }
        );
    }

    #[test]
    fn cancelling_requests_one_cancel_then_only_polls() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Cancelling;
        let mut binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        binding.state = ResourceStage1RunBindingState::Running;
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[binding.clone()], &[], &[]))
                .expect("active task gets one cancel action"),
            Stage1DirectScheduleAction::CancelBinding {
                binding_id: "binding_research".to_owned(),
                public_run_id: "run_research".to_owned(),
            }
        );
        binding.state = ResourceStage1RunBindingState::Cancelling;
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[binding], &[], &[]))
                .expect("cancel waits on the same run"),
            Stage1DirectScheduleAction::PollBinding {
                binding_id: "binding_research".to_owned(),
                public_run_id: "run_research".to_owned(),
            }
        );
    }

    #[test]
    fn cancelling_abandons_a_prepared_binding_then_finalizes_locally() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Cancelling;
        let mut binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        binding.state = ResourceStage1RunBindingState::Prepared;
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[binding], &[], &[]))
                .expect("prepared work is closed locally"),
            Stage1DirectScheduleAction::AbandonPreparedBinding {
                binding_id: "binding_research".to_owned(),
            }
        );
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[], &[], &[]))
                .expect("cancellation can complete without an external run"),
            Stage1DirectScheduleAction::FinalizeCancellation
        );
    }

    #[test]
    fn duplicate_active_binding_for_one_target_is_a_hard_conflict() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let first = test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        let mut second = first.clone();
        second.binding_id = "binding_research_2".to_owned();
        second.public_run_id = "run_research_2".to_owned();
        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[first, second], &[], &[]))
                .expect_err("two live B bindings may not share a target")
                .kind(),
            Stage1DirectErrorKind::InvalidBinding
        );
    }

    #[test]
    fn complete_confirmed_rows_open_review_only_after_the_field_gate() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Running;
        let mut target = confirmed_research_target(test_fixtures::target(
            ResourceStage1ResearchStatus::Confirmed,
            ResourceStage1VerificationStatus::NotApplicable,
        ));
        target.writer_research_run_id = Some("run_research".to_owned());
        target.review_state = ResourceStage1ReviewState::Pending;
        target.review_kind = ResourceStage1ReviewKind::Normal;

        let mut field = test_fixtures::field();
        field.field_contract_sha256 = {
            use sha2::{Digest, Sha256};
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&session.field_catalog[0]).expect("contract"))
            )
        };
        field.research_state = yichen_contracts::ResourceStage1FactState::Known;
        field.candidate_value = Some(serde_json::json!("Example"));
        field.research_revision_sha256 = Some(test_fixtures::digest('3'));
        field.row_revision = 2;

        assert_eq!(
            next_stage1_direct_schedule_action(snapshot(&session, &[], &[target], &[field]))
                .expect("complete rows open review"),
            Stage1DirectScheduleAction::OpenReview
        );
    }
}
