//! Deliver one acquired ZIP to the original plugin owner for inert inspection.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Webview};
use yichen_mod_store::{OwnedArchiveBinding, OwnedArchiveDelivery, OwnedArchiveReceipt, PostgresModStore, RuntimeMemberDigest, RuntimeOwnerIdentity};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ModPackageKind, ModPendingInstallStatus,
};

use super::{CapturedInstallationHost, local_installation_command, store_error, valid_ref};
use crate::{
    conversation_workbench::identity_payload, ipc, llm_workbench::DesktopLlmWorkbenchState,
};

const COMMAND: &str = "mod_store.runtime.preview_conversation_plugin";
const PRIVATE_OPERATION: &str = "conversation.framework.plugin.repository-preview-private";
const INVALID: &str = "mod_store.plugin_delivery_request_invalid";
const WRONG_KIND: &str = "mod_store.plugin_delivery_wrong_kind";
const CHANGED: &str = "mod_store.plugin_delivery_source_changed";
const UNCONFIRMED: &str = "mod_store.plugin_delivery_preview_unconfirmed";
const MAX_ARCHIVE_BYTES: u64 = 8 * 1024 * 1024;
const CHUNK_BYTES: usize = 512 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewRepositoryPluginRequest {
    contract_version: u16,
    request_id: String,
    pending_id: String,
    expected_zip_sha256: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PreviewPlugin {
    plugin_id: String,
    version: String,
    package_digest: String,
    display_name: String,
    enabled: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepositoryPluginCandidate {
    request_id: String,
    candidate_id: String,
    pending_id: String,
    zip_sha256: String,
    revision: u64,
    status: String,
    plugin: PreviewPlugin,
    members: Vec<RuntimeMemberDigest>,
}

impl RepositoryPluginCandidate {
    pub(crate) fn binding(&self) -> OwnedArchiveBinding {
        OwnedArchiveBinding { pending_id: self.pending_id.clone(), package_kind: ModPackageKind::ConversationPlugin,
            package_id: self.plugin.plugin_id.clone(), version: self.plugin.version.clone(), zip_sha256: self.zip_sha256.clone(),
            owner_content_sha256: self.plugin.package_digest.clone(), handbook_ref: "handbooks/conversation_plugin_install.md".to_owned(),
            members: self.members.clone() }
    }
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn acknowledge(value: Value, transfer_id: &str, offset: usize) -> Result<(), &'static str> {
    let valid = value.as_object().is_some_and(|object| {
        object.len() == 2
            && object.get("transfer_id").and_then(Value::as_str) == Some(transfer_id)
            && object.get("next_offset").and_then(Value::as_u64) == Some(offset as u64)
    });
    if valid { Ok(()) } else { Err(UNCONFIRMED) }
}

fn capture(
    app: &AppHandle,
    captured: &CapturedInstallationHost,
    input: PreviewRepositoryPluginRequest,
) -> Result<RepositoryPluginCandidate, &'static str> {
    capture_plugin_archive(app, &captured.scope, &captured.original_store, &input.pending_id, &input.expected_zip_sha256, &input.request_id)
}

pub(crate) fn capture_plugin_archive(
    app: &AppHandle,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    store: &PostgresModStore,
    pending_id: &str,
    expected_zip_sha256: &str,
    request_id: &str,
) -> Result<RepositoryPluginCandidate, &'static str> {
    if !valid_ref(pending_id, 128)
        || !lower_hex(request_id, 32)
        || !lower_hex(expected_zip_sha256, 64)
    {
        return Err(INVALID);
    }
    let pending = store
        .pending_install_record(pending_id)
        .map_err(store_error)?;
    if pending.package.package_kind != ModPackageKind::ConversationPlugin {
        return Err(WRONG_KIND);
    }
    if !matches!(
        pending.status,
        ModPendingInstallStatus::Downloaded
            | ModPendingInstallStatus::NeedsLlmReview
            | ModPendingInstallStatus::AwaitingUserConfirmation
    ) || pending.package.zip_sha256 != expected_zip_sha256
        || !(1..=MAX_ARCHIVE_BYTES).contains(&pending.package.zip_size_bytes)
    {
        return Err(CHANGED);
    }
    // The original store already checks the acquired blob against the pending
    // manifest. No repository address, downloader, or source path is used.
    let owner = RuntimeOwnerIdentity { person_id: scope.native.owner_person_id.clone(), workspace_id: scope.native.personal_workspace_id.clone() };
    let archive = store
        .pending_owned_archive_zip(&owner, pending_id)
        .map_err(store_error)?;
    if archive.len() as u64 != pending.package.zip_size_bytes
        || store
            .pending_install_record(pending_id)
            .map_err(store_error)?
            != pending
    {
        return Err(CHANGED);
    }
    let transfer_id = ipc::random_hex(16)?;
    let send = |value| plugin_request(app, scope, PRIVATE_OPERATION, value);
    let result = (|| {
        acknowledge(
            send(json!({
                "phase": "begin", "transfer_id": transfer_id, "request_id": request_id,
                "pending_id": pending.pending_id, "plugin_id": pending.package.package_id,
                "version": pending.package.version_label, "zip_sha256": pending.package.zip_sha256,
                "zip_size": pending.package.zip_size_bytes,
            }))?,
            &transfer_id,
            0,
        )?;
        let mut offset = 0;
        for chunk in archive.chunks(CHUNK_BYTES) {
            acknowledge(
                send(json!({
                    "phase": "append", "transfer_id": transfer_id, "offset": offset,
                    "content_base64": STANDARD.encode(chunk),
                }))?,
                &transfer_id,
                offset + chunk.len(),
            )?;
            offset += chunk.len();
        }
        let value = send(json!({ "phase": "finish", "transfer_id": transfer_id }))?;
        let preview: RepositoryPluginCandidate =
            serde_json::from_value(value).map_err(|_| UNCONFIRMED)?;
        if preview.status != "review_required"
            || preview.request_id != request_id
            || preview.pending_id != pending.pending_id
            || preview.zip_sha256 != pending.package.zip_sha256
            || !lower_hex(&preview.candidate_id, 32)
            || !lower_hex(&preview.plugin.package_digest, 64)
            || preview.plugin.enabled
            || preview.plugin.plugin_id != pending.package.package_id
            || preview.plugin.version != pending.package.version_label
            || preview.plugin.display_name.trim().is_empty()
            || preview.plugin.display_name.chars().count() > 80
        {
            return Err(UNCONFIRMED);
        }
        preview.binding().validate().map_err(store_error)?;
        Ok(preview)
    })();
    if result.is_err() {
        // This releases only the same transient capture. It cannot install,
        // retry a business effect, or mutate the pending warehouse record.
        let _ = send(json!({ "phase": "abort", "transfer_id": transfer_id }));
    }
    result
}

fn plugin_request(app: &AppHandle, scope: &crate::auth::AuthenticatedInterconnectScope, operation: &str, value: Value)
    -> Result<Value, &'static str> {
    let identity = app.state::<crate::auth::DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let workbench = app.state::<DesktopLlmWorkbenchState>();
    let person = &scope.native.owner_person_id;
    workbench.ensure_person_active(person)?;
    let result = workbench.native_conversation_request(person, ipc::fresh_trace()?, identity_payload(scope, operation, value))?;
    identity.check_interconnect_scope(scope)?;
    Ok(result)
}

pub(crate) fn commit_plugin_archive(app: &AppHandle, scope: &crate::auth::AuthenticatedInterconnectScope,
    candidate: &RepositoryPluginCandidate, delivery: &OwnedArchiveDelivery) -> Result<OwnedArchiveReceipt, &'static str> {
    let value = plugin_request(app, scope, "conversation.framework.plugin.repository-commit-private", json!({
        "delivery_id": delivery.delivery_id, "review_id": delivery.review_id, "pending_id": delivery.pending_id,
        "zip_sha256": candidate.zip_sha256, "candidate_id": candidate.candidate_id, "binding_sha256": delivery.binding_sha256,
        "package_digest": candidate.plugin.package_digest, "members": candidate.members,
    }))?;
    serde_json::from_value(value).map_err(|_| "mod_store.archive_delivery_result_unknown")
}

pub(crate) fn read_plugin_archive_receipt(app: &AppHandle, scope: &crate::auth::AuthenticatedInterconnectScope,
    delivery_id: &str) -> Result<Option<OwnedArchiveReceipt>, &'static str> {
    let value = plugin_request(app, scope, "conversation.framework.plugin.repository-receipt-private", json!({"delivery_id": delivery_id}))?;
    if value.as_object().is_none_or(|object| object.len() != 1 || !object.contains_key("receipt")) {
        return Err("mod_store.archive_delivery_result_unknown");
    }
    serde_json::from_value(value["receipt"].clone()).map_err(|_| "mod_store.archive_delivery_result_unknown")
}

#[tauri::command]
pub(crate) async fn mod_store_runtime_preview_conversation_plugin(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PreviewRepositoryPluginRequest>,
) -> Result<CommandResponseEnvelope<RepositoryPluginCandidate>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(
        app,
        caller,
        request,
        COMMAND,
        version,
        |app, _, captured, input| capture(app, captured, input),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{UNCONFIRMED, acknowledge};
    use serde_json::json;

    #[test]
    fn repository_transfer_accepts_only_the_same_chunk_boundary() {
        assert_eq!(
            acknowledge(
                json!({"transfer_id": "exact", "next_offset": 512}),
                "exact",
                512
            ),
            Ok(())
        );
        assert_eq!(
            acknowledge(
                json!({"transfer_id": "other", "next_offset": 512}),
                "exact",
                512
            ),
            Err(UNCONFIRMED)
        );
        assert_eq!(
            acknowledge(
                json!({"transfer_id": "exact", "next_offset": 511}),
                "exact",
                512
            ),
            Err(UNCONFIRMED)
        );
        assert_eq!(
            acknowledge(
                json!({"transfer_id": "exact", "next_offset": 512, "installed": true}),
                "exact",
                512
            ),
            Err(UNCONFIRMED)
        );
    }
}
