//! Local installation commands adapt the existing installer and original store.
//! Saved summaries/receipts are data, never a replacement for native admission.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, ModPendingInstallStatus};
use yichen_mod_store::{
    PostgresModStore, RUNTIME_SAVED_REVIEW_MAX_PAGE_SIZE, RuntimeActivationReceipt, RuntimeFeature,
    RuntimeLocalConfirmation, RuntimeOwnerIdentity, RuntimePendingSnapshot, RuntimeReviewMaterial,
    RuntimeSavedConfirmationCursor, RuntimeSavedReviewCursor, RuntimeSavedReviewPage,
};

use super::{capture_native_host, respond, valid_ref, validate_request};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_local_activation::NativeLocalComponentActivationPort;
use crate::component_package_install::{
    DesktopComponentPackageInstallState, RuntimeInstallPreview,
};
use crate::desktop_instance::DesktopDataRootWriterLease;
use crate::ipc_caller::is_main_renderer;
use crate::postgres::DesktopPostgresState;

#[path = "mod_store_installation_zip.rs"]
mod zip_input;
#[path = "mod_store_distribution.rs"]
pub(crate) mod distribution;
#[path = "mod_store_plugin_delivery.rs"]
mod plugin_delivery;
pub(crate) use plugin_delivery::{RepositoryPluginCandidate, capture_plugin_archive, commit_plugin_archive, read_plugin_archive_receipt};
pub(crate) use plugin_delivery::{
    __cmd__mod_store_runtime_preview_conversation_plugin,
    __tauri_command_name_mod_store_runtime_preview_conversation_plugin,
    mod_store_runtime_preview_conversation_plugin,
};

const INVALID: &str = "mod_store.runtime_install_command_invalid";
const UNAVAILABLE: &str = "mod_store.component_runtime_unavailable";
const IMPORT_COMMAND: &str = "mod_store.runtime.import_zip";
const IMPORT_OWNED_ARCHIVE_COMMAND: &str = "mod_store.owned_archive.import_zip";
const SAVED_REVIEWS_COMMAND: &str = "mod_store.runtime.saved_reviews";
const MATERIAL_COMMAND: &str = "mod_store.runtime.review_material";
const CONFIRM_COMMAND: &str = "mod_store.runtime.confirm_local";
const ACTIVATE_COMMAND: &str = "mod_store.runtime.activate_confirmed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreImportZipCommand {
    contract_version: u16,
    import_request_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreSavedReviewsCommand {
    contract_version: u16,
    pending_id: String,
    limit: u16,
    after: Option<RuntimeSavedReviewCursor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreReviewMaterialCommand {
    contract_version: u16,
    pending_id: String,
    review_id: String,
    after_confirmation: Option<RuntimeSavedConfirmationCursor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreConfirmLocalCommand {
    contract_version: u16,
    confirmation_request_ref: String,
    pending_id: String,
    review_id: String,
    approved_features: Vec<RuntimeFeature>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModStoreActivateConfirmedCommand {
    contract_version: u16,
    confirmation_id: String,
}

#[derive(Serialize)]
pub(crate) struct ModStoreImportZipResult {
    cancelled: bool,
    preview: Option<RuntimeInstallPreview>,
}

#[derive(Serialize)]
pub(crate) struct ModStoreSavedConfirmationView {
    confirmation: RuntimeLocalConfirmation,
    activation_id: String,
    receipt: Option<RuntimeActivationReceipt>,
}

#[derive(Serialize)]
pub(crate) struct ModStoreReviewMaterialResult {
    pending_id: String,
    pending_status: ModPendingInstallStatus,
    preview: RuntimeInstallPreview,
    material: RuntimeReviewMaterial,
    content_kind: &'static str,
    result_summary: Option<String>,
    confirmations: Vec<ModStoreSavedConfirmationView>,
    next_confirmation_cursor: Option<RuntimeSavedConfirmationCursor>,
}

struct CapturedInstallationHost {
    scope: AuthenticatedInterconnectScope,
    original_store: Arc<PostgresModStore>,
}

impl CapturedInstallationHost {
    fn capture(app: &AppHandle) -> Result<Self, &'static str> {
        let scope = capture_native_host(app)?;
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&scope)?;
        let original_store = app
            .state::<DesktopPostgresState>()
            .mod_store_for_workspace(scope.profile.workspace_database_key())?;
        identity.check_interconnect_scope(&scope)?;
        Ok(Self {
            scope,
            original_store,
        })
    }

    fn require_current(&self, app: &AppHandle) -> Result<(), &'static str> {
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&self.scope)
    }

    fn owner(&self) -> RuntimeOwnerIdentity {
        RuntimeOwnerIdentity {
            person_id: self.scope.native.owner_person_id.clone(),
            workspace_id: self.scope.native.personal_workspace_id.clone(),
        }
    }
}

async fn local_installation_command<P: Send + 'static, T: Send + 'static>(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<P>,
    expected: &'static str,
    version: u16,
    call: impl FnOnce(
        &AppHandle,
        &Webview,
        &CapturedInstallationHost,
        P,
    ) -> Result<T, &'static str>
    + Send
    + 'static,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let trace = validate_request(&request, expected, version, is_main_renderer(&caller))?;
    // Capture before the picker or worker can yield. A switched active DB is
    // never an alternate destination for this original local human operation.
    let captured = CapturedInstallationHost::capture(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        captured.require_current(&app)?;
        let result = call(&app, &caller, &captured, request.payload)?;
        captured.require_current(&app)?;
        respond(trace, request.command_id, result)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_import_zip(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreImportZipCommand>,
) -> Result<CommandResponseEnvelope<ModStoreImportZipResult>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(
        app,
        caller,
        request,
        IMPORT_COMMAND,
        version,
        |app, _, captured, input| {
            if !valid_ref(&input.import_request_ref, 192) {
                return Err(INVALID);
            }
            let Some(bytes) = zip_input::pick_zip_bytes(app, captured)? else {
                return Ok(ModStoreImportZipResult {
                    cancelled: true,
                    preview: None,
                });
            };
            let preview = app
                .state::<DesktopComponentPackageInstallState>()
                .import_zip(
                    &app.state::<DesktopIdentityState>(),
                    &captured.scope,
                    &app.state::<DesktopDataRootWriterLease>(),
                    &captured.original_store,
                    &input.import_request_ref,
                    &bytes,
                )?;
            Ok(ModStoreImportZipResult {
                cancelled: false,
                preview: Some(preview),
            })
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_owned_archive_import_zip(app: AppHandle, caller: Webview,
    request: CommandEnvelope<ModStoreImportZipCommand>) -> Result<CommandResponseEnvelope<Option<yichen_contracts::ModPendingInstallRecord>>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(app, caller, request, IMPORT_OWNED_ARCHIVE_COMMAND, version,
        |app, _, captured, input| {
            if !valid_ref(&input.import_request_ref, 192) { return Err(INVALID); }
            let Some(bytes) = zip_input::pick_archive_bytes(app, captured, "导入对话插件或北辰中枢（AI）工具包（序轨协议）ZIP", "modstore.owned_archive.import", 8 * 1024 * 1024)? else {
                return Ok(None);
            };
            captured.require_current(app)?;
            crate::mod_store_owned_archive::stage_picked_archive(&captured.original_store, &captured.scope, &bytes).map(Some)
        }).await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_saved_reviews(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreSavedReviewsCommand>,
) -> Result<CommandResponseEnvelope<RuntimeSavedReviewPage>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(
        app,
        caller,
        request,
        SAVED_REVIEWS_COMMAND,
        version,
        |_, _, captured, input| {
            if !valid_ref(&input.pending_id, 128) {
                return Err(INVALID);
            }
            captured
                .original_store
                .runtime_saved_reviews(
                    &captured.owner(),
                    &input.pending_id,
                    input.limit,
                    input.after.as_ref(),
                )
                .map_err(store_error)
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_review_material(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreReviewMaterialCommand>,
) -> Result<CommandResponseEnvelope<ModStoreReviewMaterialResult>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(
        app,
        caller,
        request,
        MATERIAL_COMMAND,
        version,
        |_, _, captured, input| {
            if !valid_ref(&input.pending_id, 128) || !valid_ref(&input.review_id, 256) {
                return Err(INVALID);
            }
            let owner = captured.owner();
            let frozen = captured
                .original_store
                .runtime_pending_snapshot(&owner, &input.pending_id)
                .map_err(store_error)?;
            let material = captured
                .original_store
                .runtime_review_material(&owner, &input.review_id)
                .map_err(store_error)?;
            material
                .validate_binding(&input.pending_id, &frozen.zip_sha256, &frozen.material)
                .map_err(store_error)?;
            let pending = captured
                .original_store
                .pending_install_record(&input.pending_id)
                .map_err(store_error)?;
            let saved = captured
                .original_store
                .runtime_saved_confirmations(
                    &owner,
                    &input.pending_id,
                    &input.review_id,
                    RUNTIME_SAVED_REVIEW_MAX_PAGE_SIZE,
                    input.after_confirmation.as_ref(),
                )
                .map_err(store_error)?;
            let confirmations = saved
                .confirmations
                .into_iter()
                .map(|stored| {
                    Ok(ModStoreSavedConfirmationView {
                        activation_id: activation_id_for_confirmation(
                            &stored.confirmation.confirmation_id,
                        )?,
                        confirmation: stored.confirmation,
                        receipt: stored.receipt,
                    })
                })
                .collect::<Result<Vec<_>, &'static str>>()?;
            let result_summary = original_result_summary(&material);
            Ok(ModStoreReviewMaterialResult {
                pending_id: input.pending_id,
                pending_status: pending.status,
                preview: preview(&frozen)?,
                material,
                content_kind: "terminal_result_summary",
                result_summary,
                confirmations,
                next_confirmation_cursor: saved.next_cursor,
            })
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_confirm_local(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreConfirmLocalCommand>,
) -> Result<CommandResponseEnvelope<RuntimeLocalConfirmation>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(
        app,
        caller,
        request,
        CONFIRM_COMMAND,
        version,
        |app, caller, captured, input| {
            if !valid_ref(&input.confirmation_request_ref, 192)
                || !valid_ref(&input.pending_id, 128)
                || !valid_ref(&input.review_id, 256)
            {
                return Err(INVALID);
            }
            app.state::<DesktopComponentPackageInstallState>()
                .confirm_local(
                    caller,
                    &app.state::<DesktopIdentityState>(),
                    &captured.scope,
                    &app.state::<DesktopDataRootWriterLease>(),
                    &captured.original_store,
                    &input.confirmation_request_ref,
                    &input.pending_id,
                    &input.review_id,
                    input.approved_features,
                )
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_activate_confirmed(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<ModStoreActivateConfirmedCommand>,
) -> Result<CommandResponseEnvelope<RuntimeActivationReceipt>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(
        app,
        caller,
        request,
        ACTIVATE_COMMAND,
        version,
        |app, _, captured, input| {
            let activation_id = activation_id_for_confirmation(&input.confirmation_id)?;
            let gate = NativeLocalComponentActivationPort::new(app.clone(), captured.owner())?;
            app.state::<DesktopComponentPackageInstallState>()
                .activate_confirmed(
                    &app.state::<DesktopIdentityState>(),
                    &captured.scope,
                    &app.state::<DesktopDataRootWriterLease>(),
                    &captured.original_store,
                    &input.confirmation_id,
                    &activation_id,
                    &gate,
                )
        },
    )
    .await
}

/// One deterministic install transaction key per durable human confirmation.
/// Unknown outcomes and reopened views use the same key through the installer's
/// existing readback; this neither resumes nor reconstructs a Workbench Task.
fn activation_id_for_confirmation(confirmation_id: &str) -> Result<String, &'static str> {
    if !valid_ref(confirmation_id, 256) {
        return Err(INVALID);
    }
    let digest = Sha256::digest(
        format!("modstore.component-runtime.activation.v1\0{confirmation_id}").as_bytes(),
    );
    Ok(format!("component-activation:{digest:x}"))
}

fn original_result_summary(material: &RuntimeReviewMaterial) -> Option<String> {
    // Pull exposes the original terminal summary, not artifact/self-review
    // bodies. Preserve it exactly and never invent missing report prose.
    material
        .original_report
        .get("result_summary")
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn preview(frozen: &RuntimePendingSnapshot) -> Result<RuntimeInstallPreview, &'static str> {
    Ok(RuntimeInstallPreview {
        pending_id: frozen.pending_id.clone(),
        component_id: frozen.material.component_id.clone(),
        component_version: frozen.material.component_version.clone(),
        provider_id: frozen.material.provider_id.clone(),
        zip_sha256: frozen.zip_sha256.clone(),
        version_digest: frozen.material.version_digest.clone(),
        permissions_digest: frozen.material.permissions_digest().map_err(store_error)?,
        requested_features: frozen.material.requested_features.clone(),
    })
}

fn store_error(error: yichen_mod_store::ModStoreError) -> &'static str {
    use yichen_mod_store::ModStoreErrorKind as Kind;
    match error.kind() {
        Kind::Unauthorized => "mod_store.component_runtime_owner_denied",
        Kind::IntegrityMismatch | Kind::CorruptRecord => {
            "mod_store.component_runtime_integrity_mismatch"
        }
        Kind::InvalidInput => INVALID,
        Kind::NotFound => "mod_store.component_runtime_record_not_found",
        _ => UNAVAILABLE,
    }
}

#[cfg(test)]
#[path = "mod_store_installation_commands_tests.rs"]
mod tests;
