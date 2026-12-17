//! Local database OCR uses the authenticated Workbench OCR port.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION, LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION,
    LLM_WORKBENCH_OCR_TASK_START_OPERATION, LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION,
    LlmWorkbenchOcrExecutionKind, LlmWorkbenchOcrTaskCancelRequest, LlmWorkbenchOcrTaskListRequest,
    LlmWorkbenchOcrTaskReference, LlmWorkbenchOcrTaskSnapshot, LlmWorkbenchOcrTaskStartRequest,
    LlmWorkbenchOcrTaskState,
};
use yichen_file_native::NativeDirectory;
use yichen_llm_toolbox::LlmWorkbenchOcrPort;

use crate::auth::AuthenticatedInterconnectScope;
use crate::llm_workbench::{DesktopLlmWorkbenchState, NativeWorkbenchSession};

use super::{require_owner, safe_code};

const INVALID: &str = "resource.database_index.ocr_request_invalid";
const NOT_OWNED: &str = "resource.database_index.ocr_task_not_owned";
const PORT_UNAVAILABLE: &str = "resource.database_index.ocr_port_unavailable";
const UNAVAILABLE: &str = "resource.database_index.ocr_receipt_unavailable";
const RECEIPT_INVALID: &str = "resource.database_index.ocr_receipt_invalid";
const INPUT_INVALID: &str = "resource.database_index.ocr_input_invalid";
const RECOVER: &str = "resource.database_index.ocr_recover";
pub(super) const ROUTE_CHANGED: &str = "resource.database_index.ocr_route_changed";
const MAX_PAGE_BYTES: u64 = 64 * 1024 * 1024;
const CHUNK_BYTES: u64 = 1024 * 1024;

pub(super) fn local_ocr_enabled(
    app: &AppHandle,
    owner: &AuthenticatedInterconnectScope,
) -> Result<bool, &'static str> {
    require_owner(app, owner)?;
    let enabled = app
        .state::<DesktopLlmWorkbenchState>()
        .ocr_settings_snapshot(&owner.native.owner_person_id, crate::ipc::fresh_trace()?)
        .map_err(|_| PORT_UNAVAILABLE)?
        .enabled;
    require_owner(app, owner)?;
    Ok(enabled)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: String,
    request: Value,
    original_task_id: Option<String>,
}

#[derive(Clone)]
struct Admission {
    session: NativeWorkbenchSession,
    request_id: String,
    source_sha256: String,
}

#[derive(Default)]
pub(super) struct OcrAuthority {
    tasks: Mutex<BTreeMap<String, Admission>>,
}

impl OcrAuthority {
    pub(super) fn request(
        &self,
        app: &AppHandle,
        owner: &AuthenticatedInterconnectScope,
        root: &Path,
        args: Value,
    ) -> Result<Value, String> {
        let Request {
            operation,
            request,
            original_task_id,
        } = serde_json::from_value(args).map_err(|_| INVALID)?;
        if original_task_id.is_some() && operation != RECOVER {
            return Err(INVALID.into());
        }
        let trace = crate::ipc::fresh_trace()?;
        let workbench = app.state::<DesktopLlmWorkbenchState>().runtime_bridge();
        let port = workbench.ocr_port_for_actor(owner.native.owner_person_id.clone());
        require_owner(app, owner)?;

        match operation.as_str() {
            LLM_WORKBENCH_OCR_TASK_START_OPERATION | RECOVER => {
                let mut request: LlmWorkbenchOcrTaskStartRequest =
                    serde_json::from_value(request).map_err(|_| INVALID)?;
                let page = page_for_request(&request)?;
                let relative = image_path(&request.input_path, page)?;
                // Keep the page handle and its parent chain alive across the original admission.
                let input = checked_page(root, &relative, &request.source_sha256)?;
                request.input_path = root
                    .join(relative)
                    .into_os_string()
                    .into_string()
                    .map_err(|_| INPUT_INVALID)?;
                request.validate().map_err(|_| INVALID)?;
                let session = workbench
                    .capture_native_session(owner, &trace)
                    .map_err(|_| PORT_UNAVAILABLE)?;
                require_owner(app, owner)?;
                session.require_current()?;
                let result = if operation == RECOVER {
                    // Rebind only the exact owner-scoped receipt. A lookup miss is
                    // not evidence that the original START was never admitted.
                    if let Some(task_id) = &original_task_id {
                        port.ocr_task_status(
                            &trace,
                            &LlmWorkbenchOcrTaskReference {
                                task_id: task_id.clone(),
                            },
                        )
                        .map_err(|error| safe_code(&error.code))?
                    } else {
                        original_snapshot(
                            port.ocr_task_list(
                                &trace,
                                &LlmWorkbenchOcrTaskListRequest { limit: 100 },
                            )
                            .map_err(|error| safe_code(&error.code))?
                            .tasks,
                            &request,
                        )?
                    }
                } else {
                    if self.tasks.lock().map_err(|_| PORT_UNAVAILABLE)?.len() >= 4096 {
                        return Err(PORT_UNAVAILABLE.into());
                    }
                    // Never choose the per-page forwarding route for a new database OCR job.
                    if !local_ocr_enabled(app, owner)? {
                        return Err(ROUTE_CHANGED.into());
                    }
                    session.require_current()?;
                    port.ocr_task_start(&trace, &request)
                        .map_err(|error| safe_code(&error.code))?
                };
                let admitted = Admission {
                    session,
                    request_id: request.request_id,
                    source_sha256: request.source_sha256,
                };
                require_owner(app, owner)?;
                admitted.session.require_current()?;
                check_snapshot(
                    &result,
                    original_task_id.as_deref().unwrap_or(&result.task_id),
                    &admitted,
                )?;
                if input.snapshot().map_err(|_| RECEIPT_INVALID)?.length != result.source_size_bytes
                {
                    return Err(RECEIPT_INVALID.into());
                }
                if operation != RECOVER
                    && result.execution_kind != LlmWorkbenchOcrExecutionKind::LocalOcr
                {
                    // START has no settings revision guard. A concurrent change may have
                    // already admitted another route; retain the worker's original receipt.
                    let _ = port.ocr_task_cancel(
                        &trace,
                        &LlmWorkbenchOcrTaskCancelRequest {
                            task_id: result.task_id,
                            expected_revision: None,
                        },
                    );
                    return Err(UNAVAILABLE.into());
                }
                let mut tasks = self.tasks.lock().map_err(|_| UNAVAILABLE)?;
                if let Some(previous) = tasks.get(&result.task_id)
                    && (!previous.session.matches_owner(owner)
                        || previous.request_id != admitted.request_id
                        || previous.source_sha256 != admitted.source_sha256)
                {
                    return Err(RECEIPT_INVALID.into());
                }
                if matches!(
                    result.state,
                    LlmWorkbenchOcrTaskState::Failed | LlmWorkbenchOcrTaskState::Cancelled
                ) {
                    tasks.remove(&result.task_id);
                } else {
                    tasks.insert(result.task_id.clone(), admitted);
                }
                encode(result)
            }
            LLM_WORKBENCH_OCR_TASK_STATUS_OPERATION
            | LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION
            | LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION => {
                let cancel = operation == LLM_WORKBENCH_OCR_TASK_CANCEL_OPERATION;
                let (reference, expected_revision) = if cancel {
                    let input: LlmWorkbenchOcrTaskCancelRequest =
                        serde_json::from_value(request).map_err(|_| INVALID)?;
                    (
                        LlmWorkbenchOcrTaskReference {
                            task_id: input.task_id,
                        },
                        input.expected_revision,
                    )
                } else {
                    (serde_json::from_value(request).map_err(|_| INVALID)?, None)
                };
                let admitted = self
                    .tasks
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .get(&reference.task_id)
                    .cloned()
                    .ok_or(NOT_OWNED)?;
                admitted.session.require_current()?;
                if !admitted.session.matches_owner(owner) {
                    return Err(NOT_OWNED.into());
                }
                require_owner(app, owner)?;
                if operation == LLM_WORKBENCH_OCR_TASK_RESULT_OPERATION {
                    let result = port
                        .ocr_task_result(&trace, &reference)
                        .map_err(|error| safe_code(&error.code))?;
                    admitted.session.require_current()?;
                    require_owner(app, owner)?;
                    if result.request_id != admitted.request_id
                        || result.source_sha256 != admitted.source_sha256
                        || !matches!(result.pages.as_slice(), [page] if page.source_sha256 == admitted.source_sha256)
                    {
                        return Err(RECEIPT_INVALID.into());
                    }
                    self.tasks
                        .lock()
                        .map_err(|_| UNAVAILABLE)?
                        .remove(&reference.task_id);
                    return encode(result);
                }
                let result = if cancel {
                    port.ocr_task_cancel(
                        &trace,
                        &LlmWorkbenchOcrTaskCancelRequest {
                            task_id: reference.task_id.clone(),
                            expected_revision,
                        },
                    )
                } else {
                    port.ocr_task_status(&trace, &reference)
                }
                .map_err(|error| safe_code(&error.code))?;
                admitted.session.require_current()?;
                require_owner(app, owner)?;
                check_snapshot(&result, &reference.task_id, &admitted)?;
                if matches!(
                    result.state,
                    LlmWorkbenchOcrTaskState::Failed | LlmWorkbenchOcrTaskState::Cancelled
                ) {
                    self.tasks
                        .lock()
                        .map_err(|_| UNAVAILABLE)?
                        .remove(&reference.task_id);
                }
                encode(result)
            }
            _ => Err(INVALID.into()),
        }
    }
}

fn encode(value: impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|_| RECEIPT_INVALID.into())
}

fn original_snapshot(
    snapshots: Vec<LlmWorkbenchOcrTaskSnapshot>,
    request: &LlmWorkbenchOcrTaskStartRequest,
) -> Result<LlmWorkbenchOcrTaskSnapshot, &'static str> {
    let mut original = snapshots
        .into_iter()
        .filter(|task| task.request_id == request.request_id);
    let found = original.next().ok_or(UNAVAILABLE)?;
    if original.next().is_some() || found.source_sha256 != request.source_sha256 {
        return Err(RECEIPT_INVALID);
    }
    Ok(found)
}

fn page_for_request(request: &LlmWorkbenchOcrTaskStartRequest) -> Result<u32, &'static str> {
    if request.model_id.is_some()
        || request.chat_channel_id.is_some()
        || request.chat_model_id.is_some()
        || request.chat_definition_fingerprint.is_some()
        || request.continuation_hint.is_some()
    {
        return Err(INVALID);
    }
    let (page, nonce) = request
        .request_id
        .strip_prefix("db-ocr-")
        .and_then(|suffix| suffix.split_once('-'))
        .ok_or(INVALID)?;
    if !lower_hex(nonce, 32) {
        return Err(INVALID);
    }
    page.parse::<u32>()
        .ok()
        .filter(|value| *value > 0 && value.to_string() == page)
        .ok_or(INVALID)
}

fn check_snapshot(
    receipt: &LlmWorkbenchOcrTaskSnapshot,
    task_id: &str,
    admission: &Admission,
) -> Result<(), &'static str> {
    if receipt.task_id == task_id
        && receipt.request_id == admission.request_id
        && receipt.source_sha256 == admission.source_sha256
    {
        Ok(())
    } else {
        Err(RECEIPT_INVALID)
    }
}

fn lower_hex(value: &str, count: usize) -> bool {
    value.len() == count
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn image_path(source: &str, page: u32) -> Result<PathBuf, &'static str> {
    let parts: Vec<_> = source.split('/').collect();
    let ["work", sha, "pdf", target, "material", file] = parts.as_slice() else {
        return Err(INPUT_INVALID);
    };
    let prefix = format!("ocr-page-{page}-");
    let nonce = file
        .strip_prefix(&prefix)
        .and_then(|suffix| suffix.strip_suffix(".png"))
        .ok_or(INPUT_INVALID)?;
    if !lower_hex(sha, 64)
        || !lower_hex(target, 64)
        || nonce.len() != 8
        || !nonce
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err(INPUT_INVALID);
    }
    Ok(parts.into_iter().collect())
}

fn checked_page(
    root: &Path,
    relative: &Path,
    digest: &str,
) -> Result<yichen_file_native::NativeFile, &'static str> {
    let mut parent = NativeDirectory::open_trusted(root).map_err(|_| INPUT_INVALID)?;
    for name in relative.parent().ok_or(INPUT_INVALID)?.iter() {
        parent = parent.open_directory(name).map_err(|_| INPUT_INVALID)?;
    }
    let mut file = parent
        .open_file(relative.file_name().ok_or(INPUT_INVALID)?, false)
        .map_err(|_| INPUT_INVALID)?;
    let snapshot = file.snapshot().map_err(|_| INPUT_INVALID)?;
    if !(8..=MAX_PAGE_BYTES).contains(&snapshot.length) {
        return Err(INPUT_INVALID);
    }
    let mut body_hash = Sha256::new();
    let mut offset = 0;
    while offset < snapshot.length {
        let count = (snapshot.length - offset).min(CHUNK_BYTES) as u32;
        let block = file
            .read_range(snapshot, offset, count)
            .map_err(|_| INPUT_INVALID)?;
        if block.len() != count as usize
            || (offset == 0 && !block.starts_with(b"\x89PNG\r\n\x1a\n"))
        {
            return Err(INPUT_INVALID);
        }
        body_hash.update(&block);
        offset += u64::from(count);
    }
    if format!("{:x}", body_hash.finalize()) != digest {
        return Err(INPUT_INVALID);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_ocr_cannot_select_a_provider_or_use_arbitrary_paths() {
        let uri = format!(
            "work/{}/pdf/{}/material/ocr-page-1-a0_b2yx9.png",
            "a".repeat(64),
            "b".repeat(64)
        );
        assert!(image_path(&uri, 1).is_ok());
        assert!(image_path(&uri, 2).is_err());
        assert!(image_path(&uri.replace("/material/", "/../"), 1).is_err());
        assert!(image_path(&format!("I:/owner/{uri}"), 1).is_err());
        let mut request = LlmWorkbenchOcrTaskStartRequest {
            request_id: format!("db-ocr-1-{}", "a".repeat(32)),
            input_path: uri,
            source_sha256: "a".repeat(64),
            model_id: None,
            continuation_hint: None,
            chat_channel_id: None,
            chat_model_id: None,
            chat_definition_fingerprint: None,
        };
        assert_eq!(page_for_request(&request), Ok(1));
        request.model_id = Some("another-model".into());
        assert_eq!(page_for_request(&request), Err(INVALID));
    }

    #[test]
    fn recovery_matches_the_exact_original_page_and_rejects_ambiguity() {
        let request_id = format!("db-ocr-3-{}", "a".repeat(32));
        let digest = "b".repeat(64);
        let request: LlmWorkbenchOcrTaskStartRequest = serde_json::from_value(serde_json::json!({
            "request_id": request_id,
            "input_path": "not-used-in-receipt-lookup.png",
            "source_sha256": digest
        }))
        .unwrap();
        let original: LlmWorkbenchOcrTaskSnapshot = serde_json::from_value(serde_json::json!({
            "protocol": "yichen.llm_workbench.ocr_tasks.v1",
            "task_id": "original",
            "request_id": request_id,
            "state": "succeeded",
            "revision": 3,
            "model_id": "fixture-model",
            "source_sha256": digest,
            "source_size_bytes": 348,
            "attempt_count": 1,
            "created_at_unix_ms": 10,
            "updated_at_unix_ms": 40,
            "cancel_requested": false,
            "resources_released": true,
            "result_available": true
        }))
        .unwrap();
        let other = LlmWorkbenchOcrTaskSnapshot {
            request_id: format!("db-ocr-3-{}", "c".repeat(32)),
            ..original.clone()
        };
        assert_eq!(
            original_snapshot(vec![other.clone(), original.clone()], &request)
                .unwrap()
                .task_id,
            "original"
        );
        assert_eq!(original_snapshot(vec![other], &request), Err(UNAVAILABLE));
        assert_eq!(
            original_snapshot(vec![original.clone(), original.clone()], &request),
            Err(RECEIPT_INVALID)
        );
        let changed = LlmWorkbenchOcrTaskSnapshot {
            source_sha256: "d".repeat(64),
            ..original
        };
        assert_eq!(
            original_snapshot(vec![changed], &request),
            Err(RECEIPT_INVALID)
        );
    }
}
