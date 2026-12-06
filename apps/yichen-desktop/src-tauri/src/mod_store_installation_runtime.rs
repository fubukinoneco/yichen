//! Process-local caller for the repository's existing native review owner.
//! Views retain only opaque references; the original Run owns its DB and Task.

use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, TraceContext};

use crate::auth::{
    AuthenticatedInterconnectScope, AuthenticatedNativeIdentityContext, DesktopIdentityState,
};
use crate::component_package_install::{
    DesktopComponentPackageInstallState, RuntimeInstallPreview,
};
use crate::ipc;
use crate::ipc_caller::is_main_renderer;
use crate::mod_store_review_workbench::{ModStoreReviewWorkbenchRun, ReviewGrantRelease, UnsuccessfulReviewFinish};
use crate::postgres::DesktopPostgresState;
use crate::private_tool_runtime::PrivateToolLoanRegistration;

#[path = "mod_store_installation_commands.rs"]
mod installation_commands;
pub(crate) use installation_commands::distribution;
pub(crate) use installation_commands::{
    __cmd__mod_store_owned_archive_import_zip, __tauri_command_name_mod_store_owned_archive_import_zip, mod_store_owned_archive_import_zip,
    RepositoryPluginCandidate, capture_plugin_archive, commit_plugin_archive, read_plugin_archive_receipt,
    __cmd__mod_store_runtime_activate_confirmed, __cmd__mod_store_runtime_confirm_local,
    __cmd__mod_store_runtime_import_zip, __cmd__mod_store_runtime_review_material,
    __cmd__mod_store_runtime_saved_reviews, __cmd__mod_store_runtime_preview_conversation_plugin,
    __tauri_command_name_mod_store_runtime_activate_confirmed,
    __tauri_command_name_mod_store_runtime_confirm_local,
    __tauri_command_name_mod_store_runtime_import_zip,
    __tauri_command_name_mod_store_runtime_review_material,
    __tauri_command_name_mod_store_runtime_saved_reviews, mod_store_runtime_activate_confirmed,
    __tauri_command_name_mod_store_runtime_preview_conversation_plugin,
    mod_store_runtime_confirm_local, mod_store_runtime_import_zip,
    mod_store_runtime_review_material, mod_store_runtime_saved_reviews, mod_store_runtime_preview_conversation_plugin,
};

const INVALID: &str = "mod_store.runtime_review_command_invalid";
const DENIED: &str = "mod_store.runtime_review_scope_mismatch";
const UNAVAILABLE: &str = "mod_store.runtime_review_unavailable";
const NOT_FOUND: &str = "mod_store.runtime_review_run_not_found";
const CAPTURE_COMMAND: &str = "mod_store.runtime_review.capture";
const LIST_COMMAND: &str = "mod_store.runtime_review.list";
const PREPARE_COMMAND: &str = "mod_store.runtime_review.prepare";
const SUBMIT_COMMAND: &str = "mod_store.runtime_review.submit";
const GET_COMMAND: &str = "mod_store.runtime_review.get";
const PERSIST_COMMAND: &str = "mod_store.runtime_review.persist";
const RELEASE_COMMAND: &str = "mod_store.runtime_review.release_unsubmitted";
const FINISH_UNSUCCESSFUL_COMMAND: &str = "mod_store.runtime_review.finish_unsuccessful";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreReviewCaptureCommand {
    contract_version: u16,
    pending_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreReviewRunCommand {
    contract_version: u16,
    run_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreReviewListCommand {
    contract_version: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ModStoreReviewRunView {
    run_ref: String,
    pending_id: String,
}

#[derive(Serialize)]
pub(crate) struct ModStoreReviewPersistResult {
    run_ref: String,
    pending_id: String,
    preview: Option<RuntimeInstallPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archive: Option<yichen_mod_store::OwnedArchiveBinding>,
    #[serde(flatten)]
    release: ReviewGrantRelease,
}

#[derive(Serialize)]
pub(crate) struct ModStoreReviewUnsuccessfulFinishResult {
    run_ref: String,
    pending_id: String,
    #[serde(flatten)]
    finish: UnsuccessfulReviewFinish,
}

#[derive(Clone, PartialEq, Eq)]
struct OriginalReviewCaller {
    epoch: String,
    native: AuthenticatedNativeIdentityContext,
    identity_public_key: String,
    device_public_key: String,
    workspace_database_key: String,
}

impl From<&AuthenticatedInterconnectScope> for OriginalReviewCaller {
    fn from(scope: &AuthenticatedInterconnectScope) -> Self {
        Self {
            epoch: scope.epoch.clone(),
            native: scope.native.clone(),
            identity_public_key: scope.identity_public_key.clone(),
            device_public_key: scope.device_public_key.clone(),
            workspace_database_key: scope.profile.workspace_database_key().to_owned(),
        }
    }
}

struct CapturedReview<R> {
    run_ref: String,
    run: R,
}

struct RetainedReview<R> {
    caller: OriginalReviewCaller,
    pending_id: String,
    captured: OnceLock<Result<Arc<CapturedReview<R>>, &'static str>>,
}

impl<R> RetainedReview<R> {
    fn original(&self) -> Result<Arc<CapturedReview<R>>, &'static str> {
        self.captured.get().ok_or(UNAVAILABLE)?.clone()
    }

    fn view(&self) -> Result<ModStoreReviewRunView, &'static str> {
        Ok(ModStoreReviewRunView {
            run_ref: self.original()?.run_ref.clone(),
            pending_id: self.pending_id.clone(),
        })
    }
}

/// Only native ownership and original capture results are indexed here. This
/// container stores no Task lifecycle, provider route, timer or replay request.
struct ReviewRegistry<R> {
    retained: Mutex<Vec<Arc<RetainedReview<R>>>>,
}

impl<R> Default for ReviewRegistry<R> {
    fn default() -> Self {
        Self {
            retained: Mutex::new(Vec::new()),
        }
    }
}

impl<R> ReviewRegistry<R> {
    fn capture(
        &self,
        caller: &OriginalReviewCaller,
        pending_id: &str,
        capture: impl FnOnce() -> Result<(String, R), &'static str>,
    ) -> Result<Arc<RetainedReview<R>>, &'static str> {
        let retained = {
            let mut entries = self.retained.lock().map_err(|_| UNAVAILABLE)?;
            match entries
                .iter()
                .find(|entry| entry.caller == *caller && entry.pending_id == pending_id)
            {
                Some(entry) => Arc::clone(entry),
                None => {
                    let entry = Arc::new(RetainedReview {
                        caller: caller.clone(),
                        pending_id: pending_id.to_owned(),
                        captured: OnceLock::new(),
                    });
                    entries.push(Arc::clone(&entry));
                    entry
                }
            }
        };
        // The per-pending cell serializes capture without holding the map lock:
        // a second pending package can still capture or resolve independently.
        let result = retained.captured.get_or_init(|| {
            capture().map(|(run_ref, run)| Arc::new(CapturedReview { run_ref, run }))
        });
        if let Err(error) = result {
            // Run::capture has not prepared/submitted anything on this path.
            // A later explicit capture may try again, never an automatic retry.
            let _ = self.remove(&retained);
            return Err(*error);
        }
        Ok(retained)
    }

    fn resolve(
        &self,
        caller: &OriginalReviewCaller,
        run_ref: &str,
    ) -> Result<Arc<RetainedReview<R>>, &'static str> {
        let entries = self.retained.lock().map_err(|_| UNAVAILABLE)?;
        let entry = entries
            .iter()
            .find(|entry| {
                entry
                    .captured
                    .get()
                    .and_then(|result| result.as_ref().ok())
                    .is_some_and(|original| original.run_ref == run_ref)
            })
            .ok_or(NOT_FOUND)?;
        if entry.caller != *caller {
            return Err(DENIED);
        }
        Ok(Arc::clone(entry))
    }

    fn list(
        &self,
        caller: &OriginalReviewCaller,
    ) -> Result<Vec<ModStoreReviewRunView>, &'static str> {
        let entries = self.retained.lock().map_err(|_| UNAVAILABLE)?;
        Ok(entries
            .iter()
            .filter(|entry| entry.caller == *caller)
            .filter_map(|entry| entry.view().ok())
            .collect())
    }

    fn with_original<T>(
        &self,
        caller: &OriginalReviewCaller,
        run_ref: &str,
        original_session_invalid: impl FnOnce(&R) -> bool,
        call: impl FnOnce(&Arc<RetainedReview<R>>, &CapturedReview<R>) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let retained = self.resolve(caller, run_ref)?;
        let original = retained.original()?;
        let result = call(&retained, &original);
        if original_session_invalid(&original.run) {
            let _ = self.remove(&retained);
        }
        result
    }

    fn remove(&self, original: &Arc<RetainedReview<R>>) -> Result<(), &'static str> {
        self.retained
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .retain(|entry| !Arc::ptr_eq(entry, original));
        Ok(())
    }

    fn invalid_entries(
        &self,
        caller: &OriginalReviewCaller,
        original_session_invalid: impl Fn(&R) -> bool,
    ) -> Result<Vec<Arc<RetainedReview<R>>>, &'static str> {
        let snapshot = self.retained.lock().map_err(|_| UNAVAILABLE)?.clone();
        Ok(snapshot
            .into_iter()
            .filter(|entry| {
                entry.caller != *caller
                    || entry
                        .captured
                        .get()
                        .and_then(|result| result.as_ref().ok())
                        .is_some_and(|original| original_session_invalid(&original.run))
            })
            .collect())
    }
}

#[derive(Default)]
pub(crate) struct DesktopModStoreInstallationState {
    reviews: ReviewRegistry<ModStoreReviewWorkbenchRun>,
}

impl DesktopModStoreInstallationState {
    fn prune_invalid(
        &self,
        identity: &DesktopIdentityState,
        captured_host: &AuthenticatedInterconnectScope,
    ) -> Result<(), &'static str> {
        let invalid =
            self.reviews
                .invalid_entries(&OriginalReviewCaller::from(captured_host), |run| {
                    // The original native generation witness is not an inference
                    // from a failed prepare, unknown submission or closed view.
                    run.native_session().require_current().is_err()
                })?;
        // A stale caller cannot discard a newly authenticated owner's runs.
        // Keep these Arcs until after the bounded identity guard has returned.
        identity.with_current_interconnect_scope(captured_host, |_| {
            for entry in &invalid {
                self.reviews.remove(entry)?;
            }
            Ok(())
        })
    }
}

fn capture_native_host(app: &AppHandle) -> Result<AuthenticatedInterconnectScope, &'static str> {
    app.state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
    contract_version: u16,
    main_renderer: bool,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command || contract_version != 1 {
        return Err(INVALID);
    }
    if !main_renderer {
        return Err("mod_store.local_review_window_required");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn valid_ref(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@-".contains(&byte))
}

fn respond<T>(
    trace: TraceContext,
    command_id: String,
    result: T,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    CommandResponseEnvelope::succeeded(trace, command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_capture(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewCaptureCommand>,
) -> Result<CommandResponseEnvelope<ModStoreReviewRunView>, &'static str> {
    let trace = validate_request(
        &request,
        CAPTURE_COMMAND,
        request.payload.contract_version,
        is_main_renderer(&caller),
    )?;
    if !valid_ref(&request.payload.pending_id, 128) {
        return Err(INVALID);
    }
    let captured_host = capture_native_host(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&captured_host)?;
        let caller = OriginalReviewCaller::from(&captured_host);
        let runtime = app.state::<DesktopModStoreInstallationState>();
        runtime.prune_invalid(&identity, &captured_host)?;
        let retained = runtime
            .reviews
            .capture(&caller, &request.payload.pending_id, || {
                let original_store = app
                    .state::<DesktopPostgresState>()
                    .mod_store_for_workspace(captured_host.profile.workspace_database_key())?;
                let run = ModStoreReviewWorkbenchRun::capture(
                    &app,
                    &captured_host,
                    original_store,
                    &request.payload.pending_id,
                )?;
                Ok((run.run_ref().to_owned(), run))
            })?;
        identity.check_interconnect_scope(&captured_host)?;
        respond(trace, request.command_id, retained.view()?)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_list(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewListCommand>,
) -> Result<CommandResponseEnvelope<Vec<ModStoreReviewRunView>>, &'static str> {
    let trace = validate_request(
        &request,
        LIST_COMMAND,
        request.payload.contract_version,
        is_main_renderer(&caller),
    )?;
    let captured_host = capture_native_host(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&captured_host)?;
        let caller = OriginalReviewCaller::from(&captured_host);
        let runtime = app.state::<DesktopModStoreInstallationState>();
        runtime.prune_invalid(&identity, &captured_host)?;
        let views = runtime.reviews.list(&caller)?;
        identity.check_interconnect_scope(&captured_host)?;
        respond(trace, request.command_id, views)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

async fn original_run_command<T: Send + 'static>(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewRunCommand>,
    expected_command: &'static str,
    call: impl FnOnce(
        &AppHandle,
        &Arc<RetainedReview<ModStoreReviewWorkbenchRun>>,
        &CapturedReview<ModStoreReviewWorkbenchRun>,
    ) -> Result<T, &'static str>
    + Send
    + 'static,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let trace = validate_request(
        &request,
        expected_command,
        request.payload.contract_version,
        is_main_renderer(&caller),
    )?;
    if !valid_ref(&request.payload.run_ref, 192) {
        return Err(INVALID);
    }
    let captured_host = capture_native_host(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&captured_host)?;
        let runtime = app.state::<DesktopModStoreInstallationState>();
        // No registry lock spans any Run/installer/workbench call.
        let result = runtime.reviews.with_original(
            &OriginalReviewCaller::from(&captured_host),
            &request.payload.run_ref,
            |run| run.native_session().require_current().is_err(),
            |retained, original| call(&app, retained, original),
        );
        respond(trace, request.command_id, result?)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_prepare(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewRunCommand>,
) -> Result<CommandResponseEnvelope<PrivateToolLoanRegistration>, &'static str> {
    // The main-window caller must await its existing attachNativeModuleLoan
    // after this response and before submitting. No ready boolean is a grant.
    original_run_command(app, caller, request, PREPARE_COMMAND, |_, _, original| {
        original.run.prepare()
    })
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_submit(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewRunCommand>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    original_run_command(app, caller, request, SUBMIT_COMMAND, |_, _, original| {
        original.run.submit()
    })
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_get(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewRunCommand>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    original_run_command(app, caller, request, GET_COMMAND, |_, _, original| {
        original.run.task_snapshot()
    })
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_persist(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewRunCommand>,
) -> Result<CommandResponseEnvelope<ModStoreReviewPersistResult>, &'static str> {
    original_run_command(
        app,
        caller,
        request,
        PERSIST_COMMAND,
        |app, retained, original| {
            let (preview, archive, release) = if original.run.is_owned_archive() {
                let (archive, released) = original.run.persist_owned_archive_review_and_release()?;
                (None, Some(archive), released)
            } else {
                let (preview, released) = original.run.persist_completed_review_and_release(
                    &app.state::<DesktopComponentPackageInstallState>(),
                )?;
                (Some(preview), None, released)
            };
            if release.released {
                // History stays in the original DB, not a second memory ledger.
                let _ = app
                    .state::<DesktopModStoreInstallationState>()
                    .reviews
                    .remove(retained);
            }
            Ok(ModStoreReviewPersistResult {
                run_ref: original.run_ref.clone(),
                pending_id: retained.pending_id.clone(),
                preview,
                archive,
                release,
            })
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_release_unsubmitted(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewRunCommand>,
) -> Result<CommandResponseEnvelope<bool>, &'static str> {
    original_run_command(
        app,
        caller,
        request,
        RELEASE_COMMAND,
        |app, retained, original| {
            let released = original.run.release_unsubmitted()?;
            if released {
                let _ = app
                    .state::<DesktopModStoreInstallationState>()
                    .reviews
                    .remove(retained);
            }
            Ok(released)
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_finish_unsuccessful(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewRunCommand>,
) -> Result<CommandResponseEnvelope<ModStoreReviewUnsuccessfulFinishResult>, &'static str> {
    original_run_command(
        app,
        caller,
        request,
        FINISH_UNSUCCESSFUL_COMMAND,
        |app, retained, original| {
            let finish = original.run.finish_unsuccessful_review()?;
            if finish.released() {
                let _ = app
                    .state::<DesktopModStoreInstallationState>()
                    .reviews
                    .remove(retained);
            }
            Ok(ModStoreReviewUnsuccessfulFinishResult {
                run_ref: original.run_ref.clone(),
                pending_id: retained.pending_id.clone(),
                finish,
            })
        },
    )
    .await
}

// ZIP import, local human confirmation and activation remain the existing
// DesktopComponentPackageInstallState ports; review never invokes those ports.

#[cfg(test)]
#[path = "mod_store_installation_runtime_tests.rs"]
mod tests;
