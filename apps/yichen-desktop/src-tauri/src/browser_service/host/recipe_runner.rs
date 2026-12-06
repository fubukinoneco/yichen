use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::AppHandle;
use yichen_contracts::{
    BrowserServiceDisposition, BrowserServiceExtractRequest, BrowserServiceExtractResult,
    BrowserServiceReceiptRef, BrowserServiceRecipeParameterValue, BrowserServiceRecipeRef,
    BrowserServiceRecipeTermination, CommandEnvelope, CommandResponseEnvelope,
    validate_browser_service_command,
};

use super::BrowserServiceHost;
use super::PersonRuntime;
use super::mapping::{
    action_backend_disposition, backend_disposition, empty_result, policy_disposition,
    public_http_url, session_disposition,
};
use super::operation::{access_failure, recheck_locked_page, require_document_generation, run_idempotent};
use super::recipe_result::finish_recipe;
use crate::auth::DesktopIdentityState;
use crate::browser_service::admission::{
    BrowserServiceAdmittedCaller, BrowserServiceCommandSlice, BrowserServiceHostAuthorization,
};
use crate::browser_service::backend::{self, BackendAction, BackendFindQuery, BackendPageMeta};
use crate::browser_service::recipes::{
    ManagedRecipeAction, ManagedRecipeDescriptor, ManagedRecipeStep, ManagedRecipeStore,
    ManagedRecipeTermination,
};
use crate::browser_service::sessions::PageCommand;
use crate::browser_service::settings::BrowserSiteOperation;
use crate::ipc;
use crate::mode::DesktopModeState;

const RECIPE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_EXTRACTION_CONTENT_BYTES: usize = 24 * 1_024 * 1_024;

impl BrowserServiceHost {
    pub(crate) async fn extract(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        command: CommandEnvelope<BrowserServiceExtractRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserServiceExtractResult>, &'static str> {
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
                BrowserServiceCommandSlice::Extract,
            )
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        let request = command.payload.clone();
        run_idempotent(
            runtime,
            caller,
            &command,
            Some(request.lease.clone()),
            |runtime, caller, receipt, cancelled| async move {
                execute_recipe(
                    app,
                    runtime.as_ref(),
                    &caller,
                    &request,
                    receipt,
                    &cancelled,
                )
                .await
            },
        )
        .await
    }
}

async fn execute_recipe(
    app: &AppHandle,
    runtime: &PersonRuntime,
    caller: &BrowserServiceAdmittedCaller,
    request: &BrowserServiceExtractRequest,
    receipt: BrowserServiceReceiptRef,
    cancelled: &AtomicBool,
) -> BrowserServiceExtractResult {
    if request.resume_from.is_some() {
        return empty_result(BrowserServiceDisposition::AutomationProhibited, receipt);
    }
    let descriptor = match required_recipe_descriptor(&runtime.recipes, &request.recipe_ref) {
        Ok(descriptor) => descriptor,
        Err(disposition) => return empty_result(disposition, receipt),
    };
    if descriptor.validate_parameters(&request.parameters).is_err() {
        return empty_result(BrowserServiceDisposition::Failed, receipt);
    }
    let now = match ipc::unix_time_ms() {
        Ok(now) => now,
        Err(_) => return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt),
    };
    let page_command =
        match runtime
            .sessions
            .page_command(caller, &request.lease, &request.page, now)
        {
            Ok(command) => command,
            Err(error) => return empty_result(session_disposition(error), receipt),
        };
    let _page_lock = page_command.command_lock.lock().await;
    let (current, _) = match recheck_locked_page(
        app, runtime, caller, &request.lease, &page_command, cancelled,
        Some(BrowserSiteOperation::Recipe),
    ) {
        Ok(checked) => checked,
        Err(disposition) => return empty_result(disposition, receipt),
    };
    if let Err(disposition) = require_document_generation(&page_command, &current) {
        return empty_result(disposition, receipt);
    }
    let page_command = current;
    let Some(initial_meta) = page_command.last_meta.clone() else {
        return empty_result(BrowserServiceDisposition::BackendUnavailable, receipt);
    };
    if let Some(disposition) = recipe_policy(runtime, &descriptor, &initial_meta) {
        return empty_result(disposition, receipt);
    }
    let deadline = tokio::time::Instant::now()
        + Duration::from_millis(u64::from(descriptor.limits().max_duration_ms));
    let mut state = RecipeState {
        meta: initial_meta,
        document_generation: page_command.document_generation,
        zoom_percent: page_command.zoom_percent,
        pages_processed: 1,
        records_emitted: 0,
        completed_steps: 0,
        actions: 0,
        records: Vec::new(),
        record_digests: BTreeSet::new(),
        last_found: None,
        approximate_bytes: 0,
        effect_applied: false,
    };
    let execution = RecipeExecutionContext {
        app,
        runtime,
        caller,
        request,
        descriptor: &descriptor,
        page: &page_command,
        deadline,
        cancelled,
    };
    if let Err(disposition) = apply_recipe_visual_limits(&execution, &mut state).await {
        return empty_result(disposition, receipt);
    }

    let mut termination = BrowserServiceRecipeTermination::Completed;
    'pages: for pass in 0..descriptor.limits().max_pages {
        let records_before = state.records_emitted;
        for (step_index, step) in descriptor.steps().iter().enumerate() {
            if let Err(disposition) = execution.check_live(&state) {
                return empty_result(disposition, receipt);
            }
            if tokio::time::Instant::now() >= deadline {
                return empty_result(state.interrupted(BrowserServiceDisposition::TimedOut), receipt);
            }
            let result = execute_step(&execution, step, &mut state).await;
            if let Err(disposition) = execution.check_live(&state) {
                return empty_result(disposition, receipt);
            }
            match result {
                Ok(StepOutcome::Continue) => {
                    state.completed_steps = state.completed_steps.saturating_add(1);
                }
                Ok(StepOutcome::NoMatch)
                    if matches!(
                        descriptor.termination(),
                        ManagedRecipeTermination::NoMatch { find_step_index }
                            if usize::from(*find_step_index) == step_index
                    ) =>
                {
                    termination = BrowserServiceRecipeTermination::EndConditionReached;
                    break 'pages;
                }
                Ok(StepOutcome::NoMatch) => {
                    state.completed_steps = state.completed_steps.saturating_add(1);
                }
                Err(disposition @ (BrowserServiceDisposition::Cancelled | BrowserServiceDisposition::TimedOut)) =>
                    return empty_result(state.interrupted(disposition), receipt),
                Err(BrowserServiceDisposition::Failed) => {
                    termination = BrowserServiceRecipeTermination::Failed;
                    break 'pages;
                }
                Err(disposition) => return empty_result(disposition, receipt),
            }
            if state.records_emitted >= descriptor.limits().max_records
                || state.approximate_bytes >= MAX_EXTRACTION_CONTENT_BYTES
            {
                termination = BrowserServiceRecipeTermination::RecordLimitReached;
                break 'pages;
            }
        }
        match descriptor.termination() {
            ManagedRecipeTermination::SinglePass => break,
            ManagedRecipeTermination::NoNewRecords if state.records_emitted == records_before => {
                termination = BrowserServiceRecipeTermination::EndConditionReached;
                break;
            }
            _ if pass + 1 >= descriptor.limits().max_pages => {
                termination = BrowserServiceRecipeTermination::PageLimitReached;
            }
            _ => {
                state.pages_processed = state.pages_processed.saturating_add(1);
            }
        }
    }
    if let Err(disposition) = execution.before_action(&state) {
        return empty_result(disposition, receipt);
    }
    finish_recipe(
        runtime,
        caller,
        request,
        &descriptor,
        receipt,
        state,
        termination,
    )
}

fn required_recipe_descriptor(
    store: &ManagedRecipeStore,
    recipe_ref: &BrowserServiceRecipeRef,
) -> Result<ManagedRecipeDescriptor, BrowserServiceDisposition> {
    store
        .lookup(recipe_ref)
        .map_err(|_| BrowserServiceDisposition::BackendUnavailable)?
        .ok_or(BrowserServiceDisposition::RecipeNotConfigured)
}

pub(super) struct RecipeState {
    pub(super) meta: BackendPageMeta,
    pub(super) document_generation: u64,
    pub(super) zoom_percent: u16,
    pub(super) pages_processed: u32,
    pub(super) records_emitted: u32,
    pub(super) completed_steps: u32,
    pub(super) actions: u32,
    pub(super) records: Vec<Value>,
    record_digests: BTreeSet<String>,
    pub(super) last_found: Option<String>,
    pub(super) approximate_bytes: usize,
    effect_applied: bool,
}

enum StepOutcome {
    Continue,
    NoMatch,
}

struct RecipeExecutionContext<'a> {
    app: &'a AppHandle,
    runtime: &'a PersonRuntime,
    caller: &'a BrowserServiceAdmittedCaller,
    request: &'a BrowserServiceExtractRequest,
    descriptor: &'a ManagedRecipeDescriptor,
    page: &'a PageCommand,
    deadline: tokio::time::Instant,
    cancelled: &'a AtomicBool,
}

impl RecipeExecutionContext<'_> {
    fn check_live(&self, state: &RecipeState) -> Result<(), BrowserServiceDisposition> {
        let checked = recheck_locked_page(
            self.app, self.runtime, self.caller, &self.request.lease, self.page,
            self.cancelled, Some(BrowserSiteOperation::Recipe),
        ).and_then(|(page, _)| {
            if page.document_generation != state.document_generation {
                Err(BrowserServiceDisposition::StaleGeneration)
            } else if !self.descriptor.allows_url(&state.meta.url) {
                Err(BrowserServiceDisposition::SitePolicyDenied)
            } else {
                Ok(())
            }
        });
        checked.map_err(|disposition| state.interrupted(disposition))
    }

    fn before_action(&self, state: &RecipeState) -> Result<(), BrowserServiceDisposition> {
        self.check_live(state)?;
        if tokio::time::Instant::now() >= self.deadline {
            return Err(state.interrupted(BrowserServiceDisposition::TimedOut));
        }
        Ok(())
    }
}

impl RecipeState {
    fn interrupted(&self, disposition: BrowserServiceDisposition) -> BrowserServiceDisposition {
        if self.effect_applied { BrowserServiceDisposition::OutcomeUnknown } else { disposition }
    }
}

async fn execute_step(
    context: &RecipeExecutionContext<'_>,
    step: &ManagedRecipeStep,
    state: &mut RecipeState,
) -> Result<StepOutcome, BrowserServiceDisposition> {
    match step {
        ManagedRecipeStep::WaitReady { timeout_ms } => {
            wait_for_recipe_document(context, *timeout_ms, false, state).await?;
            Ok(StepOutcome::Continue)
        }
        ManagedRecipeStep::WaitDocumentChanged { timeout_ms } => {
            wait_for_recipe_document(context, *timeout_ms, true, state).await?;
            Ok(StepOutcome::Continue)
        }
        ManagedRecipeStep::Observe { max_text_bytes } => {
            let observed = backend::observe(
                context.app,
                &context.runtime.surfaces,
                &context.page.browser_instance_id,
                128,
                *max_text_bytes,
            )
            .await
            .map_err(|error| backend_disposition(&error))?;
            context.before_action(state)?;
            update_document(
                context.runtime,
                context.caller,
                context.request,
                context.descriptor,
                state,
                observed.page.clone(),
            )?;
            let public_url = public_http_url(&observed.page.url)
                .map_err(|_| BrowserServiceDisposition::BackendUnavailable)?;
            let record = json!({
                "kind": "observation",
                "url": public_url,
                "title": observed.page.title,
                "visible_text": observed.visible_text,
                "nodes": observed.nodes.iter().map(|node| json!({
                    "role": node.role,
                    "label": node.label,
                    "value": node.value,
                    "states": node.states,
                })).collect::<Vec<_>>(),
            });
            push_record(state, record);
            Ok(StepOutcome::Continue)
        }
        ManagedRecipeStep::FindText { text } => {
            let found = backend::find(
                context.app,
                &context.runtime.surfaces,
                &context.page.browser_instance_id,
                &state.meta.document_token,
                &BackendFindQuery {
                    text: text.clone(),
                    semantic_role: None,
                    exact: false,
                    maximum_matches: 128,
                },
            )
            .await
            .map_err(|error| backend_disposition(&error))?;
            context.before_action(state)?;
            update_document(
                context.runtime,
                context.caller,
                context.request,
                context.descriptor,
                state,
                found.page,
            )?;
            state.last_found = found.element_ids.into_iter().next();
            Ok(if state.last_found.is_some() {
                StepOutcome::Continue
            } else {
                StepOutcome::NoMatch
            })
        }
        ManagedRecipeStep::Act { action } => {
            if state.actions >= context.descriptor.limits().max_actions {
                return Err(BrowserServiceDisposition::Failed);
            }
            reject_access_challenge(
                context.app,
                context.runtime,
                &context.page.browser_instance_id,
                &state.meta,
            )
            .await?;
            let action = recipe_action(action, &state.last_found, &context.request.parameters)?;
            let acted = backend::act(
                context.app,
                &context.runtime.surfaces,
                &context.page.browser_instance_id,
                &state.meta.document_token,
                action,
                || context.before_action(state),
            )
            .await
            .map_err(|error| action_backend_disposition(&error))?;
            if !acted.acted {
                return Err(BrowserServiceDisposition::Failed);
            }
            state.effect_applied = true;
            context.check_live(state)?;
            state.actions = state.actions.saturating_add(1);
            update_document(
                context.runtime,
                context.caller,
                context.request,
                context.descriptor,
                state,
                acted.page,
            ).map_err(|_| BrowserServiceDisposition::OutcomeUnknown)?;
            Ok(StepOutcome::Continue)
        }
        ManagedRecipeStep::Scroll { delta_y_px } => {
            if state.actions >= context.descriptor.limits().max_actions {
                return Err(BrowserServiceDisposition::Failed);
            }
            reject_access_challenge(
                context.app,
                context.runtime,
                &context.page.browser_instance_id,
                &state.meta,
            )
            .await?;
            let acted = backend::act(
                context.app,
                &context.runtime.surfaces,
                &context.page.browser_instance_id,
                &state.meta.document_token,
                BackendAction::Scroll {
                    delta_x_px: 0,
                    delta_y_px: *delta_y_px,
                },
                || context.before_action(state),
            )
            .await
            .map_err(|error| action_backend_disposition(&error))?;
            state.effect_applied = true;
            context.check_live(state)?;
            state.actions = state.actions.saturating_add(1);
            update_document(
                context.runtime,
                context.caller,
                context.request,
                context.descriptor,
                state,
                acted.page,
            ).map_err(|_| BrowserServiceDisposition::OutcomeUnknown)?;
            Ok(StepOutcome::Continue)
        }
    }
}

async fn reject_access_challenge(
    app: &AppHandle,
    runtime: &PersonRuntime,
    browser_instance_id: &str,
    expected: &BackendPageMeta,
) -> Result<(), BrowserServiceDisposition> {
    let challenge = backend::challenge_signal(
        app,
        &runtime.surfaces,
        browser_instance_id,
        &expected.document_token,
    )
    .await
    .map_err(|error| backend_disposition(&error))?;
    if challenge.page.document_token != expected.document_token
        || challenge.page.url != expected.url
    {
        return Err(BrowserServiceDisposition::StaleGeneration);
    }
    if challenge.detected {
        return Err(BrowserServiceDisposition::AccessChallenge);
    }
    Ok(())
}

async fn wait_for_recipe_document(
    context: &RecipeExecutionContext<'_>,
    timeout_ms: u32,
    require_change: bool,
    state: &mut RecipeState,
) -> Result<(), BrowserServiceDisposition> {
    let expected_document = state.meta.document_token.clone();
    let step_deadline = context
        .deadline
        .min(tokio::time::Instant::now() + Duration::from_millis(u64::from(timeout_ms)));
    loop {
        context.check_live(state)?;
        if tokio::time::Instant::now() >= step_deadline {
            return Err(state.interrupted(BrowserServiceDisposition::TimedOut));
        }
        let meta = backend::page_meta(
            context.app,
            &context.runtime.surfaces,
            &context.page.browser_instance_id,
        )
        .await
        .map_err(|error| backend_disposition(&error))?;
        context.check_live(state)?;
        if tokio::time::Instant::now() >= step_deadline {
            return Err(state.interrupted(BrowserServiceDisposition::TimedOut));
        }
        if meta.ready && (!require_change || meta.document_token != expected_document) {
            update_document(
                context.runtime,
                context.caller,
                context.request,
                context.descriptor,
                state,
                meta,
            )?;
            return Ok(());
        }
        tokio::time::sleep(RECIPE_POLL_INTERVAL).await;
    }
}

async fn apply_recipe_visual_limits(
    context: &RecipeExecutionContext<'_>,
    state: &mut RecipeState,
) -> Result<(), BrowserServiceDisposition> {
    let zoom = context.descriptor.limits().zoom_percent;
    let zoom_result = backend::act(
        context.app,
        &context.runtime.surfaces,
        &context.page.browser_instance_id,
        &state.meta.document_token,
        BackendAction::SetZoom { zoom_percent: zoom },
        || context.before_action(state),
    )
    .await
    .map_err(|error| action_backend_disposition(&error))?;
    if !zoom_result.acted {
        return Err(BrowserServiceDisposition::OutcomeUnknown);
    }
    state.effect_applied = true;
    context.check_live(state)?;
    update_document(
        context.runtime,
        context.caller,
        context.request,
        context.descriptor,
        state,
        zoom_result.page,
    ).map_err(|_| BrowserServiceDisposition::OutcomeUnknown)?;
    let now = ipc::unix_time_ms().map_err(|_| BrowserServiceDisposition::OutcomeUnknown)?;
    context
        .runtime
        .sessions
        .commit_zoom_percent(
            context.caller,
            &context.request.lease,
            &context.request.page,
            zoom,
            now,
        )
        .map_err(|_| BrowserServiceDisposition::OutcomeUnknown)?;
    state.zoom_percent = zoom;
    let viewport = context.descriptor.limits().viewport;
    let viewport_result = backend::act(
        context.app,
        &context.runtime.surfaces,
        &context.page.browser_instance_id,
        &state.meta.document_token,
        BackendAction::SetViewport {
            width_px: viewport.width_px,
            height_px: viewport.height_px,
            zoom_percent: zoom,
        },
        || context.before_action(state),
    )
    .await
    .map_err(|error| action_backend_disposition(&error))?;
    if !viewport_result.acted {
        return Err(BrowserServiceDisposition::OutcomeUnknown);
    }
    context.check_live(state)?;
    update_document(
        context.runtime,
        context.caller,
        context.request,
        context.descriptor,
        state,
        viewport_result.page,
    ).map_err(|_| BrowserServiceDisposition::OutcomeUnknown)?;
    Ok(())
}

fn update_document(
    runtime: &PersonRuntime,
    caller: &BrowserServiceAdmittedCaller,
    request: &BrowserServiceExtractRequest,
    descriptor: &ManagedRecipeDescriptor,
    state: &mut RecipeState,
    meta: BackendPageMeta,
) -> Result<(), BrowserServiceDisposition> {
    if !meta.ready {
        return Err(BrowserServiceDisposition::TimedOut);
    }
    if let Some(disposition) = recipe_policy(runtime, descriptor, &meta) {
        return Err(disposition);
    }
    let changed = meta.document_token != state.meta.document_token;
    let now = ipc::unix_time_ms().map_err(|_| BrowserServiceDisposition::BackendUnavailable)?;
    state.document_generation = runtime
        .sessions
        .commit_ready_meta(
            caller,
            &request.lease,
            &request.page,
            meta.clone(),
            changed,
            now,
        )
        .map_err(session_disposition)?;
    if changed {
        state.last_found = None;
    }
    state.meta = meta;
    Ok(())
}

fn recipe_policy(
    runtime: &PersonRuntime,
    descriptor: &ManagedRecipeDescriptor,
    meta: &BackendPageMeta,
) -> Option<BrowserServiceDisposition> {
    if !descriptor.allows_url(&meta.url) {
        return Some(BrowserServiceDisposition::SitePolicyDenied);
    }
    let policies = match runtime.policies.snapshot() {
        Ok(policies) => policies,
        Err(_) => return Some(BrowserServiceDisposition::BackendUnavailable),
    };
    policy_disposition(policies.decision_for_url(&meta.url, BrowserSiteOperation::Recipe))
}

fn recipe_action(
    action: &ManagedRecipeAction,
    last_found: &Option<String>,
    parameters: &BTreeMap<String, BrowserServiceRecipeParameterValue>,
) -> Result<BackendAction, BrowserServiceDisposition> {
    match action {
        ManagedRecipeAction::ClickLastFound => Ok(BackendAction::Click {
            element_id: last_found
                .clone()
                .ok_or(BrowserServiceDisposition::Failed)?,
        }),
        ManagedRecipeAction::TypeParameter { parameter } => Ok(BackendAction::Type {
            element_id: last_found
                .clone()
                .ok_or(BrowserServiceDisposition::Failed)?,
            text: text_parameter(parameters, parameter)?,
            replace_existing: true,
        }),
        ManagedRecipeAction::SelectParameter { parameter } => Ok(BackendAction::Select {
            element_id: last_found
                .clone()
                .ok_or(BrowserServiceDisposition::Failed)?,
            value: text_parameter(parameters, parameter)?,
        }),
        ManagedRecipeAction::PressEnter => Ok(BackendAction::Press {
            key: backend::BackendKey::Enter,
        }),
    }
}

fn text_parameter(
    parameters: &BTreeMap<String, BrowserServiceRecipeParameterValue>,
    name: &str,
) -> Result<String, BrowserServiceDisposition> {
    match parameters.get(name) {
        Some(BrowserServiceRecipeParameterValue::Text(value)) => Ok(value.clone()),
        _ => Err(BrowserServiceDisposition::Failed),
    }
}

fn push_record(state: &mut RecipeState, record: Value) {
    let (digest, bytes) = canonical_record(&record);
    if !state.record_digests.insert(digest) {
        return;
    }
    state.approximate_bytes = state.approximate_bytes.saturating_add(bytes);
    state.records.push(record);
    state.records_emitted = state.records_emitted.saturating_add(1);
}

fn canonical_record(value: &Value) -> (String, usize) {
    fn append(value: &Value, output: &mut String) {
        match value {
            Value::Null => output.push_str("null"),
            Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
            Value::Number(value) => output.push_str(&value.to_string()),
            Value::String(value) => output
                .push_str(&serde_json::to_string(value).expect("a JSON string always serializes")),
            Value::Array(values) => {
                output.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index != 0 {
                        output.push(',');
                    }
                    append(value, output);
                }
                output.push(']');
            }
            Value::Object(values) => {
                output.push('{');
                let mut entries = values.iter().collect::<Vec<_>>();
                entries.sort_unstable_by_key(|(key, _)| *key);
                for (index, (key, value)) in entries.into_iter().enumerate() {
                    if index != 0 {
                        output.push(',');
                    }
                    output.push_str(
                        &serde_json::to_string(key).expect("a JSON object key always serializes"),
                    );
                    output.push(':');
                    append(value, output);
                }
                output.push('}');
            }
        }
    }

    let mut canonical = String::new();
    append(value, &mut canonical);
    let digest = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    (digest, canonical.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_managed_recipe_is_a_configuration_failure_with_a_typed_receipt() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-missing-recipe-{}-{}",
            std::process::id(),
            ipc::random_hex(8).expect("test nonce")
        ));
        std::fs::create_dir(&root).expect("fixture root");
        let store = ManagedRecipeStore::open(&root).expect("recipe store");
        let recipe_ref = BrowserServiceRecipeRef::new("unconfigured-recipe").expect("recipe ref");
        assert!(matches!(
            required_recipe_descriptor(&store, &recipe_ref),
            Err(BrowserServiceDisposition::RecipeNotConfigured)
        ));
        let result: BrowserServiceExtractResult = empty_result(
            BrowserServiceDisposition::RecipeNotConfigured,
            BrowserServiceReceiptRef::new("missing-recipe-receipt").expect("receipt"),
        );
        result
            .context
            .validate()
            .expect("typed configuration failure");
        let replay: BrowserServiceExtractResult =
            serde_json::from_value(serde_json::to_value(&result).expect("encode"))
                .expect("decode replay");
        assert_eq!(replay.context, result.context);
        assert!(replay.artifact.is_none());
        drop(store);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    fn state() -> RecipeState {
        RecipeState {
            meta: BackendPageMeta {
                document_token: "document-token".to_owned(),
                url: "https://example.com/".to_owned(),
                title: "Example".to_owned(),
                ready_state: "complete".to_owned(),
                ready: true,
                viewport_width_px: 800,
                viewport_height_px: 600,
                device_scale_milli: 1_000,
                scroll_x_px: 0,
                scroll_y_px: 0,
            },
            document_generation: 1,
            zoom_percent: 100,
            pages_processed: 1,
            records_emitted: 0,
            completed_steps: 0,
            actions: 0,
            records: Vec::new(),
            record_digests: BTreeSet::new(),
            last_found: None,
            approximate_bytes: 0,
            effect_applied: false,
        }
    }

    #[test]
    fn no_new_records_counts_only_first_canonical_record() {
        let mut state = state();
        push_record(&mut state, json!({"a": 1, "b": [2, 3]}));
        let records_before = state.records_emitted;
        push_record(&mut state, json!({"b": [2, 3], "a": 1}));
        assert_eq!(state.records_emitted, records_before);
        assert_eq!(state.records.len(), 1);

        push_record(&mut state, json!({"a": 2, "b": [2, 3]}));
        assert_eq!(state.records_emitted, records_before + 1);
        assert_eq!(state.records.len(), 2);
    }

    #[test]
    fn stopped_recipe_never_claims_no_effect_after_an_applied_step() {
        let mut state = state();
        for disposition in [BrowserServiceDisposition::Cancelled, BrowserServiceDisposition::TimedOut,
            BrowserServiceDisposition::SitePolicyDenied] {
            assert_eq!(state.interrupted(disposition), disposition);
            state.effect_applied = true;
            assert_eq!(state.interrupted(disposition), BrowserServiceDisposition::OutcomeUnknown);
            state.effect_applied = false;
        }
    }
}
