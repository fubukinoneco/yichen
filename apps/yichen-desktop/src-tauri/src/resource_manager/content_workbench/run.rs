//! Dispatch, receive, and acknowledge the original standard Task for one package.
use std::time::{Duration, Instant};

use tauri::Emitter;
use yichen_contracts::ResourceManagerIndexStatus;
use yichen_resource::content_catalogue::{
    Catalogue, initial_worksheet, local_evidence, lower_hex_ref,
};
use yichen_resource::content_fields::formal_item_projection;
use yichen_resource::read_manager_resource_at_credential_path;

use crate::ipc;
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::module_llm_workbench::{
    AuthorizedModuleWorkbenchScope, DesktopModuleLlmWorkbenchState, MODULE_TASK_PORT_REF,
    ModuleTaskDispatchAttempt, ModuleWorkbenchDeclaration, ModuleWorkbenchOwnerPort,
    ModuleWorkbenchTaskOperation as TaskOp,
};
use crate::private_tool_host::PrivateToolBinding;
use crate::private_tool_runtime::readonly_input::NativeReadonlyInputGrant;
use crate::private_tool_runtime::{
    AuthorizedPrivateToolCaller, DesktopPrivateToolState, PrivateToolLoanRegistration,
    RuntimeResourceHoldings,
};
use crate::private_tool_worker_assets::DesktopPrivateToolWorkerAssets;

use super::settings::{ExtraPrompts, IndexSettings, WikiAllowlist};
use super::worksheet::{self, Worksheet};
use super::*;

const TASK: &str = include_str!("../../../../../../crates/yichen-resource/content_index_task.json");
const RUN_PREFIX: &str = "resource-content:";
const ATTACH_EVENT: &str = "resource-content-loan-ready";
const STRUCTURE_RUNNING: &str = "resource.content_index.structure_in_flight";
const SOURCE_CHANGED: &str = "resource.content_index.source_changed";
const ATTACH_MISSING: &str = "resource.content_index.worksheet_not_attached";
const REPORT_FORMAT: &str = "resource.content_index.report_format_invalid";
const TERMINAL_FAILURE: &str = "resource.content_index.task_not_completed";
const REPORT_UNCONFIRMED: &str = "resource.content_index.report_unconfirmed";
const ORIGINAL_ACTIVE: &str = "resource.content_index.original_task_active";
const MAX_ATTEMPTS: usize = 3;
const MAX_ROWS: usize = 128;
const ATTACH_PULSES: usize = 10;
const ATTACH_INTERVAL: Duration = Duration::from_millis(750);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_OBSERVATION_ERRORS: u8 = 4;

#[derive(Deserialize)]
struct TaskDefinition {
    module_id: String,
    module_version: String,
    declaration_ref: String,
    task_type_id: String,
    feature_slices: Vec<String>,
}

fn new_run_ref() -> Result<String, &'static str> {
    Ok(format!("{RUN_PREFIX}{}", ipc::random_hex(32)?))
}

struct Plan {
    entry: ResourceManagerResourceInfo,
    rows: Vec<String>,
    review_refs: BTreeMap<String, String>,
    original: BTreeMap<String, (bool, Option<String>)>,
    worksheet: Arc<Worksheet>,
    request: Value,
    wiki: WikiAllowlist,
    web: bool,
}

fn structure_available(entry: &ResourceManagerResourceInfo) -> Result<(), &'static str> {
    if matches!(
        entry.status,
        ResourceManagerIndexStatus::Indexing
            | ResourceManagerIndexStatus::Updating
            | ResourceManagerIndexStatus::WaitingForChannel
    ) {
        return Err(STRUCTURE_RUNNING);
    }
    Ok(())
}

fn current_credential(
    entry: &ResourceManagerResourceInfo,
) -> Result<ResourceManagerResourceInfo, &'static str> {
    let actual = read_manager_resource_at_credential_path(
        Path::new(&entry.credential_absolute_path),
        ipc::unix_time_ms()?,
    )
    .map_err(|_| SOURCE_CHANGED)?;
    if actual.resource_id != entry.resource_id
        || actual.source_issue.is_some()
        || actual.credential_revision != entry.credential_revision
    {
        return Err(SOURCE_CHANGED);
    }
    Ok(actual)
}

fn frozen_view(view: &ContentIndexView) -> (bool, Option<String>) {
    (
        view.published,
        view.candidate.as_ref().map(|row| row.execution_ref.clone()),
    )
}

impl Plan {
    fn current_views(
        &self,
        owner: &LocalOwner,
    ) -> Result<BTreeMap<String, ContentIndexView>, &'static str> {
        owner.check()?;
        let current = owner.entry(&self.entry.entry_id, Some(self.entry.resource_id))?;
        structure_available(&current)?;
        if current.credential_absolute_path != self.entry.credential_absolute_path
            || current.credential_revision != self.entry.credential_revision
        {
            return Err(SOURCE_CHANGED);
        }
        let actual = current_credential(&current)?;
        let views = owner
            .content_store()
            .load_package(
                Path::new(&current.credential_absolute_path),
                current.resource_id,
            )
            .map_err(ContentIndexError::code)?;
        for item in &self.rows {
            require_item(&current, item)?;
            require_item(&actual, item)?;
            let view = views.get(item).ok_or(SOURCE_CHANGED)?;
            if view.credential_revision != self.entry.credential_revision {
                return Err(SOURCE_CHANGED);
            }
        }
        Ok(views)
    }

    fn require_frozen(
        &self,
        views: &BTreeMap<String, ContentIndexView>,
    ) -> Result<(), &'static str> {
        if self
            .rows
            .iter()
            .any(|item| frozen_view(&views[item]) != self.original[item])
        {
            return Err(SOURCE_CHANGED);
        }
        Ok(())
    }

    fn check(&self, owner: &LocalOwner) -> Result<(), &'static str> {
        self.require_frozen(&self.current_views(owner)?)
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_plan(
    entry: ResourceManagerResourceInfo,
    rows: Vec<String>,
    review_refs: BTreeMap<String, String>,
    views: &BTreeMap<String, ContentIndexView>,
    table: &Catalogue,
    settings: &IndexSettings,
    extras: &ExtraPrompts,
    web: bool,
) -> Result<Plan, &'static str> {
    if rows.len() > MAX_ROWS || !delivery::size_possible(rows.len()) {
        return Err("resource.content_index.package_too_large");
    }
    let actual = current_credential(&entry)?;
    let mut shared = Value::Null;
    let mut worksheets = Vec::with_capacity(rows.len());
    let mut original = BTreeMap::new();
    for (index, item) in rows.iter().enumerate() {
        let row = actual
            .items
            .iter()
            .find(|row| &row.item_id == item)
            .ok_or(SOURCE_CHANGED)?;
        let view = &views[item];
        if view.credential_revision != entry.credential_revision {
            return Err(SOURCE_CHANGED);
        }
        original.insert(item.clone(), frozen_view(view));
        let mut material = table.material(
            formal_item_projection(row),
            &json!(view.values),
            &row.indexing_note,
            index == 0,
            web,
        );
        let evidence = local_evidence(
            Path::new(&entry.credential_absolute_path),
            &actual,
            row,
            entry.credential_revision,
        );
        let mut worksheet = json!({"row_ref":delivery::row_ref(index), "local_evidence":evidence});
        worksheet["local_evidence"]
            .as_object_mut()
            .ok_or(UNAVAILABLE)?
            .remove("package_name");
        let values = material.as_object_mut().ok_or(UNAVAILABLE)?;
        for key in ["local", "item_note", "previously_approved_template"] {
            if let Some(value) = values.remove(key) {
                worksheet[key] = value;
            }
        }
        worksheets.push(worksheet);
        if index == 0 {
            values.remove("task");
            shared = material;
        }
    }
    shared["rows"] = json!(worksheets);
    shared["package_context"] = json!({"name":actual.package_name});
    let mut preference = settings.material(table, web);
    let mut preference_fields = std::mem::take(preference.as_object_mut().ok_or(UNAVAILABLE)?);
    let mut goal = preference_fields
        .remove("goal")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or(UNAVAILABLE)?;
    shared
        .as_object_mut()
        .ok_or(UNAVAILABLE)?
        .append(&mut preference_fields);
    let prompt = super::settings::prompt(settings, table, web);
    shared["return_shape"] = prompt["return_shape"].clone();
    shared["delivery"] = prompt["delivery"].clone();
    extras.apply(
        &mut goal,
        &mut shared,
        &entry.entry_id,
        entry.resource_id,
        &rows,
    );
    let worksheet = Arc::new(Worksheet::capture(&shared)?);
    let lean = initial_worksheet(&shared)?;
    let request = json!({"goal":goal, "acceptance_contract":prompt["acceptance_contract"],
        "context":{"locale":"zh-CN","web_available":web},
        "business_input":{"resource_content_index":lean}});
    Ok(Plan {
        entry,
        rows,
        review_refs,
        original,
        worksheet,
        request,
        wiki: settings.wiki.clone(),
        web,
    })
}

pub(super) fn enqueue(
    owner: &LocalOwner,
    state: &DesktopResourceContentState,
    command: &str,
    request: GroupArgs,
) -> Result<Value, &'static str> {
    if request.targets.is_empty()
        || request.targets.len() > MAX_TARGETS
        || (command != "start_batch" && request.force.is_some())
    {
        return Err(INVALID);
    }
    let web = owner.web_available();
    let operation = owner
        .manager
        .begin_fenced_operation(&owner.fence)
        .map_err(|_| BUSY)?;
    let mut runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
    if runtime.live.contains(&owner.root) {
        return Err(BUSY);
    }
    owner.check()?;
    owner
        .manager
        .ensure_operation(&operation)
        .map_err(|_| DENIED)?;
    runtime.prune_originals(&owner.root);
    let mut history = read_activity(&owner.root, &runtime)?;
    let table = catalogue()?;
    let settings = IndexSettings::load(&owner.root, &table)?;
    let extras = ExtraPrompts::load(&owner.root)?;
    let mut seen = BTreeSet::new();
    let mut entry_positions = BTreeMap::new();
    let mut groups: Vec<Vec<Selector>> = Vec::new();
    let review = command == "reindex_review";
    for selector in request.targets {
        if (review
            && (!selector.execution_ref.as_deref().is_some_and(task_ref)
                || selector.force.is_some()))
            || (!review && selector.execution_ref.is_some())
            || (command == "start_batch" && selector.force.is_some())
            || !seen.insert((selector.entry_id.clone(), selector.item_id.clone()))
        {
            return Err(INVALID);
        }
        let position = *entry_positions
            .entry(selector.entry_id.clone())
            .or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
        groups[position].push(selector);
    }
    let mut plans = Vec::new();
    let mut skipped = Vec::new();
    let mut queued = Vec::new();
    for group in groups {
        let entry = owner.entry(&group[0].entry_id, Some(group[0].resource_id))?;
        structure_available(&entry)?;
        ensure_fresh_attempt(&history, &entry)?;
        let views = owner
            .content_store()
            .load_package(
                Path::new(&entry.credential_absolute_path),
                entry.resource_id,
            )
            .map_err(ContentIndexError::code)?;
        let mut rows = Vec::new();
        let mut review_refs = BTreeMap::new();
        for target in group {
            if target.resource_id != entry.resource_id {
                return Err(INVALID);
            }
            require_item(&entry, &target.item_id)?;
            let view = views.get(&target.item_id).ok_or(INVALID)?;
            let force = target.force.or(request.force).unwrap_or(false);
            let skip = if let Some(execution) = target.execution_ref.as_deref() {
                delivery::original_candidate(&target.item_id, view, execution).err()
            } else if view.candidate.is_some() {
                Some("resource.content_index.pending_candidate")
            } else if view.published != force {
                Some(if view.published {
                    "resource.content_index.already_published"
                } else {
                    "resource.content_index.not_published"
                })
            } else {
                None
            };
            if let Some(code) = skip {
                skipped.push(json!({"entry_id":target.entry_id,"resource_id":target.resource_id,
                    "item_id":target.item_id,"execution_ref":target.execution_ref,"error_code":code}));
                continue;
            }
            if let Some(execution) = target.execution_ref {
                review_refs.insert(target.item_id.clone(), execution);
            }
            rows.push(target.item_id);
        }
        if !rows.is_empty() {
            let plan = prepare_plan(
                entry,
                rows,
                review_refs,
                &views,
                &table,
                &settings,
                &extras,
                web,
            )?;
            let row = Activity::new(new_run_ref()?, &plan.entry, plan.rows.clone(), None);
            queued.extend(plan.rows.iter().map(|item| {
                json!({"entry_id":row.entry_id,"resource_id":row.resource_id,
                "item_id":item,"run_ref":row.run_ref,"phase":row.phase,"execution_ref":null})
            }));
            plans.push((row, Arc::new(plan)));
        }
    }
    let packages = plans
        .iter()
        .map(|(row, _)| row.public())
        .collect::<Vec<_>>();
    if !plans.is_empty() {
        reserve_history(&mut history, plans.len())?;
        history.extend(plans.iter().map(|(row, _)| row.clone()));
        owner.check()?;
        settings::save(&owner.root, JOURNAL, &history)?;
        runtime.live.insert(owner.root.clone());
        let (owner, state) = (owner.clone(), state.clone());
        drop(runtime);
        drop(operation);
        tauri::async_runtime::spawn_blocking(move || drive_queue(owner, state, plans));
    }
    Ok(json!({"queued":queued,"skipped":skipped,"packages":packages}))
}

struct TaskOwner {
    local: LocalOwner,
    declaration: ModuleWorkbenchDeclaration,
    task_type: String,
    instance: String,
    worksheet: Arc<Worksheet>,
    loan: Mutex<Option<String>>,
}

impl TaskOwner {
    fn check(&self, scope: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
        if self.local.scope.epoch != scope.epoch || self.local.scope.native != scope.native {
            return Err(DENIED);
        }
        // The Workbench rechecks its original identity on every operation.
        // This callback additionally fences the business owner's epoch and mode.
        if !self
            .local
            .app
            .state::<DesktopModeState>()
            .personal_beichen_available()?
        {
            return Err(DENIED);
        }
        self.local
            .manager
            .ensure_epoch_fence(&self.local.fence)
            .map_err(|_| DENIED)
    }
}

impl ModuleWorkbenchOwnerPort for TaskOwner {
    fn authorize(
        &self,
        scope: &AuthenticatedInterconnectScope,
        declaration: &ModuleWorkbenchDeclaration,
        instance: &str,
        feature: Option<&str>,
        task_type: Option<&str>,
    ) -> Result<(), &'static str> {
        self.check(scope)?;
        if declaration != &self.declaration
            || instance != self.instance
            || match feature {
                None => task_type.is_some(),
                Some("llm.task.submit") => task_type != Some(self.task_type.as_str()),
                Some(feature) => {
                    !self.declaration.feature_slices().contains(feature) || task_type.is_some()
                }
            }
        {
            return Err(DENIED);
        }
        Ok(())
    }

    fn capture_private_resources(
        &self,
        scope: &AuthenticatedInterconnectScope,
        loan_id: &str,
    ) -> Result<RuntimeResourceHoldings, &'static str> {
        self.check(scope)?;
        let mut captured = self.loan.lock().map_err(|_| UNAVAILABLE)?;
        if captured.is_some() {
            return Err(DENIED);
        }
        *captured = Some(loan_id.to_owned());
        Ok(RuntimeResourceHoldings::default())
    }

    fn capture_private_readonly_inputs(
        &self,
        scope: &AuthenticatedInterconnectScope,
        loan_id: &str,
        bindings: &[PrivateToolBinding],
    ) -> Result<Vec<NativeReadonlyInputGrant>, &'static str> {
        self.check(scope)?;
        if self.loan.lock().map_err(|_| UNAVAILABLE)?.as_deref() != Some(loan_id) {
            return Err(DENIED);
        }
        Ok(vec![self.worksheet.clone().grant(bindings)?])
    }
}

struct Attempt<'a> {
    owner: &'a LocalOwner,
    state: &'a DesktopResourceContentState,
    plan: &'a Arc<Plan>,
    key: &'a str,
    previous: Option<&'a str>,
}

pub(super) struct OriginalTask {
    owner: LocalOwner,
    plan: Arc<Plan>,
    execution: String,
    grant: AuthorizedModuleWorkbenchScope,
    registration: PrivateToolLoanRegistration,
    loan_observer: AuthorizedPrivateToolCaller,
    ack: Mutex<Option<Value>>,
}

impl OriginalTask {
    pub(super) fn execution(&self) -> &str {
        &self.execution
    }

    pub(super) fn is_current(&self) -> bool {
        self.owner.check().is_ok()
            && (self
                .grant
                .authorize(
                    &self.owner.app.state::<DesktopIdentityState>(),
                    TaskOp::Get,
                    None,
                )
                .is_ok()
                || (self.grant.native_session().require_current().is_ok()
                    && self.ack.lock().is_ok_and(|value| value.is_some())))
    }

    fn read_loan(&self, key: &str) -> Result<Value, &'static str> {
        self.owner.check()?;
        self.owner
            .app
            .state::<DesktopPrivateToolState>()
            .observe_original_module_loan(
                &self.loan_observer,
                &self.registration,
                &self.execution,
                key,
            )
            .and_then(|observed| serde_json::to_value(observed).map_err(|_| BAD_RECEIPT))
    }
}

struct Failure {
    phase: Phase,
    code: &'static str,
    detail: Option<String>,
}

impl Failure {
    fn new(phase: Phase, code: &'static str) -> Self {
        Self {
            phase,
            code,
            detail: None,
        }
    }
    fn failed(code: &'static str) -> Self {
        Self::new(Phase::Failed, code)
    }
    fn unknown(code: &'static str) -> Self {
        Self::new(Phase::Unconfirmed, code)
    }
}

enum Outcome {
    Settled,
    Correction { execution: String, detail: String },
}

impl AckDecision {
    fn contract(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Accepted => ("accepted", None),
            Self::Incomplete => (
                "dropped",
                Some("Task did not complete; no index table was delivered."),
            ),
            Self::FormatInvalid => (
                "dropped",
                Some("The terminal summary did not match the requested row table."),
            ),
            Self::TargetChanged => (
                "dropped",
                Some("The original target changed before any result was written."),
            ),
        }
    }
}

fn loan_released(loan: &Value) -> bool {
    loan["phase"] == "released" && loan["root_observed"] == true
}

fn drive_queue(
    owner: LocalOwner,
    state: DesktopResourceContentState,
    plans: Vec<(Activity, Arc<Plan>)>,
) {
    let mut blocked = false;
    for (row, plan) in plans {
        if blocked {
            let _ = state.update(&owner, &row.run_ref, |row| {
                row.phase = Phase::DispatchBlocked;
                row.error_code = Some("resource.content_index.previous_task_unconfirmed".into());
            });
            continue;
        }
        blocked = drive_package(&owner, &state, row.run_ref, &plan).is_err();
    }
    if let Ok(mut runtime) = state.0.lock() {
        runtime.live.remove(&owner.root);
        runtime
            .attaching
            .retain(|_, attach| attach.root != owner.root);
    }
}

fn drive_package(
    owner: &LocalOwner,
    state: &DesktopResourceContentState,
    mut key: String,
    plan: &Arc<Plan>,
) -> Result<(), &'static str> {
    let mut previous: Option<String> = None;
    let mut correction: Option<String> = None;
    for number in 0..MAX_ATTEMPTS {
        let attempt = Attempt {
            owner,
            state,
            plan,
            key: &key,
            previous: previous.as_deref(),
        };
        match attempt.execute(correction.as_deref()) {
            Ok(Outcome::Settled) => {
                attempt.forget_finished();
                return Ok(());
            }
            Ok(Outcome::Correction { execution, detail }) if number + 1 < MAX_ATTEMPTS => {
                let next = new_run_ref()?;
                let row = Activity::new(
                    next.clone(),
                    &plan.entry,
                    plan.rows.clone(),
                    Some(execution.clone()),
                );
                // One journal commit keeps the previous candidate protected
                // while the original Task is linked to its format-only retry.
                let runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
                let mut rows = load_activity(&owner.root)?;
                reserve_history(&mut rows, 1)?;
                let old = rows
                    .iter_mut()
                    .find(|row| row.run_ref == key)
                    .ok_or(UNAVAILABLE)?;
                old.phase = Phase::Failed;
                rows.push(row);
                settings::save(&owner.root, JOURNAL, &rows)?;
                drop(runtime);
                attempt.forget_finished();
                key = next;
                previous = Some(execution);
                correction = Some(detail);
            }
            Ok(Outcome::Correction { detail, .. }) => {
                state.update(owner, &key, |row| {
                    row.phase = Phase::Failed;
                    row.error_code = Some(REPORT_FORMAT.into());
                    row.error_detail = Some(detail);
                })?;
                attempt.forget_finished();
                return Ok(());
            }
            Err(failure) => {
                state.update(owner, &key, |row| {
                    row.phase = failure.phase;
                    row.error_code = Some(failure.code.into());
                    if failure.detail.is_some() || row.decision.is_none() {
                        row.error_detail = failure.detail;
                    }
                })?;
                attempt.forget_finished();
                return if failure.phase == Phase::Unconfirmed {
                    Err(failure.code)
                } else {
                    Ok(())
                };
            }
        }
    }
    Err(UNAVAILABLE)
}

pub(super) fn reconcile(
    owner: &LocalOwner,
    state: &DesktopResourceContentState,
    request: ReconcileArgs,
) -> Result<Value, &'static str> {
    if !task_ref(&request.execution_ref) || !lower_hex_ref(&request.run_ref, RUN_PREFIX) {
        return Err(INVALID);
    }
    let mut runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
    if runtime.live.contains(&owner.root) {
        return Err(BUSY);
    }
    runtime.prune_originals(&owner.root);
    let original = runtime
        .recoverable
        .get(&owner.root)
        .and_then(|rows| rows.get(&request.run_ref))
        .filter(|original| {
            original.execution == request.execution_ref
                && original.owner.scope.epoch == owner.scope.epoch
                && original.owner.scope.native == owner.scope.native
                && original.plan.entry.entry_id == request.entry_id
                && original.plan.entry.resource_id == request.resource_id
        })
        .cloned()
        .ok_or("resource.content_index.original_task_unavailable")?;
    let mut rows = read_activity(&owner.root, &runtime)?;
    let row = rows
        .iter_mut()
        .find(|row| {
            row.run_ref == request.run_ref
                && row.execution_ref.as_deref() == Some(original.execution())
                && row.phase == Phase::Unconfirmed
        })
        .ok_or(INVALID)?;
    row.phase = Phase::Settling;
    let response = row.public();
    owner.check()?;
    settings::save(&owner.root, JOURNAL, &rows)?;
    runtime.live.insert(owner.root.clone());
    let owner = owner.clone();
    let state = state.clone();
    drop(runtime);
    tauri::async_runtime::spawn_blocking(move || {
        let attempt = Attempt {
            owner: &owner,
            state: &state,
            plan: &original.plan,
            key: &request.run_ref,
            previous: None,
        };
        match attempt.settle_original(&original, false) {
            Ok(Outcome::Settled) => {}
            Ok(Outcome::Correction { detail, .. }) => {
                let _ = attempt.update(|row| {
                    row.phase = Phase::Failed;
                    row.error_code = Some(REPORT_FORMAT.into());
                    row.error_detail = Some(detail);
                });
            }
            Err(failure) => {
                let _ = attempt.update(|row| {
                    row.phase = failure.phase;
                    row.error_code = Some(failure.code.into());
                    if failure.detail.is_some() || row.decision.is_none() {
                        row.error_detail = failure.detail;
                    }
                });
            }
        }
        attempt.forget_finished();
        if let Ok(mut runtime) = state.0.lock() {
            runtime.live.remove(&owner.root);
        }
    });
    Ok(response)
}

impl Attempt<'_> {
    fn update(&self, f: impl FnOnce(&mut Activity)) -> Result<(), &'static str> {
        self.state.update(self.owner, self.key, f)
    }

    fn forget_finished(&self) {
        if let Ok(mut runtime) = self.state.0.lock() {
            let settled = load_activity(&self.owner.root).is_ok_and(|history| {
                history
                    .iter()
                    .any(|row| row.run_ref == self.key && !row.phase.holds_package())
            });
            if settled && let Some(rows) = runtime.recoverable.get_mut(&self.owner.root) {
                rows.remove(self.key);
            }
        }
    }

    fn execute(&self, correction: Option<&str>) -> Result<Outcome, Failure> {
        self.update(|row| row.phase = Phase::Activating)
            .map_err(Failure::failed)?;
        self.plan.check(self.owner).map_err(Failure::failed)?;
        let app = &self.owner.app;
        let identity = app.state::<DesktopIdentityState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let tools = app.state::<DesktopPrivateToolState>();
        let definition: TaskDefinition =
            serde_json::from_str(TASK).map_err(|_| Failure::failed(UNAVAILABLE))?;
        let slices = definition
            .feature_slices
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let declaration = worksheet::declaration(
            &definition.module_id,
            &definition.module_version,
            &definition.declaration_ref,
            &slices,
            &definition.task_type_id,
        )
        .map_err(Failure::failed)?;
        let port = Arc::new(TaskOwner {
            local: self.owner.clone(),
            declaration,
            task_type: definition.task_type_id,
            instance: self.key.to_owned(),
            worksheet: self.plan.worksheet.clone(),
            loan: Mutex::new(None),
        });
        let grant = app
            .state::<DesktopModuleLlmWorkbenchState>()
            .capture_owner_scope(
                &identity,
                &workbench,
                self.key,
                port.declaration.clone(),
                port.clone(),
            )
            .map_err(Failure::failed)?;
        let registration = match grant.prepare_private_tools(
            &identity,
            &workbench,
            &tools,
            &app.state::<DesktopPrivateToolWorkerAssets>(),
            &format!("{}.prepare", self.key),
            self.key,
            ipc::fresh_trace().map_err(Failure::failed)?,
            Some(&port.task_type),
        ) {
            Ok(registration) => registration,
            Err(code) => {
                let mut failure = Failure::failed(code);
                if grant.release(&identity, &workbench) != Ok(true) {
                    failure.detail =
                        Some("Task was not submitted; worksheet cleanup was not confirmed.".into());
                }
                return Err(failure);
            }
        };
        let release_unsubmitted = |code| {
            let mut failure = Failure::failed(code);
            if grant
                .release_unsubmitted_tools(&identity, &tools, &registration.loan_id)
                .is_ok()
                && grant.release(&identity, &workbench) == Ok(true)
            {
                return failure;
            }
            failure.detail =
                Some("Task was not submitted; worksheet cleanup was not confirmed.".into());
            failure
        };
        self.await_attach(&registration.loan_id)
            .map_err(release_unsubmitted)?;
        self.plan.check(self.owner).map_err(release_unsubmitted)?;
        let mut request = self.plan.request.clone();
        request["task_type_id"] = json!(port.task_type);
        request["caller_idempotency_key"] = json!(self.key);
        request["external_task_ref"] = json!(self.key);
        if let (Some(previous), Some(detail)) = (self.previous, correction) {
            request["context"]["format_correction"] =
                json!({"previous_execution_ref":previous,"error":detail});
        }
        let trace = ipc::fresh_trace().map_err(release_unsubmitted)?;
        let loan_observer = grant
            .native_private_caller(&identity, Some(&port.task_type))
            .map_err(release_unsubmitted)?;
        self.update(|row| row.phase = Phase::Submitting)
            .map_err(release_unsubmitted)?;
        let submission = grant
            .submit_with_private_tools_attempt(
                app,
                &identity,
                &workbench,
                &tools,
                &registration.loan_id,
                trace,
                request,
            )
            .map_err(release_unsubmitted)?;
        let execution = match admission(&submission, self.key) {
            Ok(Some(execution)) => execution.to_owned(),
            Ok(None) => {
                let released = grant.release(&identity, &workbench) == Ok(true);
                self.update(|row| {
                    row.submit_receipt = submission.result.ok();
                })
                .map_err(Failure::unknown)?;
                let mut failure =
                    Failure::new(Phase::Refused, "resource.content_index.task_refused");
                failure.detail = Some(if released {
                    "The original Workbench submit returned admitted=false and no execution reference."
                } else {
                    "The original Workbench submit returned admitted=false; worksheet cleanup was not confirmed."
                }.into());
                return Err(failure);
            }
            Err(code) => return Err(Failure::unknown(code)),
        };
        let original = Arc::new(OriginalTask {
            owner: self.owner.clone(),
            plan: self.plan.clone(),
            grant,
            registration,
            loan_observer,
            execution: execution.clone(),
            ack: Mutex::new(None),
        });
        self.state
            .0
            .lock()
            .map_err(|_| Failure::unknown(UNAVAILABLE))?
            .recoverable
            .entry(self.owner.root.clone())
            .or_default()
            .insert(self.key.to_owned(), original.clone());
        self.update(|row| {
            row.phase = Phase::Admitted;
            row.execution_ref = Some(execution.clone());
            row.submit_receipt = submission.result.ok();
        })
        .map_err(Failure::unknown)?;
        if let Some(prior) = self.previous {
            let runtime = self
                .state
                .0
                .lock()
                .map_err(|_| Failure::unknown(UNAVAILABLE))?;
            let mut rows = load_activity(&self.owner.root).map_err(Failure::unknown)?;
            if let Some(row) = rows
                .iter_mut()
                .find(|row| row.execution_ref.as_deref() == Some(prior))
            {
                row.next_execution_ref = Some(execution.clone());
                settings::save(&self.owner.root, JOURNAL, &rows).map_err(Failure::unknown)?;
            }
            drop(runtime);
        }
        self.settle_original(&original, true)
    }

    fn settle_original(&self, original: &OriginalTask, wait: bool) -> Result<Outcome, Failure> {
        let execution = original.execution();
        let activity = self
            .state
            .existing(self.owner, self.key)
            .map_err(Failure::unknown)?;
        if activity.execution_ref.as_deref() != Some(execution) {
            return Err(Failure::unknown(BAD_RECEIPT));
        }
        if let Some(decision) = activity.decision {
            return self.finish_decision(original, activity, decision, true);
        }
        let report = if wait {
            self.wait_original(&original.grant, execution)
                .map_err(Failure::unknown)?
        } else {
            self.check_original(&original.grant, execution)
                .map_err(Failure::unknown)?
        };
        self.update(|row| {
            row.phase = Phase::Settling;
            row.terminal_disposition = report["terminal_disposition"].as_str().map(str::to_owned);
            row.report_ref = report["report_ref"].as_str().map(str::to_owned);
            row.report_sha256 = report["report_sha256"].as_str().map(str::to_owned);
            row.final_record_sha256 = report["final_record_sha256"].as_str().map(str::to_owned);
        })
        .map_err(Failure::unknown)?;

        let disposition = report["terminal_disposition"]
            .as_str()
            .ok_or_else(|| Failure::unknown(BAD_RECEIPT))?;
        let raw = report["result_summary"]
            .as_str()
            .ok_or_else(|| Failure::unknown(BAD_RECEIPT))?;
        let decision = if disposition != "completed" {
            let detail = report["errors"]
                .get(0)
                .and_then(|error| error["sanitized_summary"].as_str())
                .unwrap_or(disposition);
            self.update(|row| {
                row.decision = Some(AckDecision::Incomplete);
                row.error_code = Some(TERMINAL_FAILURE.into());
                row.error_detail = Some(detail.to_owned());
            })
            .map_err(Failure::unknown)?;
            AckDecision::Incomplete
        } else {
            match delivery::parse(raw, self.plan.rows.len()) {
                Ok(rows) => self.deliver(execution, rows)?,
                Err(detail) => {
                    self.update(|row| {
                        row.decision = Some(AckDecision::FormatInvalid);
                        row.error_code = Some(REPORT_FORMAT.into());
                        row.error_detail = Some(detail);
                    })
                    .map_err(Failure::unknown)?;
                    AckDecision::FormatInvalid
                }
            }
        };
        let activity = self
            .state
            .existing(self.owner, self.key)
            .map_err(Failure::unknown)?;
        self.finish_decision(original, activity, decision, false)
    }

    fn deliver(
        &self,
        execution: &str,
        rows: Vec<delivery::RowTable>,
    ) -> Result<AckDecision, Failure> {
        let (decision, received, code) = match self.persist(execution, rows) {
            Ok(received) => (AckDecision::Accepted, received, None),
            Err(failure) if failure.phase == Phase::Failed => {
                (AckDecision::TargetChanged, Vec::new(), Some(failure.code))
            }
            Err(failure) => return Err(failure),
        };
        self.update(|row| {
            row.decision = Some(decision);
            row.received_item_ids = received;
            row.error_code = code.map(str::to_owned);
            row.error_detail = None;
        })
        .map_err(Failure::unknown)?;
        Ok(decision)
    }

    fn finish_decision(
        &self,
        original: &OriginalTask,
        activity: Activity,
        decision: AckDecision,
        resume: bool,
    ) -> Result<Outcome, Failure> {
        let report = activity
            .report_ref
            .as_deref()
            .filter(|value| lower_hex_ref(value, "terminal-report:"))
            .ok_or_else(|| Failure::unknown(BAD_RECEIPT))?;
        let (disposition, reason) = decision.contract();
        let key = format!("{}.ack", self.key);
        let acked = activity
            .ack_receipt
            .clone()
            .or_else(|| original.ack.lock().ok().and_then(|value| value.clone()));
        let response = match acked {
            Some(value) => {
                require_ack(&value, &key, report, disposition).map_err(Failure::unknown)?;
                value
            }
            None => {
                if resume {
                    let state = self
                        .call(
                            &original.grant,
                            TaskOp::Get,
                            json!({"execution_ref":original.execution()}),
                        )
                        .map_err(Failure::unknown)?;
                    let terminal =
                        task_state(&state, original.execution()).map_err(Failure::unknown)?;
                    if terminal.is_none() || terminal != activity.terminal_disposition.as_deref() {
                        return Err(Failure::unknown(BAD_RECEIPT));
                    }
                    // A lost ACK may have hidden the report from Pull. Only a
                    // prior durable decision and exact output can repeat it.
                    if decision == AckDecision::Accepted {
                        self.verify_received(original.execution(), &activity.received_item_ids)
                            .map_err(Failure::unknown)?;
                    }
                }
                self.observe_loan(original).map_err(Failure::unknown)?;
                let response = self.call(&original.grant, TaskOp::TerminalReportAck, json!({
                    "caller_idempotency_key":key,"report_ref":report,"disposition":disposition,"reason":reason,
                })).map_err(Failure::unknown)?;
                require_ack(&response, &key, report, disposition).map_err(Failure::unknown)?;
                *original
                    .ack
                    .lock()
                    .map_err(|_| Failure::unknown(UNAVAILABLE))? = Some(response.clone());
                response
            }
        };
        self.update(|row| row.ack_receipt = Some(response))
            .map_err(Failure::unknown)?;
        let app = &self.owner.app;
        let _ = original.grant.release(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopLlmWorkbenchState>(),
        );
        self.observe_loan(original).map_err(Failure::unknown)?;
        if !self
            .state
            .existing(self.owner, self.key)
            .map_err(Failure::unknown)?
            .loan_receipt
            .as_ref()
            .is_some_and(loan_released)
        {
            return Err(Failure::unknown(
                "resource.content_index.tool_return_unconfirmed",
            ));
        }
        match decision {
            AckDecision::Accepted => {
                self.update(|row| {
                    row.phase = Phase::Settled;
                    row.error_code = None;
                    row.error_detail = None;
                })
                .map_err(Failure::unknown)?;
                Ok(Outcome::Settled)
            }
            AckDecision::FormatInvalid => Ok(Outcome::Correction {
                execution: original.execution.clone(),
                detail: activity.error_detail.unwrap_or_default(),
            }),
            AckDecision::Incomplete | AckDecision::TargetChanged => Err(Failure {
                phase: Phase::Failed,
                code: if decision == AckDecision::Incomplete {
                    TERMINAL_FAILURE
                } else {
                    SOURCE_CHANGED
                },
                detail: activity.error_detail,
            }),
        }
    }

    fn await_attach(&self, loan_id: &str) -> Result<(), &'static str> {
        let (sender, mut receipt) = oneshot::channel();
        {
            let mut runtime = self.state.0.lock().map_err(|_| UNAVAILABLE)?;
            if !runtime.live.contains(&self.owner.root) || runtime.attaching.contains_key(self.key)
            {
                return Err(DENIED);
            }
            runtime.attaching.insert(
                self.key.to_owned(),
                Attach {
                    root: self.owner.root.clone(),
                    epoch: self.owner.scope.epoch.clone(),
                    loan_id: loan_id.to_owned(),
                    receipt: sender,
                },
            );
        }
        let deadline = Instant::now() + ATTACH_INTERVAL * ATTACH_PULSES as u32;
        let mut next_pulse = Instant::now();
        let result = loop {
            match receipt.try_recv() {
                Ok(true) => break Ok(()),
                Ok(false) | Err(oneshot::error::TryRecvError::Closed) => break Err(ATTACH_MISSING),
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
            if let Err(code) = self.owner.check() {
                break Err(code);
            }
            let now = Instant::now();
            if now >= deadline {
                break Err(ATTACH_MISSING);
            }
            if now >= next_pulse {
                let _ = self
                    .owner
                    .app
                    .emit_to("main", ATTACH_EVENT, json!({"run_ref":self.key}));
                next_pulse = now + ATTACH_INTERVAL;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        self.state
            .0
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .attaching
            .remove(self.key);
        result
    }

    fn call(
        &self,
        grant: &AuthorizedModuleWorkbenchScope,
        op: TaskOp,
        request: Value,
    ) -> Result<Value, &'static str> {
        let app = &self.owner.app;
        grant.task_request(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopLlmWorkbenchState>(),
            op,
            ipc::fresh_trace()?,
            request,
        )
    }

    fn wait_original(
        &self,
        grant: &AuthorizedModuleWorkbenchScope,
        execution: &str,
    ) -> Result<Value, &'static str> {
        let mut terminal = None;
        let mut unavailable = 0;
        loop {
            self.owner.check()?;
            if let Some(disposition) = terminal.as_deref() {
                match self.call(
                    grant,
                    TaskOp::TerminalReportPull,
                    json!({"execution_ref":execution,"limit":1}),
                ) {
                    Ok(value) => {
                        if let Some(report) =
                            terminal_report(value, execution, self.key, disposition)?
                        {
                            return Ok(report);
                        }
                        unavailable += 1;
                    }
                    Err(_) => unavailable += 1,
                }
            } else {
                match self.call(grant, TaskOp::Get, json!({"execution_ref":execution})) {
                    Ok(value) => {
                        terminal = task_state(&value, execution)?.map(str::to_owned);
                        unavailable = 0;
                        if terminal.is_some() {
                            continue;
                        }
                    }
                    Err(_) => unavailable += 1,
                }
            }
            if unavailable >= MAX_OBSERVATION_ERRORS {
                return Err(REPORT_UNCONFIRMED);
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    fn check_original(
        &self,
        grant: &AuthorizedModuleWorkbenchScope,
        execution: &str,
    ) -> Result<Value, &'static str> {
        check_original_once(self.key, execution, |op, request| {
            self.call(grant, op, request)
        })
    }

    fn observe_loan(&self, original: &OriginalTask) -> Result<(), &'static str> {
        let observe = || original.read_loan(self.key);
        let mut state = observe();
        for _ in 0..3 {
            if !state.as_ref().is_ok_and(|loan| !loan_released(loan)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            state = observe();
        }
        let state = state.unwrap_or_else(|code| json!({"phase":"unconfirmed","error_code":code}));
        self.update(|row| {
            if !row.loan_receipt.as_ref().is_some_and(loan_released) {
                row.loan_receipt = Some(state);
            }
        })
    }

    fn verify_received(&self, execution: &str, received: &[String]) -> Result<(), &'static str> {
        let operation = self
            .owner
            .manager
            .begin_fenced_operation(&self.owner.fence)
            .map_err(|_| BUSY)?;
        self.owner
            .manager
            .ensure_operation(&operation)
            .map_err(|_| DENIED)?;
        let views = self.plan.current_views(self.owner)?;
        if received == self.plan.rows.as_slice()
            && delivery::received_rows(&views, &self.plan.rows, execution)?
        {
            Ok(())
        } else {
            Err("resource.content_index.delivery_unconfirmed")
        }
    }

    fn persist(
        &self,
        execution: &str,
        rows: Vec<delivery::RowTable>,
    ) -> Result<Vec<String>, Failure> {
        let op = self
            .owner
            .manager
            .begin_fenced_operation(&self.owner.fence)
            .map_err(|_| Failure::unknown(BUSY))?;
        self.owner
            .manager
            .ensure_operation(&op)
            .map_err(|_| Failure::unknown(DENIED))?;
        let views = self.plan.current_views(self.owner).map_err(|code| {
            if matches!(code, SOURCE_CHANGED | STRUCTURE_RUNNING | INVALID) {
                Failure::failed(code)
            } else {
                Failure::unknown(code)
            }
        })?;
        if delivery::received_rows(&views, &self.plan.rows, execution).map_err(Failure::unknown)? {
            return Ok(self.plan.rows.clone());
        }
        self.plan.require_frozen(&views).map_err(Failure::failed)?;
        let table = catalogue().map_err(Failure::unknown)?;
        let current = {
            let _runtime = self
                .state
                .0
                .lock()
                .map_err(|_| Failure::unknown(UNAVAILABLE))?;
            IndexSettings::load(&self.owner.root, &table).map_err(Failure::unknown)?
        };
        let store = self.owner.content_store();
        delivery::TargetDelivery {
            store: &store,
            path: Path::new(&self.plan.entry.credential_absolute_path),
            resource: self.plan.entry.resource_id,
            revision: self.plan.entry.credential_revision,
            execution,
            items: &self.plan.rows,
            review_refs: &self.plan.review_refs,
            task_wiki: &self.plan.wiki,
            web_available: self.plan.web,
        }
        .persist(rows, &table, &current.wiki)
        .map_err(Failure::unknown)
    }
}

fn check_original_once(
    run: &str,
    execution: &str,
    mut call: impl FnMut(TaskOp, Value) -> Result<Value, &'static str>,
) -> Result<Value, &'static str> {
    let state = call(TaskOp::Get, json!({"execution_ref":execution}))?;
    let disposition = task_state(&state, execution)?.ok_or(ORIGINAL_ACTIVE)?;
    let value = call(
        TaskOp::TerminalReportPull,
        json!({"execution_ref":execution,"limit":1}),
    )?;
    terminal_report(value, execution, run, disposition)?.ok_or(REPORT_UNCONFIRMED)
}

fn admission<'a>(
    attempt: &'a ModuleTaskDispatchAttempt,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    let request = &attempt.canonical_request;
    let value = attempt.result.as_ref().map_err(|error| *error)?;
    if request["schema_version"] != "2.0"
        || request["operation"] != "llm.task.submit"
        || request["task_port_ref"] != MODULE_TASK_PORT_REF
        || request["external_task_ref"] != key
        || request["caller_idempotency_key"] != key
        || value["schema_version"] != "2.0"
        || value["operation"] != "llm.task.submit.result"
        || value["task_port_ref"] != MODULE_TASK_PORT_REF
        || value["caller_idempotency_key"] != key
    {
        return Err(BAD_RECEIPT);
    }
    if value["admitted"] == false
        && value.get("execution_ref") == Some(&Value::Null)
        && value["error"].is_object()
    {
        return Ok(None);
    }
    if value["admitted"] != true
        || value["disposition"] != "admitted"
        || value["lifecycle_state"] != "queued"
        || value.get("error") != Some(&Value::Null)
    {
        return Err(BAD_RECEIPT);
    }
    value["execution_ref"]
        .as_str()
        .filter(|value| task_ref(value))
        .map(Some)
        .ok_or(BAD_RECEIPT)
}

fn task_state<'a>(value: &'a Value, execution: &str) -> Result<Option<&'a str>, &'static str> {
    let task = &value["task"];
    let terminal = task["lifecycle_state"] == "terminal";
    if value["schema_version"] != "2.0"
        || value["operation"] != "llm.task.get.result"
        || value["execution_ref"] != execution
        || value["disposition"] != if terminal { "final" } else { "active" }
        || value.get("error") != Some(&Value::Null)
        || task["execution_ref"] != execution
        || task["task_port_ref"] != MODULE_TASK_PORT_REF
    {
        return Err(BAD_RECEIPT);
    }
    if terminal {
        return task["terminal_disposition"]
            .as_str()
            .filter(|value| matches!(*value, "completed" | "failed" | "blocked" | "cancelled"))
            .map(Some)
            .ok_or(BAD_RECEIPT);
    }
    if !matches!(
        task["lifecycle_state"].as_str(),
        Some("queued" | "active" | "waiting_for_beichen" | "cancelling" | "finalizing")
    ) || task.get("terminal_disposition") != Some(&Value::Null)
    {
        return Err(BAD_RECEIPT);
    }
    Ok(None)
}

fn terminal_report(
    value: Value,
    execution: &str,
    run: &str,
    disposition: &str,
) -> Result<Option<Value>, &'static str> {
    if value["schema_version"] != "2.0"
        || value["operation"] != "llm.task.terminal-report.pull.result"
    {
        return Err(BAD_RECEIPT);
    }
    let mut reports = value["reports"].as_array().ok_or(BAD_RECEIPT)?.iter();
    let Some(report) = reports.next() else {
        return Ok(None);
    };
    if reports.next().is_some()
        || report["schema_version"] != "terminal-report.v1"
        || report["execution_ref"] != execution
        || report["external_task_ref"] != run
        || report["task_port_ref"] != MODULE_TASK_PORT_REF
        || report["terminal_disposition"] != disposition
        || report["finalized_at_unix_ms"].as_u64().is_none()
        || !report["report_ref"]
            .as_str()
            .is_some_and(|value| lower_hex_ref(value, "terminal-report:"))
        || !report["final_record_sha256"]
            .as_str()
            .is_some_and(|value| lower_hex_ref(value, ""))
        || !report["report_sha256"]
            .as_str()
            .is_some_and(|value| lower_hex_ref(value, ""))
        || !report["result_summary"].is_string()
    {
        return Err(BAD_RECEIPT);
    }
    Ok(Some(report.clone()))
}

fn require_ack(
    value: &Value,
    key: &str,
    report: &str,
    disposition: &str,
) -> Result<(), &'static str> {
    if value["schema_version"] != "2.0"
        || value["operation"] != "llm.task.terminal-report.ack.result"
        || value["caller_idempotency_key"] != key
        || value["report_ref"] != report
        || value["disposition"] != disposition
        || value["acknowledged"] != true
        || value["acknowledged_at_unix_ms"].as_u64().is_none()
        || value.get("error") != Some(&Value::Null)
    {
        return Err(BAD_RECEIPT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rechecking_the_original_reads_only_its_get_and_report() {
        let key = format!("{RUN_PREFIX}{}", "a".repeat(64));
        let execution = format!("task:{}", "b".repeat(64));
        for active in [true, false] {
            let mut calls = Vec::new();
            let found = check_original_once(&key, &execution, |op, input: Value| {
                calls.push(op);
                assert_eq!(input["execution_ref"], execution);
                match op {
                    TaskOp::Get => Ok(json!({
                        "schema_version":"2.0","operation":"llm.task.get.result","execution_ref":execution,
                        "disposition":if active {"active"} else {"final"},"error":null,"task":{
                            "execution_ref":execution,"task_port_ref":MODULE_TASK_PORT_REF,
                            "lifecycle_state":if active {"active"} else {"terminal"},
                            "terminal_disposition":if active {None} else {Some("completed")},
                        },
                    })),
                    TaskOp::TerminalReportPull => Ok(json!({
                        "schema_version":"2.0","operation":"llm.task.terminal-report.pull.result","reports":[{
                            "schema_version":"terminal-report.v1","execution_ref":execution,"external_task_ref":key,
                            "task_port_ref":MODULE_TASK_PORT_REF,"terminal_disposition":"completed","finalized_at_unix_ms":25,
                            "report_ref":format!("terminal-report:{}", "c".repeat(64)),
                            "final_record_sha256":"d".repeat(64),"report_sha256":"e".repeat(64),"result_summary":"{}",
                        }],
                    })),
                    _ => panic!("Reconciliation must not submit, list, or guess another task."),
                }
            });
            if active {
                assert_eq!(found, Err(ORIGINAL_ACTIVE));
                assert_eq!(calls, [TaskOp::Get]);
            } else {
                assert_eq!(found.unwrap()["execution_ref"], execution);
                assert_eq!(calls, [TaskOp::Get, TaskOp::TerminalReportPull]);
            }
        }
    }

    #[test]
    fn only_original_submit_creates_a_visible_task() {
        let key = format!("{RUN_PREFIX}{}", "a".repeat(64));
        let execution = format!("task:{}", "b".repeat(64));
        let mut attempt = ModuleTaskDispatchAttempt {
            canonical_request: json!({"schema_version":"2.0","operation":"llm.task.submit",
                "task_port_ref":MODULE_TASK_PORT_REF,"external_task_ref":key,"caller_idempotency_key":key}),
            result: Ok(
                json!({"schema_version":"2.0","operation":"llm.task.submit.result","task_port_ref":MODULE_TASK_PORT_REF,
                "caller_idempotency_key":key,"admitted":true,"disposition":"admitted","lifecycle_state":"queued",
                "error":null,"execution_ref":execution}),
            ),
        };
        assert_eq!(admission(&attempt, &key), Ok(Some(execution.as_str())));
        assert_eq!(admission(&attempt, "unrelated"), Err(BAD_RECEIPT));
        let value = attempt.result.as_mut().unwrap();
        value["admitted"] = json!(false);
        value["disposition"] = json!("agent_name_pool_exhausted");
        value["error"] = json!({"code":"agent_name_pool_exhausted"});
        assert_eq!(admission(&attempt, &key), Err(BAD_RECEIPT));
        attempt.result.as_mut().unwrap()["execution_ref"] = Value::Null;
        assert_eq!(admission(&attempt, &key), Ok(None));
        attempt.result = Err("llm.workbench.private_tool.outcome_unknown");
        assert_eq!(
            admission(&attempt, &key),
            Err("llm.workbench.private_tool.outcome_unknown")
        );
    }

    #[test]
    fn report_and_ack_require_original_execution_run_and_receipt_identifiers() {
        let key = format!("{RUN_PREFIX}{}", "a".repeat(64));
        let execution = format!("task:{}", "b".repeat(64));
        let report_ref = format!("terminal-report:{}", "c".repeat(64));
        let mut state = json!({"schema_version":"2.0","operation":"llm.task.get.result","execution_ref":execution,
            "disposition":"active","error":null,"task":{"execution_ref":execution,
                "task_port_ref":MODULE_TASK_PORT_REF,"lifecycle_state":"active","terminal_disposition":null}});
        assert_eq!(task_state(&state, &execution), Ok(None));
        state["task"]["lifecycle_state"] = json!("terminal");
        state["task"]["terminal_disposition"] = json!("completed");
        state["disposition"] = json!("final");
        assert_eq!(task_state(&state, &execution), Ok(Some("completed")));
        assert_eq!(task_state(&state, "different-execution"), Err(BAD_RECEIPT));

        let mut pull = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.pull.result","reports":[{
            "schema_version":"terminal-report.v1","execution_ref":execution,"external_task_ref":key,"task_port_ref":MODULE_TASK_PORT_REF,
            "report_ref":report_ref,"terminal_disposition":"completed","finalized_at_unix_ms":10,"final_record_sha256":"d".repeat(64),
            "report_sha256":"e".repeat(64),"result_summary":r#"{"rows":[{"row_ref":"r1","values":{}}]}"#
        }]});
        assert_eq!(
            terminal_report(pull.clone(), &execution, &key, "completed")
                .unwrap()
                .unwrap()["report_ref"],
            report_ref
        );
        assert_eq!(
            terminal_report(pull.clone(), &execution, &key, "failed"),
            Err(BAD_RECEIPT)
        );
        pull["reports"][0]["external_task_ref"] = json!("other-task");
        assert_eq!(
            terminal_report(pull, &execution, &key, "completed"),
            Err(BAD_RECEIPT)
        );

        let ack_key = format!("{key}.ack");
        let mut ack = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack.result",
            "caller_idempotency_key":ack_key,"report_ref":report_ref,"disposition":"accepted",
            "acknowledged":true,"acknowledged_at_unix_ms":10,"error":null});
        assert_eq!(require_ack(&ack, &ack_key, &report_ref, "accepted"), Ok(()));
        assert_eq!(
            require_ack(&ack, &ack_key, &report_ref, "dropped"),
            Err(BAD_RECEIPT)
        );
        ack["acknowledged"] = json!(false);
        assert_eq!(
            require_ack(&ack, &ack_key, &report_ref, "accepted"),
            Err(BAD_RECEIPT)
        );
    }
}
