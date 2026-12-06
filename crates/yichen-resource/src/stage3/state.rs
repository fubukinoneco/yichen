use yichen_contracts::{ResourceStage3Session, ResourceStage3SessionState};

use super::Stage3DomainError;

#[must_use]
pub const fn stage3_transition_allowed(
    current: ResourceStage3SessionState,
    next: ResourceStage3SessionState,
) -> bool {
    use ResourceStage3SessionState::{
        Analyzing, Cancelled, Cleaning, Completed, Failed, Preflight, Queued, Reading,
        ReadyForReview, Stale, Structuring, Unsupported, Validating,
    };
    if current.is_terminal() {
        return false;
    }
    if matches!(next, Failed | Cancelled | Stale) {
        return true;
    }
    matches!(
        (current, next),
        (Queued, Preflight)
            | (Preflight, Reading)
            | (Preflight, Unsupported)
            | (Reading, Cleaning)
            | (Cleaning, Structuring)
            | (Structuring, Analyzing)
            | (Analyzing, Validating)
            | (Validating, Completed)
            | (Validating, ReadyForReview)
    )
}

pub fn advance_stage3_session(
    session: &ResourceStage3Session,
    expected_revision: u64,
    next: ResourceStage3SessionState,
    error_code: Option<String>,
    now_unix_ms: u64,
) -> Result<ResourceStage3Session, Stage3DomainError> {
    session
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    if session.revision != expected_revision {
        return Err(Stage3DomainError::invalid_state(format!(
            "session revision {} does not match expected revision {expected_revision}",
            session.revision
        )));
    }
    if now_unix_ms < session.updated_at_unix_ms {
        return Err(Stage3DomainError::validation(
            "state transition timestamp cannot move backwards",
        ));
    }
    if !stage3_transition_allowed(session.state, next) {
        return Err(Stage3DomainError::invalid_state(format!(
            "transition from {:?} to {next:?} is not allowed",
            session.state
        )));
    }
    let error_required = matches!(
        next,
        ResourceStage3SessionState::Unsupported
            | ResourceStage3SessionState::Failed
            | ResourceStage3SessionState::Stale
    );
    if error_required != error_code.is_some() {
        return Err(Stage3DomainError::validation(
            "unsupported, failed and stale states require one error code; other states forbid it",
        ));
    }

    let mut advanced = session.clone();
    advanced.state = next;
    advanced.last_error_code = error_code;
    advanced.operation_ordinal = advanced.operation_ordinal.saturating_add(1);
    advanced.revision = advanced.revision.saturating_add(1);
    advanced.updated_at_unix_ms = now_unix_ms;
    advanced
        .validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    Ok(advanced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        RESOURCE_STAGE3_DECODER_VERSION, ResourceBoundaryKind, ResourceStage3ContentScope,
        ResourceStage3PipelineBinding, ResourceStage3SourceEncoding, ResourceStage3SourceRef,
    };

    fn session() -> ResourceStage3Session {
        let mut source = ResourceStage3SourceRef {
            owner_id: "owner-1".to_owned(),
            workspace_id: None,
            entry_id: "entry-1".to_owned(),
            resource_id: 1,
            subject: yichen_contracts::ResourceStage3Subject::Resource,
            credential_revision: 1,
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "book.txt".to_owned(),
            controlled_file_reference_id: "file-ref-1".to_owned(),
            content_scope: ResourceStage3ContentScope::WholeFile,
            byte_length: 4,
            modified_at_unix_ms: 1,
            content_sha256: "a".repeat(64),
            encoding: ResourceStage3SourceEncoding::Utf8,
            decoder_version: RESOURCE_STAGE3_DECODER_VERSION.to_owned(),
            source_fence_sha256: String::new(),
        };
        source.source_fence_sha256 = source.canonical_fence_sha256().expect("fence");
        ResourceStage3Session {
            session_id: "session-1".to_owned(),
            owner_id: "owner-1".to_owned(),
            workspace_id: None,
            resource_id: 1,
            generation: 1,
            source,
            parser_binding: None,
            read_pipeline: ResourceStage3PipelineBinding {
                pipeline_id: "stage3.read.direct_text".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "b".repeat(64),
            },
            rag_pipeline: Some(ResourceStage3PipelineBinding {
                pipeline_id: "stage3.rag.narrative".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "c".repeat(64),
            }),
            prompt_bundle_sha256: "d".repeat(64),
            tool_package_id: "resource_index.stage3".to_owned(),
            tool_package_version: "1.0.0".to_owned(),
            tool_package_sha256: "e".repeat(64),
            state: ResourceStage3SessionState::Queued,
            operation_ordinal: 0,
            revision: 1,
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    #[test]
    fn complete_execution_path_is_monotonic() {
        let mut current = session();
        for (time, next) in [
            (2, ResourceStage3SessionState::Preflight),
            (3, ResourceStage3SessionState::Reading),
            (4, ResourceStage3SessionState::Cleaning),
            (5, ResourceStage3SessionState::Structuring),
            (6, ResourceStage3SessionState::Analyzing),
            (7, ResourceStage3SessionState::Validating),
            (8, ResourceStage3SessionState::Completed),
        ] {
            current = advance_stage3_session(&current, current.revision, next, None, time)
                .expect("advance");
        }
        assert_eq!(current.revision, 8);
        assert_eq!(current.operation_ordinal, 7);
        assert!(current.state.is_terminal());
    }

    #[test]
    fn skipped_phases_and_terminal_revival_are_rejected() {
        let session = session();
        assert!(
            advance_stage3_session(&session, 1, ResourceStage3SessionState::Analyzing, None, 2,)
                .is_err()
        );
        let cancelled =
            advance_stage3_session(&session, 1, ResourceStage3SessionState::Cancelled, None, 2)
                .expect("cancel");
        assert!(
            advance_stage3_session(
                &cancelled,
                cancelled.revision,
                ResourceStage3SessionState::Preflight,
                None,
                3,
            )
            .is_err()
        );
    }

    #[test]
    fn compare_and_swap_revision_and_failure_code_are_enforced() {
        let session = session();
        assert!(
            advance_stage3_session(&session, 9, ResourceStage3SessionState::Preflight, None, 2,)
                .is_err()
        );
        assert!(
            advance_stage3_session(&session, 1, ResourceStage3SessionState::Failed, None, 2,)
                .is_err()
        );
        let failed = advance_stage3_session(
            &session,
            1,
            ResourceStage3SessionState::Failed,
            Some("resource.stage3.provider_unavailable".to_owned()),
            2,
        )
        .expect("failed closure");
        assert_eq!(
            failed.last_error_code.as_deref(),
            Some("resource.stage3.provider_unavailable")
        );
    }

    #[test]
    fn preflight_can_close_as_queryable_unsupported_terminal() {
        let queued = session();
        let preflight = advance_stage3_session(
            &queued,
            queued.revision,
            ResourceStage3SessionState::Preflight,
            None,
            2,
        )
        .expect("preflight");
        let unsupported = advance_stage3_session(
            &preflight,
            preflight.revision,
            ResourceStage3SessionState::Unsupported,
            Some("resource.stage3.unsupported_file_type".to_owned()),
            3,
        )
        .expect("unsupported closure");

        assert!(unsupported.state.is_terminal());
        assert_eq!(
            unsupported.last_error_code.as_deref(),
            Some("resource.stage3.unsupported_file_type")
        );
    }
}
