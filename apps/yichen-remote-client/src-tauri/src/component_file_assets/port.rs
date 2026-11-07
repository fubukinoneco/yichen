use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use yichen_interconnect::client::ClientError;

use crate::{component_projection::PortLease, state::NativeWork};
use crate::native_files::NativeFileConfig;
use super::{ComponentFileAssets, FileOperation, NativeFileDialogs};

fn reply(value: impl Serialize) -> Result<Value, ClientError> {
    serde_json::to_value(value).map_err(|_| "file_picker.response_invalid".into())
}

pub(crate) fn execute_file(
    port: &Arc<PortLease>,
    files: &ComponentFileAssets,
    _request_id: &str,
    method: &str,
    args: &Value,
    work: &mut Option<NativeWork>,
    config: NativeFileConfig,
    dialogs: &mut dyn NativeFileDialogs,
) -> Result<Value, ClientError> {
    if !port.is_current() { return Err("remote.request_context_changed".into()); }
    let operation = super::parse(method, args)?;
    match operation {
        FileOperation::Select(request) => {
            let (client, _, _) = port.native_file_context();
            let native = client.core.native_file_owner.acquire(&client.core.root, config)
                .map_err(|_| "file_picker.native_unavailable")?;
            reply(files.select(port, &native, request, dialogs)?)
        }
        FileOperation::Enumerate { reference, recursive, extensions, max_items } => {
            reply(files.enumerate(port, &reference, recursive, extensions, max_items)?)
        }
        FileOperation::Read { reference, offset, max_bytes } => {
            reply(files.read(port, &reference, offset, max_bytes)?)
        }
        FileOperation::PrepareAsset { asset_id, reference } => {
            let same_work = work.take().ok_or("remote.native_work_unavailable")?;
            let binding = files.prepare_asset(port.clone(), same_work, &asset_id, &reference, |completion| {
                let binding = port.finalize_component_asset(&completion.descriptor.identity, &asset_id,
                    &completion.receipt.sha256, completion.receipt.size_bytes)?;
                if binding.validate().is_err() || binding.asset_id != asset_id
                    || binding.handle.sha256 != completion.receipt.sha256
                    || binding.handle.size_bytes != completion.receipt.size_bytes
                    || binding.handle.size_bytes != completion.descriptor.total_bytes
                {
                    return Err("transfer.receipt_mismatch".into());
                }
                Ok(binding)
            })?;
            reply(binding)
        }
        FileOperation::Release(references) => reply(files.release(port, references)?),
        FileOperation::Renew(references) => reply(files.renew(port, references)?),
        FileOperation::SaveBegin(request) => reply(files.save_begin(port, request, dialogs)?),
        FileOperation::SaveChunk { save_id, offset, bytes } => {
            files.save_chunk(port, &save_id, offset, &bytes)?;
            Ok(Value::Null)
        }
        FileOperation::SaveFinish(save_id) => reply(files.save_finish(port, &save_id)?),
    }
}
