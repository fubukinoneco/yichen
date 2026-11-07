use super::*;
use yichen_local_files::{LocalFileRecyclePage, LocalFileRecycleRestoreRequest,
    LocalFileRecycleRestoreOriginalRequest, LocalFileRecyclePurgeRequest, LocalFileRecyclePurgeReceipt,
    LocalFileRecyclePurgeControl};

#[derive(serde::Serialize)]
pub(crate) struct RecyclePurgeView {
    receipt: LocalFileRecyclePurgeReceipt,
    revision: String,
}

fn purge_view(receipt: LocalFileRecyclePurgeReceipt) -> Result<RecyclePurgeView, &'static str> {
    let revision = receipt.revision().map_err(error_code)?;
    Ok(RecyclePurgeView { receipt, revision })
}

#[tauri::command]
pub(crate) async fn local_files_recycle_list(app: AppHandle, after: Option<String>, limit: u16)
    -> Result<LocalFileRecyclePage, &'static str> {
    with_owner(app, false, move |domain, _| domain.manager.list_recycle(&domain.actor, after.as_deref(), limit)).await
}

#[tauri::command]
pub(crate) async fn local_files_recycle_restore(app: AppHandle, request: LocalFileRecycleRestoreRequest)
    -> Result<LocalFileEffectReceipt, &'static str> {
    with_owner(app, true, move |domain, now| domain.manager.restore_recycle(&domain.actor, &request, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_recycle_restore_original(app: AppHandle, request: LocalFileRecycleRestoreOriginalRequest)
    -> Result<LocalFileEffectReceipt, &'static str> {
    with_owner(app, true, move |domain, now| domain.manager.restore_recycle_original(&domain.actor, &request, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_recycle_purge(app: AppHandle, request: LocalFileRecyclePurgeRequest)
    -> Result<RecyclePurgeView, &'static str> {
    // The original blocking owner call outlives a closed view. Its finite
    // cancellation points consume the same durable effect, not a renderer flag.
    with_owner(app, true, move |domain, now| domain.manager.purge_recycle(&domain.actor, &request,
        &mut |_| LocalFileRecyclePurgeControl::Continue, now)).await.and_then(purge_view)
}

#[tauri::command]
pub(crate) async fn local_files_recycle_purge_lookup(app: AppHandle, operation_id: String)
    -> Result<Option<RecyclePurgeView>, &'static str> {
    with_owner(app, false, move |domain, _| domain.manager.lookup_recycle_purge(&domain.actor, &operation_id)).await?
        .map(purge_view).transpose()
}

#[tauri::command]
pub(crate) async fn local_files_recycle_purge_cancel(app: AppHandle, operation_id: String, expected_revision: String)
    -> Result<RecyclePurgeView, &'static str> {
    with_owner(app, true, move |domain, _| domain.manager.cancel_recycle_purge(&domain.actor,
        &operation_id, &expected_revision)).await.and_then(purge_view)
}
