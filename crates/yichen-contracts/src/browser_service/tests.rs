use serde_json::json;

use super::*;
use crate::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    IdempotencyContext, IdempotencyResult, IdempotencyResultOrigin, Retryability, TraceContext,
};

const IDEMPOTENCY_KEY: &str = "0123456789abcdef0123456789abcdef";
const OTHER_IDEMPOTENCY_KEY: &str = "fedcba9876543210fedcba9876543210";
const REQUEST_FINGERPRINT: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const JS_SAFE_INTEGER_MAX: u64 = 9_007_199_254_740_991;

fn generation(value: u64) -> BrowserServiceGeneration {
    BrowserServiceGeneration::new(value).expect("valid generation")
}

fn caller() -> BrowserServiceCallerAuthorityRef {
    BrowserServiceCallerAuthorityRef {
        authority_namespace: "caller.service".to_owned(),
        subject_ref: "Orion@20260828T101530123456Z-000042".to_owned(),
        correlation_ref: operation("Correlation@20260828T101530123456Z-000007"),
        generation: generation(3),
    }
}

fn operation(value: &str) -> BrowserServiceOperationCorrelationRef {
    BrowserServiceOperationCorrelationRef::new(value).expect("valid operation correlation")
}

fn lease() -> BrowserServiceLeaseRef {
    lease_with("browser-lease-01")
}

fn lease_with(value: &str) -> BrowserServiceLeaseRef {
    BrowserServiceLeaseRef {
        lease_ref: BrowserServiceLeaseId::new(value).expect("valid lease"),
        generation: generation(2),
    }
}

fn page() -> BrowserServicePageRef {
    page_with("browser-page-01")
}

fn page_with(value: &str) -> BrowserServicePageRef {
    BrowserServicePageRef {
        page_ref: BrowserServicePageId::new(value).expect("valid page"),
        generation: generation(4),
    }
}

fn element() -> BrowserServiceElementRef {
    BrowserServiceElementRef {
        element_ref: BrowserServiceElementId::new("element-01").expect("valid element"),
        page: page(),
        document_generation: generation(9),
        expires_at_unix_ms: 1_900_000_000_000,
    }
}

fn trace() -> TraceContext {
    TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef").expect("valid trace")
}

fn other_trace() -> TraceContext {
    TraceContext::root("fedcba9876543210fedcba9876543210", "fedcba9876543210").expect("valid trace")
}

fn idempotent<T>(command: CommandEnvelope<T>) -> CommandEnvelope<T> {
    let scope = command.command.clone();
    command
        .with_idempotency(
            IdempotencyContext::new(IDEMPOTENCY_KEY, REQUEST_FINGERPRINT, scope)
                .expect("valid idempotency"),
        )
        .expect("matching operation scope")
}

fn idempotency_result(key: &str) -> IdempotencyResult {
    IdempotencyResult::new(key, IdempotencyResultOrigin::Executed)
        .expect("valid idempotency result")
}

fn response<T>(command_id: &str, data: T, with_idempotency: bool) -> CommandResponseEnvelope<T> {
    let response =
        CommandResponseEnvelope::succeeded(trace(), command_id, data).expect("valid response");
    if with_idempotency {
        response
            .with_idempotency(idempotency_result(IDEMPOTENCY_KEY))
            .expect("valid idempotent response")
    } else {
        response
    }
}

fn result_context(disposition: BrowserServiceDisposition) -> BrowserServiceResultContext {
    BrowserServiceResultContext {
        schema_version: BROWSER_SERVICE_SCHEMA_VERSION,
        disposition,
        outcome_known: disposition != BrowserServiceDisposition::OutcomeUnknown,
        receipt_ref: Some(
            BrowserServiceReceiptRef::new("browser-receipt-01").expect("valid receipt"),
        ),
        artifact_refs: Vec::new(),
    }
}

fn ready_page_snapshot(page: BrowserServicePageRef) -> BrowserServicePageSnapshot {
    BrowserServicePageSnapshot {
        page,
        document_generation: generation(9),
        current_url: BrowserServiceHttpUrl::new("https://example.com/research").expect("HTTP URL"),
        title: "Research".to_owned(),
        load_state: BrowserServicePageLoadState::Ready,
        ready: true,
        access: BrowserServiceAccessSnapshot {
            authentication_state: BrowserServiceAuthenticationState::Anonymous,
            site_policy_state: BrowserServiceSitePolicyState::Allowed,
        },
        updated_at_unix_ms: 1_800_000_000_000,
    }
}

fn closed_page_snapshot(page: BrowserServicePageRef) -> BrowserServicePageSnapshot {
    let mut snapshot = ready_page_snapshot(page);
    snapshot.load_state = BrowserServicePageLoadState::Closed;
    snapshot.ready = false;
    snapshot
}

fn visual_state() -> BrowserServiceVisualState {
    BrowserServiceVisualState {
        viewport: BrowserServiceViewport {
            width_px: 1_280,
            height_px: 720,
        },
        device_scale_milli: 1_000,
        zoom_percent: 100,
        scroll_x_px: 0,
        scroll_y_px: 0,
    }
}

fn image_size() -> BrowserServicePixelSize {
    BrowserServicePixelSize {
        width_px: 1_280,
        height_px: 720,
    }
}

fn digest() -> BrowserServiceContentDigest {
    BrowserServiceContentDigest::new(
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .expect("valid digest")
}

fn artifact_receipt(
    kind: BrowserServiceArtifactKind,
    page: BrowserServicePageRef,
    artifact_ref: BrowserServiceArtifactRef,
) -> BrowserServiceArtifactReceipt {
    BrowserServiceArtifactReceipt {
        artifact_ref,
        kind,
        content_digest: digest(),
        byte_length: 128,
        provenance: BrowserServiceArtifactProvenance {
            operation: operation("Correlation@20260828T101530123456Z-000007"),
            page,
            document_generation: generation(9),
            final_url: BrowserServiceHttpUrl::new("https://example.com/research")
                .expect("HTTP URL"),
            document_digest: digest(),
            produced_at_unix_ms: 1_800_000_000_000,
        },
    }
}

fn observation_snapshot(
    page: BrowserServicePageRef,
    observation_kind: BrowserServiceObservationKind,
    artifact_ref: BrowserServiceArtifactRef,
) -> BrowserServiceObservationSnapshot {
    BrowserServiceObservationSnapshot {
        source_kind: BrowserServiceObservationSourceKind::BrowserPage,
        observation_kind,
        artifact: artifact_receipt(BrowserServiceArtifactKind::Observation, page, artifact_ref),
        summary: "A bounded projection of the canonical page artifact.".to_owned(),
        nodes: Vec::new(),
    }
}

#[test]
fn effecting_commands_require_canonical_idempotency_but_status_may_omit_it() {
    let acquire_payload = BrowserServiceAcquireRequest {
        context: BrowserServiceRequestContext::current(caller()),
        intent: BrowserServiceAcquireIntent::StructuredReading,
    };
    let acquire = CommandEnvelope::new(
        trace(),
        "browser-request-acquire",
        BROWSER_SERVICE_ACQUIRE_OPERATION,
        acquire_payload.clone(),
    )
    .expect("transport-valid acquire");
    assert!(validate_browser_service_command(&acquire).is_err());
    validate_browser_service_command(&idempotent(acquire)).expect("idempotent acquire");

    let open = CommandEnvelope::new(
        trace(),
        "browser-request-open",
        BROWSER_SERVICE_OPEN_OPERATION,
        BrowserServiceOpenRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
            destination: BrowserServiceHttpUrl::new("https://example.com/").expect("HTTP URL"),
        },
    )
    .expect("transport-valid open");
    assert!(validate_browser_service_command(&open).is_err());

    let navigate = CommandEnvelope::new(
        trace(),
        "browser-request-navigate",
        BROWSER_SERVICE_NAVIGATE_OPERATION,
        BrowserServiceNavigateRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
            page: page(),
            destination: BrowserServiceHttpUrl::new("https://example.com/next").expect("HTTP URL"),
        },
    )
    .expect("transport-valid navigate");
    assert!(validate_browser_service_command(&navigate).is_err());

    let observe = CommandEnvelope::new(
        trace(),
        "browser-request-observe",
        BROWSER_SERVICE_OBSERVE_OPERATION,
        BrowserServiceObserveRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
            page: page(),
            observation: BrowserServiceObservationKind::Combined,
        },
    )
    .expect("transport-valid observe");
    assert!(validate_browser_service_command(&observe).is_err());

    let release = CommandEnvelope::new(
        trace(),
        "browser-request-release",
        BROWSER_SERVICE_RELEASE_OPERATION,
        BrowserServiceReleaseRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
            reason: BrowserServiceReleaseReason::CallerFinished,
        },
    )
    .expect("transport-valid release");
    assert!(validate_browser_service_command(&release).is_err());

    let status = CommandEnvelope::new(
        trace(),
        "browser-request-status",
        BROWSER_SERVICE_LEASE_STATUS_OPERATION,
        BrowserServiceLeaseStatusRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
        },
    )
    .expect("valid status command");
    validate_browser_service_command(&status).expect("status may omit idempotency");

    let mismatched = CommandEnvelope::new(
        trace(),
        "browser-request-mismatch",
        BROWSER_SERVICE_RELEASE_OPERATION,
        acquire_payload,
    )
    .expect("transport-valid command");
    assert!(validate_browser_service_command(&mismatched).is_err());
}

#[test]
fn new_controlled_operations_are_fixed_bounded_and_idempotent_where_effecting() {
    let refresh = CommandEnvelope::new(
        trace(),
        "browser-request-refresh",
        BROWSER_SERVICE_REFRESH_OPERATION,
        BrowserServiceRefreshRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
            page: page(),
        },
    )
    .expect("transport-valid refresh");
    assert!(validate_browser_service_command(&refresh).is_err());

    let act_payload = BrowserServiceActRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
        action: BrowserServiceAction::Click { element: element() },
    };
    let act = CommandEnvelope::new(
        trace(),
        "browser-request-act",
        BROWSER_SERVICE_ACT_OPERATION,
        act_payload.clone(),
    )
    .expect("transport-valid act");
    assert!(validate_browser_service_command(&act).is_err());
    validate_browser_service_command(&idempotent(act)).expect("idempotent controlled action");

    let wait = CommandEnvelope::new(
        trace(),
        "browser-request-wait",
        BROWSER_SERVICE_WAIT_OPERATION,
        BrowserServiceWaitRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
            page: page(),
            condition: BrowserServiceWaitCondition::PageReady,
            timeout_ms: 30_000,
        },
    )
    .expect("valid bounded wait");
    validate_browser_service_command(&wait).expect("wait is a bounded observation");

    let extract_payload = BrowserServiceExtractRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
        recipe_ref: BrowserServiceRecipeRef::new("managed-recipe-01").expect("valid recipe"),
        parameters: std::collections::BTreeMap::from([(
            "query".to_owned(),
            BrowserServiceRecipeParameterValue::Text("evidence".to_owned()),
        )]),
        resume_from: None,
    };
    let extract = CommandEnvelope::new(
        trace(),
        "browser-request-extract",
        BROWSER_SERVICE_EXTRACT_OPERATION,
        extract_payload.clone(),
    )
    .expect("transport-valid extraction");
    assert!(validate_browser_service_command(&extract).is_err());

    let mut extract_json = serde_json::to_value(extract_payload).expect("serializable request");
    extract_json
        .as_object_mut()
        .expect("request object")
        .insert("raw_script".to_owned(), json!("return document.body"));
    assert!(serde_json::from_value::<BrowserServiceExtractRequest>(extract_json).is_err());

    let mut act_json = serde_json::to_value(act_payload).expect("serializable action");
    act_json["action"]
        .as_object_mut()
        .expect("action object")
        .insert("selector".to_owned(), json!("#submit"));
    assert!(serde_json::from_value::<BrowserServiceActRequest>(act_json).is_err());
}

#[test]
fn artifacts_and_operation_reconciliation_have_closed_request_scoped_results() {
    let page_snapshot = ready_page_snapshot(page());
    let capture_artifact = artifact_receipt(
        BrowserServiceArtifactKind::Capture,
        page(),
        BrowserServiceArtifactRef::new("capture-artifact-01").expect("valid artifact"),
    );
    let capture_request = BrowserServiceCaptureRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
        area: BrowserServiceCaptureArea::Viewport,
    };
    BrowserServiceCaptureResult {
        context: BrowserServiceResultContext {
            artifact_refs: vec![capture_artifact.artifact_ref.clone()],
            ..result_context(BrowserServiceDisposition::Succeeded)
        },
        page: Some(page_snapshot),
        visual_state: Some(visual_state()),
        image_size: Some(image_size()),
        artifact: Some(capture_artifact),
    }
    .validate_for_request(&capture_request)
    .expect("capture closes with canonical provenance");

    let recipe_ref = BrowserServiceRecipeRef::new("managed-recipe-01").expect("valid recipe");
    let extract_request = BrowserServiceExtractRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
        recipe_ref: recipe_ref.clone(),
        parameters: std::collections::BTreeMap::new(),
        resume_from: None,
    };
    let extraction_artifact = artifact_receipt(
        BrowserServiceArtifactKind::Extraction,
        page(),
        BrowserServiceArtifactRef::new("extraction-artifact-01").expect("valid artifact"),
    );
    BrowserServiceExtractResult {
        context: BrowserServiceResultContext {
            artifact_refs: vec![extraction_artifact.artifact_ref.clone()],
            ..result_context(BrowserServiceDisposition::Succeeded)
        },
        page: Some(ready_page_snapshot(page())),
        artifact: Some(extraction_artifact),
        checkpoint: Some(BrowserServiceRecipeCheckpoint {
            checkpoint_ref: BrowserServiceRecipeCheckpointRef::new("recipe-checkpoint-01")
                .expect("valid checkpoint"),
            recipe_ref,
            page: page(),
            document_generation: generation(9),
            pages_processed: 1,
            records_emitted: 4,
            completed_steps: 3,
            termination: BrowserServiceRecipeTermination::Completed,
        }),
    }
    .validate_for_request(&extract_request)
    .expect("managed recipe closes with artifact and checkpoint");

    let target = operation("Correlation@20260828T101530123456Z-000099");
    let reconcile_request = BrowserServiceReconcileRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        operation: target.clone(),
    };
    BrowserServiceReconcileResult {
        context: result_context(BrowserServiceDisposition::OutcomeUnknown),
        operation: Some(BrowserServiceOperationSnapshot {
            operation: target,
            state: BrowserServiceOperationState::Settled,
            disposition: Some(BrowserServiceDisposition::OutcomeUnknown),
            receipt_ref: Some(
                BrowserServiceReceiptRef::new("operation-receipt-01").expect("valid receipt"),
            ),
        }),
    }
    .validate_for_request(&reconcile_request)
    .expect("unknown operation is durably and explicitly closed");
}

#[test]
fn close_is_idempotent_and_returns_only_the_closed_requested_page() {
    let request = BrowserServiceCloseRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
    };
    let command = CommandEnvelope::new(
        trace(),
        "browser-close-01",
        BROWSER_SERVICE_CLOSE_OPERATION,
        request.clone(),
    )
    .expect("transport-valid close");
    assert!(validate_browser_service_command(&command).is_err());
    validate_browser_service_command(&idempotent(command)).expect("idempotent close");

    BrowserServiceCloseResult {
        context: result_context(BrowserServiceDisposition::Succeeded),
        page: Some(closed_page_snapshot(page())),
    }
    .validate_for_request(&request)
    .expect("closed page result");

    let mut live = closed_page_snapshot(page());
    live.load_state = BrowserServicePageLoadState::Ready;
    live.ready = true;
    assert!(
        BrowserServiceCloseResult {
            context: result_context(BrowserServiceDisposition::Succeeded),
            page: Some(live),
        }
        .validate_for_request(&request)
        .is_err()
    );
}

#[test]
fn dom_source_fragment_is_bounded_and_binds_page_generation_artifact_and_range() {
    let request = BrowserServiceDomSourceFragmentRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
        offset_bytes: 4,
        max_bytes: 12,
    };
    request.validate_payload().expect("bounded source request");

    let mut too_wide = request.clone();
    too_wide.offset_bytes = MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES - 1;
    too_wide.max_bytes = 2;
    assert!(too_wide.validate_payload().is_err());
    let mut empty = request.clone();
    empty.max_bytes = 0;
    assert!(empty.validate_payload().is_err());

    let artifact_ref =
        BrowserServiceArtifactRef::new("dom-source-artifact-01").expect("valid artifact");
    let mut artifact = artifact_receipt(
        BrowserServiceArtifactKind::DomSource,
        page(),
        artifact_ref.clone(),
    );
    artifact.byte_length = 16;
    BrowserServiceDomSourceFragmentResult {
        context: BrowserServiceResultContext {
            artifact_refs: vec![artifact_ref],
            ..result_context(BrowserServiceDisposition::Succeeded)
        },
        page: Some(ready_page_snapshot(page())),
        artifact: Some(artifact.clone()),
        fragment: Some("<main>ok</ma".to_owned()),
        offset_bytes: 4,
        returned_bytes: 12,
        total_bytes: 16,
        complete: true,
    }
    .validate_for_request(&request)
    .expect("bound source fragment");

    let mut wrong_generation = artifact;
    wrong_generation.provenance.document_generation = generation(8);
    assert!(
        BrowserServiceDomSourceFragmentResult {
            context: BrowserServiceResultContext {
                artifact_refs: vec![wrong_generation.artifact_ref.clone()],
                ..result_context(BrowserServiceDisposition::Succeeded)
            },
            page: Some(ready_page_snapshot(page())),
            artifact: Some(wrong_generation),
            fragment: Some("<main>ok</ma".to_owned()),
            offset_bytes: 4,
            returned_bytes: 12,
            total_bytes: 16,
            complete: true,
        }
        .validate_for_request(&request)
        .is_err()
    );

    BrowserServiceDomSourceFragmentResult {
        context: result_context(BrowserServiceDisposition::Failed),
        page: None,
        artifact: None,
        fragment: None,
        offset_bytes: 0,
        returned_bytes: 0,
        total_bytes: 0,
        complete: false,
    }
    .validate_for_request(&request)
    .expect("generic empty failure result");
}

#[test]
fn visual_actions_require_an_exact_capture_anchor_and_image_local_bounds() {
    let capture = artifact_receipt(
        BrowserServiceArtifactKind::Capture,
        page(),
        BrowserServiceArtifactRef::new("capture-anchor-01").expect("valid artifact"),
    );
    let anchor = BrowserServiceVisualAnchor {
        capture,
        page: page(),
        document_generation: generation(9),
        visual_state: visual_state(),
        image_size: image_size(),
    };
    BrowserServiceActRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
        action: BrowserServiceAction::ClickPoint {
            anchor: anchor.clone(),
            x_px: 1_279,
            y_px: 719,
        },
    }
    .validate_payload()
    .expect("point inside exact capture");

    let mut wrong_kind = anchor.clone();
    wrong_kind.capture.kind = BrowserServiceArtifactKind::Observation;
    let mut wrong_page = anchor.clone();
    wrong_page.page = page_with("browser-page-02");
    let mut wrong_generation = anchor.clone();
    wrong_generation.document_generation = generation(8);
    for bad_anchor in [wrong_kind, wrong_page, wrong_generation] {
        assert!(
            BrowserServiceActRequest {
                context: BrowserServiceRequestContext::current(caller()),
                lease: lease(),
                page: page(),
                action: BrowserServiceAction::ClickPoint {
                    anchor: bad_anchor,
                    x_px: 10,
                    y_px: 10,
                },
            }
            .validate_payload()
            .is_err()
        );
    }

    assert!(
        BrowserServiceActRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
            page: page(),
            action: BrowserServiceAction::TypeAtPoint {
                anchor,
                x_px: 1_280,
                y_px: 0,
                text: "bounded input".to_owned(),
                replace_existing: true,
            },
        }
        .validate_payload()
        .is_err()
    );
}

#[test]
fn response_closure_binds_transport_idempotency_and_typed_domain_result() {
    let request = idempotent(
        CommandEnvelope::new(
            trace(),
            "browser-request-01",
            BROWSER_SERVICE_ACQUIRE_OPERATION,
            BrowserServiceAcquireRequest {
                context: BrowserServiceRequestContext::current(caller()),
                intent: BrowserServiceAcquireIntent::StructuredReading,
            },
        )
        .expect("valid request"),
    );
    let result = BrowserServiceAcquireResult {
        context: result_context(BrowserServiceDisposition::Succeeded),
        lease: Some(BrowserServiceLeaseSnapshot {
            lease: lease(),
            pages: vec![page()],
            expires_at_unix_ms: 1_900_000_000_000,
        }),
    };
    let valid = response(&request.command_id, result.clone(), true);
    validate_browser_service_response(&request, &valid).expect("closed BrowserService response");

    let encoded = serde_json::to_vec(&valid).expect("encode response");
    let decoded: CommandResponseEnvelope<BrowserServiceAcquireResult> =
        serde_json::from_slice(&encoded).expect("strict decode response");
    validate_browser_service_response(&request, &decoded).expect("closed decoded response");

    let mut wrong_command = valid.clone();
    wrong_command.command_id = "browser-request-other".to_owned();
    assert!(validate_browser_service_response(&request, &wrong_command).is_err());

    let mut wrong_trace = valid.clone();
    wrong_trace.trace = other_trace();
    assert!(validate_browser_service_response(&request, &wrong_trace).is_err());

    let mut wrong_key = valid.clone();
    wrong_key.idempotency = Some(idempotency_result(OTHER_IDEMPOTENCY_KEY));
    assert!(validate_browser_service_response(&request, &wrong_key).is_err());

    let missing_result = CommandResponseEnvelope::succeeded(trace(), &request.command_id, result)
        .expect("transport-valid response");
    assert!(validate_browser_service_response(&request, &missing_result).is_err());

    let error = ErrorEnvelope::new(
        "browser.denied",
        ErrorCategory::Authorization,
        "error.browser.denied",
        Retryability::Never,
        ErrorSeverity::Warning,
        trace().trace_id,
    )
    .expect("valid admission error");
    let failed = CommandResponseEnvelope::<BrowserServiceAcquireResult>::failed(
        trace(),
        &request.command_id,
        error,
    )
    .expect("valid failed response")
    .with_idempotency(idempotency_result(IDEMPOTENCY_KEY))
    .expect("valid idempotency closure");
    validate_browser_service_response(&request, &failed)
        .expect("transport or admission error needs no typed domain receipt");
}

#[test]
fn response_closure_binds_request_specific_lease_page_and_observation() {
    let status_request = CommandEnvelope::new(
        trace(),
        "browser-status-01",
        BROWSER_SERVICE_LEASE_STATUS_OPERATION,
        BrowserServiceLeaseStatusRequest {
            context: BrowserServiceRequestContext::current(caller()),
            lease: lease(),
        },
    )
    .expect("valid status request");
    let wrong_status = response(
        &status_request.command_id,
        BrowserServiceLeaseStatusResult {
            context: result_context(BrowserServiceDisposition::Succeeded),
            lease: Some(BrowserServiceLeaseSnapshot {
                lease: lease_with("browser-lease-02"),
                pages: Vec::new(),
                expires_at_unix_ms: 1_900_000_000_000,
            }),
            operations: Vec::new(),
        },
        false,
    );
    assert!(validate_browser_service_response(&status_request, &wrong_status).is_err());

    let release_request = idempotent(
        CommandEnvelope::new(
            trace(),
            "browser-release-01",
            BROWSER_SERVICE_RELEASE_OPERATION,
            BrowserServiceReleaseRequest {
                context: BrowserServiceRequestContext::current(caller()),
                lease: lease(),
                reason: BrowserServiceReleaseReason::CallerFinished,
            },
        )
        .expect("valid release request"),
    );
    let wrong_release = response(
        &release_request.command_id,
        BrowserServiceReleaseResult {
            context: result_context(BrowserServiceDisposition::Succeeded),
            cleanup: Some(BrowserServiceCleanupReceipt {
                lease: lease_with("browser-lease-02"),
                disposition: BrowserServiceCleanupDisposition::Released,
                closed_pages: Vec::new(),
                completed_at_unix_ms: 1_800_000_000_000,
            }),
        },
        true,
    );
    assert!(validate_browser_service_response(&release_request, &wrong_release).is_err());

    let navigate_request = idempotent(
        CommandEnvelope::new(
            trace(),
            "browser-navigate-01",
            BROWSER_SERVICE_NAVIGATE_OPERATION,
            BrowserServiceNavigateRequest {
                context: BrowserServiceRequestContext::current(caller()),
                lease: lease(),
                page: page(),
                destination: BrowserServiceHttpUrl::new("https://example.com/next")
                    .expect("HTTP URL"),
            },
        )
        .expect("valid navigate request"),
    );
    let wrong_navigate = response(
        &navigate_request.command_id,
        BrowserServiceNavigateResult {
            context: result_context(BrowserServiceDisposition::Succeeded),
            page: Some(ready_page_snapshot(page_with("browser-page-02"))),
        },
        true,
    );
    assert!(validate_browser_service_response(&navigate_request, &wrong_navigate).is_err());

    let observe_request = idempotent(
        CommandEnvelope::new(
            trace(),
            "browser-observe-01",
            BROWSER_SERVICE_OBSERVE_OPERATION,
            BrowserServiceObserveRequest {
                context: BrowserServiceRequestContext::current(caller()),
                lease: lease(),
                page: page(),
                observation: BrowserServiceObservationKind::VisibleText,
            },
        )
        .expect("valid observe request"),
    );
    let artifact =
        BrowserServiceArtifactRef::new("observation-artifact-01").expect("valid artifact ref");
    let wrong_kind = response(
        &observe_request.command_id,
        BrowserServiceObserveResult {
            context: BrowserServiceResultContext {
                artifact_refs: vec![artifact.clone()],
                ..result_context(BrowserServiceDisposition::Succeeded)
            },
            observation: Some(observation_snapshot(
                page(),
                BrowserServiceObservationKind::Combined,
                artifact.clone(),
            )),
        },
        true,
    );
    assert!(validate_browser_service_response(&observe_request, &wrong_kind).is_err());

    let wrong_page = response(
        &observe_request.command_id,
        BrowserServiceObserveResult {
            context: BrowserServiceResultContext {
                artifact_refs: vec![artifact.clone()],
                ..result_context(BrowserServiceDisposition::Succeeded)
            },
            observation: Some(observation_snapshot(
                page_with("browser-page-02"),
                BrowserServiceObservationKind::VisibleText,
                artifact,
            )),
        },
        true,
    );
    assert!(validate_browser_service_response(&observe_request, &wrong_page).is_err());
}

#[test]
fn element_refs_bind_the_exact_page_and_document_generation() {
    let element = element();
    element
        .validate_for(&page(), generation(9))
        .expect("exact page binding");
    assert!(element.validate_for(&page(), generation(8)).is_err());

    let other_page_same_generation = page_with("browser-page-02");
    assert_eq!(other_page_same_generation.generation, page().generation);
    assert!(
        element
            .validate_for(&other_page_same_generation, generation(9))
            .is_err()
    );
}

#[test]
fn observation_is_artifact_first_bounded_and_request_scoped() {
    let artifact_ref =
        BrowserServiceArtifactRef::new("observation-artifact-01").expect("valid artifact ref");
    let request = BrowserServiceObserveRequest {
        context: BrowserServiceRequestContext::current(caller()),
        lease: lease(),
        page: page(),
        observation: BrowserServiceObservationKind::Combined,
    };
    let mut observation = observation_snapshot(
        page(),
        BrowserServiceObservationKind::Combined,
        artifact_ref.clone(),
    );
    observation
        .nodes
        .push(BrowserServiceSemanticNodeProjection {
            role: "button".to_owned(),
            label: "Continue".to_owned(),
            value: None,
            states: vec!["enabled".to_owned()],
            element: Some(element()),
        });
    observation
        .validate_for_request(&request)
        .expect("request-scoped observation");
    BrowserServiceObserveResult {
        context: BrowserServiceResultContext {
            artifact_refs: vec![artifact_ref],
            ..result_context(BrowserServiceDisposition::Succeeded)
        },
        observation: Some(observation),
    }
    .validate_for_request(&request)
    .expect("artifact-first observation result");

    let large_states = (0..32)
        .map(|index| format!("state{index:02}{}", "a".repeat(119)))
        .collect::<Vec<_>>();
    let large_node = BrowserServiceSemanticNodeProjection {
        role: "region".to_owned(),
        label: "l".repeat(1_024),
        value: Some("v".repeat(1_024)),
        states: large_states,
        element: None,
    };
    let mut oversized = observation_snapshot(
        page(),
        BrowserServiceObservationKind::Combined,
        BrowserServiceArtifactRef::new("observation-artifact-02").expect("valid artifact ref"),
    );
    oversized.nodes = vec![large_node; 12];
    assert!(oversized.validate().is_err());

    // DTO validation cannot prove the artifact store's bytes or provenance.
    // The host must resolve the reference and verify digest, generations,
    // correlation, and durable commit before returning this projection.
}

#[test]
fn typed_domain_outcomes_always_require_a_durable_receipt() {
    let mut missing_receipt = result_context(BrowserServiceDisposition::Succeeded);
    missing_receipt.receipt_ref = None;
    assert!(missing_receipt.validate().is_err());

    for disposition in [
        BrowserServiceDisposition::AuthenticationRequired,
        BrowserServiceDisposition::Failed,
        BrowserServiceDisposition::OutcomeUnknown,
    ] {
        let mut context = result_context(disposition);
        context.receipt_ref = None;
        assert!(context.validate().is_err());
    }
}

#[test]
fn page_results_are_ready_and_http_urls_do_not_claim_network_safety() {
    let with_query =
        BrowserServiceHttpUrl::new("https://example.com/research?opaque=value#section")
            .expect("HTTP syntax permits query and fragment");
    assert_eq!(
        with_query.as_str(),
        "https://example.com/research?opaque=value#section"
    );
    assert!(BrowserServiceHttpUrl::new("file:///C:/private.txt").is_err());
    assert!(BrowserServiceHttpUrl::new("https://user:secret@example.com/").is_err());
    assert!(BrowserServiceHttpUrl::new("https://@example.com/").is_err());
    assert!(BrowserServiceHttpUrl::new("javascript:alert(1)").is_err());

    let mut not_ready = ready_page_snapshot(page());
    not_ready.load_state = BrowserServicePageLoadState::DocumentReady;
    assert!(
        BrowserServiceOpenResult {
            context: result_context(BrowserServiceDisposition::Succeeded),
            page: Some(not_ready),
        }
        .validate()
        .is_err()
    );
}

#[test]
fn opaque_refs_and_caller_claims_use_their_distinct_safe_syntaxes() {
    caller().validate().expect("valid neutral caller claim");
    lease().validate().expect("valid lease ref");
    page().validate().expect("valid page ref");

    for invalid in [
        ".",
        "..",
        "a/b",
        "a\\b",
        "a:b",
        "https://example.com/id",
        "C:\\browser\\lease",
    ] {
        assert!(BrowserServiceLeaseId::new(invalid).is_err(), "{invalid}");
        assert!(BrowserServicePageId::new(invalid).is_err(), "{invalid}");
        assert!(BrowserServiceElementId::new(invalid).is_err(), "{invalid}");
        assert!(BrowserServiceReceiptRef::new(invalid).is_err(), "{invalid}");
        assert!(
            BrowserServiceArtifactRef::new(invalid).is_err(),
            "{invalid}"
        );
    }

    let mut invalid_namespace = caller();
    invalid_namespace.authority_namespace = "caller/service".to_owned();
    assert!(invalid_namespace.validate().is_err());

    let decoded: BrowserServiceCallerAuthorityRef = serde_json::from_value(json!({
        "authority_namespace": "caller.service",
        "subject_ref": "Orion@20260828T101530123456Z-000042",
        "correlation_ref": "Correlation@20260828T101530123456Z-000007",
        "generation": 0
    }))
    .expect("wire shape decodes before semantic validation");
    assert!(decoded.validate().is_err());
}

#[test]
fn every_exported_browser_number_stays_within_javascript_safe_integer_range() {
    BrowserServiceGeneration::new(JS_SAFE_INTEGER_MAX).expect("safe integer boundary");
    assert!(BrowserServiceGeneration::new(JS_SAFE_INTEGER_MAX + 1).is_err());

    let mut element = element();
    element.expires_at_unix_ms = JS_SAFE_INTEGER_MAX;
    element.validate().expect("safe element timestamp");
    element.expires_at_unix_ms = JS_SAFE_INTEGER_MAX + 1;
    assert!(element.validate().is_err());

    let mut lease_snapshot = BrowserServiceLeaseSnapshot {
        lease: lease(),
        pages: Vec::new(),
        expires_at_unix_ms: JS_SAFE_INTEGER_MAX,
    };
    lease_snapshot.validate().expect("safe lease timestamp");
    lease_snapshot.expires_at_unix_ms = JS_SAFE_INTEGER_MAX + 1;
    assert!(lease_snapshot.validate().is_err());

    let mut cleanup = BrowserServiceCleanupReceipt {
        lease: lease(),
        disposition: BrowserServiceCleanupDisposition::Released,
        closed_pages: Vec::new(),
        completed_at_unix_ms: JS_SAFE_INTEGER_MAX,
    };
    cleanup.validate().expect("safe cleanup timestamp");
    cleanup.completed_at_unix_ms = JS_SAFE_INTEGER_MAX + 1;
    assert!(cleanup.validate().is_err());

    let mut page_snapshot = ready_page_snapshot(page());
    page_snapshot.updated_at_unix_ms = JS_SAFE_INTEGER_MAX;
    page_snapshot.validate().expect("safe page timestamp");
    page_snapshot.updated_at_unix_ms = JS_SAFE_INTEGER_MAX + 1;
    assert!(page_snapshot.validate().is_err());

    let mut observation = observation_snapshot(
        page(),
        BrowserServiceObservationKind::VisibleText,
        BrowserServiceArtifactRef::new("observation-artifact-01").expect("valid artifact ref"),
    );
    observation.artifact.provenance.produced_at_unix_ms = JS_SAFE_INTEGER_MAX;
    observation.validate().expect("safe observation timestamp");
    observation.artifact.provenance.produced_at_unix_ms = JS_SAFE_INTEGER_MAX + 1;
    assert!(observation.validate().is_err());
}

#[test]
fn browser_payload_decode_rejects_unknown_fields_and_unsupported_versions() {
    let unknown = json!({
        "context": {
            "schema_version": BROWSER_SERVICE_SCHEMA_VERSION,
            "caller": {
                "authority_namespace": "caller.service",
                "subject_ref": "Orion@20260828T101530123456Z-000042",
                "correlation_ref": "Correlation@20260828T101530123456Z-000007",
                "generation": 3
            },
            "unexpected": true
        },
        "intent": "structured_reading"
    });
    assert!(serde_json::from_value::<BrowserServiceAcquireRequest>(unknown).is_err());

    let unsupported = BrowserServiceAcquireRequest {
        context: BrowserServiceRequestContext {
            schema_version: BROWSER_SERVICE_SCHEMA_VERSION + 1,
            caller: caller(),
        },
        intent: BrowserServiceAcquireIntent::StructuredReading,
    };
    assert!(unsupported.validate_payload().is_err());
}

#[test]
fn shared_contract_source_has_no_caller_or_backend_specific_types() {
    let source = [
        include_str!("../browser_service.rs"),
        include_str!("actions.rs"),
        include_str!("artifacts.rs"),
        include_str!("capture.rs"),
        include_str!("control.rs"),
        include_str!("geometry.rs"),
        include_str!("identity.rs"),
        include_str!("lifecycle.rs"),
        include_str!("page.rs"),
        include_str!("port.rs"),
        include_str!("recipes.rs"),
        include_str!("validation.rs"),
    ]
    .join("\n")
    .to_ascii_lowercase();

    for forbidden in [
        "browsercallerkind",
        "agentidentityref",
        "taskexecution",
        "mainagent",
        "childagent",
        "workbench",
        "beichen",
        "person_id",
        "device_id",
        "profile",
        "login",
        "profile_path",
        "user_data_folder",
        "cookie",
        "corewebview",
        "webview2",
        "windows::",
        "devtools_protocol",
        "hwnd",
        "javascript",
        "raw_script",
        "script_source",
        "shell_command",
        "selector",
        "channel",
        "provider",
        "model_option",
        "budget",
    ] {
        assert!(
            !source.contains(forbidden),
            "specific implementation detail leaked into shared contract: {forbidden}"
        );
    }
}
