use std::time::Duration;

use serde_json::json;
use tauri::AppHandle;
use yichen_contracts::{
    BrowserServiceArtifactKind, BrowserServiceCaptureArea, BrowserServiceCaptureRequest,
    BrowserServiceCaptureResult, BrowserServiceDisposition, BrowserServiceDomSourceFragmentRequest,
    BrowserServiceDomSourceFragmentResult, BrowserServiceFindRequest, BrowserServiceFindResult,
    BrowserServiceObservationKind, BrowserServiceObservationSnapshot,
    BrowserServiceObservationSourceKind, BrowserServiceObserveRequest, BrowserServiceObserveResult,
    BrowserServicePixelSize, BrowserServiceSemanticNodeProjection, CommandEnvelope,
    CommandResponseEnvelope, MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES,
    validate_browser_service_command,
};

use super::BrowserServiceHost;
use super::mapping::{
    artifact_provenance, backend_disposition, element_ref, empty_result, page_snapshot_from_meta,
    result_context, session_disposition, visual_state,
};
use super::operation::{
    access_failure, current_site_policy, recheck_locked_page, require_document_generation,
    run_idempotent, run_read,
};
use crate::auth::DesktopIdentityState;
use crate::browser_service::admission::{
    BrowserServiceCommandSlice, BrowserServiceHostAuthorization,
};
use crate::browser_service::artifacts::BrowserArtifactCommit;
use crate::browser_service::backend::{self, BackendFindQuery, BackendPageMeta};
use crate::browser_service::settings::BrowserSiteOperation;
use crate::ipc;
use crate::mode::DesktopModeState;

const ELEMENT_REF_TTL: Duration = Duration::from_secs(5 * 60);

impl BrowserServiceHost {
    pub(crate) async fn observe(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceObserveRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceObserveResult>, &'static str> {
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
                BrowserServiceCommandSlice::Observe,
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
                let (current, _) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Read),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                let page_command = current;
                let Some(expected) = page_command.last_meta.as_ref() else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                let observed = match backend::observe(
                    app,
                    &runtime.surfaces,
                    &page_command.browser_instance_id,
                    128,
                    65_536,
                )
                .await
                {
                    Ok(observed) => observed,
                    Err(error) => return empty_result(backend_disposition(&error), receipt),
                };
                if !same_document(expected, &observed.page) {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
                let (_, produced_at) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Read),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                let policies = match current_site_policy(&runtime, &observed.page.url, BrowserSiteOperation::Read) {
                    Ok(policies) => policies,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                let generation = match runtime.sessions.commit_ready_meta(
                    &caller,
                    &request.lease,
                    &request.page,
                    observed.page.clone(),
                    false,
                    produced_at,
                ) {
                    Ok(generation) => generation,
                    Err(error) => return empty_result(session_disposition(error), receipt),
                };
                let expires_at = produced_at.saturating_add(ELEMENT_REF_TTL.as_millis() as u64);
                let nodes = match observation_nodes(
                    request.observation,
                    &request.page,
                    generation,
                    expires_at,
                    &observed.nodes,
                ) {
                    Ok(nodes) => nodes,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let summary = match request.observation {
                    BrowserServiceObservationKind::VisibleText
                    | BrowserServiceObservationKind::Combined => {
                        truncate_utf8(&observed.visible_text, 8_192)
                    }
                    _ => String::new(),
                };
                let provenance = match artifact_provenance(
                    caller.claim().correlation_ref.clone(),
                    request.page.clone(),
                    generation,
                    &observed.page,
                    produced_at,
                ) {
                    Ok(provenance) => provenance,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let canonical = match serde_json::to_vec(&json!({
                    "schema_version": 1,
                    "source_kind": "browser_page",
                    "observation_kind": request.observation,
                    "page": request.page,
                    "document_generation": generation,
                    "final_url": provenance.final_url.as_str(),
                    "title": observed.page.title,
                    "visible_text": observed.visible_text,
                    "nodes": observed.nodes.iter().map(|node| json!({
                        "element_id": node.element_id,
                        "role": node.role,
                        "label": node.label,
                        "value": node.value,
                        "states": node.states,
                    })).collect::<Vec<_>>(),
                })) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let artifact = match runtime.artifacts.commit(BrowserArtifactCommit {
                    kind: BrowserServiceArtifactKind::Observation,
                    media_type: "application/json",
                    provenance,
                    content: canonical,
                }) {
                    Ok(artifact) => artifact,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                BrowserServiceObserveResult {
                    context: result_context(
                        BrowserServiceDisposition::Succeeded,
                        receipt,
                        vec![artifact.artifact_ref.clone()],
                    ),
                    observation: Some(BrowserServiceObservationSnapshot {
                        source_kind: BrowserServiceObservationSourceKind::BrowserPage,
                        observation_kind: request.observation,
                        artifact,
                        summary,
                        nodes,
                    }),
                }
            },
        )
        .await
    }

    pub(crate) async fn find(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceFindRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceFindResult>, &'static str> {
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
                BrowserServiceCommandSlice::Find,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_read(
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
                let (current, _) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Read),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                let page_command = current;
                let Some(expected) = page_command.last_meta.as_ref() else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                let found = match backend::find(
                    app,
                    &runtime.surfaces,
                    &page_command.browser_instance_id,
                    &expected.document_token,
                    &BackendFindQuery {
                        text: request.query.text.clone(),
                        semantic_role: request.query.semantic_role.clone(),
                        exact: request.query.exact,
                        maximum_matches: request.maximum_matches,
                    },
                )
                .await
                {
                    Ok(found) => found,
                    Err(error) => return empty_result(backend_disposition(&error), receipt),
                };
                if !same_document(expected, &found.page) {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
                let (_, completed_at) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Read),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                let policies = match current_site_policy(&runtime, &found.page.url, BrowserSiteOperation::Read) {
                    Ok(policies) => policies,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                let generation = match runtime.sessions.commit_ready_meta(
                    &caller,
                    &request.lease,
                    &request.page,
                    found.page.clone(),
                    false,
                    completed_at,
                ) {
                    Ok(generation) => generation,
                    Err(error) => return empty_result(session_disposition(error), receipt),
                };
                let expires_at = completed_at.saturating_add(ELEMENT_REF_TTL.as_millis() as u64);
                let matches = match found
                    .element_ids
                    .into_iter()
                    .map(|id| element_ref(&request.page, generation, id, expires_at))
                    .collect::<Result<Vec<_>, _>>()
                {
                    Ok(matches) => matches,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                match page_snapshot_from_meta(
                    &request.page,
                    generation,
                    &found.page,
                    &policies,
                    completed_at,
                ) {
                    Ok(page) => BrowserServiceFindResult {
                        context: result_context(
                            BrowserServiceDisposition::Succeeded,
                            receipt,
                            Vec::new(),
                        ),
                        page: Some(page),
                        matches,
                    },
                    Err(_) => empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
                }
            },
        )
        .await
    }

    pub(crate) async fn capture(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceCaptureRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceCaptureResult>, &'static str> {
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
                BrowserServiceCommandSlice::Capture,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                if !supported_capture_area(&request.area) {
                    return empty_result(BrowserServiceDisposition::AutomationProhibited, receipt);
                }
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
                let (current, _) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Capture),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return empty_result(disposition, receipt),
                };
                if let Err(disposition) = require_document_generation(&page_command, &current) {
                    return empty_result(disposition, receipt);
                }
                let page_command = current;
                let Some(expected) = page_command.last_meta.as_ref() else {
                    return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
                };
                let captured = match backend::capture_viewport(
                    app,
                    &runtime.surfaces,
                    &page_command.browser_instance_id,
                    &expected.document_token,
                    &runtime.artifacts.capture_pending_directory(),
                    || {
                        let (current, _) = recheck_locked_page(
                            app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                            Some(BrowserSiteOperation::Capture),
                        )?;
                        require_document_generation(&page_command, &current)
                    },
                )
                .await
                {
                    Ok(captured) => captured,
                    Err(error) => return empty_result(backend_disposition(&error), receipt),
                };
                if !same_document(expected, &captured.page) {
                    return empty_result(BrowserServiceDisposition::StaleGeneration, receipt);
                }
                let (_, produced_at) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Capture),
                ) {
                    Ok(checked) => checked,
                    Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
                };
                let policies = match current_site_policy(&runtime, &captured.page.url, BrowserSiteOperation::Capture) {
                    Ok(policies) => policies,
                    Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
                };
                let generation = match runtime.sessions.commit_ready_meta(
                    &caller,
                    &request.lease,
                    &request.page,
                    captured.page.clone(),
                    false,
                    produced_at,
                ) {
                    Ok(generation) => generation,
                    Err(error) => return empty_result(session_disposition(error), receipt),
                };
                let provenance = match artifact_provenance(
                    caller.claim().correlation_ref.clone(),
                    request.page.clone(),
                    generation,
                    &captured.page,
                    produced_at,
                ) {
                    Ok(provenance) => provenance,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let artifact = match runtime.artifacts.commit(BrowserArtifactCommit {
                    kind: BrowserServiceArtifactKind::Capture,
                    media_type: "image/png",
                    provenance,
                    content: captured.png_bytes,
                }) {
                    Ok(artifact) => artifact,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                let page = match page_snapshot_from_meta(
                    &request.page,
                    generation,
                    &captured.page,
                    &policies,
                    produced_at,
                ) {
                    Ok(page) => page,
                    Err(_) => {
                        return empty_result(
                            BrowserServiceDisposition::BackendUnavailable,
                            receipt,
                        );
                    }
                };
                BrowserServiceCaptureResult {
                    context: result_context(
                        BrowserServiceDisposition::Succeeded,
                        receipt,
                        vec![artifact.artifact_ref.clone()],
                    ),
                    visual_state: Some(visual_state(&captured.page, page_command.zoom_percent)),
                    image_size: Some(BrowserServicePixelSize {
                        width_px: captured.width_px,
                        height_px: captured.height_px,
                    }),
                    page: Some(page),
                    artifact: Some(artifact),
                }
            },
        )
        .await
    }

    pub(crate) async fn dom_source_fragment(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceDomSourceFragmentRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceDomSourceFragmentResult>, &'static str> {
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
                BrowserServiceCommandSlice::DomSourceFragment,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                let failed = |disposition| BrowserServiceDomSourceFragmentResult {
                    context: result_context(disposition, receipt.clone(), Vec::new()),
                    page: None,
                    artifact: None,
                    fragment: None,
                    offset_bytes: 0,
                    returned_bytes: 0,
                    total_bytes: 0,
                    complete: false,
                };
                // A live DOM is not a stable byte stream. BrowserService v1
                // exposes one bounded snapshot and rejects offset pagination,
                // so callers cannot concatenate bytes from different page
                // states while presenting them as one artifact.
                if request.offset_bytes != 0
                    || request.max_bytes != MAX_BROWSER_SERVICE_DOM_SOURCE_BYTES
                {
                    return failed(BrowserServiceDisposition::Failed);
                }
                let now = match ipc::unix_time_ms() {
                    Ok(now) => now,
                    Err(_) => return failed(BrowserServiceDisposition::BackendUnavailable),
                };
                let page_command =
                    match runtime
                        .sessions
                        .page_command(&caller, &request.lease, &request.page, now)
                    {
                        Ok(command) => command,
                        Err(error) => return failed(session_disposition(error)),
                    };
                let _page_lock = page_command.command_lock.lock().await;
                let (current, _) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Read),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return failed(disposition),
                };
                let page_command = current;
                let Some(expected) = page_command.last_meta.as_ref() else {
                    return failed(BrowserServiceDisposition::BackendUnavailable);
                };
                let source = match backend::dom_source_fragment(
                    app,
                    &runtime.surfaces,
                    &page_command.browser_instance_id,
                    &expected.document_token,
                )
                .await
                {
                    Ok(source) => source,
                    Err(error) => return failed(backend_disposition(&error)),
                };
                if !same_document(expected, &source.page) {
                    return failed(BrowserServiceDisposition::StaleGeneration);
                }
                let fragment =
                    match utf8_fragment(&source.html, request.offset_bytes, request.max_bytes) {
                        Some(fragment) => fragment.to_owned(),
                        None => return failed(BrowserServiceDisposition::Failed),
                    };
                let (_, produced_at) = match recheck_locked_page(
                    app, &runtime, &caller, &request.lease, &page_command, &cancelled,
                    Some(BrowserSiteOperation::Read),
                ) {
                    Ok(checked) => checked,
                    Err(disposition) => return failed(disposition),
                };
                let policies = match current_site_policy(&runtime, &source.page.url, BrowserSiteOperation::Read) {
                    Ok(policies) => policies,
                    Err(disposition) => return failed(disposition),
                };
                let generation = match runtime.sessions.commit_ready_meta(
                    &caller,
                    &request.lease,
                    &request.page,
                    source.page.clone(),
                    false,
                    produced_at,
                ) {
                    Ok(generation) => generation,
                    Err(error) => return failed(session_disposition(error)),
                };
                let provenance = match artifact_provenance(
                    caller.claim().correlation_ref.clone(),
                    request.page.clone(),
                    generation,
                    &source.page,
                    produced_at,
                ) {
                    Ok(provenance) => provenance,
                    Err(_) => return failed(BrowserServiceDisposition::BackendUnavailable),
                };
                let total_bytes = source.html.len() as u32;
                let artifact = match runtime.artifacts.commit(BrowserArtifactCommit {
                    kind: BrowserServiceArtifactKind::DomSource,
                    media_type: "text/html",
                    provenance,
                    content: source.html.into_bytes(),
                }) {
                    Ok(artifact) => artifact,
                    Err(_) => return failed(BrowserServiceDisposition::BackendUnavailable),
                };
                let page = match page_snapshot_from_meta(
                    &request.page,
                    generation,
                    &source.page,
                    &policies,
                    produced_at,
                ) {
                    Ok(page) => page,
                    Err(_) => return failed(BrowserServiceDisposition::BackendUnavailable),
                };
                let returned_bytes = fragment.len() as u32;
                BrowserServiceDomSourceFragmentResult {
                    context: result_context(
                        BrowserServiceDisposition::Succeeded,
                        receipt,
                        vec![artifact.artifact_ref.clone()],
                    ),
                    page: Some(page),
                    artifact: Some(artifact),
                    fragment: Some(fragment),
                    offset_bytes: request.offset_bytes,
                    returned_bytes,
                    total_bytes,
                    complete: request.offset_bytes.saturating_add(returned_bytes) == total_bytes,
                }
            },
        )
        .await
    }
}

fn observation_nodes(
    kind: BrowserServiceObservationKind,
    page: &yichen_contracts::BrowserServicePageRef,
    generation: u64,
    expires_at: u64,
    nodes: &[backend::BackendSemanticNode],
) -> Result<Vec<BrowserServiceSemanticNodeProjection>, &'static str> {
    if matches!(kind, BrowserServiceObservationKind::VisibleText) {
        return Ok(Vec::new());
    }
    nodes
        .iter()
        .filter(|node| {
            !matches!(kind, BrowserServiceObservationKind::DocumentOutline)
                || matches!(node.role.as_str(), "heading" | "link" | "listitem")
        })
        .map(|node| {
            Ok(BrowserServiceSemanticNodeProjection {
                role: node.role.clone(),
                label: node.label.clone(),
                value: node.value.clone(),
                states: node.states.clone(),
                element: node
                    .element_id
                    .clone()
                    .map(|id| element_ref(page, generation, id, expires_at))
                    .transpose()?,
            })
        })
        .collect()
}

fn same_document(expected: &BackendPageMeta, actual: &BackendPageMeta) -> bool {
    expected.document_token == actual.document_token && expected.url == actual.url && actual.ready
}

fn supported_capture_area(area: &BrowserServiceCaptureArea) -> bool {
    matches!(area, BrowserServiceCaptureArea::Viewport)
}

fn truncate_utf8(value: &str, maximum_bytes: usize) -> String {
    if value.len() <= maximum_bytes {
        return value.to_owned();
    }
    let mut end = maximum_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

fn utf8_fragment(value: &str, offset_bytes: u32, maximum_bytes: u32) -> Option<&str> {
    let start = usize::try_from(offset_bytes).ok()?;
    let maximum = usize::try_from(maximum_bytes).ok()?;
    if start > value.len() || !value.is_char_boundary(start) {
        return None;
    }
    let mut end = start.saturating_add(maximum).min(value.len());
    while !value.is_char_boundary(end) {
        end = end.checked_sub(1)?;
    }
    value.get(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_disclosure_matches_the_only_implemented_backend_area() {
        assert!(supported_capture_area(&BrowserServiceCaptureArea::Viewport));
        assert!(!supported_capture_area(
            &BrowserServiceCaptureArea::FullPage
        ));
    }

    #[test]
    fn dom_source_pagination_preserves_utf8_boundaries() {
        let source = "ab中文cd";
        assert_eq!(utf8_fragment(source, 0, 4), Some("ab"));
        assert_eq!(utf8_fragment(source, 2, 6), Some("中文"));
        assert_eq!(utf8_fragment(source, 3, 6), None);
        assert_eq!(utf8_fragment(source, source.len() as u32, 1), Some(""));
    }
}
