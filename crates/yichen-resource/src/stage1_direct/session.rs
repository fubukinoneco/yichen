//! Session-level orchestration rules for the Stage 1 direct-write engine.

use yichen_contracts::{
    ResourceStage1RunBinding, ResourceStage1RunBindingStage, ResourceStage1RunBindingState,
    ResourceStage1Session, ResourceStage1SessionStage, ResourceStage1SessionStatus,
};

use super::errors::{Stage1DirectError, Stage1DirectErrorKind, error, error_at};

pub type Stage1SessionSnapshot = ResourceStage1Session;
pub type Stage1SessionStage = ResourceStage1SessionStage;
pub type Stage1SessionStatus = ResourceStage1SessionStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1TargetGate {
    Closed,
    StructureReview,
    ResearchReady { confirmed_draft_revision: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage1SessionCommand {
    StartBoundary,
    ConfirmBoundaryComplete {
        confirmed_draft_revision: u64,
    },
    ConfirmBoundaryNeedsReview {
        draft_revision: u64,
    },
    ConfirmStructureReview {
        confirmed_draft_revision: u64,
    },
    BeginResearch,
    /// This is an aggregate UI/progress transition after all B runs eligible
    /// for C have been confirmed. Per-target B -> C authorization is checked
    /// separately by `allow_verification_from_research_binding`.
    BeginVerificationWave {
        all_research_targets_ready: bool,
    },
    OpenFactReview {
        all_targets_ready: bool,
    },
    BeginPublishing,
    MarkPublished,
    Pause,
    Resume,
    RequestCancel,
    /// Cancellation stops new work, but already confirmed B/C targets may be
    /// retained as an independently reviewable subset. The storage adapter
    /// proves that subset and writes its queue rows in the same transaction.
    OpenCancellationReview {
        all_bindings_terminal: bool,
        has_reviewable_targets: bool,
    },
    MarkCancelled {
        all_bindings_terminal: bool,
    },
    MarkFailed,
    MarkSourceChanged,
}

#[derive(Clone, Debug)]
pub struct Stage1SessionLifecycle {
    snapshot: ResourceStage1Session,
}

impl Stage1SessionLifecycle {
    pub fn new(snapshot: ResourceStage1Session) -> Result<Self, Stage1DirectError> {
        snapshot
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
        Ok(Self { snapshot })
    }

    #[must_use]
    pub fn snapshot(&self) -> &ResourceStage1Session {
        &self.snapshot
    }

    #[must_use]
    pub fn into_snapshot(self) -> ResourceStage1Session {
        self.snapshot
    }

    #[must_use]
    pub fn target_gate(&self) -> Stage1TargetGate {
        match (self.snapshot.stage, self.snapshot.status) {
            (ResourceStage1SessionStage::StructureReview, ResourceStage1SessionStatus::Waiting) => {
                Stage1TargetGate::StructureReview
            }
            (ResourceStage1SessionStage::Research, ResourceStage1SessionStatus::Queued) => {
                self.snapshot.confirmed_draft_revision.map_or(
                    Stage1TargetGate::Closed,
                    |confirmed_draft_revision| Stage1TargetGate::ResearchReady {
                        confirmed_draft_revision,
                    },
                )
            }
            _ => Stage1TargetGate::Closed,
        }
    }

    /// Applies a session transition under the exact `(revision, generation,
    /// source-fence)` guard persisted by the adapter.
    pub fn apply(
        &mut self,
        expected_state_revision: u64,
        expected_generation: u64,
        expected_source_fence_sha256: &str,
        updated_at_unix_ms: u64,
        command: Stage1SessionCommand,
    ) -> Result<(), Stage1DirectError> {
        self.require_guard(
            expected_state_revision,
            expected_generation,
            expected_source_fence_sha256,
            updated_at_unix_ms,
        )?;
        match command {
            Stage1SessionCommand::StartBoundary => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::Boundary)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Queued)?;
                self.snapshot.status = ResourceStage1SessionStatus::Running;
            }
            Stage1SessionCommand::ConfirmBoundaryComplete {
                confirmed_draft_revision,
            } => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::Boundary)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Running)?;
                require_positive_draft(confirmed_draft_revision)?;
                self.snapshot.confirmed_draft_revision = Some(confirmed_draft_revision);
                self.snapshot.stage = ResourceStage1SessionStage::Research;
                self.snapshot.status = ResourceStage1SessionStatus::Queued;
            }
            Stage1SessionCommand::ConfirmBoundaryNeedsReview { draft_revision } => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::Boundary)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Running)?;
                require_positive_draft(draft_revision)?;
                // A non-final draft stays solely in pending_resources. It is
                // intentionally not a confirmed session revision.
                self.snapshot.confirmed_draft_revision = None;
                self.snapshot.stage = ResourceStage1SessionStage::StructureReview;
                self.snapshot.status = ResourceStage1SessionStatus::Waiting;
            }
            Stage1SessionCommand::ConfirmStructureReview {
                confirmed_draft_revision,
            } => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::StructureReview)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Waiting)?;
                require_positive_draft(confirmed_draft_revision)?;
                self.snapshot.confirmed_draft_revision = Some(confirmed_draft_revision);
                self.snapshot.stage = ResourceStage1SessionStage::Research;
                self.snapshot.status = ResourceStage1SessionStatus::Queued;
            }
            Stage1SessionCommand::BeginResearch => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::Research)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Queued)?;
                self.require(self.snapshot.confirmed_draft_revision.is_some())?;
                self.snapshot.status = ResourceStage1SessionStatus::Running;
            }
            Stage1SessionCommand::BeginVerificationWave {
                all_research_targets_ready,
            } => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::Research)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Running)?;
                self.require(all_research_targets_ready)?;
                self.snapshot.stage = ResourceStage1SessionStage::Verification;
            }
            Stage1SessionCommand::OpenFactReview { all_targets_ready } => {
                self.require(matches!(
                    self.snapshot.stage,
                    ResourceStage1SessionStage::Research | ResourceStage1SessionStage::Verification
                ))?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Running)?;
                self.require(self.snapshot.confirmed_draft_revision.is_some())?;
                self.require(all_targets_ready)?;
                self.snapshot.stage = ResourceStage1SessionStage::Review;
                self.snapshot.status = ResourceStage1SessionStatus::ReviewReady;
            }
            Stage1SessionCommand::BeginPublishing => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::Review)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::ReviewReady)?;
                self.snapshot.stage = ResourceStage1SessionStage::Publishing;
                self.snapshot.status = ResourceStage1SessionStatus::Publishing;
            }
            Stage1SessionCommand::MarkPublished => {
                self.require(self.snapshot.stage == ResourceStage1SessionStage::Publishing)?;
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Publishing)?;
                self.snapshot.status = ResourceStage1SessionStatus::Published;
            }
            Stage1SessionCommand::Pause => {
                self.require(!is_terminal(self.snapshot.status))?;
                self.require(self.snapshot.status != ResourceStage1SessionStatus::Paused)?;
                self.require(self.snapshot.status != ResourceStage1SessionStatus::Cancelling)?;
                self.snapshot.paused_from_status = Some(self.snapshot.status);
                self.snapshot.status = ResourceStage1SessionStatus::Paused;
            }
            Stage1SessionCommand::Resume => {
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Paused)?;
                let previous = self
                    .snapshot
                    .paused_from_status
                    .ok_or_else(|| error(Stage1DirectErrorKind::InvalidSession))?;
                self.snapshot.status = previous;
                self.snapshot.paused_from_status = None;
            }
            Stage1SessionCommand::RequestCancel => {
                self.require(!is_terminal(self.snapshot.status))?;
                self.require(self.snapshot.status != ResourceStage1SessionStatus::Cancelling)?;
                self.snapshot.status = ResourceStage1SessionStatus::Cancelling;
                self.snapshot.paused_from_status = None;
            }
            Stage1SessionCommand::OpenCancellationReview {
                all_bindings_terminal,
                has_reviewable_targets,
            } => {
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Cancelling)?;
                self.require(all_bindings_terminal && has_reviewable_targets)?;
                self.require(self.snapshot.confirmed_draft_revision.is_some())?;
                self.require(matches!(
                    self.snapshot.stage,
                    ResourceStage1SessionStage::Research
                        | ResourceStage1SessionStage::Verification
                        | ResourceStage1SessionStage::Review
                ))?;
                self.snapshot.stage = ResourceStage1SessionStage::Review;
                self.snapshot.status = ResourceStage1SessionStatus::ReviewReady;
            }
            Stage1SessionCommand::MarkCancelled {
                all_bindings_terminal,
            } => {
                self.require(self.snapshot.status == ResourceStage1SessionStatus::Cancelling)?;
                self.require(all_bindings_terminal)?;
                self.snapshot.status = ResourceStage1SessionStatus::Cancelled;
            }
            Stage1SessionCommand::MarkFailed => {
                self.require(!is_terminal(self.snapshot.status))?;
                self.snapshot.status = ResourceStage1SessionStatus::Failed;
                self.snapshot.paused_from_status = None;
            }
            Stage1SessionCommand::MarkSourceChanged => {
                self.require(!is_terminal(self.snapshot.status))?;
                self.snapshot.status = ResourceStage1SessionStatus::SourceChanged;
                self.snapshot.paused_from_status = None;
            }
        }
        self.snapshot.state_revision = self
            .snapshot
            .state_revision
            .checked_add(1)
            .ok_or_else(|| error(Stage1DirectErrorKind::InvalidSession))?;
        self.snapshot.updated_at_unix_ms = updated_at_unix_ms;
        self.snapshot
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))
    }

    /// Enforces the A terminal gate: a raw A finalize is insufficient. The
    /// binding must already be confirmed by the resource orchestrator after
    /// Workbench terminal success before B targets may be created.
    #[allow(clippy::too_many_arguments)]
    pub fn confirm_boundary_from_binding(
        &mut self,
        expected_state_revision: u64,
        expected_generation: u64,
        expected_source_fence_sha256: &str,
        updated_at_unix_ms: u64,
        binding: &ResourceStage1RunBinding,
        draft_revision: u64,
        needs_structure_review: bool,
    ) -> Result<Stage1TargetGate, Stage1DirectError> {
        binding
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
        if binding.session_id != self.snapshot.session_id {
            return Err(error(Stage1DirectErrorKind::SessionMismatch));
        }
        if binding.stage != ResourceStage1RunBindingStage::Boundary {
            return Err(error(Stage1DirectErrorKind::StageMismatch));
        }
        if binding.state != ResourceStage1RunBindingState::Confirmed {
            return Err(error(Stage1DirectErrorKind::MissingWorkbenchSuccess));
        }
        let command = if needs_structure_review {
            Stage1SessionCommand::ConfirmBoundaryNeedsReview { draft_revision }
        } else {
            Stage1SessionCommand::ConfirmBoundaryComplete {
                confirmed_draft_revision: draft_revision,
            }
        };

        // A may finish after its parent session was paused. Commit that
        // already-submitted terminal result, but retain the pause at the next
        // stage so B cannot begin until an explicit resume.
        if self.snapshot.status == ResourceStage1SessionStatus::Paused {
            if self.snapshot.paused_from_status != Some(ResourceStage1SessionStatus::Running) {
                return Err(error(Stage1DirectErrorKind::InvalidTransition));
            }
            let mut resumed_snapshot = self.snapshot.clone();
            resumed_snapshot.status = ResourceStage1SessionStatus::Running;
            resumed_snapshot.paused_from_status = None;
            let mut resumed = Self::new(resumed_snapshot)?;
            resumed.apply(
                expected_state_revision,
                expected_generation,
                expected_source_fence_sha256,
                updated_at_unix_ms,
                command,
            )?;
            let next_status = resumed.snapshot.status;
            resumed.snapshot.status = ResourceStage1SessionStatus::Paused;
            resumed.snapshot.paused_from_status = Some(next_status);
            resumed
                .snapshot
                .validate()
                .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
            self.snapshot = resumed.into_snapshot();
        } else {
            self.apply(
                expected_state_revision,
                expected_generation,
                expected_source_fence_sha256,
                updated_at_unix_ms,
                command,
            )?;
        }
        Ok(self.target_gate())
    }

    /// Checks the B -> C per-target handoff without changing the whole session
    /// stage. A package can have several B/C chains; switching the entire
    /// session on the first confirmed B would block its siblings.
    pub fn allow_verification_from_research_binding(
        &self,
        expected_state_revision: u64,
        expected_generation: u64,
        expected_source_fence_sha256: &str,
        binding: &ResourceStage1RunBinding,
    ) -> Result<(), Stage1DirectError> {
        self.require_guard(
            expected_state_revision,
            expected_generation,
            expected_source_fence_sha256,
            self.snapshot.updated_at_unix_ms,
        )?;
        if self.snapshot.status == ResourceStage1SessionStatus::Paused {
            return Err(error(Stage1DirectErrorKind::Paused));
        }
        if self.snapshot.status != ResourceStage1SessionStatus::Running {
            return Err(error(Stage1DirectErrorKind::InvalidTransition));
        }
        if !matches!(
            self.snapshot.stage,
            ResourceStage1SessionStage::Research | ResourceStage1SessionStage::Verification
        ) {
            return Err(error(Stage1DirectErrorKind::StageMismatch));
        }
        binding
            .validate()
            .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
        if binding.session_id != self.snapshot.session_id {
            return Err(error(Stage1DirectErrorKind::SessionMismatch));
        }
        if binding.stage != ResourceStage1RunBindingStage::Research {
            return Err(error(Stage1DirectErrorKind::StageMismatch));
        }
        if binding.state != ResourceStage1RunBindingState::Confirmed {
            return Err(error(Stage1DirectErrorKind::MissingWorkbenchSuccess));
        }
        Ok(())
    }

    fn require_guard(
        &self,
        expected_state_revision: u64,
        expected_generation: u64,
        expected_source_fence_sha256: &str,
        updated_at_unix_ms: u64,
    ) -> Result<(), Stage1DirectError> {
        if self.snapshot.state_revision != expected_state_revision {
            return Err(error(Stage1DirectErrorKind::RevisionConflict));
        }
        if self.snapshot.generation != expected_generation {
            return Err(error(Stage1DirectErrorKind::GenerationMismatch));
        }
        if self.snapshot.source_fence_sha256 != expected_source_fence_sha256 {
            return Err(error(Stage1DirectErrorKind::SourceFenceMismatch));
        }
        if updated_at_unix_ms < self.snapshot.updated_at_unix_ms {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidSession,
                "updated_at_unix_ms",
            ));
        }
        Ok(())
    }

    fn require(&self, condition: bool) -> Result<(), Stage1DirectError> {
        if condition {
            Ok(())
        } else {
            Err(error(Stage1DirectErrorKind::InvalidTransition))
        }
    }
}

/// Narrow persistence boundary. Database adapters own transactions and map
/// their errors; this state machine never owns a connection or query string.
pub trait Stage1SessionStore {
    type Error;

    fn load_session(&self, session_id: &str) -> Result<Option<ResourceStage1Session>, Self::Error>;

    fn compare_and_swap_session(
        &self,
        session: &ResourceStage1Session,
        expected_state_revision: u64,
    ) -> Result<bool, Self::Error>;
}

fn require_positive_draft(revision: u64) -> Result<(), Stage1DirectError> {
    if revision == 0 {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidTransition,
            "draft_revision",
        ));
    }
    Ok(())
}

fn is_terminal(status: ResourceStage1SessionStatus) -> bool {
    matches!(
        status,
        ResourceStage1SessionStatus::Cancelled
            | ResourceStage1SessionStatus::Failed
            | ResourceStage1SessionStatus::SourceChanged
            | ResourceStage1SessionStatus::Published
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        ResourceStage1ReviewAtomicity, ResourceStage1RunBinding, ResourceStage1RunBindingStage,
        ResourceStage1RunBindingState, ResourceStage1Session, ResourceStage1SessionStage,
        ResourceStage1SessionStatus, default_resource_index_classification_definitions,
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
            status: ResourceStage1SessionStatus::Queued,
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

    fn confirmed_binding(stage: ResourceStage1RunBindingStage) -> ResourceStage1RunBinding {
        ResourceStage1RunBinding {
            binding_id: "binding_1".to_owned(),
            session_id: "session_1".to_owned(),
            target_id: "target_1".to_owned(),
            stage,
            semantic_revision: 1,
            public_run_id: "run_1".to_owned(),
            internal_job_id: "job_1".to_owned(),
            input_sha256: digest('1'),
            prompt_sha256: digest('2'),
            private_token_sha256: digest('3'),
            expires_at_unix_ms: 100,
            state: ResourceStage1RunBindingState::Confirmed,
            agent_finalize_sha256: Some(digest('4')),
            workbench_terminal_state: Some("succeeded".to_owned()),
            workbench_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    #[test]
    fn boundary_finalize_cannot_open_targets_until_orchestrator_confirms_success() {
        let mut lifecycle = Stage1SessionLifecycle::new(session()).expect("session");
        lifecycle
            .apply(1, 1, &digest('b'), 2, Stage1SessionCommand::StartBoundary)
            .expect("start boundary");

        let mut unconfirmed = confirmed_binding(ResourceStage1RunBindingStage::Boundary);
        unconfirmed.state = ResourceStage1RunBindingState::AgentFinalized;
        unconfirmed.workbench_terminal_state = None;
        assert_eq!(
            lifecycle
                .confirm_boundary_from_binding(2, 1, &digest('b'), 3, &unconfirmed, 1, false)
                .expect_err("agent finalize alone must not create targets")
                .kind(),
            Stage1DirectErrorKind::MissingWorkbenchSuccess
        );

        assert_eq!(
            lifecycle
                .confirm_boundary_from_binding(
                    2,
                    1,
                    &digest('b'),
                    3,
                    &confirmed_binding(ResourceStage1RunBindingStage::Boundary),
                    1,
                    false,
                )
                .expect("confirmed boundary"),
            Stage1TargetGate::ResearchReady {
                confirmed_draft_revision: 1
            }
        );
        assert_eq!(
            lifecycle.snapshot().stage,
            ResourceStage1SessionStage::Research
        );
        assert_eq!(
            lifecycle.snapshot().status,
            ResourceStage1SessionStatus::Queued
        );
    }

    #[test]
    fn research_binding_must_be_confirmed_before_verification_is_allowed() {
        let mut lifecycle = Stage1SessionLifecycle::new(session()).expect("session");
        lifecycle
            .apply(1, 1, &digest('b'), 2, Stage1SessionCommand::StartBoundary)
            .expect("start");
        lifecycle
            .confirm_boundary_from_binding(
                2,
                1,
                &digest('b'),
                3,
                &confirmed_binding(ResourceStage1RunBindingStage::Boundary),
                1,
                false,
            )
            .expect("boundary");
        lifecycle
            .apply(3, 1, &digest('b'), 4, Stage1SessionCommand::BeginResearch)
            .expect("begin research");

        let mut not_confirmed = confirmed_binding(ResourceStage1RunBindingStage::Research);
        not_confirmed.state = ResourceStage1RunBindingState::AgentFinalized;
        assert_eq!(
            lifecycle
                .allow_verification_from_research_binding(4, 1, &digest('b'), &not_confirmed)
                .expect_err("must have orchestrator confirmation")
                .kind(),
            Stage1DirectErrorKind::MissingWorkbenchSuccess
        );
        lifecycle
            .allow_verification_from_research_binding(
                4,
                1,
                &digest('b'),
                &confirmed_binding(ResourceStage1RunBindingStage::Research),
            )
            .expect("research confirmation allows this target's C run");
    }

    #[test]
    fn pause_blocks_new_target_handoffs_and_cancellation_waits_for_bindings() {
        let mut lifecycle = Stage1SessionLifecycle::new(session()).expect("session");
        lifecycle
            .apply(1, 1, &digest('b'), 2, Stage1SessionCommand::StartBoundary)
            .expect("start");
        lifecycle
            .apply(2, 1, &digest('b'), 3, Stage1SessionCommand::Pause)
            .expect("pause");
        assert_eq!(
            lifecycle.snapshot().status,
            ResourceStage1SessionStatus::Paused
        );
        lifecycle
            .apply(3, 1, &digest('b'), 4, Stage1SessionCommand::RequestCancel)
            .expect("cancel request");
        assert_eq!(
            lifecycle
                .apply(
                    4,
                    1,
                    &digest('b'),
                    5,
                    Stage1SessionCommand::MarkCancelled {
                        all_bindings_terminal: false
                    },
                )
                .expect_err("active binding still needs a terminal receipt")
                .kind(),
            Stage1DirectErrorKind::InvalidTransition
        );
        lifecycle
            .apply(
                4,
                1,
                &digest('b'),
                5,
                Stage1SessionCommand::MarkCancelled {
                    all_bindings_terminal: true,
                },
            )
            .expect("all binding cancellation complete");
        assert_eq!(
            lifecycle.snapshot().status,
            ResourceStage1SessionStatus::Cancelled
        );
    }

    #[test]
    fn cancellation_can_preserve_a_proven_complete_review_subset() {
        let mut lifecycle = Stage1SessionLifecycle::new(session()).expect("session");
        lifecycle
            .apply(1, 1, &digest('b'), 2, Stage1SessionCommand::StartBoundary)
            .expect("start");
        lifecycle
            .confirm_boundary_from_binding(
                2,
                1,
                &digest('b'),
                3,
                &confirmed_binding(ResourceStage1RunBindingStage::Boundary),
                1,
                false,
            )
            .expect("boundary");
        lifecycle
            .apply(3, 1, &digest('b'), 4, Stage1SessionCommand::BeginResearch)
            .expect("research");
        lifecycle
            .apply(4, 1, &digest('b'), 5, Stage1SessionCommand::RequestCancel)
            .expect("cancel request");
        lifecycle
            .apply(
                5,
                1,
                &digest('b'),
                6,
                Stage1SessionCommand::OpenCancellationReview {
                    all_bindings_terminal: true,
                    has_reviewable_targets: true,
                },
            )
            .expect("complete targets remain independently reviewable");

        assert_eq!(
            lifecycle.snapshot().stage,
            ResourceStage1SessionStage::Review
        );
        assert_eq!(
            lifecycle.snapshot().status,
            ResourceStage1SessionStatus::ReviewReady
        );
    }

    #[test]
    fn pause_resume_preserves_an_active_binding_state() {
        let mut lifecycle = Stage1SessionLifecycle::new(session()).expect("session");
        lifecycle
            .apply(1, 1, &digest('b'), 2, Stage1SessionCommand::StartBoundary)
            .expect("start boundary");
        lifecycle
            .apply(2, 1, &digest('b'), 3, Stage1SessionCommand::Pause)
            .expect("pause active binding");
        assert_eq!(
            lifecycle.snapshot().paused_from_status,
            Some(ResourceStage1SessionStatus::Running)
        );
        lifecycle
            .apply(3, 1, &digest('b'), 4, Stage1SessionCommand::Resume)
            .expect("resume active binding");
        assert_eq!(
            lifecycle.snapshot().status,
            ResourceStage1SessionStatus::Running
        );
        assert_eq!(lifecycle.snapshot().paused_from_status, None);
    }

    #[test]
    fn paused_boundary_terminal_handoff_advances_without_resuming_new_work() {
        let mut complete = Stage1SessionLifecycle::new(session()).expect("session");
        complete
            .apply(1, 1, &digest('b'), 2, Stage1SessionCommand::StartBoundary)
            .expect("start boundary");
        complete
            .apply(2, 1, &digest('b'), 3, Stage1SessionCommand::Pause)
            .expect("pause submitted A");
        assert_eq!(
            complete
                .confirm_boundary_from_binding(
                    3,
                    1,
                    &digest('b'),
                    4,
                    &confirmed_binding(ResourceStage1RunBindingStage::Boundary),
                    1,
                    false,
                )
                .expect("terminal A can commit while paused"),
            Stage1TargetGate::Closed
        );
        assert_eq!(
            complete.snapshot().stage,
            ResourceStage1SessionStage::Research
        );
        assert_eq!(
            complete.snapshot().status,
            ResourceStage1SessionStatus::Paused
        );
        assert_eq!(
            complete.snapshot().paused_from_status,
            Some(ResourceStage1SessionStatus::Queued)
        );
        assert_eq!(complete.snapshot().confirmed_draft_revision, Some(1));
        assert_eq!(
            complete
                .apply(4, 1, &digest('b'), 5, Stage1SessionCommand::BeginResearch)
                .expect_err("B remains blocked until an explicit resume")
                .kind(),
            Stage1DirectErrorKind::InvalidTransition
        );

        let mut review = Stage1SessionLifecycle::new(session()).expect("session");
        review
            .apply(1, 1, &digest('b'), 2, Stage1SessionCommand::StartBoundary)
            .expect("start boundary");
        review
            .apply(2, 1, &digest('b'), 3, Stage1SessionCommand::Pause)
            .expect("pause submitted A");
        review
            .confirm_boundary_from_binding(
                3,
                1,
                &digest('b'),
                4,
                &confirmed_binding(ResourceStage1RunBindingStage::Boundary),
                1,
                true,
            )
            .expect("terminal A review state can commit while paused");
        assert_eq!(
            review.snapshot().stage,
            ResourceStage1SessionStage::StructureReview
        );
        assert_eq!(
            review.snapshot().status,
            ResourceStage1SessionStatus::Paused
        );
        assert_eq!(
            review.snapshot().paused_from_status,
            Some(ResourceStage1SessionStatus::Waiting)
        );
        assert_eq!(review.snapshot().confirmed_draft_revision, None);
    }

    #[test]
    fn stale_fence_rejects_even_an_otherwise_valid_transition() {
        let mut lifecycle = Stage1SessionLifecycle::new(session()).expect("session");
        assert_eq!(
            lifecycle
                .apply(1, 1, &digest('a'), 2, Stage1SessionCommand::StartBoundary)
                .expect_err("source changed")
                .kind(),
            Stage1DirectErrorKind::SourceFenceMismatch
        );
    }
}
