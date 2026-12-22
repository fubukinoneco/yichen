use std::fmt;

use yichen_contracts::ContractValidationError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanningErrorKind {
    InvalidRequest,
    NotFound,
    RevisionConflict,
    MutationConflict,
    ItemKindMismatch,
    ItemArchived,
    ItemNotArchived,
    ReferenceNotFound,
    ReferenceArchived,
    StateConflict,
    CursorExpired,
    RecurrenceWindowIncomplete,
    StorageUnavailable,
    StorageIntegrity,
    EffectUncertain,
}

#[derive(Clone, Debug)]
pub struct PlanningError {
    kind: PlanningErrorKind,
    field: Option<&'static str>,
    current_revision: Option<u64>,
}

impl PlanningError {
    pub(crate) const fn new(kind: PlanningErrorKind) -> Self {
        Self {
            kind,
            field: None,
            current_revision: None,
        }
    }

    pub(crate) const fn invalid(field: &'static str) -> Self {
        Self {
            kind: PlanningErrorKind::InvalidRequest,
            field: Some(field),
            current_revision: None,
        }
    }

    pub(crate) const fn conflict(revision: u64) -> Self {
        Self {
            kind: PlanningErrorKind::RevisionConflict,
            field: None,
            current_revision: Some(revision),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> PlanningErrorKind {
        self.kind
    }
    #[must_use]
    pub const fn field(&self) -> Option<&'static str> {
        self.field
    }
    #[must_use]
    pub const fn current_revision(&self) -> Option<u64> {
        self.current_revision
    }
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            PlanningErrorKind::InvalidRequest => "planning.request_invalid",
            PlanningErrorKind::NotFound => "planning.item_not_found",
            PlanningErrorKind::RevisionConflict => "planning.revision_conflict",
            PlanningErrorKind::MutationConflict => "planning.mutation_conflict",
            PlanningErrorKind::ItemKindMismatch => "planning.item_kind_mismatch",
            PlanningErrorKind::ItemArchived => "planning.item_archived",
            PlanningErrorKind::ItemNotArchived => "planning.item_not_archived",
            PlanningErrorKind::ReferenceNotFound => "planning.reference_not_found",
            PlanningErrorKind::ReferenceArchived => "planning.reference_archived",
            PlanningErrorKind::StateConflict => "planning.state_conflict",
            PlanningErrorKind::CursorExpired => "planning.cursor_expired",
            PlanningErrorKind::RecurrenceWindowIncomplete => "planning.recurrence_window_incomplete",
            PlanningErrorKind::StorageUnavailable => "planning.storage_unavailable",
            PlanningErrorKind::StorageIntegrity => "planning.storage_integrity",
            PlanningErrorKind::EffectUncertain => "planning.effect_uncertain",
        }
    }
}

impl From<ContractValidationError> for PlanningError {
    fn from(value: ContractValidationError) -> Self {
        Self::invalid(value.field())
    }
}
impl fmt::Display for PlanningError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}
impl std::error::Error for PlanningError {}

#[cfg(test)]
mod tests {
    use super::{PlanningError, PlanningErrorKind};

    #[test]
    fn reference_codes_do_not_expose_removed_plan_entities() {
        for (kind, code) in [
            (
                PlanningErrorKind::ReferenceNotFound,
                "planning.reference_not_found",
            ),
            (
                PlanningErrorKind::ReferenceArchived,
                "planning.reference_archived",
            ),
        ] {
            let error = PlanningError::new(kind);
            assert_eq!(error.code(), code);
            assert_eq!(error.to_string(), code);
        }
    }

    #[test]
    fn item_kind_and_parent_validation_codes_remain_stable() {
        assert_eq!(
            PlanningError::new(PlanningErrorKind::ItemKindMismatch).code(),
            "planning.item_kind_mismatch"
        );
        let invalid_parent = PlanningError::invalid("parent_task_id");
        assert_eq!(invalid_parent.code(), "planning.request_invalid");
        assert_eq!(invalid_parent.field(), Some("parent_task_id"));
    }
}
