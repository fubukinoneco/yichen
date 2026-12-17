//! Local Resource owner for package-level information index and human review.
//! A view can observe this owner; it is not responsible for running the Task.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tauri::{Manager, Webview};
use tokio::sync::oneshot;
use yichen_contracts::ResourceManagerResourceInfo;
use yichen_resource::content_catalogue::{catalogue, task_ref};
use yichen_resource::content_index::{ContentIndexError, ContentIndexStore, ContentIndexView};
use yichen_resource::{PostgresResourceIdentityStore, refresh_manager_known_resource};

use super::{
    DesktopResourceManagerState, ResourceManagerEpochFence, authenticated_resource_store,
    next_catalog_scope,
};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::mode::DesktopModeState;

mod delivery;
mod run;
mod settings;
mod worksheet;

const INVALID: &str = "resource.content_index.target_invalid";
const DENIED: &str = "resource.content_index.owner_scope_denied";
const UNAVAILABLE: &str = "resource.content_index.task_unavailable";
const BAD_RECEIPT: &str = "resource.content_index.receipt_mismatch";
const BUSY: &str = "resource.content_index.in_flight";
const JOURNAL: &str = "task-receipts.json";
const MAX_HISTORY: usize = 384;
const MAX_TARGETS: usize = 512;

#[derive(Default, Clone)]
pub(crate) struct DesktopResourceContentState(Arc<Mutex<Runtime>>);

#[derive(Default)]
struct Runtime {
    live: BTreeSet<PathBuf>,
    attaching: BTreeMap<String, Attach>,
    recoverable: BTreeMap<PathBuf, BTreeMap<String, Arc<run::OriginalTask>>>,
}

struct Attach {
    root: PathBuf,
    epoch: String,
    loan_id: String,
    receipt: oneshot::Sender<bool>,
}

#[derive(Clone)]
struct LocalOwner {
    app: tauri::AppHandle,
    scope: AuthenticatedInterconnectScope,
    manager: DesktopResourceManagerState,
    fence: ResourceManagerEpochFence,
    identities: Arc<PostgresResourceIdentityStore>,
    root: PathBuf,
}

impl LocalOwner {
    fn check(&self) -> Result<(), &'static str> {
        self.app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(&self.scope)?;
        if !self
            .app
            .state::<DesktopModeState>()
            .personal_beichen_available()?
        {
            return Err(DENIED);
        }
        settings::verify_root(&self.root)?;
        self.manager
            .ensure_epoch_fence(&self.fence)
            .map_err(|_| DENIED)
    }

    fn person(&self) -> &str {
        &self.scope.native.owner_person_id
    }

    fn catalog(&self) -> Result<yichen_resource::ResourceManagerCatalogRecord, &'static str> {
        self.identities
            .load_catalog(self.person())
            .map_err(|_| UNAVAILABLE)?
            .ok_or(UNAVAILABLE)
    }

    fn entry(
        &self,
        id: &str,
        resource: Option<u64>,
    ) -> Result<ResourceManagerResourceInfo, &'static str> {
        let row = self
            .catalog()?
            .resources
            .into_iter()
            .find(|row| row.entry_id == id)
            .ok_or(INVALID)?;
        if resource.is_some_and(|resource| resource != row.resource_id)
            || row.source_issue.is_some()
            || row.resource_id == 0
        {
            return Err(INVALID);
        }
        Ok(row)
    }

    fn content_store(&self) -> ContentIndexStore {
        ContentIndexStore::new(self.root.clone())
    }

    fn web_available(&self) -> bool {
        crate::ipc::fresh_trace()
            .and_then(|trace| {
                self.app
                    .state::<crate::llm_workbench::DesktopLlmWorkbenchState>()
                    .web_management_snapshot(self.person(), trace)
            })
            .is_ok_and(|snapshot| snapshot["availability"] == "available")
    }

    fn publish_catalog_readback(
        &self,
        original: &ResourceManagerResourceInfo,
    ) -> Result<(), &'static str> {
        let now = crate::ipc::unix_time_ms()?;
        let mut catalog = self.catalog()?;
        let row = catalog
            .resources
            .iter_mut()
            .find(|row| {
                row.entry_id == original.entry_id
                    && row.resource_id == original.resource_id
                    && row.credential_absolute_path == original.credential_absolute_path
            })
            .ok_or(INVALID)?;
        let updated = refresh_manager_known_resource(row, now)
            .map_err(|_| UNAVAILABLE)?
            .ok_or(INVALID)?;
        if updated.source_issue.is_some() {
            return Err(INVALID);
        }
        if updated != *row {
            *row = updated;
            self.check()?;
            let scope = next_catalog_scope(Some(&catalog), now).map_err(|_| UNAVAILABLE)?;
            self.identities
                .save_catalog_calibration(
                    self.person(),
                    catalog.scope.generation,
                    &scope,
                    &catalog.resources,
                    &[],
                    now,
                )
                .map_err(|_| UNAVAILABLE)?;
        }
        Ok(())
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Queued,
    Activating,
    Submitting,
    Admitted,
    Settling,
    Settled,
    Failed,
    Refused,
    DispatchBlocked,
    NotDispatched,
    Unconfirmed,
    HistoricalUnconfirmed,
}

impl Phase {
    fn holds_package(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Activating
                | Self::Submitting
                | Self::Admitted
                | Self::Settling
                | Self::Unconfirmed
        )
    }

    fn observed(self, live: bool, original: bool) -> Self {
        match (self, live, original) {
            (Self::Queued | Self::Activating, false, _) => Self::NotDispatched,
            (Self::Submitting | Self::Admitted | Self::Settling, false, true) => Self::Unconfirmed,
            (Self::Submitting | Self::Admitted | Self::Settling, false, false)
            | (Self::Unconfirmed, _, false) => Self::HistoricalUnconfirmed,
            (phase, _, _) => phase,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AckDecision {
    Accepted,
    Incomplete,
    FormatInvalid,
    TargetChanged,
}

#[derive(Clone, Deserialize, Serialize)]
struct Activity {
    kind: String,
    run_ref: String,
    entry_id: String,
    resource_id: u64,
    item_ids: Vec<String>,
    phase: Phase,
    execution_ref: Option<String>,
    previous_execution_ref: Option<String>,
    next_execution_ref: Option<String>,
    error_code: Option<String>,
    error_detail: Option<String>,
    terminal_disposition: Option<String>,
    report_ref: Option<String>,
    #[serde(default)]
    report_sha256: Option<String>,
    final_record_sha256: Option<String>,
    submit_receipt: Option<Value>,
    loan_receipt: Option<Value>,
    received_item_ids: Vec<String>,
    ack_receipt: Option<Value>,
    #[serde(default)]
    decision: Option<AckDecision>,
    #[serde(default)]
    fresh_attempt_acknowledged: bool,
}

impl Activity {
    fn new(
        run_ref: String,
        entry: &ResourceManagerResourceInfo,
        items: Vec<String>,
        previous: Option<String>,
    ) -> Self {
        Self {
            kind: "content".into(),
            run_ref,
            entry_id: entry.entry_id.clone(),
            resource_id: entry.resource_id,
            item_ids: items,
            phase: Phase::Queued,
            execution_ref: None,
            previous_execution_ref: previous,
            next_execution_ref: None,
            error_code: None,
            error_detail: None,
            terminal_disposition: None,
            report_ref: None,
            report_sha256: None,
            final_record_sha256: None,
            submit_receipt: None,
            loan_receipt: None,
            received_item_ids: Vec::new(),
            ack_receipt: None,
            decision: None,
            fresh_attempt_acknowledged: false,
        }
    }

    fn public(&self) -> Value {
        json!({"kind":self.kind,"run_ref":self.run_ref,"entry_id":self.entry_id,"resource_id":self.resource_id,
            "item_ids":self.item_ids,"phase":self.phase,"execution_ref":self.execution_ref,
            "previous_execution_ref":self.previous_execution_ref,"next_execution_ref":self.next_execution_ref,
            "error_code":self.error_code,"error_detail":self.error_detail,"terminal_disposition":self.terminal_disposition,
            "report_ref":self.report_ref,"final_record_sha256":self.final_record_sha256,
            "received_item_ids":self.received_item_ids,
            "can_reconcile": self.phase == Phase::Unconfirmed,
            "fresh_attempt_acknowledged": self.fresh_attempt_acknowledged,
            "tool_loan_released":self.loan_receipt.as_ref().is_some_and(|loan| loan["phase"] == "released" && loan["root_observed"] == true),
            "acknowledged":self.ack_receipt.as_ref().is_some_and(|ack| ack["acknowledged"] == true)})
    }
}

fn load_activity(root: &Path) -> Result<Vec<Activity>, &'static str> {
    Ok(settings::load(root, JOURNAL)?.unwrap_or_default())
}

fn read_activity(root: &Path, runtime: &Runtime) -> Result<Vec<Activity>, &'static str> {
    let mut history = load_activity(root)?;
    let live = runtime.live.contains(root);
    let recoverable = runtime.recoverable.get(root);
    for row in &mut history {
        let original = recoverable
            .and_then(|rows| rows.get(&row.run_ref))
            .is_some_and(|original| {
                row.execution_ref.as_deref() == Some(original.execution()) && original.is_current()
            });
        row.observe(live, original);
    }
    Ok(history)
}

impl Activity {
    fn observe(&mut self, live: bool, original: bool) {
        let phase = self.phase.observed(live, original);
        if phase != self.phase {
            self.phase = phase;
            if self.error_code.is_none() {
                self.error_code = Some("resource.content_index.task_owner_interrupted".into());
            }
        }
    }
}

impl Runtime {
    fn prune_originals(&mut self, root: &Path) {
        if let Some(rows) = self.recoverable.get_mut(root) {
            rows.retain(|_, original| original.is_current());
        }
    }
}

/* Queue and reconciliation writers use the durable phase, not its reader projection. */
impl DesktopResourceContentState {
    fn existing(&self, owner: &LocalOwner, run_ref: &str) -> Result<Activity, &'static str> {
        let _runtime = self.0.lock().map_err(|_| UNAVAILABLE)?;
        load_activity(&owner.root)?
            .into_iter()
            .find(|row| row.run_ref == run_ref)
            .ok_or(INVALID)
    }
}

impl DesktopResourceContentState {
    fn update(
        &self,
        owner: &LocalOwner,
        run_ref: &str,
        f: impl FnOnce(&mut Activity),
    ) -> Result<(), &'static str> {
        let runtime = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if !runtime.live.contains(&owner.root) {
            return Err(UNAVAILABLE);
        }
        let mut rows = load_activity(&owner.root)?;
        let row = rows
            .iter_mut()
            .find(|row| row.run_ref == run_ref)
            .ok_or(UNAVAILABLE)?;
        f(row);
        settings::save(&owner.root, JOURNAL, &rows)
    }
}

fn reserve_history(history: &mut Vec<Activity>, added: usize) -> Result<(), &'static str> {
    while history.len() + added > MAX_HISTORY {
        let index = history
            .iter()
            .position(|row| {
                !row.phase.holds_package()
                    && (row.phase != Phase::HistoricalUnconfirmed || row.fresh_attempt_acknowledged)
            })
            .ok_or(BUSY)?;
        history.remove(index);
    }
    Ok(())
}

fn ensure_no_package_hold(
    history: &[Activity],
    entry: &ResourceManagerResourceInfo,
) -> Result<(), &'static str> {
    if history.iter().any(|row| {
        row.entry_id == entry.entry_id
            && row.resource_id == entry.resource_id
            && row.phase.holds_package()
    }) {
        return Err(BUSY);
    }
    Ok(())
}

fn ensure_fresh_attempt(
    history: &[Activity],
    entry: &ResourceManagerResourceInfo,
) -> Result<(), &'static str> {
    ensure_no_package_hold(history, entry)?;
    if history.iter().any(|row| {
        row.entry_id == entry.entry_id
            && row.resource_id == entry.resource_id
            && row.phase == Phase::HistoricalUnconfirmed
            && !row.fresh_attempt_acknowledged
    }) {
        return Err("resource.content_index.historical_confirmation_required");
    }
    Ok(())
}

/// Called under the Resource manager's operation fence before starting
/// structure work. Old candidates themselves are not active tasks.
pub(super) fn held_packages(
    app: &tauri::AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> Result<BTreeSet<(String, u64)>, &'static str> {
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    let state = app.state::<DesktopResourceContentState>();
    let root = scope
        .profile
        .paths()
        .personal_workspace_directory()
        .join("resource-content");
    let runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
    Ok(read_activity(&root, &runtime)?
        .into_iter()
        .filter(|row| row.phase.holds_package())
        .map(|row| (row.entry_id, row.resource_id))
        .collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContentCommand {
    command: String,
    args: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageArgs {
    entry_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemArgs {
    entry_id: String,
    resource_id: u64,
    item_id: String,
    execution_ref: Option<String>,
    relative_ref: Option<String>,
    edits: Option<delivery::Cells>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selector {
    entry_id: String,
    resource_id: u64,
    item_id: String,
    force: Option<bool>,
    execution_ref: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupArgs {
    targets: Vec<Selector>,
    force: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptArgs {
    entry_id: String,
    resource_id: u64,
    item_id: Option<String>,
    text: Option<String>,
    expected_text: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreferenceArgs {
    expected_revision: u64,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WikiArgs {
    expected_revision: u64,
    sites: Vec<settings::WikiSite>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachArgs {
    run_ref: String,
    loan_id: Option<String>,
    attached: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconcileArgs {
    run_ref: String,
    execution_ref: String,
    entry_id: String,
    resource_id: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryArgs {
    run_ref: String,
    entry_id: String,
    resource_id: u64,
    confirm_original_outcome_unknown: bool,
}

fn args<T: DeserializeOwned>(value: Value) -> Result<T, &'static str> {
    serde_json::from_value(value).map_err(|_| INVALID)
}

fn require_window(caller: &Webview) -> Result<(), &'static str> {
    crate::standard_tasks::require_local_owner_webview(caller, DENIED).map_err(|_| DENIED)
}

#[tauri::command]
pub(crate) async fn resource_manager_content_command(
    caller: Webview,
    request: ContentCommand,
) -> Result<Value, &'static str> {
    require_window(&caller)?;
    let app = caller.app_handle().clone();
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    if !app
        .state::<DesktopModeState>()
        .personal_beichen_available()?
    {
        return Err(DENIED);
    }
    let manager = app.state::<DesktopResourceManagerState>().inner().clone();
    let person = scope.native.owner_person_id.clone();
    manager.bind_authenticated_resource_workspace(&person, &scope.native.personal_workspace_id)?;
    let fence = manager
        .capture_epoch_fence(person.clone())
        .map_err(|_| DENIED)?;
    let identities = authenticated_resource_store(&app, &person).await?;
    let root = scope
        .profile
        .paths()
        .personal_workspace_directory()
        .join("resource-content");
    let owner = LocalOwner {
        app,
        scope,
        manager,
        fence,
        identities,
        root,
    };
    let state = owner
        .app
        .state::<DesktopResourceContentState>()
        .inner()
        .clone();
    tauri::async_runtime::spawn_blocking(move || {
        require_window(&caller)?;
        owner.check()?;
        let response = dispatch_content(&owner, &state, request);
        owner.check()?;
        response
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

fn dispatch_content(
    owner: &LocalOwner,
    state: &DesktopResourceContentState,
    request: ContentCommand,
) -> Result<Value, &'static str> {
    let ContentCommand {
        command,
        args: input,
    } = request;
    let command = command.as_str();
    match command {
        "attach_read" | "attach_complete" => {
            let request: AttachArgs = args(input)?;
            let mut runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
            let attach = runtime
                .attaching
                .get(&request.run_ref)
                .filter(|attach| attach.root == owner.root && attach.epoch == owner.scope.epoch)
                .ok_or(DENIED)?;
            if command == "attach_read" {
                if request.loan_id.is_some() || request.attached.is_some() {
                    return Err(INVALID);
                }
                return Ok(json!({"loan_id":attach.loan_id}));
            }
            let attached = request.attached.ok_or(INVALID)?;
            if request.loan_id.as_deref() != Some(attach.loan_id.as_str()) {
                return Err(DENIED);
            }
            let attach = runtime.attaching.remove(&request.run_ref).ok_or(DENIED)?;
            attach.receipt.send(attached).map_err(|_| UNAVAILABLE)?;
            Ok(json!({"confirmed":true}))
        }
        "definition" => {
            let _: Empty = args(input)?;
            Ok(catalogue()?.definition())
        }
        "activities" => {
            let _: Empty = args(input)?;
            let runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
            Ok(json!(
                read_activity(&owner.root, &runtime)?
                    .iter()
                    .map(Activity::public)
                    .collect::<Vec<_>>()
            ))
        }
        "reconcile" => run::reconcile(owner, state, args(input)?),
        "acknowledge_history" => {
            let request: HistoryArgs = args(input)?;
            if !request.confirm_original_outcome_unknown {
                return Err(INVALID);
            }
            let mut runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
            runtime.prune_originals(&owner.root);
            let observed = read_activity(&owner.root, &runtime)?;
            let row = observed
                .iter()
                .find(|row| {
                    row.run_ref == request.run_ref
                        && row.entry_id == request.entry_id
                        && row.resource_id == request.resource_id
                        && row.phase == Phase::HistoricalUnconfirmed
                })
                .ok_or(INVALID)?;
            let mut history = load_activity(&owner.root)?;
            let target = history
                .iter_mut()
                .find(|row| row.run_ref == request.run_ref)
                .ok_or(INVALID)?;
            *target = row.clone();
            target.fresh_attempt_acknowledged = true;
            let response = target.public();
            owner.check()?;
            settings::save(&owner.root, JOURNAL, &history)?;
            Ok(response)
        }
        "settings" | "information_preference_save" | "wiki_allowlist_save" => {
            let table = catalogue()?;
            let web = owner.web_available();
            let runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
            let mut stored = settings::IndexSettings::load(&owner.root, &table)?;
            match command {
                "settings" => {
                    let _: Empty = args(input)?;
                }
                "information_preference_save" => {
                    let request: PreferenceArgs = args(input)?;
                    owner.check()?;
                    stored.save_preference(&owner.root, request.expected_revision, request.text)?;
                }
                _ => {
                    let request: WikiArgs = args(input)?;
                    owner.check()?;
                    stored.save_wiki(&owner.root, request.expected_revision, request.sites)?;
                }
            }
            drop(runtime);
            let scheme = owner
                .manager
                .load_index_scheme(owner.person(), crate::ipc::unix_time_ms()?)
                .map_err(|_| UNAVAILABLE)?;
            let structure = crate::resource_stage1_direct_runtime::structure_prompt_preview(
                &scheme.stage1_direct_prompt_catalog,
            )
            .map_err(|_| UNAVAILABLE)?;
            stored.snapshot(&table, web, structure)
        }
        "extra_prompt" | "extra_prompt_save" => {
            let request: PromptArgs = args(input)?;
            let entry = owner.entry(&request.entry_id, Some(request.resource_id))?;
            if let Some(item) = &request.item_id {
                require_item(&entry, item)?;
                owner
                    .content_store()
                    .load(
                        Path::new(&entry.credential_absolute_path),
                        entry.resource_id,
                        item,
                    )
                    .map_err(ContentIndexError::code)?;
            }
            let _runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
            owner.check()?;
            let mut stored = settings::ExtraPrompts::load(&owner.root)?;
            let text = if command == "extra_prompt_save" {
                stored.put(
                    &owner.root,
                    &entry.entry_id,
                    entry.resource_id,
                    request.item_id.as_deref(),
                    request.text.ok_or(INVALID)?,
                    request.expected_text.as_deref(),
                )?
            } else {
                if request.text.is_some() || request.expected_text.is_some() {
                    return Err(INVALID);
                }
                stored
                    .get(
                        &entry.entry_id,
                        entry.resource_id,
                        request.item_id.as_deref(),
                    )
                    .to_owned()
            };
            Ok(json!({"text":text}))
        }
        "package" | "refresh_package" => {
            let request: PackageArgs = args(input)?;
            let entry = owner.entry(&request.entry_id, None)?;
            let path = Path::new(&entry.credential_absolute_path);
            let store = owner.content_store();
            let views = if command == "package" {
                store.load_package(path, entry.resource_id)
            } else {
                let operation = owner
                    .manager
                    .begin_fenced_operation(&owner.fence)
                    .map_err(|_| BUSY)?;
                owner
                    .manager
                    .ensure_operation(&operation)
                    .map_err(|_| DENIED)?;
                store.refresh_package(path, entry.resource_id)
            }
            .map_err(ContentIndexError::code)?;
            Ok(json!(
                views
                    .into_iter()
                    .map(|(item, view)| {
                        let view = delivery::public_view(&item, view)?;
                        Ok((item, view))
                    })
                    .collect::<Result<BTreeMap<_, _>, &'static str>>()?
            ))
        }
        "load" | "refresh" | "open" | "approve" | "discard" | "status" => {
            item_content(owner, state, command, args(input)?)
        }
        "start_batch" | "start_mixed_batch" | "reindex_review" => {
            run::enqueue(owner, state, command, args(input)?)
        }
        _ => Err(INVALID),
    }
}

fn require_item(entry: &ResourceManagerResourceInfo, item: &str) -> Result<(), &'static str> {
    if !entry.items.iter().any(|row| row.item_id == item) {
        return Err(INVALID);
    }
    Ok(())
}

fn item_content(
    owner: &LocalOwner,
    state: &DesktopResourceContentState,
    command: &str,
    request: ItemArgs,
) -> Result<Value, &'static str> {
    let entry = owner.entry(&request.entry_id, Some(request.resource_id))?;
    let item = request.item_id.as_str();
    require_item(&entry, item)?;
    let execution = request.execution_ref.as_deref();
    if ((matches!(command, "approve" | "discard" | "status")) != execution.is_some_and(task_ref))
        || (execution.is_some() && !matches!(command, "approve" | "discard" | "status"))
        || ((command == "open") != request.relative_ref.is_some())
        || (command != "approve" && request.edits.is_some())
    {
        return Err(INVALID);
    }
    if command == "status" {
        let runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
        let row = read_activity(&owner.root, &runtime)?
            .into_iter()
            .find(|row| {
                row.execution_ref.as_deref() == execution
                    && row.entry_id == entry.entry_id
                    && row.resource_id == entry.resource_id
                    && row.item_ids.contains(&request.item_id)
            })
            .ok_or(INVALID)?;
        let phase = if row.phase == Phase::Settled {
            json!("completed")
        } else {
            json!(row.phase)
        };
        return Ok(
            json!({"phase":phase,"error_code":row.error_code,"error_detail":row.error_detail,
            "next_execution_ref":row.next_execution_ref,"can_reconcile":row.phase == Phase::Unconfirmed,
            "fresh_attempt_acknowledged":row.fresh_attempt_acknowledged}),
        );
    }
    let path = Path::new(&entry.credential_absolute_path);
    let store = owner.content_store();
    let view = match command {
        "load" => store
            .load(path, entry.resource_id, item)
            .map_err(ContentIndexError::code)?,
        "open" => {
            return Ok(json!(
                store
                    .open(
                        path,
                        entry.resource_id,
                        item,
                        request.relative_ref.as_deref().ok_or(INVALID)?
                    )
                    .map_err(ContentIndexError::code)?
            ));
        }
        "refresh" => {
            let operation = owner
                .manager
                .begin_fenced_operation(&owner.fence)
                .map_err(|_| BUSY)?;
            owner
                .manager
                .ensure_operation(&operation)
                .map_err(|_| DENIED)?;
            store
                .refresh(path, entry.resource_id, item)
                .map_err(ContentIndexError::code)?
        }
        "approve" | "discard" => {
            let operation = owner
                .manager
                .begin_fenced_operation(&owner.fence)
                .map_err(|_| BUSY)?;
            let runtime = state.0.lock().map_err(|_| UNAVAILABLE)?;
            ensure_no_package_hold(&read_activity(&owner.root, &runtime)?, &entry)?;
            owner.check()?;
            owner
                .manager
                .ensure_operation(&operation)
                .map_err(|_| DENIED)?;
            let view = store
                .load(path, entry.resource_id, item)
                .map_err(ContentIndexError::code)?;
            let original = delivery::original_candidate(item, &view, execution.ok_or(INVALID)?)?;
            if command == "approve" {
                let table = catalogue()?;
                delivery::require_classification(&table, &view, request.edits.as_ref())?;
                let view = store
                    .approve(
                        path,
                        entry.resource_id,
                        item,
                        original,
                        request.edits,
                        crate::ipc::unix_time_ms()?,
                    )
                    .map_err(ContentIndexError::code)?;
                owner
                    .publish_catalog_readback(&entry)
                    .map_err(|_| "resource.content_index.published_catalog_refresh_required")?;
                view
            } else {
                store
                    .discard(path, entry.resource_id, item, original)
                    .map_err(ContentIndexError::code)?
            }
        }
        _ => return Err(INVALID),
    };
    project_view(item, view)
}

fn project_view(item: &str, view: ContentIndexView) -> Result<Value, &'static str> {
    Ok(json!(delivery::public_view(item, view)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_live_original_task_blocks_after_interrupted_observation() {
        for phase in [
            Phase::Submitting,
            Phase::Admitted,
            Phase::Settling,
            Phase::Unconfirmed,
        ] {
            assert_eq!(phase.observed(false, true), Phase::Unconfirmed);
            let cold = phase.observed(false, false);
            assert_eq!(cold, Phase::HistoricalUnconfirmed);
            assert!(!cold.holds_package());
        }
        assert_eq!(Phase::Queued.observed(false, false), Phase::NotDispatched);
        assert!(Phase::Unconfirmed.holds_package());
    }
}
