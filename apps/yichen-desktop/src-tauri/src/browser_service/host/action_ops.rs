use sha2::{Digest, Sha256};
use tauri::AppHandle;
use yichen_contracts::{
    BrowserServiceActRequest, BrowserServiceActResult, BrowserServiceAction,
    BrowserServiceArtifactKind, BrowserServiceDisposition, BrowserServiceKey,
    BrowserServiceVisualAnchor, CommandEnvelope, CommandResponseEnvelope,
    validate_browser_service_command,
};

use super::BrowserServiceHost;
use super::mapping::{
    action_backend_disposition, backend_disposition, empty_result, page_snapshot_from_meta,
    public_http_url, result_context, session_disposition, visual_state,
};
use super::operation::{
    access_failure, current_site_policy, recheck_locked_page, require_document_generation, run_idempotent,
};
use crate::auth::DesktopIdentityState;
use crate::browser_service::admission::{
    BrowserServiceCommandSlice, BrowserServiceHostAuthorization,
};
use crate::browser_service::artifacts::BrowserArtifactError;
use crate::browser_service::backend::{
    self, BackendAction, BackendCapture, BackendKey, BackendPageMeta, BackendVisualPoint,
};
use crate::browser_service::sessions::PageCommand;
use crate::browser_service::settings::BrowserSiteOperation;
use crate::ipc;
use crate::mode::DesktopModeState;

impl BrowserServiceHost {
    pub(crate) async fn act(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceActRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceActResult>, &'static str> {
        validate_browser_service_command(&command)
            .map_err(|_| "browser_service.command_invalid")?;
        let runtime = match self.current_runtime(identity, mode) {
            Ok(runtime) => runtime,
            Err(failure) => return access_failure(&command, failure),
        };
        let caller = runtime
            .admission
            .admit(
                authorization,
                &command.payload.context.caller,
                BrowserServiceCommandSlice::Act,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                let now = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let page_command =
                    match runtime
                        .sessions
                        .page_command(&caller, &request.lease, &request.page, now)
                    {
                        Ok(command) => command,
                        Err(error) => return empty_result(session_disposition(error), receipt),
                    };
                let _page_lock = page_command.command_lock.lock().await;
                let (current, now) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Act),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                if let Err(disposition) = require_document_generation(&page_command, &current) {
                    return empty_result(disposition, receipt);
                }
                let page_command = current;
                let Some(expected) = page_command.last_meta.clone() else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                if stale_action_reference(&request.action, page_command.document_generation, now) {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
                let before_dispatch = || {
                    let (current, now) = recheck_locked_page(
                        app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                        Some(BrowserSiteOperation::Act),
                    )?;
                    require_document_generation(&page_command, &current)?;
                    if stale_action_reference(&request.action, current.document_generation, now) {
                        return Err(BrowserServiceDisposition::StaleGeneration);
                    }
                    Ok(())
                };
                let challenge = match backend::challenge_signal(
                    app,
                    &runtime.surfaces,
                    &page_command.browser_instance_id,
                    &expected.document_token,
                )
                .await
                {
                    Ok(challenge) => challenge,
                    Err(error) => {
                        return empty_result(backend_disposition(&error), receipt);
                    }
                };
                if challenge.page.document_token != expected.document_token
                    || challenge.page.url != expected.url
                {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
                if challenge.detected {
                    return empty_result(BrowserServiceDisposition::AccessChallenge, receipt);
                }
                if let Err(disposition) = before_dispatch() {
                    return empty_result(disposition, receipt);
                }
                let backend_action = if let Some(anchor) = visual_anchor(&request.action) {
                    let capture = match runtime.artifacts.read(&anchor.capture) {
                        Ok(capture) => capture,
                        Err(error) => {
                            return empty_result(artifact_disposition(error), receipt);
                        }
                    };
                    // A coordinate action is dispatched only against an
                    // immediate, byte-identical recapture made while the page
                    // command lock is held. This turns any rendered-layout
                    // drift since the canonical anchor into a stale result
                    // before the action reaches the page.
                    let current = match backend::capture_viewport(
                        app,
                        &runtime.surfaces,
                        &page_command.browser_instance_id,
                        &expected.document_token,
                        &runtime.artifacts.capture_pending_directory(),
                        before_dispatch,
                    )
                    .await
                    {
                        Ok(current) => current,
                        Err(error) => {
                            return empty_result(backend_disposition(&error), receipt);
                        }
                    };
                    if !fresh_capture_matches_anchor(anchor, &capture, &current) {
                        return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                    }
                    match visual_backend_action(
                        &request.action,
                        &page_command,
                        &expected,
                        &current.page,
                        &capture,
                    ) {
                        Ok(action) => action,
                        Err(disposition) => return empty_result(disposition, receipt),
                    }
                } else {
                    match to_backend_action(&request.action, page_command.zoom_percent) {
                        Some(action) => action,
                        None => return empty_result(BrowserServiceDisposition::Failed, receipt),
                    }
                };
                let acted = match backend::act(
                    app,
                    &runtime.surfaces,
                    &page_command.browser_instance_id,
                    &expected.document_token,
                    backend_action,
                    before_dispatch,
                )
                .await
                {
                    Ok(acted) => acted,
                    Err(error) => {
                        return empty_result(action_backend_disposition(&error), receipt);
                    }
                };
                if !acted.acted {
                    return empty_result(BrowserServiceDisposition::Failed, receipt);
                }
                if acted.page.document_token != expected.document_token
                    || acted.page.url != expected.url
                {
                    return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                }
                let completed_at = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => {
                        return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                    }
                };
                let generation = match runtime.sessions.commit_ready_meta(
                    &caller,
                    &request.lease,
                    &request.page,
                    acted.page.clone(),
                    false,
                    completed_at,
                ) {
                    Ok(generation) => generation,
                    Err(_) => {
                        return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                    }
                };
                if let BrowserServiceAction::SetZoom { zoom_percent } = request.action
                    && runtime
                        .sessions
                        .commit_zoom_percent(
                            &caller,
                            &request.lease,
                            &request.page,
                            zoom_percent,
                            completed_at,
                        )
                        .is_err()
                {
                    return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                }
                let Ok(policies) = current_site_policy(&runtime, &acted.page.url, BrowserSiteOperation::Act) else {
                    return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                };
                if caller.check_operation(&cancelled).is_err() {
                    return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt);
                }
                match page_snapshot_from_meta(
                    &request.page,
                    generation,
                    &acted.page,
                    &policies,
                    completed_at,
                ) {
                    Ok(page) => BrowserServiceActResult {
                        context: result_context(
                            BrowserServiceDisposition::Succeeded,
                            receipt,
                            Vec::new(),
                        ),
                        page: Some(page),
                    },
                    Err(_) => empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
                }
            },
        )
        .await
    }
}

fn fresh_capture_matches_anchor(
    anchor: &BrowserServiceVisualAnchor,
    canonical: &[u8],
    current: &BackendCapture,
) -> bool {
    current.width_px == anchor.image_size.width_px
        && current.height_px == anchor.image_size.height_px
        && current.png_bytes.as_slice() == canonical
        && current.png_bytes.len() as u64 == anchor.capture.byte_length
        && format!("{:x}", Sha256::digest(&current.png_bytes))
            == anchor.capture.content_digest.as_str()
}

fn stale_action_reference(
    action: &BrowserServiceAction,
    document_generation: u64,
    now_unix_ms: u64,
) -> bool {
    let element = match action {
        BrowserServiceAction::Click { element }
        | BrowserServiceAction::Type { element, .. }
        | BrowserServiceAction::Select { element, .. } => Some(element),
        _ => None,
    };
    element.is_some_and(|element| {
        element.document_generation.get() != document_generation
            || element.expires_at_unix_ms < now_unix_ms
    })
}

fn to_backend_action(
    action: &BrowserServiceAction,
    current_zoom_percent: u16,
) -> Option<BackendAction> {
    Some(match action {
        BrowserServiceAction::Click { element } => BackendAction::Click {
            element_id: element.element_ref.as_str().to_owned(),
        },
        BrowserServiceAction::Type {
            element,
            text,
            replace_existing,
        } => BackendAction::Type {
            element_id: element.element_ref.as_str().to_owned(),
            text: text.clone(),
            replace_existing: *replace_existing,
        },
        BrowserServiceAction::Select { element, value } => BackendAction::Select {
            element_id: element.element_ref.as_str().to_owned(),
            value: value.clone(),
        },
        BrowserServiceAction::Scroll {
            delta_x_px,
            delta_y_px,
        } => BackendAction::Scroll {
            delta_x_px: *delta_x_px,
            delta_y_px: *delta_y_px,
        },
        BrowserServiceAction::Press { key } => BackendAction::Press {
            key: to_backend_key(*key),
        },
        BrowserServiceAction::SetZoom { zoom_percent } => BackendAction::SetZoom {
            zoom_percent: *zoom_percent,
        },
        BrowserServiceAction::SetViewport { viewport } => BackendAction::SetViewport {
            width_px: viewport.width_px,
            height_px: viewport.height_px,
            zoom_percent: current_zoom_percent,
        },
        BrowserServiceAction::ClickPoint { .. } | BrowserServiceAction::TypeAtPoint { .. } => {
            return None;
        }
    })
}

fn visual_anchor(action: &BrowserServiceAction) -> Option<&BrowserServiceVisualAnchor> {
    match action {
        BrowserServiceAction::ClickPoint { anchor, .. }
        | BrowserServiceAction::TypeAtPoint { anchor, .. } => Some(anchor),
        _ => None,
    }
}

fn visual_backend_action(
    action: &BrowserServiceAction,
    page_command: &PageCommand,
    expected: &BackendPageMeta,
    current: &BackendPageMeta,
    capture: &[u8],
) -> Result<BackendAction, BrowserServiceDisposition> {
    let anchor = visual_anchor(action).ok_or(BrowserServiceDisposition::Failed)?;
    let actual_size =
        backend::png_dimensions(capture).ok_or(BrowserServiceDisposition::StaleGeneration)?;
    let expected_document_digest =
        format!("{:x}", Sha256::digest(expected.document_token.as_bytes()));
    let expected_public_url =
        public_http_url(&expected.url).map_err(|_| BrowserServiceDisposition::StaleGeneration)?;
    if anchor.capture.kind != BrowserServiceArtifactKind::Capture
        || anchor.page != page_command.page
        || anchor.document_generation.get() != page_command.document_generation
        || anchor.capture.provenance.page != page_command.page
        || anchor.capture.provenance.document_generation.get() != page_command.document_generation
        || anchor.capture.provenance.final_url != expected_public_url
        || anchor.capture.provenance.document_digest.as_str() != expected_document_digest
        || actual_size != (anchor.image_size.width_px, anchor.image_size.height_px)
        || expected.document_token != current.document_token
        || expected.url != current.url
        || !current.ready
        || anchor.visual_state != visual_state(current, page_command.zoom_percent)
    {
        return Err(BrowserServiceDisposition::StaleGeneration);
    }
    let (image_x, image_y) = match action {
        BrowserServiceAction::ClickPoint { x_px, y_px, .. }
        | BrowserServiceAction::TypeAtPoint { x_px, y_px, .. } => (*x_px, *y_px),
        _ => return Err(BrowserServiceDisposition::Failed),
    };
    let x_px = scale_image_coordinate(
        image_x,
        anchor.image_size.width_px,
        current.viewport_width_px,
    )?;
    let y_px = scale_image_coordinate(
        image_y,
        anchor.image_size.height_px,
        current.viewport_height_px,
    )?;
    let point = BackendVisualPoint {
        x_px,
        y_px,
        viewport_width_px: current.viewport_width_px,
        viewport_height_px: current.viewport_height_px,
        device_scale_milli: current.device_scale_milli,
        scroll_x_px: current.scroll_x_px,
        scroll_y_px: current.scroll_y_px,
    };
    match action {
        BrowserServiceAction::ClickPoint { .. } => Ok(BackendAction::ClickPoint { point }),
        BrowserServiceAction::TypeAtPoint {
            text,
            replace_existing,
            ..
        } => Ok(BackendAction::TypeAtPoint {
            point,
            text: text.clone(),
            replace_existing: *replace_existing,
        }),
        _ => Err(BrowserServiceDisposition::Failed),
    }
}

fn scale_image_coordinate(
    value: u32,
    image_edge: u32,
    viewport_edge: u32,
) -> Result<u32, BrowserServiceDisposition> {
    if image_edge == 0 || viewport_edge == 0 || value >= image_edge {
        return Err(BrowserServiceDisposition::StaleGeneration);
    }
    let scaled = u64::from(value)
        .checked_mul(u64::from(viewport_edge))
        .ok_or(BrowserServiceDisposition::StaleGeneration)?
        / u64::from(image_edge);
    u32::try_from(scaled)
        .ok()
        .filter(|scaled| *scaled < viewport_edge)
        .ok_or(BrowserServiceDisposition::StaleGeneration)
}

fn artifact_disposition(error: BrowserArtifactError) -> BrowserServiceDisposition {
    match error {
        BrowserArtifactError::FinancialPolicyDenied => {
            BrowserServiceDisposition::FinancialPolicyDenied
        }
        BrowserArtifactError::StorageUnavailable | BrowserArtifactError::QuotaExceeded => {
            BrowserServiceDisposition::BackendUnavailable
        }
        BrowserArtifactError::InvalidContent
        | BrowserArtifactError::CorruptArtifact
        | BrowserArtifactError::ScopeMismatch => BrowserServiceDisposition::StaleGeneration,
    }
}

fn to_backend_key(key: BrowserServiceKey) -> BackendKey {
    match key {
        BrowserServiceKey::Enter => BackendKey::Enter,
        BrowserServiceKey::Escape => BackendKey::Escape,
        BrowserServiceKey::Tab => BackendKey::Tab,
        BrowserServiceKey::Backspace => BackendKey::Backspace,
        BrowserServiceKey::Delete => BackendKey::Delete,
        BrowserServiceKey::Home => BackendKey::Home,
        BrowserServiceKey::End => BackendKey::End,
        BrowserServiceKey::PageUp => BackendKey::PageUp,
        BrowserServiceKey::PageDown => BackendKey::PageDown,
        BrowserServiceKey::ArrowUp => BackendKey::ArrowUp,
        BrowserServiceKey::ArrowDown => BackendKey::ArrowDown,
        BrowserServiceKey::ArrowLeft => BackendKey::ArrowLeft,
        BrowserServiceKey::ArrowRight => BackendKey::ArrowRight,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use yichen_contracts::{
        BrowserServiceArtifactProvenance, BrowserServiceArtifactReceipt, BrowserServiceArtifactRef,
        BrowserServiceContentDigest, BrowserServiceGeneration,
        BrowserServiceOperationCorrelationRef, BrowserServicePageId, BrowserServicePageRef,
        BrowserServicePixelSize,
    };

    #[test]
    fn image_points_are_scaled_inside_the_css_viewport() {
        assert_eq!(scale_image_coordinate(0, 1_600, 800), Ok(0));
        assert_eq!(scale_image_coordinate(1_599, 1_600, 800), Ok(799));
        assert_eq!(
            scale_image_coordinate(1_600, 1_600, 800),
            Err(BrowserServiceDisposition::StaleGeneration)
        );
    }

    #[test]
    fn visual_anchor_rejects_document_and_viewport_drift() {
        let page = BrowserServicePageRef {
            page_ref: BrowserServicePageId::new("browser-page-test").expect("page"),
            generation: BrowserServiceGeneration::new(1).expect("generation"),
        };
        let meta = BackendPageMeta {
            document_token: "doc-12345678".to_owned(),
            url: "https://example.com".to_owned(),
            title: "Example".to_owned(),
            ready_state: "complete".to_owned(),
            ready: true,
            viewport_width_px: 800,
            viewport_height_px: 600,
            device_scale_milli: 2_000,
            scroll_x_px: 0,
            scroll_y_px: 10,
        };
        let document_digest = format!("{:x}", Sha256::digest(meta.document_token.as_bytes()));
        let capture_receipt = BrowserServiceArtifactReceipt {
            artifact_ref: BrowserServiceArtifactRef::new("browser-artifact-test")
                .expect("artifact"),
            kind: BrowserServiceArtifactKind::Capture,
            content_digest: BrowserServiceContentDigest::new("a".repeat(64)).expect("digest"),
            byte_length: 24,
            provenance: BrowserServiceArtifactProvenance {
                operation: BrowserServiceOperationCorrelationRef::new("capture-operation")
                    .expect("operation"),
                page: page.clone(),
                document_generation: BrowserServiceGeneration::new(7).expect("generation"),
                final_url: public_http_url(&meta.url).expect("projected url"),
                document_digest: BrowserServiceContentDigest::new(document_digest)
                    .expect("document digest"),
                produced_at_unix_ms: 1,
            },
        };
        let anchor = BrowserServiceVisualAnchor {
            capture: capture_receipt,
            page: page.clone(),
            document_generation: BrowserServiceGeneration::new(7).expect("generation"),
            visual_state: visual_state(&meta, 100),
            image_size: BrowserServicePixelSize {
                width_px: 1_600,
                height_px: 1_200,
            },
        };
        let action = BrowserServiceAction::ClickPoint {
            anchor,
            x_px: 800,
            y_px: 600,
        };
        let page_command = PageCommand {
            page,
            browser_instance_id: "browser-instance-test".to_owned(),
            command_lock: Arc::new(tokio::sync::Mutex::new(())),
            document_generation: 7,
            last_meta: Some(meta.clone()),
            zoom_percent: 100,
        };
        let mut png_header = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        png_header.extend_from_slice(&1_600_u32.to_be_bytes());
        png_header.extend_from_slice(&1_200_u32.to_be_bytes());
        let mut exact_anchor = visual_anchor(&action).expect("anchor").clone();
        exact_anchor.capture.content_digest =
            BrowserServiceContentDigest::new(format!("{:x}", Sha256::digest(&png_header)))
                .expect("capture digest");
        let fresh = BackendCapture {
            page: meta.clone(),
            png_bytes: png_header.clone(),
            width_px: 1_600,
            height_px: 1_200,
        };
        exact_anchor.capture.byte_length = png_header.len() as u64;
        assert!(fresh_capture_matches_anchor(
            &exact_anchor,
            &png_header,
            &fresh
        ));
        let mut drifted_capture = fresh.clone();
        drifted_capture.png_bytes.push(0);
        assert!(!fresh_capture_matches_anchor(
            &exact_anchor,
            &png_header,
            &drifted_capture
        ));
        assert!(visual_backend_action(&action, &page_command, &meta, &meta, &png_header,).is_ok());

        let mut drifted = meta.clone();
        drifted.scroll_y_px += 1;
        assert_eq!(
            visual_backend_action(&action, &page_command, &meta, &drifted, &png_header),
            Err(BrowserServiceDisposition::StaleGeneration)
        );
    }

    #[test]
    fn canonical_artifact_failures_do_not_dispatch_visual_actions() {
        assert_eq!(
            artifact_disposition(BrowserArtifactError::ScopeMismatch),
            BrowserServiceDisposition::StaleGeneration
        );
        assert_eq!(
            artifact_disposition(BrowserArtifactError::StorageUnavailable),
            BrowserServiceDisposition::BackendUnavailable
        );
    }
}
