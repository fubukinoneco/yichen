use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use yichen_contracts::{RemoteResponseOutcome, RemoteWireRequest, RemoteWireResponse};
use yichen_interconnect::{RemoteTransportDiagnostic, RemoteTransportErrorKind};

use crate::auth::DesktopIdentityState;

#[path = "interconnect_debug_conversation.rs"]
mod conversation;
pub(crate) use conversation::{
    record_server_conversation_result, record_server_receiver_confirmation, record_server_upload_confirmation,
    verified_conversation_test_scope,
};

const MAX_RECORDS: usize = 512;
const MAX_BYTES: usize = 512 * 1024;
const FILE_NAME: &str = "connection-debug-v1.jsonl";
static WRITER: OnceLock<SyncSender<Message>> = OnceLock::new();
static CONVERSATION_EVIDENCE_ENABLED: OnceLock<()> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);
static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);
thread_local! {
    static OPERATION: Cell<u64> = Cell::new(NEXT_OPERATION.fetch_add(1, Ordering::Relaxed));
    static CONNECTION: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}
#[cfg(test)]
thread_local! {
    static RECORD_CAPTURE: std::cell::RefCell<Option<VecDeque<Record>>> = const { std::cell::RefCell::new(None) };
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    timestamp_unix_ms: u64,
    #[serde(default)]
    local_operation_id: u64,
    stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    listener_metrics: Option<crate::interconnect_runtime::ListenerAdmissionSnapshot>,
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    target: Option<(String, u16)>,
    code: Option<String>,
    #[serde(default)]
    os_error: Option<i32>,
    elapsed_ms: u64,
    endpoint: Option<SocketAddr>,
    candidate_index: Option<usize>,
    correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effect: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispatch_started: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    granted_capabilities_bits: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    close_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conversation_evidence: Option<conversation::Evidence>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlConnectionCloseReason {
    IdleTimeout,
    FrameTimeout,
    PeerClosed,
    ReceiveFailed,
    InvalidRequest,
    SendFailed,
    ServerStopped,
    HandlerEnded,
}

impl ControlConnectionCloseReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdleTimeout => "wire_idle",
            Self::FrameTimeout => "frame_timeout",
            Self::PeerClosed => "peer_closed",
            Self::ReceiveFailed => "receive_failed",
            Self::InvalidRequest => "invalid_request",
            Self::SendFailed => "send_failed",
            Self::ServerStopped => "server_stopped",
            Self::HandlerEnded => "handler_ended",
        }
    }
}

/// The ID names one accepted TLS control connection, not an identity or token.
pub struct ControlConnectionSpan {
    previous: Option<(u64, u64)>,
    endpoint: SocketAddr,
    direction: &'static str,
    reason: ControlConnectionCloseReason,
    started: Instant,
}

impl ControlConnectionSpan {
    pub fn accepted(direction: &'static str, endpoint: SocketAddr) -> Self {
        let id = (crate::ipc::unix_time_ms().unwrap_or(0), NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed));
        let previous = CONNECTION.replace(Some(id));
        record_correlated("control.connection.accepted", None, 0, Some(endpoint), None, None, Some(direction));
        Self { previous, endpoint, direction, reason: ControlConnectionCloseReason::HandlerEnded, started: Instant::now() }
    }

    pub fn close_as(&mut self, reason: ControlConnectionCloseReason) {
        self.reason = reason;
    }
}

impl Drop for ControlConnectionSpan {
    fn drop(&mut self) {
        if let Some(sender) = WRITER.get() {
            let mut record = diagnostic_record("control.connection.closed", None,
                self.started.elapsed().as_millis() as u64, Some(self.endpoint), None, None, Some(self.direction));
            record.close_reason = Some(self.reason.as_str().to_owned());
            send_record(sender, record);
        }
        CONNECTION.set(self.previous);
    }
}

enum Message {
    Record(Record),
    Export(SyncSender<Result<String, &'static str>>),
}

/// Logging is best effort and uses a bounded queue; network threads never wait for disk I/O.
pub fn initialize(logs_directory: &Path, conversation_evidence: bool) {
    if WRITER.get().is_some() {
        return;
    }
    let (sender, receiver) = mpsc::sync_channel(256);
    let path = logs_directory.join(FILE_NAME);
    if std::thread::Builder::new()
        .name("connection-debug".into())
        .spawn(move || {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let mut records = load(&path, conversation_evidence);
            let mut storage_error = None;
            while let Ok(message) = receiver.recv() {
                match message {
                    Message::Record(record) => {
                        records.push_back(record);
                        bound(&mut records);
                        // Drain bursts before writing, without starving an export request.
                        for _ in 0..255 {
                            match receiver.try_recv() {
                                Ok(Message::Record(record)) => {
                                    records.push_back(record);
                                    bound(&mut records);
                                }
                                Ok(Message::Export(reply)) => {
                                    storage_error = persist(&path, &records).err();
                                    let _ = reply.send(encode_export(&records, storage_error));
                                }
                                Err(_) => break,
                            }
                        }
                        storage_error = persist(&path, &records).err();
                    }
                    Message::Export(reply) => {
                        let _ = reply.send(encode_export(&records, storage_error));
                    }
                }
            }
        })
        .is_ok()
    {
        let _ = WRITER.set(sender);
        if conversation_evidence {
            let _ = CONVERSATION_EVIDENCE_ENABLED.set(());
        }
        yichen_interconnect::install_transport_observer(transport_event);
        record("debug.started", None, 0, None, None);
    }
}

pub fn export(identity: &DesktopIdentityState) -> Result<String, &'static str> {
    if !identity.is_authenticated()? {
        return Err("identity.authentication_required");
    }
    let sender = WRITER.get().ok_or("interconnect.debug_unavailable")?;
    let (reply, receiver) = mpsc::sync_channel(1);
    sender
        .try_send(Message::Export(reply))
        .map_err(|_| "interconnect.debug_busy")?;
    receiver
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "interconnect.debug_export_timeout")?
}

pub fn record(
    stage: &'static str,
    code: Option<&str>,
    elapsed_ms: u64,
    endpoint: Option<SocketAddr>,
    candidate_index: Option<usize>,
) {
    record_correlated(
        stage,
        code,
        elapsed_ms,
        endpoint,
        candidate_index,
        None,
        None,
    );
}

pub fn record_correlated(
    stage: &'static str,
    code: Option<&str>,
    elapsed_ms: u64,
    endpoint: Option<SocketAddr>,
    candidate_index: Option<usize>,
    correlation_id: Option<&str>,
    direction: Option<&'static str>,
) {
    record_if_enabled(|| diagnostic_record(
        stage,
        code,
        elapsed_ms,
        endpoint,
        candidate_index,
        correlation_id,
        direction,
    ));
}

pub fn record_command_trace(trace_id: &str) {
    record_if_enabled(|| {
        let mut record = diagnostic_record("interconnect.command_trace", None, 0, None, None, None, None);
        record.trace_id = safe_hex(trace_id, 32).then(|| trace_id.to_owned());
        record
    });
}

fn record_if_enabled(make_record: impl FnOnce() -> Record) {
    #[cfg(test)]
    if RECORD_CAPTURE.with(|records| records.borrow().is_some()) {
        RECORD_CAPTURE.with(|records| records.borrow_mut().as_mut().unwrap().push_back(make_record()));
        return;
    }
    if let Some(sender) = WRITER.get() {
        send_record(sender, make_record());
    }
}

#[cfg(test)]
pub(crate) fn capture_records<T>(operation: impl FnOnce() -> T) -> (T, String) {
    struct RestoreCapture(Option<VecDeque<Record>>);
    impl Drop for RestoreCapture {
        fn drop(&mut self) {
            RECORD_CAPTURE.replace(self.0.take());
        }
    }
    let restore = RestoreCapture(RECORD_CAPTURE.replace(Some(VecDeque::new())));
    let result = operation();
    let records = RECORD_CAPTURE.replace(None).expect("active diagnostic capture");
    drop(restore);
    (result, encode_export(&records, None).expect("diagnostic capture export"))
}

fn diagnostic_record(
    stage: &'static str,
    code: Option<&str>,
    elapsed_ms: u64,
    endpoint: Option<SocketAddr>,
    candidate_index: Option<usize>,
    correlation_id: Option<&str>,
    direction: Option<&'static str>,
) -> Record {
    Record {
        timestamp_unix_ms: crate::ipc::unix_time_ms().unwrap_or(0),
        local_operation_id: OPERATION.get(),
        stage: stage.to_owned(),
        action: None,
        listener_metrics: None,
        direction: direction.map(str::to_owned),
        target: None,
        code: code.map(|code| {
            if stable_code(code) {
                code
            } else {
                "interconnect.debug_code_redacted"
            }
            .to_owned()
        }),
        os_error: None,
        elapsed_ms,
        endpoint,
        candidate_index,
        correlation_id: correlation_id
            .filter(|value| value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned),
        connection_id: if direction == Some("client") { None } else {
            CONNECTION.get().map(|(time, sequence)| format!("{time:016x}{sequence:016x}"))
        },
        ..Record::default()
    }
}

fn send_record(sender: &SyncSender<Message>, record: Record) {
    if sender.try_send(Message::Record(record)).is_err() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
pub struct RequestDiagnostic<'a> {
    pub stage: &'static str,
    pub action: Option<&'static str>,
    effect: Option<yichen_contracts::RemoteRequestEffect>,
    trace_id: Option<&'a str>,
    workspace_id: Option<&'a str>,
    session_id: Option<&'a str>,
}

pub fn request_diagnostic(request: &RemoteWireRequest) -> RequestDiagnostic<'_> {
    let action = match request {
        RemoteWireRequest::Session { request } => {
            if request.operation == yichen_contracts::TRANSFER_MANAGEMENT_OPERATION
                || request.operation == "pdi.appearance.transfer"
            {
                transfer_diagnostic_action(&request.payload)
            } else {
                let value = match request.operation.as_str() {
                    yichen_contracts::WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION => request
                        .payload
                        .get("action")
                        .and_then(serde_json::Value::as_str),
                    yichen_contracts::WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION => request
                        .payload
                        .get("operation")
                        .and_then(serde_json::Value::as_str),
                    operation => Some(operation),
                };
                value.and_then(allowlisted_action)
            }
        }
        _ => None,
    };
    RequestDiagnostic {
        stage: request_stage(request),
        action,
        effect: match request { RemoteWireRequest::Session { request } => Some(request.effect), _ => None },
        trace_id: match request { RemoteWireRequest::Session { request } => Some(&request.trace.trace_id), _ => None },
        workspace_id: match request { RemoteWireRequest::Session { request } => Some(&request.workspace_id), _ => None },
        session_id: match request {
            RemoteWireRequest::Session { request } => match &request.scope {
                yichen_contracts::RemoteRequestScope::Session { session_id } => Some(session_id), _ => None,
            },
            _ => None,
        },
    }
}

fn transfer_diagnostic_action(payload: &serde_json::Value) -> Option<&'static str> {
    use yichen_contracts::TransferManagementRequest as Action;
    let action: Action = serde_json::from_value(payload.clone()).ok()?;
    Some(match action {
        Action::Enqueue { .. } => "transfer.enqueue",
        Action::Query { .. } => "transfer.query",
        Action::Queue { .. } => "transfer.queue",
        Action::VerifiedRanges { .. } => "transfer.verified_ranges",
        Action::RenewTicket { .. } => "transfer.renew_ticket",
        Action::Pause { .. } => "transfer.pause",
        Action::Resume { .. } => "transfer.resume",
        Action::Cancel { .. } => "transfer.cancel",
        Action::FinishUpload { .. } => "transfer.finish_upload",
        Action::PrepareReceiverCommit { .. } => "transfer.prepare_receiver_commit",
        Action::ReceiverReceipt { .. } => "transfer.receiver_receipt",
    })
}

pub fn record_request_correlated(
    diagnostic: RequestDiagnostic<'_>,
    code: Option<&str>,
    elapsed_ms: u64,
    endpoint: Option<SocketAddr>,
    candidate_index: Option<usize>,
    correlation_id: Option<&str>,
    direction: Option<&'static str>,
) {
    let Some(sender) = WRITER.get() else {
        return;
    };
    let mut record = diagnostic_record(
        diagnostic.stage,
        code,
        elapsed_ms,
        endpoint,
        candidate_index,
        correlation_id,
        direction,
    );
    apply_request_diagnostic(&mut record, diagnostic);
    send_record(sender, record);
}

fn apply_request_diagnostic(record: &mut Record, diagnostic: RequestDiagnostic<'_>) {
    record.action = diagnostic
        .action
        .and_then(allowlisted_action)
        .map(str::to_owned);
    record.message_id = record.correlation_id.clone();
    record.trace_id = diagnostic.trace_id.filter(|value| safe_hex(value, 32)).map(str::to_owned);
    record.effect = diagnostic.effect.map(|effect| match effect {
        yichen_contracts::RemoteRequestEffect::ReadOnly => "read_only",
        yichen_contracts::RemoteRequestEffect::Mutation => "mutation",
    }.to_owned());
    record.recovery = diagnostic.action.and_then(yichen_contracts::mobile_server_member_operation)
        .map(|spec| spec.recovery.as_str().to_owned())
        .or_else(|| diagnostic.action.filter(|action| action.starts_with("transfer.")).and(diagnostic.effect).map(|effect| {
            match effect {
                yichen_contracts::RemoteRequestEffect::ReadOnly => "read_only_once",
                yichen_contracts::RemoteRequestEffect::Mutation => "never_replay",
            }.to_owned()
        }));
    record.source_digest = diagnostic.workspace_id.map(|value| yichen_contracts::mobile_server_member_diagnostic_digest(
        yichen_contracts::MobileDiagnosticDigestKind::Source, value));
    record.session_digest = diagnostic.session_id.map(|value| yichen_contracts::mobile_server_member_diagnostic_digest(
        yichen_contracts::MobileDiagnosticDigestKind::Session, value));
    record.dispatch_started = Some(true);
}

/// Authentication carries the grant snapshot. Later requests join it only by
/// the domain-separated session digest; no extra authorization queries occur.
pub fn record_authenticated_session(response: &RemoteWireResponse, message_id: &str, direction: &'static str) {
    let session = match response {
        RemoteWireResponse::AuthenticationResult { result } => &result.session,
        RemoteWireResponse::PersonalDeviceLinkAuthenticationResult { result } => &result.session,
        _ => return,
    };
    let Some(sender) = WRITER.get() else { return; };
    let mut record = diagnostic_record("control.session.authenticated", None, 0, None, None, Some(message_id), Some(direction));
    record.message_id = record.correlation_id.clone();
    record.source_digest = Some(yichen_contracts::mobile_server_member_diagnostic_digest(
        yichen_contracts::MobileDiagnosticDigestKind::Source, &session.workspace_id));
    record.session_digest = Some(yichen_contracts::mobile_server_member_diagnostic_digest(
        yichen_contracts::MobileDiagnosticDigestKind::Session, &session.session_id));
    record.granted_capabilities_bits = Some(yichen_contracts::mobile_server_member_capability_bits(&session.granted_capabilities));
    record.policy_generation = Some(session.policy_generation);
    send_record(sender, record);
}

pub fn record_listener_metrics(
    stage: &'static str,
    code: Option<&str>,
    direction: &'static str,
    metrics: crate::interconnect_runtime::ListenerAdmissionSnapshot,
) {
    let Some(sender) = WRITER.get() else {
        return;
    };
    let mut record = diagnostic_record(stage, code, 0, None, None, None, Some(direction));
    record.listener_metrics = Some(metrics);
    send_record(sender, record);
}

fn allowlisted_action(action: &str) -> Option<&'static str> {
    if let Some(spec) = yichen_contracts::mobile_server_member_operation(action) {
        return Some(spec.action);
    }
    const ACTIONS: &[&str] = &[
        "workspace.page.get",
        "workspace.connection.keepalive",
        "workspace.membership.leave",
        "transfer.enqueue",
        "transfer.query",
        "transfer.queue",
        "transfer.verified_ranges",
        "transfer.renew_ticket",
        "transfer.pause",
        "transfer.resume",
        "transfer.cancel",
        "transfer.finish_upload",
        "transfer.prepare_receiver_commit",
        "transfer.receiver_receipt",
        "pdi.directory",
        "pdi.session_list",
        "pdi.scope_status",
        "pdi.content_capabilities",
        "pdi.content_history_v1",
        "pdi.content_receipt_v1",
        "pdi.content_event_source_v1",
        "pdi.file_capabilities_v1",
        "pdi.file_prepare_v1",
        "pdi.file_receipt_v1",
        "pdi.file_metadata_v1",
        "pdi.session_create",
        "pdi.session_rename",
        "pdi.session_close",
        "pdi.content_publish_v1",
        "pdi.content_ai_publish_v1",
        "pdi.file_publish_v1",
        "pdi.history",
        "pdi.presentation_capabilities_v1",
        "pdi.presentation_history_v1",
        "pdi.receipt",
        "pdi.profile",
        "pdi.pull",
        "pdi.ai_receipt",
        "pdi.participants",
        "pdi.groups",
        "pdi.group_members",
        "pdi.group_receipt",
        "pdi.event_source",
        "pdi.relay_scopes",
        "pdi.roster",
        "pdi.live_poll",
        "pdi.publish",
        "pdi.profile_publish",
        "pdi.ack",
        "pdi.ai_publish",
        "pdi.start_accepting",
        "pdi.stop_accepting",
        "pdi.group_create",
        "pdi.group_dissolve",
        "framework.profile",
        "framework.messages",
        "framework.send",
        "conversation.directory",
        "conversation.framework_profile",
        "conversation.threads_list",
        "conversation.messages_list",
        "conversation.message_send",
        "conversation.read_update",
        "conversation.presence_update",
        "forum.boards_list",
        "forum.tags_list",
        "forum.threads_list",
        "forum.thread_get",
        "forum.thread_create",
        "forum.latest_posts",
        "forum.reply_create",
        "pixel_room.snapshot",
        "pixel_room.document_get",
        "pixel_room.contents_list",
        "pixel_room.presence_list",
        "pixel_room.document_update",
        "pixel_room.content_upsert",
        "pixel_room.content_delete",
        "pixel_room.read_update",
        "pixel_room.presence_update",
        "pixel_room.content_moderate",
        "pixel_room.world_read",
        "pixel_room.world_write_part",
        "pixel_room.asset.upload.begin",
        "pixel_room.asset.upload.chunk",
        "pixel_room.asset.upload.commit",
        "pixel_room.asset.upload.abort",
        "pixel_room.asset.describe",
        "pixel_room.asset.read_range",
        "pixel_room.asset.delete",
        "component.catalog",
        "component.session_close",
        "component.instance_create",
        "component.instance_status_get",
        "component.instance_status_publish",
        "component.content_get",
        "component.content_publish",
        "component.content_patch_reject",
        "component.instance_command_pull",
        "component.instance_command_ack",
        "component.view_activate",
        "component.view_release",
        "component.instance_close",
    ];
    ACTIONS
        .iter()
        .copied()
        .find(|candidate| *candidate == action)
}

fn stable_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.contains('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.')
}

fn safe_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn transport_event(event: &RemoteTransportDiagnostic) {
    let Some(sender) = WRITER.get() else {
        return;
    };
    let target = event
        .target
        .as_ref()
        .filter(|(host, _)| safe_host(host))
        .cloned();
    let record = Record {
        timestamp_unix_ms: crate::ipc::unix_time_ms().unwrap_or(0),
        local_operation_id: OPERATION.get(),
        stage: event.stage.to_owned(),
        action: None,
        listener_metrics: None,
        direction: None,
        target,
        code: event.error.map(transport_code).map(str::to_owned),
        elapsed_ms: event.elapsed_ms,
        os_error: event.os_error,
        endpoint: event.endpoint,
        candidate_index: event.candidate_index,
        correlation_id: None,
        ..Record::default()
    };
    if sender.try_send(Message::Record(record)).is_err() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

fn safe_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
}

fn transport_code(kind: RemoteTransportErrorKind) -> &'static str {
    match kind {
        RemoteTransportErrorKind::InvalidTimeout => "transport.invalid_timeout",
        RemoteTransportErrorKind::NoCandidateAddresses => "transport.no_candidate_addresses",
        RemoteTransportErrorKind::InvalidCandidateAddress => "transport.invalid_candidate_address",
        RemoteTransportErrorKind::AddressResolutionFailed => "transport.address_resolution_failed",
        RemoteTransportErrorKind::TooManyResolvedAddresses => {
            "transport.too_many_resolved_addresses"
        }
        RemoteTransportErrorKind::ConnectTimedOut => "transport.connect_timed_out",
        RemoteTransportErrorKind::ConnectFailed => "transport.connect_failed",
        RemoteTransportErrorKind::TlsConfigurationFailed => "transport.tls_configuration_failed",
        RemoteTransportErrorKind::TlsHandshakeTimedOut => "transport.tls_handshake_timed_out",
        RemoteTransportErrorKind::TlsHandshakeFailed => "transport.tls_handshake_failed",
        RemoteTransportErrorKind::AlpnMismatch => "transport.alpn_mismatch",
        RemoteTransportErrorKind::BindFailed => "transport.bind_failed",
        RemoteTransportErrorKind::AcceptFailed => "transport.accept_failed",
        RemoteTransportErrorKind::ListenerStateUnavailable => {
            "transport.listener_state_unavailable"
        }
        RemoteTransportErrorKind::SocketConfigurationFailed => {
            "transport.socket_configuration_failed"
        }
        RemoteTransportErrorKind::OperationCancelled => "transport.operation_cancelled",
        RemoteTransportErrorKind::ShutdownFailed => "transport.shutdown_failed",
    }
}

pub fn request_stage(request: &RemoteWireRequest) -> &'static str {
    match request {
        RemoteWireRequest::RegistrationPolicyGet { .. } => "server.registration_policy",
        RemoteWireRequest::RegistrationSubmit { .. } => "server.registration_submit",
        RemoteWireRequest::AuthenticationBegin { .. } => "authentication.begin",
        RemoteWireRequest::AuthenticationComplete { .. } => "authentication.complete",
        RemoteWireRequest::PdiClientBegin { .. } => "pdi.authentication_begin",
        RemoteWireRequest::PdiClientComplete { .. } => "pdi.authentication_complete",
        RemoteWireRequest::PersonalDeviceLinkEnrollmentBegin { .. } => "personal.enrollment_begin",
        RemoteWireRequest::PersonalDeviceLinkEnrollmentComplete { .. } => {
            "personal.enrollment_complete"
        }
        RemoteWireRequest::PersonalDeviceLinkEnrollmentCommit { .. } => {
            "personal.enrollment_commit"
        }
        RemoteWireRequest::PersonalDeviceLinkAuthentication { .. } => "personal.authentication",
        RemoteWireRequest::Session { .. } => "session.request",
    }
}

pub fn response_code(response: &RemoteWireResponse) -> Option<&'static str> {
    match response {
        RemoteWireResponse::Failure { error } => Some(crate::interconnect_runtime::map_remote_failure(&error.code)),
        RemoteWireResponse::Session { response } => match &response.outcome {
            RemoteResponseOutcome::Failed { error } => Some(crate::interconnect_runtime::map_remote_failure(&error.code)),
            RemoteResponseOutcome::Succeeded { .. } => None,
        },
        _ => None,
    }
}

pub struct Span {
    stage: &'static str,
    started: Instant,
    previous_operation: u64,
}

impl Span {
    pub fn new(stage: &'static str) -> Self {
        let previous_operation = OPERATION.replace(NEXT_OPERATION.fetch_add(1, Ordering::Relaxed));
        record(stage, Some("interconnect.operation_started"), 0, None, None);
        Self {
            stage,
            started: Instant::now(),
            previous_operation,
        }
    }

    pub fn finish<T>(self, result: Result<T, &'static str>) -> Result<T, &'static str> {
        record(
            self.stage,
            Some(
                result
                    .as_ref()
                    .err()
                    .copied()
                    .unwrap_or("interconnect.command_returned"),
            ),
            self.started.elapsed().as_millis() as u64,
            None,
            None,
        );
        result
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        OPERATION.set(self.previous_operation);
    }
}

fn bound(records: &mut VecDeque<Record>) {
    while records.len() > MAX_RECORDS {
        records.pop_front();
    }
    while serde_json::to_vec(records).map_or(true, |bytes| bytes.len() > MAX_BYTES - MAX_RECORDS) {
        if records.pop_front().is_none() {
            break;
        }
    }
}

fn safe_file(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    return false;
                }
            }
            metadata.is_file() && !metadata.file_type().is_symlink()
        }
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

fn load(path: &Path, conversation_evidence: bool) -> VecDeque<Record> {
    let mut records = VecDeque::new();
    if !safe_file(path) || fs::metadata(path).map_or(true, |m| m.len() > MAX_BYTES as u64) {
        return records;
    }
    if let Ok(file) = fs::File::open(path) {
        for line in BufReader::new(file)
            .lines()
            .take(MAX_RECORDS)
            .map_while(Result::ok)
        {
            if let Ok(record) = serde_json::from_str::<Record>(&line) {
                let accepted = match &record.conversation_evidence {
                    Some(evidence) => conversation_evidence && record.stage == conversation::STAGE && evidence.valid(),
                    None => record.stage != conversation::STAGE,
                };
                if accepted && stable_code(&record.stage)
                    && record
                        .action
                        .as_deref()
                        .is_none_or(|action| allowlisted_action(action).is_some())
                    && record.listener_metrics.is_none_or(|metrics| {
                        (yichen_contracts::SERVER_LISTENER_MIN_CAPACITY
                            ..=yichen_contracts::SERVER_LISTENER_MAX_CAPACITY)
                            .contains(&metrics.connection_capacity)
                            && metrics.active_connections
                                <= u32::from(yichen_contracts::SERVER_LISTENER_MAX_CAPACITY)
                    })
                    && record.code.as_deref().is_none_or(stable_code)
                    && record.correlation_id.as_deref().is_none_or(|id| {
                        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    && record.connection_id.as_deref().is_none_or(|value| safe_hex(value, 32))
                    && record.message_id.as_deref().is_none_or(|value| safe_hex(value, 32))
                    && record.trace_id.as_deref().is_none_or(|value| safe_hex(value, 32))
                    && record.source_digest.as_deref().is_none_or(|value| safe_hex(value, 64))
                    && record.session_digest.as_deref().is_none_or(|value| safe_hex(value, 64))
                    && record.effect.as_deref().is_none_or(|value| matches!(value, "read_only" | "mutation"))
                    && record.recovery.as_deref().is_none_or(|value| matches!(value, "read_only_once" | "never_replay"))
                    && record.granted_capabilities_bits.is_none_or(|bits| bits <= 255)
                    && record.policy_generation.is_none_or(|generation| generation > 0)
                    && record.close_reason.as_deref().is_none_or(|value| matches!(value,
                        "wire_idle" | "frame_timeout" | "peer_closed" | "receive_failed"
                        | "invalid_request" | "send_failed" | "server_stopped" | "handler_ended"))
                    && record
                        .direction
                        .as_deref()
                        .is_none_or(|d| matches!(d, "client" | "personal_host" | "server_host"))
                    && record
                        .target
                        .as_ref()
                        .is_none_or(|(host, port)| safe_host(host) && *port > 0)
                {
                    records.push_back(record);
                }
            }
        }
    }
    bound(&mut records);
    records
}

fn persist(path: &PathBuf, records: &VecDeque<Record>) -> Result<(), &'static str> {
    if !safe_file(path) {
        return Err("interconnect.debug_path_unsafe");
    }
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let mut file = options
        .open(path)
        .map_err(|_| "interconnect.debug_write_failed")?;
    for record in records {
        serde_json::to_writer(&mut file, record).map_err(|_| "interconnect.debug_write_failed")?;
        file.write_all(b"\n")
            .map_err(|_| "interconnect.debug_write_failed")?;
    }
    file.flush().map_err(|_| "interconnect.debug_write_failed")
}

fn encode_export(
    records: &VecDeque<Record>,
    storage_error: Option<&str>,
) -> Result<String, &'static str> {
    serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1, "enabled": true, "records_limit": MAX_RECORDS,
        "bytes_limit": MAX_BYTES, "dropped_records": DROPPED.load(Ordering::Relaxed),
        "storage_error": storage_error, "records": records,
    }))
    .map_err(|_| "interconnect.debug_export_failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_grant_diagnostics_capture_restores_after_panic_and_filters_trace() {
        let (_, output) = capture_records(|| {
            let span = Span::new("server.registration_submit");
            record_command_trace(&"a".repeat(32));
            assert!(std::panic::catch_unwind(|| capture_records(|| {
                let _nested = Span::new("account_grant.member.write");
                panic!("synthetic capture unwind");
            })).is_err());
            record_command_trace("never_export_invalid_trace");
            span.finish(Ok(())).unwrap();
        });
        let export: serde_json::Value = serde_json::from_str(&output).unwrap();
        let records = export["records"].as_array().unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(records[1]["trace_id"], "a".repeat(32));
        assert!(records[2].get("trace_id").is_none());
        assert!(records.iter().all(|record| record["local_operation_id"] == records[0]["local_operation_id"]));
        assert!(!output.contains("account_grant.member.write"));
        assert!(!output.contains("never_export_invalid_trace"));
        let (_, fresh) = capture_records(|| record_command_trace(&"b".repeat(32)));
        let fresh: serde_json::Value = serde_json::from_str(&fresh).unwrap();
        assert_eq!(fresh["records"].as_array().unwrap().len(), 1);
    }

    fn diagnostic_session_request(
        operation: &str,
        payload: serde_json::Value,
    ) -> RemoteWireRequest {
        RemoteWireRequest::Session {
            request: Box::new(yichen_contracts::RemoteRequestEnvelope {
                protocol_version: yichen_contracts::REMOTE_PROTOCOL_CURRENT_VERSION,
                trace: yichen_contracts::TraceContext::root("1".repeat(32), "2".repeat(16))
                    .expect("trace"),
                request_id: "request-01".into(),
                workspace_id: "workspace-01".into(),
                scope: yichen_contracts::RemoteRequestScope::Session {
                    session_id: "never-export-session-token".into(),
                },
                operation: operation.into(),
                effect: yichen_contracts::RemoteRequestEffect::ReadOnly,
                client_time_unix_ms: 1,
                payload,
                idempotency: None,
            }),
        }
    }

    #[test]
    fn connection_debug_actions_are_static_allowlisted_and_never_export_request_arguments() {
        let request = diagnostic_session_request(
            yichen_contracts::WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            serde_json::json!({
                "action": "framework.send", "arguments": {"body": "private-message-content", "password": "private-account-password", "secret": "private-account-token"}
            }),
        );
        let diagnostic = request_diagnostic(&request);
        assert_eq!(diagnostic.stage, "session.request");
        assert_eq!(diagnostic.action, Some("framework.send"));
        let mut record = diagnostic_record(
            diagnostic.stage,
            Some("invalid code contains private-account-password"),
            7,
            None,
            None,
            None,
            Some("client"),
        );
        record.action = diagnostic.action.map(str::to_owned);
        record.listener_metrics = Some(crate::interconnect_runtime::ListenerAdmissionSnapshot {
            connection_capacity: 32,
            active_connections: 3,
            rejected_connections: 4,
            worker_spawn_failures: 1,
        });
        let output = encode_export(&VecDeque::from([record]), None).expect("safe export");
        assert!(output.contains("framework.send"));
        assert!(output.contains("interconnect.debug_code_redacted"));
        assert!(output.contains("active_connections"));
        for secret in [
            "private-message-content",
            "private-account-password",
            "private-account-token",
            "never-export-session-token",
            "arguments",
        ] {
            assert!(!output.contains(secret));
        }
        let unknown = diagnostic_session_request(
            yichen_contracts::WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            serde_json::json!({"action": "private.password.credential"}),
        );
        assert!(request_diagnostic(&unknown).action.is_none());
        let resource = diagnostic_session_request(
            yichen_contracts::WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
            serde_json::json!({"operation": "pixel_room.asset.upload.chunk", "arguments": {"bytes": "private-file-content"}}),
        );
        assert_eq!(
            request_diagnostic(&resource).action,
            Some("pixel_room.asset.upload.chunk")
        );
        assert!(allowlisted_action("component.content_get.private_password").is_none());
    }

    #[test]
    fn connection_debug_pdi_actions_are_finite_and_exclude_payload_and_session() {
        for operation in [
            yichen_interconnect::client::KEEPALIVE_OPERATION,
            "pdi.directory",
            "pdi.session_list",
            "pdi.scope_status",
            "pdi.content_capabilities",
            "pdi.content_history_v1",
            "pdi.content_receipt_v1",
            "pdi.content_event_source_v1",
            "pdi.file_capabilities_v1",
            "pdi.file_prepare_v1",
            "pdi.file_receipt_v1",
            "pdi.file_metadata_v1",
            "pdi.session_create",
            "pdi.session_rename",
            "pdi.session_close",
            "pdi.content_publish_v1",
            "pdi.content_ai_publish_v1",
            "pdi.file_publish_v1",
            "pdi.history",
            "pdi.presentation_capabilities_v1",
            "pdi.presentation_history_v1",
            "pdi.receipt",
            "pdi.profile",
            "pdi.pull",
            "pdi.ai_receipt",
            "pdi.participants",
            "pdi.groups",
            "pdi.group_members",
            "pdi.group_receipt",
            "pdi.event_source",
            "pdi.relay_scopes",
            "pdi.roster",
            "pdi.live_poll",
            "pdi.publish",
            "pdi.profile_publish",
            "pdi.ack",
            "pdi.ai_publish",
            "pdi.start_accepting",
            "pdi.stop_accepting",
            "pdi.group_create",
            "pdi.group_dissolve",
        ] {
            let request = diagnostic_session_request(operation, serde_json::json!({
                "body": "private-pdi-message", "event_id": "private-event-id",
                "source_ref": "private-source-ref", "password": "private-password",
                "reply_to_message_id": "private-anchor-id"
            }));
            let diagnostic = request_diagnostic(&request);
            assert_eq!(diagnostic.stage, "session.request");
            assert_eq!(diagnostic.action, Some(operation));
            let mut record = diagnostic_record(diagnostic.stage, None, 0, None, None, None, Some("personal_host"));
            record.action = diagnostic.action.map(str::to_owned);
            let output = encode_export(&VecDeque::from([record]), None).expect("safe PDI export");
            for secret in ["private-pdi-message", "private-event-id", "private-source-ref", "private-password", "private-anchor-id", "never-export-session-token"] {
                assert!(!output.contains(secret));
            }
        }
        for unknown in [
            "pdi.private-secret",
            "pdi.history.private-secret",
            "pdi.session_create.private-secret",
            "pdi.file_publish_v1.private-secret",
            "workspace.connection.keepalive.private-secret",
        ] {
            assert!(request_diagnostic(&diagnostic_session_request(unknown, serde_json::json!({}))).action.is_none());
        }
    }

    #[test]
    fn connection_debug_includes_failures_nested_inside_session_responses() {
        let trace =
            yichen_contracts::TraceContext::root("1".repeat(32), "2".repeat(16)).expect("trace");
        let error = yichen_contracts::ErrorEnvelope::new(
            "remote.capability_forbidden",
            yichen_contracts::ErrorCategory::Authorization,
            "error.remote.capability_forbidden",
            yichen_contracts::Retryability::Never,
            yichen_contracts::ErrorSeverity::Warning,
            trace.trace_id.clone(),
        )
        .expect("error");
        let response = RemoteWireResponse::Session {
            response: Box::new(yichen_contracts::RemoteResponseEnvelope {
                protocol_version: yichen_contracts::REMOTE_PROTOCOL_CURRENT_VERSION,
                trace,
                request_id: "request-01".into(),
                server_time_unix_ms: 1,
                outcome: RemoteResponseOutcome::Failed {
                    error: Box::new(error),
                },
                idempotency: None,
            }),
        };
        assert_eq!(
            response_code(&response),
            Some("remote.capability_forbidden")
        );
    }

    #[test]
    fn round2_control_diagnostics_bind_safe_action_trace_and_message_to_one_connection() {
        let mut request = diagnostic_session_request(
            yichen_contracts::WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            serde_json::json!({"action": "conversation.presence_update", "arguments": {
                "body": "never-export-body", "credential": "never-export-credential", "ticket": "never-export-ticket"
            }}),
        );
        if let RemoteWireRequest::Session { request } = &mut request {
            request.effect = yichen_contracts::RemoteRequestEffect::Mutation;
        }
        let endpoint = "127.0.0.1:28450".parse().unwrap();
        let mut span = ControlConnectionSpan::accepted("server_host", endpoint);
        let diagnostic = request_diagnostic(&request);
        let mut started = diagnostic_record(diagnostic.stage, Some("interconnect.operation_started"), 0,
            Some(endpoint), None, Some(&"3".repeat(32)), Some("server_host"));
        apply_request_diagnostic(&mut started, diagnostic);
        let mut failed = diagnostic_record(diagnostic.stage, Some("remote.capability_forbidden"), 1,
            Some(endpoint), None, Some(&"3".repeat(32)), Some("server_host"));
        apply_request_diagnostic(&mut failed, diagnostic);
        assert!(started.connection_id.is_some());
        assert_eq!(started.connection_id, failed.connection_id);
        assert_eq!(started.message_id.as_deref(), Some("3".repeat(32).as_str()));
        assert_eq!(started.trace_id.as_deref(), Some("1".repeat(32).as_str()));
        assert_eq!(failed.action.as_deref(), Some("conversation.presence_update"));
        assert_eq!(failed.effect.as_deref(), Some("mutation"));
        assert_eq!(failed.recovery.as_deref(), Some("never_replay"));
        assert_eq!(failed.dispatch_started, Some(true));
        assert!(safe_hex(failed.session_digest.as_deref().unwrap(), 64));
        span.close_as(ControlConnectionCloseReason::IdleTimeout);
        drop(span);
        let next = ControlConnectionSpan::accepted("server_host", endpoint);
        let mut closed = diagnostic_record("control.connection.closed", None, 15_000,
            Some(endpoint), None, None, Some("server_host"));
        closed.close_reason = Some(ControlConnectionCloseReason::IdleTimeout.as_str().to_owned());
        assert_ne!(started.connection_id, closed.connection_id);
        drop(next);
        let export = encode_export(&VecDeque::from([started, failed, closed]), None).unwrap();
        for forbidden in ["never-export-body", "never-export-credential", "never-export-ticket",
            "never-export-session-token", "workspace-01", "arguments"] {
            assert!(!export.contains(forbidden), "{forbidden}");
        }
        let failure = RemoteWireResponse::Failure { error: Box::new(yichen_contracts::ErrorEnvelope::new(
            "private.password.secret", yichen_contracts::ErrorCategory::Authorization,
            "error.private.password.secret", yichen_contracts::Retryability::Never,
            yichen_contracts::ErrorSeverity::Warning, "1".repeat(32)).unwrap()) };
        assert_eq!(response_code(&failure), Some("remote.request_rejected"));
        assert!(transfer_diagnostic_action(&serde_json::json!({"action":"private.password.secret"})).is_none());
        assert_eq!(transfer_diagnostic_action(&serde_json::json!({"action":"queue","after_sequence":0,"limit":1})), Some("transfer.queue"));
    }

    #[test]
    fn connection_debug_bounds_and_export_only_allowlisted_fields() {
        let mut records = VecDeque::new();
        for _ in 0..MAX_RECORDS + 20 {
            records.push_back(Record {
                timestamp_unix_ms: 1,
                local_operation_id: 1,
                stage: "client.candidate".into(),
                action: None,
                listener_metrics: None,
                direction: None,
                target: None,
                code: Some("transport.connect_failed".into()),
                os_error: Some(10061),
                elapsed_ms: 3,
                endpoint: Some("192.0.2.1:28450".parse().expect("diagnostic endpoint")),
                candidate_index: Some(0),
                correlation_id: None,
                ..Record::default()
            });
        }
        bound(&mut records);
        assert_eq!(records.len(), MAX_RECORDS);
        let output = encode_export(&records, None).expect("encode diagnostic export");
        assert!(output.contains("192.0.2.1:28450"));
        for forbidden in [
            "invitation",
            "password",
            "secret",
            "certificate",
            "session_token",
            "body",
        ] {
            assert!(!output.contains(forbidden));
        }
        assert!(!stable_code("password=secret"));
        assert!(!stable_code("remote.error\nprivate data"));
    }

    #[test]
    fn connection_debug_persistence_survives_restart_with_a_bounded_file() {
        let directory = std::env::temp_dir().join(format!(
            "yichen-connection-debug-{}-{}",
            std::process::id(),
            NEXT_OPERATION.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).expect("diagnostic fixture directory");
        let path = directory.join(FILE_NAME);
        let records = VecDeque::from([Record {
            timestamp_unix_ms: 1,
            local_operation_id: 2,
            stage: "personal.enrollment_begin".into(),
            action: None,
            listener_metrics: None,
            direction: Some("personal_host".into()),
            target: None,
            code: Some("personal.join_password_rejected".into()),
            elapsed_ms: 8,
            os_error: None,
            endpoint: Some("192.0.2.2:43210".parse().expect("diagnostic endpoint")),
            candidate_index: None,
            correlation_id: Some("1".repeat(32)),
            ..Record::default()
        }]);
        persist(&path, &records).expect("persist diagnostic records");
        let loaded = load(&path, false);
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].code.as_deref(),
            Some("personal.join_password_rejected")
        );
        assert!(fs::metadata(&path).expect("diagnostic file metadata").len() <= MAX_BYTES as u64);
        let mut injected = serde_json::to_value(&records[0]).expect("diagnostic record JSON");
        injected["invitation_secret"] = serde_json::json!("must-not-be-exported");
        fs::write(
            &path,
            serde_json::to_vec(&injected).expect("injected record bytes"),
        )
        .expect("write invalid record fixture");
        assert!(load(&path, false).is_empty());
        fs::write(&path, vec![b'x'; MAX_BYTES + 1]).expect("write oversized diagnostic fixture");
        assert!(load(&path, false).is_empty());
        fs::remove_file(path).expect("remove diagnostic fixture file");
        fs::remove_dir(directory).expect("remove diagnostic fixture directory");
    }
}
