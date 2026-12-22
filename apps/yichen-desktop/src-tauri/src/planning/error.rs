use std::collections::BTreeMap;

use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, FieldError, Retryability};
use yichen_planning::{PlanningError, PlanningErrorKind};

pub(super) fn envelope(
    trace_id: &str,
    code: &str,
    category: ErrorCategory,
    retryability: Retryability,
) -> ErrorEnvelope {
    ErrorEnvelope {
        code: code.to_owned(),
        category,
        message_key: format!("error.{code}"),
        safe_params: BTreeMap::new(),
        retryability,
        severity: ErrorSeverity::Warning,
        trace_id: trace_id.to_owned(),
        field_errors: Vec::new(),
        current_revision: None,
        conflict_summary: BTreeMap::new(),
        suggested_actions: Vec::new(),
        cause_code: None,
    }
}

pub(super) fn request_invalid(trace_id: &str, field: &str) -> ErrorEnvelope {
    let mut error = envelope(
        trace_id,
        "planning.request_invalid",
        ErrorCategory::Validation,
        Retryability::Never,
    );
    error.field_errors.push(FieldError {
        path: field.to_owned(),
        code: "planning.field_invalid".to_owned(),
        message_key: "error.planning.field_invalid".to_owned(),
    });
    error
}

pub(super) fn domain(trace_id: &str, failure: PlanningError) -> ErrorEnvelope {
    let (category, retryability) = match failure.kind() {
        PlanningErrorKind::InvalidRequest => (ErrorCategory::Validation, Retryability::Never),
        PlanningErrorKind::NotFound | PlanningErrorKind::ReferenceNotFound => {
            (ErrorCategory::NotFound, Retryability::Never)
        }
        PlanningErrorKind::StorageUnavailable => {
            (ErrorCategory::DependencyUnavailable, Retryability::Manual)
        }
        PlanningErrorKind::StorageIntegrity => (ErrorCategory::Integrity, Retryability::Never),
        PlanningErrorKind::EffectUncertain => {
            (ErrorCategory::TemporarilyUnavailable, Retryability::Manual)
        }
        PlanningErrorKind::RevisionConflict
        | PlanningErrorKind::MutationConflict
        | PlanningErrorKind::ItemKindMismatch
        | PlanningErrorKind::ItemArchived
        | PlanningErrorKind::ItemNotArchived
        | PlanningErrorKind::ReferenceArchived
        | PlanningErrorKind::StateConflict
        | PlanningErrorKind::RecurrenceWindowIncomplete
        | PlanningErrorKind::CursorExpired => {
            (ErrorCategory::Conflict, Retryability::AfterCondition)
        }
    };
    let mut error = envelope(trace_id, failure.code(), category, retryability);
    if category == ErrorCategory::Validation {
        error.field_errors =
            request_invalid(trace_id, failure.field().unwrap_or("payload")).field_errors;
    }
    error.current_revision = failure.current_revision();
    error
}

pub(super) fn host(trace_id: &str, failure: &str) -> ErrorEnvelope {
    match failure {
        "identity.authentication_required" => envelope(
            trace_id,
            failure,
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        ),
        "remote.request_context_changed" => envelope(
            trace_id,
            failure,
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
        ),
        _ => envelope(
            trace_id,
            "planning.storage_unavailable",
            ErrorCategory::DependencyUnavailable,
            Retryability::Manual,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::PlanningLocalTimeResolveRequest;

    const TRACE: &str = "11111111111111111111111111111111";

    #[test]
    fn validation_errors_use_formal_fields_without_private_diagnostics() {
        let request = PlanningLocalTimeResolveRequest {
            local_date_time: "2026-10-01T10:00".to_owned(),
            time_zone: "private SQL/key text".to_owned(),
        };
        let failure: PlanningError = request.validate().expect_err("invalid zone shape").into();
        let error = domain(TRACE, failure);
        error.validate().expect("formal public error");
        assert_eq!(error.category, ErrorCategory::Validation);
        assert_eq!(error.field_errors[0].path, "time_zone");
        assert!(!serde_json::to_string(&error).unwrap().contains("private"));
        assert!(
            !serde_json::to_string(&host(TRACE, "private provider detail"))
                .unwrap()
                .contains("private")
        );
    }
}
