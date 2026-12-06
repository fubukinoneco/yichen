use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering;
use std::time::Duration;
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, LlmToolboxAssetBinding, LlmToolboxJobRef,
    LlmToolboxPollResult, LlmToolboxRoute, LlmToolboxRouteCatalogRequest,
    LlmToolboxRouteCatalogSnapshot, LlmToolboxRouteRequest, LlmToolboxSubmission,
    LlmToolboxSubmitRequest, LlmWorkbenchRunReference, LlmWorkbenchRunSnapshot,
    LlmWorkbenchRunSubmitRequest, Retryability, TraceContext,
};
use yichen_llm_toolbox::{LlmRouteCatalogPort, LlmRuntimePort};

use crate::llm_workbench::DesktopLlmWorkbenchRuntimeBridge;
use crate::workbench_assets::DesktopWorkbenchAssetState;

const SCOPED_JOB_DOMAIN: &[u8] = b"yichen.workbench.scoped-job.v2";
const SCOPED_STEP_DOMAIN: &[u8] = b"yichen.workbench.scoped-step.v2";
#[allow(
    dead_code,
    reason = "Retained scoped-run namespace for the legacy managed-run compatibility adapter; its production route is deferred."
)]
const SCOPED_RUN_DOMAIN: &[u8] = b"yichen.workbench.scoped-run.v1";
const MODULE_INSTANCE_DOMAIN: &[u8] = b"yichen.workbench.module-instance.v1";
const TERMINAL_RECONCILE_POLL_MS: u64 = 5_000;
const TERMINAL_RECONCILE_MAX_BACKOFF_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkbenchCallerKind {
    Component,
    Module,
}

impl WorkbenchCallerKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Module => "module",
        }
    }
}

/// A host-issued Workbench authority. Caller code never supplies the actor or
/// ownership namespace through the public LLM request DTO.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthorizedWorkbenchCallerScope {
    actor_id: String,
    caller_kind: WorkbenchCallerKind,
    caller_id: String,
    instance_scope: String,
}

impl AuthorizedWorkbenchCallerScope {
    pub(crate) fn component(
        actor_id: &str,
        component_id: &str,
        instance_id: &str,
    ) -> Result<Self, &'static str> {
        Self::new(
            actor_id,
            WorkbenchCallerKind::Component,
            component_id,
            instance_id,
        )
    }

    pub(crate) fn module(
        actor_id: &str,
        module_id: &str,
        instance_scope: &str,
    ) -> Result<Self, &'static str> {
        Self::new(
            actor_id,
            WorkbenchCallerKind::Module,
            module_id,
            instance_scope,
        )
    }

    pub(crate) fn module_instance(
        actor_id: &str,
        module_id: &str,
        workspace_id: &str,
        instance_id: &str,
    ) -> Result<Self, &'static str> {
        if !valid_scope_value(workspace_id, 128) || !valid_scope_value(instance_id, 128) {
            return Err("llm.workbench.caller_scope_invalid");
        }
        let instance_scope = format!(
            "wbmi-v1-{}",
            digest_parts(&[
                MODULE_INSTANCE_DOMAIN,
                workspace_id.as_bytes(),
                instance_id.as_bytes(),
            ])
        );
        Self::module(actor_id, module_id, &instance_scope)
    }

    fn new(
        actor_id: &str,
        caller_kind: WorkbenchCallerKind,
        caller_id: &str,
        instance_scope: &str,
    ) -> Result<Self, &'static str> {
        if !valid_scope_value(actor_id, 256)
            || !valid_scope_value(caller_id, 128)
            || !valid_scope_value(instance_scope, 256)
        {
            return Err("llm.workbench.caller_scope_invalid");
        }
        Ok(Self {
            actor_id: actor_id.to_owned(),
            caller_kind,
            caller_id: caller_id.to_owned(),
            instance_scope: instance_scope.to_owned(),
        })
    }

    pub(crate) fn actor_id(&self) -> &str {
        &self.actor_id
    }

    pub(crate) fn caller_id(&self) -> &str {
        &self.caller_id
    }

    pub(crate) fn instance_scope(&self) -> &str {
        &self.instance_scope
    }

    pub(crate) fn is_module(&self) -> bool {
        self.caller_kind == WorkbenchCallerKind::Module
    }

    pub(crate) fn ownership_key(&self) -> String {
        digest_parts(&[
            self.actor_id.as_bytes(),
            self.caller_kind.as_str().as_bytes(),
            self.caller_id.as_bytes(),
            self.instance_scope.as_bytes(),
        ])
    }

    fn scoped_job(&self, external: &LlmToolboxJobRef) -> LlmToolboxJobRef {
        let internal_job_id = format!(
            "wbj-v2-{}",
            digest_parts(&[
                SCOPED_JOB_DOMAIN,
                self.actor_id.as_bytes(),
                self.caller_kind.as_str().as_bytes(),
                self.caller_id.as_bytes(),
                self.instance_scope.as_bytes(),
                external.job_id.as_bytes(),
            ])
        );
        let internal_step_id = format!(
            "wbs-v2-{}",
            digest_parts(&[
                SCOPED_STEP_DOMAIN,
                internal_job_id.as_bytes(),
                external.step_id.as_bytes(),
            ])
        );
        LlmToolboxJobRef {
            job_id: internal_job_id,
            step_id: internal_step_id,
        }
    }

    #[allow(
        dead_code,
        reason = "Retained deterministic actor-scoped identifier for the legacy managed-run compatibility adapter."
    )]
    pub(crate) fn scoped_run_id(&self, external_run_id: &str) -> String {
        format!(
            "wbr-v1-{}",
            digest_parts(&[
                SCOPED_RUN_DOMAIN,
                self.actor_id.as_bytes(),
                self.caller_kind.as_str().as_bytes(),
                self.caller_id.as_bytes(),
                self.instance_scope.as_bytes(),
                external_run_id.as_bytes(),
            ])
        )
    }

    #[allow(
        dead_code,
        reason = "Retained legacy scoped-run reference translation for the deferred managed-run compatibility route."
    )]
    fn scoped_run_reference(
        &self,
        external: &LlmWorkbenchRunReference,
    ) -> LlmWorkbenchRunReference {
        LlmWorkbenchRunReference {
            run_id: self.scoped_run_id(&external.run_id),
        }
    }

    fn origin(&self) -> serde_json::Value {
        let label = match self.caller_kind {
            WorkbenchCallerKind::Component => format!("组件：{}", self.caller_id),
            WorkbenchCallerKind::Module => format!("模块：{}", self.caller_id),
        };
        serde_json::json!({
            "kind": self.caller_kind.as_str(),
            "source_id": self.caller_id,
            "display_label": label,
        })
    }
}

/// The one desktop adapter from an authorized host caller to the canonical
/// Workbench port. It namespaces ownership but never starts a runtime or owns
/// an execution queue; both lifecycle and scheduling remain Workbench-owned.
#[derive(Clone)]
pub(crate) struct ScopedLlmWorkbenchPort {
    runtime: DesktopLlmWorkbenchRuntimeBridge,
    scope: AuthorizedWorkbenchCallerScope,
    assets: DesktopWorkbenchAssetState,
}

impl ScopedLlmWorkbenchPort {
    pub(crate) fn new(
        runtime: DesktopLlmWorkbenchRuntimeBridge,
        scope: AuthorizedWorkbenchCallerScope,
        assets: DesktopWorkbenchAssetState,
    ) -> Self {
        Self {
            runtime,
            scope,
            assets,
        }
    }

    pub(crate) fn resolve_route(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.request_invalid"))?;
        self.runtime
            .resolve_route_for_actor(self.scope.actor_id(), trace, request)
    }

    pub(crate) fn route_catalog(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteCatalogRequest,
    ) -> Result<LlmToolboxRouteCatalogSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.request_invalid"))?;
        self.runtime
            .route_catalog_for_actor(self.scope.actor_id(), trace, request)
    }

    /// Host-only ingress for module callers. This is deliberately not a sixth
    /// LLM Workbench DTO method: it consumes an opaque managed file reference
    /// and returns the canonical binding used inside `input.asset_bindings`.
    pub(crate) fn prepare_input_asset(
        &self,
        asset_id: &str,
        item_ref: &str,
    ) -> Result<LlmToolboxAssetBinding, &'static str> {
        self.assets
            .prepare_module_reference(&self.scope, asset_id, item_ref)
    }

    pub(crate) fn submit(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, Box<ErrorEnvelope>> {
        let external = LlmToolboxJobRef {
            job_id: request.job_id.clone(),
            step_id: request.step_id.clone(),
        };
        let internal = self.scope.scoped_job(&external);
        let mut prepared = self
            .assets
            .resolve_submit_request(&self.scope, &internal, request)
            .map_err(|code| gateway_error(trace, code))?;
        prepared.request.job_id = internal.job_id.clone();
        prepared.request.step_id = internal.step_id.clone();
        let submission = self.runtime.submit_host_resolved_for_actor(
            self.scope.actor_id(),
            trace,
            &prepared.request,
            &self.scope.origin(),
        );
        if let Err(error) = self.start_terminal_reconciler(trace, &internal) {
            let _ = self.assets.release_job_inputs(&self.scope, &internal);
            return Err(error);
        }
        match submission {
            Ok(mut submission) => {
                submission.job_id = external.job_id;
                submission.step_id = external.step_id;
                Ok(submission)
            }
            Err(error) => Err(error),
        }
    }

    #[allow(
        dead_code,
        reason = "Retained scoped managed-run compatibility entrypoint; no production caller is currently wired."
    )]
    pub(crate) fn run_submit(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchRunSubmitRequest,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        request
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.run_request_invalid"))?;
        let external_run_id = request.run_id.clone();
        let internal_run_id = self.scope.scoped_run_id(&external_run_id);
        let external_asset_job = LlmToolboxJobRef {
            job_id: external_run_id.clone(),
            step_id: "managed-run".to_owned(),
        };
        let internal_asset_job = self.scope.scoped_job(&external_asset_job);
        let resolved = self
            .assets
            .resolve_run_asset_bindings(&self.scope, &internal_asset_job, &request.asset_bindings)
            .map_err(|code| gateway_error(trace, code))?;
        let mut prepared = request.clone();
        prepared.run_id = internal_run_id.clone();
        let result = self.runtime.submit_run_host_resolved_for_actor(
            self.scope.actor_id(),
            trace,
            &prepared,
            &resolved,
            &self.scope.origin(),
        );
        if let Err(error) =
            self.start_run_terminal_reconciler(trace, &internal_run_id, &internal_asset_job)
        {
            let _ = self
                .assets
                .release_job_inputs(&self.scope, &internal_asset_job);
            return Err(error);
        }
        match result {
            Ok(snapshot) => Ok(externalize_run(snapshot, &external_run_id)),
            Err(error) => {
                let _ = self
                    .assets
                    .release_job_inputs(&self.scope, &internal_asset_job);
                Err(error)
            }
        }
    }

    #[allow(
        dead_code,
        reason = "Retained scoped managed-run compatibility entrypoint; no production caller is currently wired."
    )]
    pub(crate) fn run_get(
        &self,
        trace: &TraceContext,
        external: &LlmWorkbenchRunReference,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        external
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.run_request_invalid"))?;
        let internal = self.scope.scoped_run_reference(external);
        self.runtime
            .get_run_for_actor(self.scope.actor_id(), trace, &internal)
            .map(|snapshot| externalize_run(snapshot, &external.run_id))
    }

    #[allow(
        dead_code,
        reason = "Retained scoped managed-run compatibility entrypoint; no production caller is currently wired."
    )]
    pub(crate) fn run_cancel(
        &self,
        trace: &TraceContext,
        external: &LlmWorkbenchRunReference,
    ) -> Result<LlmWorkbenchRunSnapshot, Box<ErrorEnvelope>> {
        external
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.run_request_invalid"))?;
        let internal = self.scope.scoped_run_reference(external);
        self.runtime
            .cancel_run_for_actor(self.scope.actor_id(), trace, &internal)
            .map(|snapshot| externalize_run(snapshot, &external.run_id))
    }

    pub(crate) fn poll(
        &self,
        trace: &TraceContext,
        external: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        external
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.job_ref_invalid"))?;
        let internal = self.scope.scoped_job(external);
        let result =
            self.runtime
                .poll_host_resolved_for_actor(self.scope.actor_id(), trace, &internal)?;
        let result = self.materialize_caller_poll(trace, &internal, result)?;
        let result = externalize_poll(result, external);
        result
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.response_invalid"))?;
        Ok(result)
    }

    pub(crate) fn cancel(
        &self,
        trace: &TraceContext,
        external: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        external
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.job_ref_invalid"))?;
        let internal = self.scope.scoped_job(external);
        let result =
            self.runtime
                .cancel_host_resolved_for_actor(self.scope.actor_id(), trace, &internal)?;
        let result = self.materialize_caller_poll(trace, &internal, result)?;
        let result = externalize_poll(result, external);
        result
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.response_invalid"))?;
        Ok(result)
    }

    fn materialize_caller_poll(
        &self,
        trace: &TraceContext,
        internal: &LlmToolboxJobRef,
        result: LlmToolboxPollResult,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        let terminal = result.state != yichen_contracts::LlmToolboxPollState::Pending;
        let materialized = self
            .assets
            .materialize_poll_result(&self.scope, internal, result)
            .map_err(|code| gateway_error(trace, code));
        if terminal {
            let released = self
                .assets
                .release_job_inputs(&self.scope, internal)
                .map_err(|code| gateway_error(trace, code));
            return match materialized {
                Ok(result) => {
                    released?;
                    Ok(result)
                }
                Err(error) => {
                    let _ = released;
                    Err(error)
                }
            };
        }
        materialized
    }

    fn start_terminal_reconciler(
        &self,
        trace: &TraceContext,
        internal: &LlmToolboxJobRef,
    ) -> Result<(), Box<ErrorEnvelope>> {
        let Some(stop) = self
            .assets
            .begin_terminal_reconciliation(&self.scope, internal)
            .map_err(|code| gateway_error(trace, code))?
        else {
            return Ok(());
        };
        let port = self.clone();
        let internal = internal.clone();
        let trace = trace.clone();
        std::mem::drop(tauri::async_runtime::spawn(async move {
            let mut delay_ms = TERMINAL_RECONCILE_POLL_MS;
            loop {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let poll_port = port.clone();
                let poll_job = internal.clone();
                let poll_trace = trace.clone();
                let poll_stop = stop.clone();
                let observation = tauri::async_runtime::spawn_blocking(move || {
                    poll_port.reconcile_terminal_once(&poll_trace, &poll_job, &poll_stop)
                })
                .await;
                match observation {
                    Ok(Ok(true)) => break,
                    Ok(Ok(false)) => delay_ms = TERMINAL_RECONCILE_POLL_MS,
                    Ok(Err(_)) | Err(_) => {
                        delay_ms = next_reconcile_backoff(delay_ms);
                    }
                }
            }
            port.assets
                .finish_terminal_reconciliation(&port.scope, &internal, &stop);
        }));
        Ok(())
    }

    #[allow(
        dead_code,
        reason = "Retained terminal reconciliation for the deferred scoped managed-run compatibility route."
    )]
    fn start_run_terminal_reconciler(
        &self,
        trace: &TraceContext,
        internal_run_id: &str,
        internal_asset_job: &LlmToolboxJobRef,
    ) -> Result<(), Box<ErrorEnvelope>> {
        let Some(stop) = self
            .assets
            .begin_terminal_reconciliation(&self.scope, internal_asset_job)
            .map_err(|code| gateway_error(trace, code))?
        else {
            return Ok(());
        };
        let port = self.clone();
        let run_id = internal_run_id.to_owned();
        let asset_job = internal_asset_job.clone();
        let trace = trace.clone();
        std::mem::drop(tauri::async_runtime::spawn(async move {
            let mut delay_ms = TERMINAL_RECONCILE_POLL_MS;
            loop {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let reference = LlmWorkbenchRunReference {
                    run_id: run_id.clone(),
                };
                match port
                    .runtime
                    .get_run_for_actor(port.scope.actor_id(), &trace, &reference)
                {
                    Ok(snapshot)
                        if matches!(
                            snapshot.state,
                            yichen_contracts::LlmWorkbenchRunState::Succeeded
                                | yichen_contracts::LlmWorkbenchRunState::Failed
                                | yichen_contracts::LlmWorkbenchRunState::Cancelled
                        ) =>
                    {
                        break;
                    }
                    Ok(_) => delay_ms = TERMINAL_RECONCILE_POLL_MS,
                    Err(error) if terminal_reconcile_error_is_definitive(&error.code) => break,
                    Err(_) => delay_ms = next_reconcile_backoff(delay_ms),
                }
            }
            let _ = port.assets.release_job_inputs(&port.scope, &asset_job);
            port.assets
                .finish_terminal_reconciliation(&port.scope, &asset_job, &stop);
        }));
        Ok(())
    }

    fn reconcile_terminal_once(
        &self,
        trace: &TraceContext,
        internal: &LlmToolboxJobRef,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<bool, Box<ErrorEnvelope>> {
        let result =
            match self
                .runtime
                .poll_host_resolved_for_actor(self.scope.actor_id(), trace, internal)
            {
                Ok(result) => result,
                Err(error) if terminal_reconcile_error_is_definitive(&error.code) => {
                    self.assets
                        .release_job_inputs(&self.scope, internal)
                        .map_err(|code| gateway_error(trace, code))?;
                    return Ok(true);
                }
                Err(error) => return Err(error),
            };
        if stop.load(Ordering::Acquire) {
            return Ok(true);
        }
        let terminal = result.state != yichen_contracts::LlmToolboxPollState::Pending;
        let materialized = self
            .assets
            .materialize_poll_result(&self.scope, internal, result)
            .map_err(|code| gateway_error(trace, code));
        if terminal {
            self.assets
                .release_job_inputs(&self.scope, internal)
                .map_err(|code| gateway_error(trace, code))?;
            // Output materialization is independently retryable by a later
            // caller poll and must never extend the input asset lifetime.
            return Ok(true);
        }
        let result = materialized?;
        result
            .validate()
            .map_err(|_| gateway_error(trace, "llm.workbench.response_invalid"))?;
        Ok(false)
    }
}

impl LlmRuntimePort for ScopedLlmWorkbenchPort {
    fn resolve_route(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, Box<ErrorEnvelope>> {
        Self::resolve_route(self, trace, request)
    }

    fn submit(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, Box<ErrorEnvelope>> {
        Self::submit(self, trace, request)
    }

    fn poll(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        Self::poll(self, trace, job_ref)
    }

    fn cancel(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>> {
        Self::cancel(self, trace, job_ref)
    }
}

impl LlmRouteCatalogPort for ScopedLlmWorkbenchPort {
    fn route_catalog(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteCatalogRequest,
    ) -> Result<LlmToolboxRouteCatalogSnapshot, Box<ErrorEnvelope>> {
        Self::route_catalog(self, trace, request)
    }
}

fn externalize_poll(
    mut result: LlmToolboxPollResult,
    external: &LlmToolboxJobRef,
) -> LlmToolboxPollResult {
    result.job_id = external.job_id.clone();
    result.step_id = external.step_id.clone();
    result
}

#[allow(
    dead_code,
    reason = "Retained external run-ID projection for the deferred scoped managed-run compatibility route."
)]
fn externalize_run(
    mut snapshot: LlmWorkbenchRunSnapshot,
    external_run_id: &str,
) -> LlmWorkbenchRunSnapshot {
    snapshot.run_id = external_run_id.to_owned();
    snapshot
}

fn digest_parts(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("{:x}", hasher.finalize())
}

fn valid_scope_value(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && !value.chars().any(|character| character.is_control())
}

fn next_reconcile_backoff(current_ms: u64) -> u64 {
    current_ms.saturating_mul(2).clamp(
        TERMINAL_RECONCILE_POLL_MS,
        TERMINAL_RECONCILE_MAX_BACKOFF_MS,
    )
}

fn terminal_reconcile_error_is_definitive(code: &str) -> bool {
    code == "llm.workbench.invocation_not_found"
}

fn gateway_error(trace: &TraceContext, code: &str) -> Box<ErrorEnvelope> {
    Box::new(
        ErrorEnvelope::new(
            code,
            ErrorCategory::Internal,
            format!("error.{code}"),
            Retryability::Never,
            ErrorSeverity::Error,
            trace.trace_id.clone(),
        )
        .expect("validated gateway error contract"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_isolates_components_and_preserves_job_grouping() {
        let first =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.first", "instance-1")
                .expect("first scope");
        let second =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.second", "instance-1")
                .expect("second scope");
        let first_step = first.scoped_job(&LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        });
        let next_step = first.scoped_job(&LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-2".to_owned(),
        });
        let other_component = second.scoped_job(&LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        });

        assert_eq!(first_step.job_id, next_step.job_id);
        assert_ne!(first_step.step_id, next_step.step_id);
        assert_ne!(first_step, other_component);
    }

    #[test]
    fn namespace_is_stable_for_terminal_retries() {
        let scope =
            AuthorizedWorkbenchCallerScope::module("person-1", "module.beichen", "workspace-1")
                .expect("scope");
        let job = LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        };
        assert_eq!(scope.scoped_job(&job), scope.scoped_job(&job));
    }

    #[test]
    fn managed_run_namespace_is_stable_and_isolates_callers() {
        let first =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.first", "instance-1")
                .expect("first scope");
        let second =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.second", "instance-1")
                .expect("second scope");
        let other_instance =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.first", "instance-2")
                .expect("other instance");

        let first_id = first.scoped_run_id("run-1");
        assert_eq!(first_id, first.scoped_run_id("run-1"));
        assert_ne!(first_id, second.scoped_run_id("run-1"));
        assert_ne!(first_id, other_instance.scoped_run_id("run-1"));
        assert_ne!(first_id, first.scoped_run_id("run-2"));
    }

    #[test]
    fn caller_scope_projects_attribution_without_naming_or_rewriting_a_run() {
        let component =
            AuthorizedWorkbenchCallerScope::component("person-1", "yichen.wordbook", "book-1")
                .expect("component scope");
        let module =
            AuthorizedWorkbenchCallerScope::module("person-1", "module.beichen", "workspace-1")
                .expect("module scope");

        assert_eq!(
            component.origin(),
            serde_json::json!({
                "kind": "component",
                "source_id": "yichen.wordbook",
                "display_label": "组件：yichen.wordbook",
            })
        );
        assert_eq!(
            module.origin(),
            serde_json::json!({
                "kind": "module",
                "source_id": "module.beichen",
                "display_label": "模块：module.beichen",
            })
        );
    }

    #[test]
    fn module_principals_cannot_address_each_others_poll_or_cancel_job() {
        let first = AuthorizedWorkbenchCallerScope::module_instance(
            "person-1",
            "module.first",
            "workspace-1",
            "instance-1",
        )
        .expect("first module scope");
        let second = AuthorizedWorkbenchCallerScope::module_instance(
            "person-1",
            "module.second",
            "workspace-1",
            "instance-1",
        )
        .expect("second module scope");
        let external = LlmToolboxJobRef {
            job_id: "shared-job".to_owned(),
            step_id: "shared-step".to_owned(),
        };

        assert_ne!(first.ownership_key(), second.ownership_key());
        assert_ne!(first.scoped_job(&external), second.scoped_job(&external));
    }

    #[test]
    fn terminal_reconciler_uses_bounded_transient_failure_backoff() {
        assert_eq!(next_reconcile_backoff(TERMINAL_RECONCILE_POLL_MS), 10_000);
        assert_eq!(next_reconcile_backoff(40_000), 60_000);
        assert_eq!(next_reconcile_backoff(60_000), 60_000);
        assert!(terminal_reconcile_error_is_definitive(
            "llm.workbench.invocation_not_found"
        ));
        assert!(!terminal_reconcile_error_is_definitive(
            "llm.workbench.operation_failed"
        ));
    }
}
