//! Same-workspace native broker for the original Beichen Sequence author.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::{ModPackageKind, ModPendingInstallRecord};
use yichen_mod_store::{OwnedArchiveBinding, OwnedArchiveDelivery, OwnedArchiveReceipt, PostgresModStore};

use super::{INVALID, UNKNOWN, owner, store_error};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen::DesktopBeichenState;

const CHUNK: usize = 512 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RepositorySequenceCandidate {
    candidate_id: String,
    pub(super) binding: OwnedArchiveBinding,
}

fn request(app: &AppHandle, scope: &AuthenticatedInterconnectScope, payload: Value) -> Result<Value, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let result = app.state::<DesktopBeichenState>().sequence_repository_request(scope, payload)?;
    identity.check_interconnect_scope(scope)?;
    Ok(result)
}

pub(super) fn capture(app: &AppHandle, scope: &AuthenticatedInterconnectScope, store: &PostgresModStore,
    pending: &ModPendingInstallRecord) -> Result<RepositorySequenceCandidate, &'static str> {
    let raw = store.pending_owned_archive_zip(&owner(scope), &pending.pending_id).map_err(store_error)?;
    if raw.len() as u64 != pending.package.zip_size_bytes
        || store.pending_install_record(&pending.pending_id).map_err(store_error)? != *pending { return Err(INVALID); }
    let transfer = crate::ipc::random_hex(16)?;
    let ack = |value: Value, offset: usize| {
        if value != json!({"transfer_id": transfer, "next_offset": offset}) { Err(UNKNOWN) } else { Ok(()) }
    };
    let result = (|| {
        ack(request(app, scope, json!({"phase": "begin", "transfer_id": transfer, "pending_id": pending.pending_id,
            "protocol_id": pending.package.package_id, "version": pending.package.version_label,
            "zip_sha256": pending.package.zip_sha256, "zip_size": raw.len()}))?, 0)?;
        let mut offset = 0;
        for chunk in raw.chunks(CHUNK) {
            ack(request(app, scope, json!({"phase": "append", "transfer_id": transfer, "offset": offset,
                "content_base64": STANDARD.encode(chunk)}))?, offset + chunk.len())?;
            offset += chunk.len();
        }
        let candidate: RepositorySequenceCandidate = serde_json::from_value(request(app, scope,
            json!({"phase": "finish", "transfer_id": transfer}))?).map_err(|_| UNKNOWN)?;
        let binding = &candidate.binding;
        binding.validate().map_err(store_error)?;
        if candidate.candidate_id.len() != 32 || !candidate.candidate_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || binding.package_kind != ModPackageKind::BeichenCapabilityProtocol || binding.pending_id != pending.pending_id
            || binding.package_id != pending.package.package_id || binding.version != pending.package.version_label
            || binding.zip_sha256 != pending.package.zip_sha256 { return Err(UNKNOWN); }
        Ok(candidate)
    })();
    if result.is_err() { let _ = request(app, scope, json!({"phase": "abort", "transfer_id": transfer})); }
    result
}

pub(super) fn commit(app: &AppHandle, scope: &AuthenticatedInterconnectScope, candidate: &RepositorySequenceCandidate,
    start: &OwnedArchiveDelivery) -> Result<OwnedArchiveReceipt, &'static str> {
    let value = request(app, scope, json!({"phase": "commit", "candidate_id": candidate.candidate_id,
        "delivery_id": start.delivery_id, "review_id": start.review_id, "binding_sha256": start.binding_sha256,
        "pending_id": start.pending_id, "zip_sha256": candidate.binding.zip_sha256,
        "owner_content_sha256": candidate.binding.owner_content_sha256}))?;
    serde_json::from_value(value).map_err(|_| UNKNOWN)
}

pub(super) fn receipt(app: &AppHandle, scope: &AuthenticatedInterconnectScope, delivery_id: &str) -> Result<Option<OwnedArchiveReceipt>, &'static str> {
    let value = request(app, scope, json!({"phase": "receipt", "delivery_id": delivery_id}))?;
    if value.as_object().is_none_or(|object| object.len() != 1 || !object.contains_key("receipt")) { return Err(UNKNOWN); }
    serde_json::from_value(value["receipt"].clone()).map_err(|_| UNKNOWN)
}
