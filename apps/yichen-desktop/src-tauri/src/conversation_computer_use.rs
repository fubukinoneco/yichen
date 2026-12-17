//! Internal callback for a Workbench-owned, read-only Computer Use capture.

use serde_json::Value;
use tauri::AppHandle;
use yichen_managed_sidecar::ManagedSidecarRuntimeWitness;

use crate::auth::AuthenticatedInterconnectScope;

pub(super) const CAPTURE_ACTION: &str = "computer_use.capture_read_only";

pub(super) fn is_local_available(app: &AppHandle) -> bool {
    #[cfg(windows)]
    {
        use tauri::Manager;

        if crate::ensure_personal_beichen_available(&app.state::<crate::DesktopModeState>()).is_err() {
            return false;
        }
        let state = app.state::<crate::beichen::DesktopBeichenState>();
        let (utility, resources, data) = state.vision_utility_roots();
        utility.is_file() && resources.is_dir() && data.is_dir()
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        false
    }
}

pub(super) fn capture(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    witness: &ManagedSidecarRuntimeWitness,
    payload: Value,
) -> Result<Value, &'static str> {
    #[cfg(windows)]
    { windows::capture(app, scope, witness, payload) }
    #[cfg(not(windows))]
    {
        let _ = (app, scope, witness, payload);
        Err("vision_control.capture_platform_unsupported")
    }
}

#[cfg(windows)]
mod windows {
    use std::{collections::HashMap, path::Path, sync::{Mutex, OnceLock}};

    use base64::Engine as _;
    use serde::Deserialize;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use tauri::Manager;
    use yichen_files::exact_local_read::ExactLocalFileRead;

    use super::*;
    use crate::{
        DesktopIdentityState, DesktopModeState, DesktopWorkspaceState,
        agent_bridge::{DesktopVisionControlState, VisionCaptureBinding, VisionCaptureSource, capture_selected_vision_frame},
        beichen::DesktopBeichenState,
        beichen_computer_use::{DesktopCaptureTargetSelection, resolve_computer_use_capture_target},
        computer_use_preview::{self, ComputerUsePreviewRow, ComputerUsePreviewScope},
        ipc,
    };

    const NOT_STARTED: &str = "computer_use.conversation_capture_not_started";
    const RECEIPT_INVALID: &str = "computer_use.conversation_capture_receipt_invalid";
    const TOO_LARGE: &str = "computer_use.conversation_capture_too_large";
    const MAX_PNG_BYTES: u64 = 1_048_576;
    const MAX_CALLBACK_MS: u64 = 30_000;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SourceScope {
        project_id: String,
        conversation_id: String,
        owner_epoch: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SourcePreviewRow {
        turn_epoch: String,
        attempt_id: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CaptureRequest {
        scope: SourceScope,
        source_turn_id: String,
        capture_id: String,
        preview_row: Option<SourcePreviewRow>,
        deadline_unix_ms: u64,
        target: DesktopCaptureTargetSelection,
    }

    fn is_hex(value: &str, length: usize) -> bool {
        value.len() == length && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    impl CaptureRequest {
        fn validate(&self, now: u64) -> Result<(), &'static str> {
            self.target.validate()?;
            if self.scope.owner_epoch == 0
                || ![&self.scope.project_id, &self.scope.conversation_id, &self.source_turn_id, &self.capture_id]
                    .into_iter().all(|id| is_hex(id, 32))
                || self.deadline_unix_ms <= now || self.deadline_unix_ms > now.saturating_add(MAX_CALLBACK_MS)
            {
                return Err(NOT_STARTED);
            }
            Ok(())
        }
    }

    fn admit_capture(capture_id: &str, now: u64, expires: u64) -> Result<(), &'static str> {
        static SEEN: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
        let mut seen = SEEN.get_or_init(Mutex::default).lock().map_err(|_| NOT_STARTED)?;
        seen.retain(|_, deadline| *deadline > now);
        if seen.len() >= 128 || seen.contains_key(capture_id) {
            return Err(NOT_STARTED);
        }
        seen.insert(capture_id.to_owned(), expires);
        Ok(())
    }

    pub(super) fn capture(
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        witness: &ManagedSidecarRuntimeWitness,
        payload: Value,
    ) -> Result<Value, &'static str> {
        let request: CaptureRequest = serde_json::from_value(payload).map_err(|_| NOT_STARTED)?;
        let now = ipc::unix_time_ms().map_err(|_| NOT_STARTED)?;
        request.validate(now)?;
        let workspace = &scope.native.personal_workspace_id;
        let person = &scope.native.owner_person_id;
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        let current = || {
            identity.check_interconnect_scope(scope)?;
            crate::ensure_personal_beichen_available(&mode)?;
            if !witness.is_current() || ipc::unix_time_ms()? >= request.deadline_unix_ms {
                return Err("computer_use.conversation_capture_scope_changed");
            }
            Ok(())
        };
        current().map_err(|_| NOT_STARTED)?;
        app.state::<DesktopWorkspaceState>().resolve_page(workspace, workspace).map_err(|_| NOT_STARTED)?;
        let beichen = app.state::<DesktopBeichenState>();
        let view = app.state::<DesktopVisionControlState>();
        let _operation = view.try_operation()?;
        admit_capture(&request.capture_id, now, request.deadline_unix_ms)?;
        // The approved selector is resolved once; neither surface ever acquires focus here.
        let target = resolve_computer_use_capture_target(&beichen, person, &request.target, &current)?;
        current().map_err(|_| NOT_STARTED)?;
        target.check().map_err(|_| NOT_STARTED)?;
        let generation = witness.worker_generation();
        let (_, receipt, _) = capture_selected_vision_frame(app, &VisionCaptureBinding {
            person_id: person,
            workspace_id: workspace,
            generation,
            target_kind: target.kind(),
            target_id: target.target_id(),
            resolution: "720p",
            session_id: &request.capture_id,
            source: VisionCaptureSource::ComputerUseReadOnly { selection: &request.target, target: &target },
        }, || { current()?; target.check() })?;
        let (encoded, png) = package_receipt(&receipt, &request, person, workspace, generation)?;
        current()?;
        target.check()?;
        if let (Some(row), Some(captured_at)) = (request.preview_row, receipt["artifact"]["captured_at_unix_ms"].as_u64()) {
            computer_use_preview::record(app, scope, witness, ComputerUsePreviewScope::Workbench {
                project_id: request.scope.project_id, conversation_id: request.scope.conversation_id,
                owner_epoch: request.scope.owner_epoch,
            }, ComputerUsePreviewRow::Workbench {
                turn_id: request.source_turn_id, turn_epoch: row.turn_epoch, attempt_id: row.attempt_id,
            }, captured_at, png);
        }
        Ok(encoded)
    }

    fn package_receipt(
        receipt: &Value, request: &CaptureRequest, person: &str, workspace: &str, generation: u64,
    ) -> Result<(Value, Vec<u8>), &'static str> {
        let artifact = receipt.get("artifact").ok_or(RECEIPT_INVALID)?;
        let attachment = receipt.get("_response_attachments").and_then(Value::as_array)
            .filter(|values| values.len() == 1).and_then(|values| values.first()).ok_or(RECEIPT_INVALID)?;
        let locators = attachment["locators"].as_array().filter(|values| values.len() == 1).ok_or(RECEIPT_INVALID)?;
        let path = locators[0]["value"].as_str().map(Path::new).filter(|path| path.is_absolute()).ok_or(RECEIPT_INVALID)?;
        let size = artifact["size_bytes"].as_u64().filter(|size| *size >= 33).ok_or(RECEIPT_INVALID)?;
        let digest = artifact["content_digest"].as_str().filter(|digest| is_hex(digest, 64)).ok_or(RECEIPT_INVALID)?;
        let view_id = format!("cu-observe-{}", request.capture_id);
        let metadata = &attachment["metadata"];
        if locators[0]["kind"] != "local_path" || locators[0]["temporary"] != true
            || metadata["yichen_computer_use_read_only_capture"] != true
            || metadata["owner_person_id"] != person || metadata["workspace_id"] != workspace
            || metadata["artifact_ref"] != artifact["artifact_ref"] || metadata["content_digest"] != digest
            || artifact["captured_view_id"] != view_id || receipt["observation_target"] != json!(request.target)
            || artifact["generation"].as_u64() != Some(generation) || attachment["size_bytes"].as_u64() != Some(size)
            || artifact["mime_type"] != "image/png" || attachment["mime_type"] != "image/png"
            || receipt.get("frame_ref").is_some()
        {
            return Err(RECEIPT_INVALID);
        }
        if size > MAX_PNG_BYTES {
            return Err(TOO_LARGE);
        }
        let source = ExactLocalFileRead::capture_selected(path).map_err(|_| RECEIPT_INVALID)?;
        if source.length() != size {
            return Err(RECEIPT_INVALID);
        }
        let bytes = source.read_range(0, size as u32).map_err(|_| RECEIPT_INVALID)?;
        if bytes.len() as u64 != size || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
            || format!("{:x}", Sha256::digest(&bytes)) != digest
        {
            return Err(RECEIPT_INVALID);
        }
        let value = json!({"status": "captured", "capture_id": request.capture_id, "byte_length": size, "sha256": digest,
            "bytes_base64": base64::engine::general_purpose::STANDARD.encode(&bytes)});
        Ok((value, bytes))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn private_capture_request_requires_one_selector_and_current_source_bounds() {
            let good = json!({"scope":{"project_id":"1".repeat(32),"conversation_id":"2".repeat(32),"owner_epoch":1},
                "source_turn_id":"3".repeat(32),"capture_id":"4".repeat(32),"deadline_unix_ms":200,
                "target":{"kind":"window","application":"fixture.exe"}});
            let request: CaptureRequest = serde_json::from_value(good.clone()).unwrap();
            assert_eq!(request.validate(100), Ok(()));
            assert!(request.validate(200).is_err());
            let mut with_path = good;
            with_path["target"]["path"] = json!(r"C:\private\fixture.exe");
            assert!(serde_json::from_value::<CaptureRequest>(with_path).is_err());
        }

        #[test]
        fn capture_ids_cannot_be_replayed_while_current() {
            let id = "a".repeat(32);
            assert!(admit_capture(&id, 100, 250).is_ok());
            assert!(admit_capture(&id, 200, 250).is_err());
            assert!(admit_capture(&id, 251, 260).is_ok());
        }
    }
}
