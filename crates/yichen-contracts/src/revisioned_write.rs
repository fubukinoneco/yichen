use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RevisionedWritePrecondition {
    pub target_type: String,
    pub target_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

impl RevisionedWritePrecondition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("target_type", &self.target_type)?;
        validate_identifier("target_id", &self.target_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RevisionedWriteConflictKind {
    UnsavedChanges,
    RevisionChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RevisionedWriteResolution {
    Save,
    Discard,
    Refresh,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RevisionedWriteConflict {
    pub kind: RevisionedWriteConflictKind,
    pub precondition: RevisionedWritePrecondition,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub current_revision: Option<u64>,
    pub resolutions: Vec<RevisionedWriteResolution>,
}

impl RevisionedWriteConflict {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.precondition.validate()?;
        if self.resolutions.is_empty() {
            return Err(ContractValidationError::new(
                "resolutions",
                "must not be empty",
            ));
        }
        let unique = self.resolutions.iter().copied().collect::<BTreeSet<_>>();
        if unique.len() != self.resolutions.len() {
            return Err(ContractValidationError::new(
                "resolutions",
                "must be unique",
            ));
        }
        match self.kind {
            RevisionedWriteConflictKind::UnsavedChanges => {
                for required in [
                    RevisionedWriteResolution::Save,
                    RevisionedWriteResolution::Discard,
                    RevisionedWriteResolution::Refresh,
                    RevisionedWriteResolution::Cancel,
                ] {
                    if !unique.contains(&required) {
                        return Err(ContractValidationError::new(
                            "resolutions",
                            "must cover every unsaved-change choice",
                        ));
                    }
                }
            }
            RevisionedWriteConflictKind::RevisionChanged => {
                if !unique.contains(&RevisionedWriteResolution::Refresh)
                    || !unique.contains(&RevisionedWriteResolution::Cancel)
                {
                    return Err(ContractValidationError::new(
                        "resolutions",
                        "must allow refresh or cancellation",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn precondition() -> RevisionedWritePrecondition {
        RevisionedWritePrecondition {
            target_type: "journal.entry".to_owned(),
            target_id: "entry-01".to_owned(),
            expected_revision: 4,
        }
    }

    #[test]
    fn write_precondition_always_binds_target_and_revision() {
        assert!(precondition().validate().is_ok());
        let mut invalid = precondition();
        invalid.target_type = "journal".to_owned();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn unsaved_conflict_exposes_every_explicit_user_choice() {
        let conflict = RevisionedWriteConflict {
            kind: RevisionedWriteConflictKind::UnsavedChanges,
            precondition: precondition(),
            current_revision: Some(4),
            resolutions: vec![
                RevisionedWriteResolution::Save,
                RevisionedWriteResolution::Discard,
                RevisionedWriteResolution::Refresh,
                RevisionedWriteResolution::Cancel,
            ],
        };
        assert!(conflict.validate().is_ok());

        let invalid = RevisionedWriteConflict {
            resolutions: vec![RevisionedWriteResolution::Cancel],
            ..conflict
        };
        assert!(invalid.validate().is_err());
    }
}
