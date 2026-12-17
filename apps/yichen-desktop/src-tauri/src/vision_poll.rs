use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex, TryLockError,
    atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Manager, State, Webview};
use yichen_contracts::{
    ActivityContextEnvelope, ActivityContextFieldSource, ActivityContextFieldValue,
    ActivitySurfaceKind, BeichenConversationAttachment, BeichenConversationMediaKind,
    BeichenConversationSendRequest, CommandEnvelope, CommandResponseEnvelope, TraceContext,
};
use yichen_transfer::ConversationAttachmentStore;

use crate::agent_bridge::{DesktopVisionControlState, VisionSession, vision_runtime_generation};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen::DesktopBeichenState;
use crate::mode::DesktopModeState;
use crate::workspace_directory::DesktopWorkspaceState;
use crate::{BeichenConversationWorkerInput, ensure_personal_beichen_available, ipc};

const SEND_COMMAND: &str = "beichen.vision_control_poll_send";
const STATUS_COMMAND: &str = "beichen.vision_control_poll_admission";
const POLL_SURFACE: &str = "system:vision_control:active_poll";
const MAX_RECEIPTS: usize = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VisionPollSendPayload {
    request_id: String,
    observation_id: String,
    snapshot: BeichenConversationAttachment,
    activity_context: ActivityContextEnvelope,
    context_text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VisionPollStageBinding {
    pub(crate) observation_id: String,
    pub(crate) request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VisionPollAdmissionPayload {
    request_id: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum VisionPollAdmission {
    Accepted {
        request_id: String,
        session_id: String,
    },
    Rejected {
        request_id: String,
        code: &'static str,
    },
    Unknown {
        request_id: String,
    },
}

#[derive(Clone, PartialEq, Eq)]
struct ReceiptScope {
    epoch: String,
    owner: String,
    workspace: String,
    principal: String,
}

impl From<&AuthenticatedInterconnectScope> for ReceiptScope {
    fn from(scope: &AuthenticatedInterconnectScope) -> Self {
        Self {
            epoch: scope.epoch.clone(),
            owner: scope.native.owner_person_id.clone(),
            workspace: scope.native.personal_workspace_id.clone(),
            principal: scope.native.native_principal_id.clone(),
        }
    }
}

struct RecordedAdmission {
    request_id: String,
    scope: ReceiptScope,
    result: VisionPollAdmission,
}

impl RecordedAdmission {
    fn matches(&self, scope: &ReceiptScope, request_id: &str) -> bool {
        self.request_id == request_id && &self.scope == scope
    }
}

#[derive(Default)]
pub(crate) struct DesktopVisionPollAdmissions {
    receipts: Mutex<VecDeque<RecordedAdmission>>,
    active: Arc<AtomicBool>,
}

struct ActiveVisionPoll(Arc<AtomicBool>);

impl Drop for ActiveVisionPoll {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl DesktopVisionPollAdmissions {
    fn record(
        &self,
        scope: ReceiptScope,
        request_id: &str,
        attempt: impl FnOnce() -> VisionPollAdmission,
    ) -> Result<VisionPollAdmission, &'static str> {
        let mut receipts = self
            .receipts
            .lock()
            .map_err(|_| "vision_control.poll_state_unavailable")?;
        if let Some(previous) = receipts
            .iter()
            .find(|item| item.matches(&scope, request_id))
        {
            // Replaying an IPC receipt never reuses or discards the staged file.
            return Ok(previous.result.clone());
        }
        let result = attempt();
        if receipts.len() == MAX_RECEIPTS {
            receipts.pop_front();
        }
        receipts.push_back(RecordedAdmission {
            request_id: request_id.to_owned(),
            scope,
            result: result.clone(),
        });
        Ok(result)
    }

    fn read(
        &self,
        scope: &ReceiptScope,
        request_id: String,
    ) -> Result<VisionPollAdmission, &'static str> {
        let receipts = match self.receipts.try_lock() {
            Ok(receipts) => receipts,
            Err(TryLockError::WouldBlock) => {
                return Ok(VisionPollAdmission::Unknown { request_id });
            }
            Err(TryLockError::Poisoned(_)) => return Err("vision_control.poll_state_unavailable"),
        };
        Ok(receipts
            .iter()
            .find(|item| item.matches(scope, &request_id))
            .map(|item| item.result.clone())
            .unwrap_or_else(|| VisionPollAdmission::Unknown { request_id }))
    }

    fn claim(&self) -> Result<Arc<ActiveVisionPoll>, &'static str> {
        self.active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "vision_control.poll_busy")?;
        Ok(Arc::new(ActiveVisionPoll(self.active.clone())))
    }
}

#[derive(Clone)]
pub(crate) struct VisionPollRunBinding {
    scope: AuthenticatedInterconnectScope,
    observation: VisionSession,
    attachment_id: String,
    _active: Arc<ActiveVisionPoll>,
}

impl VisionPollRunBinding {
    pub(crate) fn generation(&self) -> u64 {
        self.observation.generation
    }

    pub(crate) fn check_current(&self, app: &AppHandle) -> Result<(), &'static str> {
        self.with_current(app, || Ok(()))
    }

    pub(crate) fn with_current<T>(
        &self,
        app: &AppHandle,
        effect: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
        app.state::<DesktopIdentityState>()
            .with_current_interconnect_scope(&self.scope, |_| {
                app.state::<DesktopVisionControlState>()
                    .with_current_observation(&self.observation, effect)
            })
    }

    pub(crate) fn retire_snapshot(&self, app: &AppHandle) {
        if let Ok(now) = ipc::unix_time_ms() {
            // This is the original temporary staged path, not a materialized copy.
            // Transfer TTL is the fallback if cleanup is interrupted.
            let _ = app.state::<ConversationAttachmentStore>().discard(
                &self.scope.native.owner_person_id,
                &self.attachment_id,
                now,
            );
        }
    }
}

pub(crate) fn validate_request_id(request_id: &str) -> Result<(), &'static str> {
    if request_id
        .strip_prefix("vision-poll-")
        .is_some_and(|suffix| {
            suffix.len() == 16
                && suffix
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        Ok(())
    } else {
        Err("vision_control.poll_request_invalid")
    }
}

fn observation_context(
    mut activity: ActivityContextEnvelope,
    workspace_id: &str,
    text: &str,
) -> Result<ActivityContextEnvelope, &'static str> {
    const INVALID: &str = "vision_control.poll_context_invalid";
    let context = &mut activity.projection;
    if context.surface.kind != ActivitySurfaceKind::SystemSurface
        || context.surface.surface_id != POLL_SURFACE
        || !context
            .workspace
            .as_ref()
            .is_some_and(|workspace| workspace.workspace_id == workspace_id)
    {
        return Err(INVALID);
    }
    context.fields.retain(|field| {
        matches!(
            field.key.as_str(),
            "vision_control.observation_start" | "vision_control.observation_end"
        )
    });
    let offset = |key| {
        context
            .fields
            .iter()
            .find(|field| field.key == key)
            .filter(|field| {
                field.source == ActivityContextFieldSource::System
                    && field.committed_revision.is_none()
            })
            .and_then(|field| match field.value {
                ActivityContextFieldValue::Integer(value) => usize::try_from(value).ok(),
                _ => None,
            })
    };
    if context.fields.len() != 2
        || !matches!(
            (offset("vision_control.observation_start"), offset("vision_control.observation_end")),
            (Some(start), Some(end)) if 0 < start && start < end && end < text.trim().chars().count()
        )
    {
        return Err(INVALID);
    }
    context.component = None;
    context.selection = None;
    context.available_capabilities.clear();
    activity.authorized_objects.clear();
    activity.validate().map_err(|_| INVALID)?;
    Ok(activity)
}

#[tauri::command]
pub(crate) fn beichen_vision_control_poll_send(
    app: AppHandle,
    webview: Webview,
    request: CommandEnvelope<VisionPollSendPayload>,
) -> Result<CommandResponseEnvelope<VisionPollAdmission>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != SEND_COMMAND || !crate::ipc_caller::is_main_renderer(&webview) {
        return Err("vision_control.native_panel_required");
    }
    let request_id = request.payload.request_id.clone();
    validate_request_id(&request_id)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let identity = app.state::<DesktopIdentityState>();
    let admission = match identity.authenticated_interconnect_scope() {
        Ok(Some(scope)) => app.state::<DesktopVisionPollAdmissions>().record(
            (&scope).into(),
            &request_id,
            || match admit_poll(
                &app,
                &identity,
                scope.clone(),
                trace.clone(),
                request.payload,
            ) {
                Ok(session_id) => VisionPollAdmission::Accepted {
                    request_id: request_id.clone(),
                    session_id,
                },
                Err(code) => VisionPollAdmission::Rejected {
                    request_id: request_id.clone(),
                    code,
                },
            },
        )?,
        Ok(None) => VisionPollAdmission::Rejected {
            request_id,
            code: "identity.authentication_required",
        },
        Err(code) => VisionPollAdmission::Rejected { request_id, code },
    };
    CommandResponseEnvelope::succeeded(trace, request.command_id, admission)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn beichen_vision_control_poll_admission(
    webview: Webview,
    identity: State<'_, DesktopIdentityState>,
    receipts: State<'_, DesktopVisionPollAdmissions>,
    request: CommandEnvelope<VisionPollAdmissionPayload>,
) -> Result<CommandResponseEnvelope<VisionPollAdmission>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != STATUS_COMMAND || !crate::ipc_caller::is_main_renderer(&webview) {
        return Err("vision_control.native_panel_required");
    }
    let request_id = request.payload.request_id;
    validate_request_id(&request_id)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let admission = receipts.read(&(&scope).into(), request_id)?;
    identity.check_interconnect_scope(&scope)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, admission)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn admit_poll(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    scope: AuthenticatedInterconnectScope,
    trace: TraceContext,
    input: VisionPollSendPayload,
) -> Result<String, &'static str> {
    let native = &scope.native;
    let person_id = &native.owner_person_id;
    let workspace_id = &native.personal_workspace_id;
    ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
    app.state::<DesktopWorkspaceState>()
        .resolve_page(workspace_id, workspace_id)?;
    let beichen = app.state::<DesktopBeichenState>();
    let vision = app.state::<DesktopVisionControlState>();
    let _profile = beichen.try_normal_profile_read(person_id)?;
    let observation = vision.authorized_session(person_id, workspace_id)?;
    if !observation.matches_scope(&scope)
        || observation.session_id != input.observation_id
        || observation.generation != vision_runtime_generation(&beichen, person_id)?
    {
        return Err("vision_control.session_ended");
    }
    if input.snapshot.media_kind != BeichenConversationMediaKind::Image
        || input.snapshot.mime_type.as_deref() != Some("image/png")
        || !input.snapshot.temporary
    {
        return Err("vision_control.poll_snapshot_unverified");
    }
    let session_id = format!(
        "vision-control-sentinel-{}-{}",
        ipc::random_hex(8)?,
        input.request_id
    );
    let conversation = BeichenConversationSendRequest {
        request_id: input.request_id,
        session_id: session_id.clone(),
        text: String::new(),
        attachments: Vec::new(),
        context_attachments: vec![input.snapshot],
        activity_context: observation_context(
            input.activity_context,
            workspace_id,
            &input.context_text,
        )?,
        context_text: input.context_text,
        speech_input: false,
        speech_output: false,
        speech_voice_id: None,
        interaction_response: None,
    };
    conversation
        .validate()
        .map_err(|_| "beichen.conversation_request_invalid")?;
    let attachment_id = conversation.context_attachments[0].attachment_id.clone();
    let now = ipc::unix_time_ms()?;
    let attachments = app
        .state::<ConversationAttachmentStore>()
        .materialize_for_sidecar(person_id, &conversation.context_attachments, now)
        .map_err(crate::map_conversation_transfer_error)?;
    let mut visibility = beichen.personal_tool_visibility(person_id, Some(workspace_id))?;
    visibility.visible_provider_modules = Some(Default::default());
    visibility.granted_permissions.clear();
    let payload = json!({
        "text": "",
        "session_id": session_id,
        "actor_id": person_id,
        "actor_name": native.display_name,
        "workspace_id": workspace_id,
        "native_principal_id": native.native_principal_id,
        "activity_context": conversation.activity_context,
        "attachments": [],
        "context_text": conversation.context_text,
        "context_attachments": attachments,
        "vision_capture_modes": { (attachment_id.as_str()): "vision_only" },
        "speech_input": false,
        "speech_output": false,
    });
    let active = app.state::<DesktopVisionPollAdmissions>().claim()?;
    let cancellation = identity.with_current_interconnect_scope(&scope, |_| {
        vision.admit_staged_poll_capture(
            &observation,
            &conversation.request_id,
            &attachment_id,
            || {
                beichen.begin_vision_poll_conversation(
                    &conversation.request_id,
                    person_id,
                    observation.generation,
                )
            },
        )
    })?;
    crate::spawn_beichen_conversation_worker(
        app.clone(),
        BeichenConversationWorkerInput {
            request_id: conversation.request_id,
            trace,
            payload,
            user_attachments: Vec::new(),
            tool_visibility: Some(visibility),
            native_browser_identity: None,
            host_command_operator: false,
            cancellation,
            repair_mode: false,
            vision_poll: Some(VisionPollRunBinding {
                scope,
                observation,
                attachment_id,
                _active: active,
            }),
        },
    );
    Ok(session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> ReceiptScope {
        ReceiptScope {
            epoch: "login-a".into(),
            owner: "owner".into(),
            workspace: "workspace".into(),
            principal: "principal".into(),
        }
    }

    #[test]
    fn vision_poll_receipt_is_bounded_owner_local_and_does_not_repeat_admission() {
        let state = DesktopVisionPollAdmissions::default();
        let owner = owner();
        let id = "vision-poll-0123456789abcdef";
        let accepted = VisionPollAdmission::Accepted {
            request_id: id.into(),
            session_id: "hidden".into(),
        };
        assert_eq!(
            state.read(&owner, id.into()),
            Ok(VisionPollAdmission::Unknown {
                request_id: id.into()
            })
        );
        assert_eq!(
            state.record(owner.clone(), id, || accepted.clone()),
            Ok(accepted.clone())
        );
        assert_eq!(
            state.record(owner.clone(), id, || panic!(
                "duplicate must not start another poll"
            )),
            Ok(accepted)
        );
        let dispatching = state.receipts.lock().unwrap();
        assert_eq!(
            state.read(&owner, id.into()),
            Ok(VisionPollAdmission::Unknown {
                request_id: id.into()
            })
        );
        drop(dispatching);
        let other_login = ReceiptScope {
            epoch: "login-b".into(),
            ..owner.clone()
        };
        assert_eq!(
            state.read(&other_login, id.into()),
            Ok(VisionPollAdmission::Unknown {
                request_id: id.into()
            })
        );
        let rejected_id = "vision-poll-fedcba9876543210";
        let rejected = VisionPollAdmission::Rejected {
            request_id: rejected_id.into(),
            code: "vision_control.session_ended",
        };
        state
            .record(owner.clone(), rejected_id, || rejected.clone())
            .unwrap();
        assert_eq!(state.read(&owner, rejected_id.into()), Ok(rejected));
        for index in 0..MAX_RECEIPTS {
            let request_id = format!("vision-poll-{index:016x}");
            state
                .record(owner.clone(), &request_id, || {
                    VisionPollAdmission::Rejected {
                        request_id: request_id.clone(),
                        code: "vision_control.poll_busy",
                    }
                })
                .unwrap();
        }
        assert_eq!(
            state.read(&owner, id.into()),
            Ok(VisionPollAdmission::Unknown {
                request_id: id.into()
            })
        );
    }

    #[test]
    fn vision_poll_claim_is_held_until_last_worker_owner_retires() {
        let state = DesktopVisionPollAdmissions::default();
        let first = state.claim().unwrap();
        let worker = first.clone();
        drop(first);
        assert!(matches!(state.claim(), Err("vision_control.poll_busy")));
        drop(worker);
        assert!(state.claim().is_ok());
    }

    #[test]
    fn vision_poll_context_drops_caller_capabilities_and_checks_caption_span_and_source() {
        let activity = serde_json::from_value::<ActivityContextEnvelope>(json!({
            "projection": {
                "schema_version": 1,
                "surface": {"kind": "system_surface", "surface_id": POLL_SURFACE, "title": "Vision"},
                "workspace": {"workspace_id": "workspace", "display_name": "Workspace"},
                "component": null, "selection": null,
                "available_capabilities": ["untrusted.tool"],
                "fields": [
                    {"key":"vision_control.observation_start", "source":"system", "value":{"type":"integer","value":1}, "committed_revision":null},
                    {"key":"vision_control.observation_end", "source":"system", "value":{"type":"integer","value":2}, "committed_revision":null},
                    {"key":"other.source", "source":"system", "value":{"type":"boolean","value":true}, "committed_revision":null}
                ]
            },
            "authorized_objects": []
        })).unwrap();
        let normalized = observation_context(activity.clone(), "workspace", "a\u{1f600}b").unwrap();
        assert!(normalized.projection.available_capabilities.is_empty());
        assert_eq!(normalized.projection.fields.len(), 2);
        assert!(observation_context(activity.clone(), "other-workspace", "abc").is_err());
        assert!(observation_context(activity, "workspace", "ab").is_err());
    }
}
