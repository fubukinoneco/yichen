//! A narrow supervisor lane on the same authenticated pipe and worker.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Write};
use std::process::ChildStdin;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use yichen_contracts::{SidecarHostRequest, SidecarInboundFrame, SidecarOutboundFrame, SidecarRequest, TraceContext};
use yichen_process_native::KillOnCloseJob;

use super::{
    ManagedSidecarError, ManagedSidecarErrorKind as Kind, ManagedSidecarRuntimeWitness,
    SIDECAR_MAX_FRAME_BYTES, SIDECAR_PROTOCOL_VERSION, host_response_frame, invoke_host_request_handler, random_hex,
};

#[path = "workbench_rechecks.rs"]
mod workbench_rechecks;

pub const MANAGED_SIDECAR_CHANNEL_STATE_OPERATION: &str = "host.beichen.channels.state";
const WORKBENCH_SEQUENCE_MCP_GATE_OPERATION: &str = "host.workbench.sequence.mcp_gate";
const BEICHEN_AUTONOMOUS_TOOL_CHECK: &str = "host.beichen.autonomous_tool.check";
const WORKBENCH_SEQUENCE_EDIT_GATE_OPERATION: &str = "host.workbench.sequence.edit_gate";
pub(super) const PRIVATE_CHANNEL_REQUEST_PREFIX: &str = "private-channel-state-";
pub(super) const PRIVATE_SEQUENCE_REQUEST_PREFIX: &str = "private-workbench-sequence-";
pub(super) const PRIVATE_FURNACE_REQUEST_PREFIX: &str = "private-furnace-";
pub const MANAGED_SIDECAR_FURNACE_HOST_ROUTE: &str = "workbench-native-furnace";
pub const MANAGED_SIDECAR_FURNACE_EFFECT_ROUTE: &str = "beichen-native-furnace-authority";
pub const MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES: usize = 1024 * 1024;
const FURNACE_GENERAL_SLOTS: usize = 24;
const FURNACE_CONTROL_SLOTS: usize = 8;
const MAX_CONTROL_FRAME: usize = 65_536;
const MAX_SEQUENCE_REQUEST_FRAME: usize = 128 * 1024;
const MAX_SEQUENCE_REPLY_BYTES: u32 = 640 * 1024;
const MAX_SEQUENCE_MCP_GATE_FRAME: usize = 8192;
const MAX_SEQUENCE_MCP_GATE_REPLY_BYTES: u32 = 1024;

type WriteResult = Result<(), ManagedSidecarError>;

struct WriteFrame {
    bytes: Vec<u8>,
    requires_ready: bool,
    sent: Option<SyncSender<WriteResult>>,
}

struct PendingReply {
    request_id: String,
    revision: u64,
    reply: SyncSender<bool>,
}

struct SequenceReply {
    id: String,
    catalog_read: bool,
    reply: SyncSender<Result<Value, ManagedSidecarSequenceError>>,
}

struct FurnaceReply {
    control: bool,
    interactive_check: Option<workbench_rechecks::CheckScope>,
    reply: SyncSender<Result<Value, ManagedSidecarFurnaceError>>,
}

type FurnaceHostHandler = Arc<dyn Fn(&SidecarHostRequest) -> Result<Value, String> + Send + Sync>;

struct FurnaceHostRoute {
    parent_id: &'static str,
    handler: FurnaceHostHandler,
}

#[derive(Default)]
struct Queue {
    closed: bool,
    shutdown: Option<(Instant, WriteFrame)>,
    ready: bool,
    revision: u64,
    admission_floor: u64,
    normal: Option<WriteFrame>,
    priority: Option<WriteFrame>,
    pending: Option<PendingReply>,
    sequence: Option<(String, WriteFrame)>,
    sequence_pending: Option<SequenceReply>,
    sequence_revoked: bool,
    furnace: VecDeque<(String, WriteFrame)>,
    furnace_control: VecDeque<(String, WriteFrame)>,
    furnace_pending: BTreeMap<String, FurnaceReply>,
    furnace_revoked: bool,
    furnace_host: Option<FurnaceHostRoute>,
    furnace_host_replies: VecDeque<(bool, WriteFrame)>,
    furnace_host_live: [usize; 2],
    workbench_reads: workbench_rechecks::ReadMailbox,
}

impl Queue {
    fn close(&mut self) {
        self.closed = true;
        self.ready = false;
        self.shutdown.take();
        self.normal.take();
        self.priority.take();
        self.pending.take();
        self.sequence.take();
        self.sequence_pending.take();
        self.furnace.clear();
        self.furnace_control.clear();
        self.furnace_pending.clear();
        self.furnace_host.take();
        self.furnace_host_replies.clear();
        self.workbench_reads = Default::default();
    }
}

#[derive(Default)]
struct JobState {
    owned: Option<KillOnCloseJob>,
    isolating: bool,
    empty: bool,
}

pub(super) struct PriorityPipe {
    queue: Mutex<Queue>,
    queued: Condvar,
    job: Mutex<JobState>,
}

impl PriorityPipe {
    fn close(&self) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.close();
            self.queued.notify_all();
        }
    }

    pub(super) fn reader_ended(&self) {
        self.close();
    }

    pub(super) fn receive_private_reply(&self, frame: &SidecarOutboundFrame) -> bool {
        let (request_id, result) = match frame {
            SidecarOutboundFrame::Result(result) => {
                (Some(result.request_id.as_str()), Some(result))
            }
            SidecarOutboundFrame::Failure(failure) => (failure.request_id.as_deref(), None),
            SidecarOutboundFrame::Event(event) => (Some(event.request_id.as_str()), None),
            SidecarOutboundFrame::CancelAccepted(cancel) => {
                (Some(cancel.request_id.as_str()), None)
            }
            _ => (None, None),
        };
        if let Some(id) = request_id.filter(|id| id.starts_with(PRIVATE_FURNACE_REQUEST_PREFIX)) {
            if let Ok(mut queue) = self.queue.lock()
                && let Some(pending) = queue.furnace_pending.remove(id)
            {
                use ManagedSidecarFurnaceError as Error;
                let result = match frame {
                    SidecarOutboundFrame::Result(result) if result.sequence == 0 && result.payload.is_object()
                        && serde_json::to_vec(&result.payload).is_ok_and(|bytes| bytes.len() <= MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES) => {
                        Ok(result.payload.clone())
                    }
                    SidecarOutboundFrame::Failure(failure) if failure.code.starts_with("furnace.") => {
                        Err(Error::Rejected(failure.code.clone()))
                    }
                    SidecarOutboundFrame::Failure(failure) if failure.code == "sidecar.furnace_concurrency_limit_reached" => {
                        Err(Error::Busy)
                    }
                    _ => Err(Error::OutcomeUnknown),
                };
                let _ = pending.reply.try_send(result);
            }
            return true;
        }
        if let Some(id) = request_id.filter(|id| id.starts_with(PRIVATE_SEQUENCE_REQUEST_PREFIX)) {
            if let Ok(mut queue) = self.queue.lock()
                && queue.sequence_pending.as_ref().is_some_and(|pending| pending.id == id)
                && let Some(pending) = queue.sequence_pending.take()
            {
                let result = match frame {
                    // Beichen emits this unsequenced refusal before starting the reserved worker.
                    SidecarOutboundFrame::Failure(failure) if pending.catalog_read
                        && failure.protocol_version == SIDECAR_PROTOCOL_VERSION && failure.sequence.is_none()
                        && failure.code == "sidecar.reserved_concurrency_limit_reached"
                        && failure.retryable && failure.retry_after_ms.is_none() => Err(ManagedSidecarSequenceError::Busy),
                    _ => result.filter(|result| result.sequence == 0 && result.payload.is_object())
                        .map(|result| result.payload.clone())
                        .ok_or(ManagedSidecarSequenceError::OutcomeUnknown),
                };
                let _ = pending.reply.try_send(result);
            }
            return true;
        }
        let Some(id) = request_id.filter(|id| id.starts_with(PRIVATE_CHANNEL_REQUEST_PREFIX))
        else {
            return false;
        };
        if let Ok(mut queue) = self.queue.lock()
            && queue
                .pending
                .as_ref()
                .is_some_and(|pending| pending.request_id == id)
            && let Some(pending) = queue.pending.take()
        {
            let accepted = result.is_some_and(|result| {
                result.sequence == 0
                    && result.payload == json!({"state_revision": pending.revision})
            });
            let _ = pending.reply.try_send(accepted);
        }
        // Never feed a late supervisor frame into a business request.
        true
    }

    pub(super) fn receive_furnace_host_request(self: &Arc<Self>, frame: &SidecarOutboundFrame) -> bool {
        let SidecarOutboundFrame::HostRequest(request) = frame else { return false };
        if !matches!(request.parent_request_id.as_str(),
            MANAGED_SIDECAR_FURNACE_HOST_ROUTE | MANAGED_SIDECAR_FURNACE_EFFECT_ROUTE)
        {
            return false;
        }
        let Some(action) = ManagedSidecarFurnaceOperation::from_callback(&request.operation) else {
            return true;
        };
        let control = action.is_control();
        let index = usize::from(control);
        let limit = if control { FURNACE_CONTROL_SLOTS } else { FURNACE_GENERAL_SLOTS };
        let handler = {
            let Ok(mut queue) = self.queue.lock() else { return true };
            if queue.closed {
                return true;
            }
            let handler = queue.furnace_host.as_ref()
                .filter(|route| route.parent_id == request.parent_request_id)
                .map(|route| Arc::clone(&route.handler));
            if queue.furnace_host_live[index] >= limit {
                // A caller already accounts for this bounded lost reply. Do
                // not grow a second mailbox to send overload responses.
                return true;
            }
            queue.furnace_host_live[index] += 1;
            handler
        };
        let pipe = Arc::clone(self);
        let owned = request.clone();
        if thread::Builder::new().name("sidecar-furnace-host".into()).spawn(move || {
            let result = handler.map_or_else(|| Err("furnace.unavailable".to_owned()), |handler| {
                invoke_host_request_handler(|| handler(&owned))
            });
            pipe.furnace_host_response(&owned, control, result);
        }).is_err() {
            self.furnace_host_response(request, control, Err("furnace.busy".to_owned()));
        }
        true
    }

    fn furnace_host_response(&self, request: &SidecarHostRequest, control: bool, result: Result<Value, String>) {
        let response = host_response_frame(request, result).frame;
        let bytes = encode_frame(&response, MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES + MAX_CONTROL_FRAME);
        if let Ok(mut queue) = self.queue.lock() {
            if let Ok(bytes) = bytes && !queue.closed {
                let frame = WriteFrame { bytes, requires_ready: false, sent: None };
                if control {
                    queue.furnace_host_replies.push_front((control, frame));
                } else {
                    queue.furnace_host_replies.push_back((control, frame));
                }
                self.queued.notify_one();
            } else {
                queue.furnace_host_live[usize::from(control)] -= 1;
            }
        }
    }

    fn writer_loop(&self, mut input: ChildStdin) {
        loop {
            let work = self
                .queue
                .lock()
                .ok()
                .and_then(|queue| {
                    self.queued
                        .wait_while(queue, |queue| {
                            !queue.closed && queue.priority.is_none()
                                && queue.normal.is_none() && queue.sequence.is_none()
                                && queue.furnace.is_empty() && queue.furnace_control.is_empty()
                                && queue.furnace_host_replies.is_empty()
                                && !queue.workbench_reads.has_reply()
                        })
                        .ok()
                })
                .and_then(|mut queue| {
                    if queue.closed {
                        return queue.shutdown.take()
                            .filter(|(deadline, _)| Instant::now() < *deadline)
                            .map(|(_, frame)| (frame, true));
                    }
                    let frame = queue.priority.take()
                        .or_else(|| queue.furnace_control.pop_front().map(|(_, frame)| frame))
                        .or_else(|| queue.furnace_host_replies.pop_front().map(|(control, frame)| {
                            queue.furnace_host_live[usize::from(control)] -= 1;
                            frame
                        }))
                        .or_else(|| queue.normal.take())
                        .or_else(|| queue.take_workbench_reply())
                        .or_else(|| queue.sequence.take().map(|(_, frame)| frame))
                        .or_else(|| queue.furnace.pop_front().map(|(_, frame)| frame))?;
                    let admitted = !frame.requires_ready || queue.ready;
                    Some((frame, admitted))
                });
            let Some((frame, admitted)) = work else { break };
            if !admitted {
                if let Some(sent) = frame.sent {
                    let _ = sent.try_send(Err(ManagedSidecarError::new(Kind::RuntimeNotReady)));
                }
                continue;
            }
            let result = input.write_all(&frame.bytes).and_then(|()| input.flush());
            let failed = result.is_err();
            if let Some(sent) = frame.sent {
                let _ = sent.try_send(
                    result.map_err(|error| ManagedSidecarError::io(Kind::ProtocolFailed, error)),
                );
            }
            if failed {
                self.close();
                break;
            }
        }
    }
}

pub(super) struct PriorityInput {
    pipe: Arc<PriorityPipe>,
    writer: Option<JoinHandle<()>>,
}

impl PriorityInput {
    pub(super) fn start(
        input: ChildStdin,
        job: KillOnCloseJob,
    ) -> Result<Self, (io::Error, KillOnCloseJob)> {
        let pipe = Arc::new(PriorityPipe {
            queue: Mutex::new(Queue::default()),
            queued: Condvar::new(),
            job: Mutex::new(JobState::default()),
        });
        let worker = Arc::clone(&pipe);
        let writer = match thread::Builder::new()
            .name("sidecar-priority-stdin".into())
            .spawn(move || worker.writer_loop(input))
        {
            Ok(writer) => writer,
            Err(error) => return Err((error, job)),
        };
        pipe.job.lock().expect("unshared new job slot").owned = Some(job);
        Ok(Self {
            pipe,
            writer: Some(writer),
        })
    }

    pub(super) fn reader(&self) -> Arc<PriorityPipe> {
        Arc::clone(&self.pipe)
    }

    pub(super) fn port(
        &self,
        witness: ManagedSidecarRuntimeWitness,
    ) -> ManagedSidecarChannelStatePort {
        ManagedSidecarChannelStatePort {
            pipe: Arc::clone(&self.pipe),
            witness,
        }
    }

    pub(super) fn sequence_port(
        &self, witness: ManagedSidecarRuntimeWitness,
    ) -> ManagedSidecarSequencePort {
        ManagedSidecarSequencePort { pipe: Arc::clone(&self.pipe), witness }
    }

    pub(super) fn furnace_port(
        &self, witness: ManagedSidecarRuntimeWitness, effect_gate: bool,
    ) -> ManagedSidecarFurnacePort {
        ManagedSidecarFurnacePort { pipe: Arc::clone(&self.pipe), witness, effect_gate }
    }

    pub(super) fn register_furnace_host(
        &self, parent_id: &'static str, handler: FurnaceHostHandler,
    ) -> WriteResult {
        let mut queue = self.pipe.queue.lock().map_err(|_| disconnected())?;
        if queue.closed {
            return Err(disconnected());
        }
        if queue.furnace_host.is_some() {
            return Err(ManagedSidecarError::new(Kind::HostRequestRouteAlreadyRegistered));
        }
        queue.furnace_host = Some(FurnaceHostRoute { parent_id, handler });
        Ok(())
    }

    pub(super) fn contained(&self) -> bool {
        self.pipe
            .job
            .lock()
            .is_ok_and(|job| job.owned.is_some() || job.isolating)
    }

    pub(super) fn write_normal(&self, frame: &SidecarInboundFrame) -> WriteResult {
        self.queue_normal_write(frame)?.recv().map_err(|_| disconnected())?
    }

    /// For deadline-bound control frames. On expiry the caller must account for
    /// a write already queued or in progress; it must not resend the frame.
    pub(super) fn write_normal_before(&self, frame: &SidecarInboundFrame, deadline: Instant) -> WriteResult {
        let receive = self.queue_normal_write(frame)?;
        Self::await_write(receive, deadline)
    }

    pub(super) fn write_shutdown_before(&self, frame: &SidecarInboundFrame, deadline: Instant) -> WriteResult {
        let bytes = encode_frame(frame, SIDECAR_MAX_FRAME_BYTES)?;
        let (sent, receive) = sync_channel(1);
        {
            let mut queue = self.pipe.queue.lock().map_err(|_| disconnected())?;
            if queue.closed {
                return Err(disconnected());
            }
            if Instant::now() >= deadline {
                return Err(ManagedSidecarError::new(Kind::ProtocolTimedOut));
            }
            // No next business frame can pass this stop. The current write
            // may already have reached the worker and is never replayed.
            queue.close();
            queue.shutdown = Some((deadline, WriteFrame { bytes, requires_ready: false, sent: Some(sent) }));
            self.pipe.queued.notify_all();
        }
        Self::await_write(receive, deadline)
    }

    fn await_write(receive: Receiver<WriteResult>, deadline: Instant) -> WriteResult {
        match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(ManagedSidecarError::new(Kind::ProtocolTimedOut)),
            Err(RecvTimeoutError::Disconnected) => Err(disconnected()),
        }
    }

    fn queue_normal_write(&self, frame: &SidecarInboundFrame) -> Result<Receiver<WriteResult>, ManagedSidecarError> {
        let bytes = encode_frame(frame, SIDECAR_MAX_FRAME_BYTES)?;
        let requires_ready = matches!(frame, SidecarInboundFrame::Request(request) if new_channel_effect(&request.operation));
        let (sent, receive) = sync_channel(1);
        {
            let mut queue = self.pipe.queue.lock().map_err(|_| disconnected())?;
            if queue.closed || queue.normal.is_some() {
                return Err(disconnected());
            }
            if requires_ready && !queue.ready {
                return Err(ManagedSidecarError::new(Kind::RuntimeNotReady));
            }
            queue.normal = Some(WriteFrame {
                bytes,
                requires_ready,
                sent: Some(sent),
            });
            self.pipe.queued.notify_one();
        }
        Ok(receive)
    }

    pub(super) fn close_admission(&self) {
        self.pipe.close();
    }

    pub(super) fn retire(&mut self) -> Option<JoinHandle<()>> {
        self.close_admission();
        // Only the owner slot or the isolation caller can take this exact job.
        // Drop the job before the caller waits for its blocked writer.
        if let Ok(mut job) = self.pipe.job.lock() {
            job.owned.take();
        }
        self.writer.take()
    }
}

impl Drop for PriorityInput {
    fn drop(&mut self) {
        if let Some(writer) = self.retire().filter(JoinHandle::is_finished) {
            let _ = writer.join();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManagedSidecarFurnaceOperation {
    Catalog,
    CliOptions,
    Bind,
    Release,
    Submit,
    Read,
    Cancel,
    Asset,
    Ack,
    Check,
}

impl ManagedSidecarFurnaceOperation {
    pub fn from_callback(wire: &str) -> Option<Self> {
        match wire {
            "host.furnace.catalog" => Some(Self::Catalog),
            "host.furnace.cli_options" => Some(Self::CliOptions),
            "host.furnace.bind" => Some(Self::Bind),
            "host.furnace.release" => Some(Self::Release),
            "host.furnace.submit" => Some(Self::Submit),
            "host.furnace.read" => Some(Self::Read),
            "host.furnace.cancel" => Some(Self::Cancel),
            "host.furnace.asset" => Some(Self::Asset),
            "host.furnace.ack" => Some(Self::Ack),
            "host.furnace.check" => Some(Self::Check),
            _ => None,
        }
    }

    const fn wire(self) -> &'static str {
        match self {
            Self::Catalog => "furnace.private.catalog",
            Self::CliOptions => "furnace.private.cli_options",
            Self::Bind => "furnace.private.bind",
            Self::Release => "furnace.private.release",
            Self::Submit => "furnace.private.submit",
            Self::Read => "furnace.private.read",
            Self::Cancel => "furnace.private.cancel",
            Self::Asset => "furnace.private.asset",
            Self::Ack => "furnace.private.ack",
            Self::Check => "host.workbench.furnace.check",
        }
    }

    const fn is_control(self) -> bool {
        matches!(self, Self::Cancel | Self::Release | Self::Ack | Self::Check)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedSidecarFurnaceError {
    Unavailable,
    Busy,
    InvalidRequest,
    OutcomeUnknown,
    Rejected(String),
}

/// Native-only mailbox bound to one authenticated worker, independent of its manager.
#[derive(Clone)]
pub struct ManagedSidecarFurnacePort {
    pipe: Arc<PriorityPipe>,
    witness: ManagedSidecarRuntimeWitness,
    effect_gate: bool,
}

impl ManagedSidecarFurnacePort {
    pub fn is_current(&self) -> bool {
        self.witness.is_current()
            && self.pipe.queue.lock().is_ok_and(|queue| !queue.closed && !queue.furnace_revoked)
    }

    pub fn is_same_worker(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pipe, &other.pipe) && self.witness.worker_generation() == other.witness.worker_generation()
    }

    pub fn revoke(&self) {
        if let Ok(mut queue) = self.pipe.queue.lock() {
            queue.furnace_revoked = true;
            queue.furnace.clear();
            queue.furnace_control.clear();
            queue.furnace_pending.clear();
            queue.workbench_reads = Default::default();
        }
    }

    pub fn request(
        &self, operation: ManagedSidecarFurnaceOperation, payload: Value, timeout: Duration,
    ) -> Result<Value, ManagedSidecarFurnaceError> {
        use ManagedSidecarFurnaceError as Error;
        if !payload.is_object() || timeout.is_zero() || timeout > Duration::from_secs(3)
            || self.effect_gate != (operation == ManagedSidecarFurnaceOperation::Check)
            || serde_json::to_vec(&payload).map_or(true, |bytes| bytes.len() > MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES)
        {
            return Err(Error::InvalidRequest);
        }
        let control = operation.is_control();
        let interactive_check = (operation == ManagedSidecarFurnaceOperation::Check)
            .then(|| workbench_rechecks::CheckScope::from_request(&payload, self.witness.worker_generation())).flatten();
        let id = format!("{PRIVATE_FURNACE_REQUEST_PREFIX}{}", random_hex(16).map_err(|_| Error::Unavailable)?);
        let trace = TraceContext::root(
            random_hex(16).map_err(|_| Error::Unavailable)?,
            random_hex(8).map_err(|_| Error::Unavailable)?,
        ).map_err(|_| Error::Unavailable)?;
        let frame = SidecarInboundFrame::Request(SidecarRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION, request_id: id.clone(),
            operation: operation.wire().to_owned(), trace, payload,
            max_output_bytes: MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES as u32,
        });
        let bytes = encode_frame(&frame, MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES + MAX_CONTROL_FRAME)
            .map_err(|_| Error::InvalidRequest)?;
        let (reply, receiver) = sync_channel(1);
        {
            let mut queue = self.pipe.queue.lock().map_err(|_| Error::Unavailable)?;
            if queue.closed || queue.furnace_revoked || !self.witness.is_current() {
                return Err(Error::Unavailable);
            }
            let limit = if control { FURNACE_CONTROL_SLOTS } else { FURNACE_GENERAL_SLOTS };
            if queue.furnace_pending.values().filter(|entry| entry.control == control).count() >= limit {
                return Err(Error::Busy);
            }
            queue.furnace_pending.insert(id.clone(), FurnaceReply { control, interactive_check, reply });
            let mailbox = if control { &mut queue.furnace_control } else { &mut queue.furnace };
            mailbox.push_back((id.clone(), WriteFrame { bytes, requires_ready: false, sent: None }));
            self.pipe.queued.notify_one();
        }
        if let Ok(reply) = receiver.recv_timeout(timeout) {
            return if self.is_current() { reply } else { Err(Error::OutcomeUnknown) };
        }
        let mut queue = self.pipe.queue.lock().map_err(|_| Error::OutcomeUnknown)?;
        queue.furnace_pending.remove(&id);
        let mailbox = if control { &mut queue.furnace_control } else { &mut queue.furnace };
        if let Some(position) = mailbox.iter().position(|(queued, _)| queued == &id) {
            mailbox.remove(position);
            return Err(Error::Unavailable);
        }
        // The request may have reached the owner. Only its original receipt
        // can settle this; late replies cannot enter the business protocol.
        Err(Error::OutcomeUnknown)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedSidecarSequenceOperation {
    Discover,
    Submit,
    Read,
    Cancel,
    Chunk,
    Ack,
    McpOffer,
    McpSubmit,
    McpRead,
    McpCancel,
    McpAck,
    McpRecover,
    SkillOffer,
    SkillCheck,
    SkillActivate,
    SkillRead,
    SkillTerminal,
    Edit,
}

impl ManagedSidecarSequenceOperation {
    pub(super) const fn wire(self) -> &'static str {
        match self {
            Self::Discover => "host.workbench.sequence.discover",
            Self::Submit => "host.workbench.sequence.submit",
            Self::Read => "host.workbench.sequence.read",
            Self::Cancel => "host.workbench.sequence.cancel",
            Self::Chunk => "host.workbench.sequence.chunk",
            Self::Ack => "host.workbench.sequence.ack",
            Self::McpOffer => "host.workbench.sequence.mcp_offer",
            Self::McpSubmit => "host.workbench.sequence.mcp_submit",
            Self::McpRead => "host.workbench.sequence.mcp_read",
            Self::McpCancel => "host.workbench.sequence.mcp_cancel",
            Self::McpAck => "host.workbench.sequence.mcp_ack",
            Self::McpRecover => "host.workbench.sequence.mcp_recover",
            Self::SkillOffer => "host.workbench.sequence.skill_offer",
            Self::SkillCheck => "host.workbench.sequence.skill_check",
            Self::SkillActivate => "host.workbench.sequence.skill_activate",
            Self::SkillRead => "host.workbench.sequence.skill_read",
            Self::SkillTerminal => "host.workbench.sequence.skill_terminal",
            Self::Edit => "host.workbench.sequence.edit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedSidecarSequenceError {
    Unavailable,
    Busy,
    InvalidRequest,
    OutcomeUnknown,
}

// McpOffer also carries observations and use-time checks. Only classify the
// three interactive catalog reads that the desktop builds and authorizes.
fn is_interactive_catalog_read(payload: &Value) -> bool {
    let bounded = |value: &Value, limit| value.as_str().is_some_and(|s| !s.is_empty() && s.len() <= limit);
    let identity = |v: &Value| ["owner_person_id", "subject_id", "workspace_id", "identity_epoch"]
        .iter().all(|key| bounded(&v[*key], 192));
    let scope = |v: &Value| v.as_object().is_some_and(|fields| fields.len() == 8) && identity(v)
        && ["project_id", "conversation_id"].iter().all(|key| v[*key].as_str().is_some_and(|id|
            id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))))
        && bounded(&v["workbench_worker"], 192)
        && v["owner_epoch"].as_u64().is_some_and(|epoch| epoch < 1 << 53);
    let Some(fields) = payload.as_object() else { return false };
    if fields.len() == 2 && fields.get("package_id") == Some(&Value::Null) {
        return scope(&payload["scope"]);
    }
    if fields.len() != 1 { return false; }
    if let Some(control) = fields.get("workbench_control") {
        return control.as_object().is_some_and(|v| v.len() == 2) && scope(&control["scope"])
            && matches!(control["resource"].as_str(), Some("conversation" | "guide" | "schedule"));
    }
    let Some(group) = fields.get("tool_group") else { return false };
    group.as_object().is_some_and(|v| v.len() == 11)
        && identity(group) && bounded(&group["scope"], 512)
        && group["workbench_worker_generation"].as_u64().is_some_and(|n| n > 0)
        && ["execution_id", "attempt_ref", "expected_revision"].iter().all(|key| group.get(*key) == Some(&Value::Null))
        && matches!((group["package_id"].as_str(), group["package_sha256"].as_str()),
            (Some(yichen_contracts::BROWSER_SERVICE_TOOL_PACKAGE_ID), Some(yichen_contracts::BROWSER_SERVICE_TOOL_PACKAGE_DIGEST))
            | (Some("workbench.engineering"), Some("")))
}

/// A finite mailbox on a live Beichen worker, not a manager or stop capability.
#[derive(Clone)]
pub struct ManagedSidecarSequencePort {
    pipe: Arc<PriorityPipe>,
    witness: ManagedSidecarRuntimeWitness,
}

impl ManagedSidecarSequencePort {
    pub fn is_current(&self) -> bool {
        self.witness.is_current()
            && self.pipe.queue.lock().is_ok_and(|queue| !queue.closed && !queue.sequence_revoked)
    }

    pub fn is_same_worker(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pipe, &other.pipe) && self.witness.worker_generation() == other.witness.worker_generation()
    }

    pub fn revoke(&self) {
        if let Ok(mut queue) = self.pipe.queue.lock() {
            queue.sequence_revoked = true;
            queue.sequence.take();
            queue.sequence_pending.take();
        }
    }

    pub fn request(
        &self, operation: ManagedSidecarSequenceOperation, payload: Value, timeout: Duration,
    ) -> Result<Value, ManagedSidecarSequenceError> {
        self.request_frame(operation.wire(), payload, timeout,
            MAX_SEQUENCE_REQUEST_FRAME, MAX_SEQUENCE_REPLY_BYTES, false)
    }

    /// Check a single owner-held Beichen runtime invocation without entering the
    /// normal model request lane. Only the admission response can include its command.
    pub fn check_beichen_autonomous_tool(
        &self, invocation_ref: &str, take: bool, timeout: Duration,
    ) -> Result<Value, ManagedSidecarSequenceError> {
        if invocation_ref.len() != 32 || !invocation_ref.bytes().all(|byte|
            byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(ManagedSidecarSequenceError::InvalidRequest);
        }
        let phase = if take { "take" } else { "current" };
        self.request_frame(BEICHEN_AUTONOMOUS_TOOL_CHECK,
            serde_json::json!({"invocation_ref": invocation_ref, "phase": phase}), timeout,
            MAX_SEQUENCE_MCP_GATE_FRAME,
            if take { MAX_SEQUENCE_REPLY_BYTES } else { MAX_SEQUENCE_MCP_GATE_REPLY_BYTES }, false)
    }

    /// Read the live interactive catalog once. Only a proven pre-admission
    /// refusal can additionally return Busy; an admitted or unknown outcome is never replayed here.
    pub fn request_catalog_read(
        &self, payload: Value, timeout: Duration,
    ) -> Result<Value, ManagedSidecarSequenceError> {
        if !is_interactive_catalog_read(&payload) { return Err(ManagedSidecarSequenceError::InvalidRequest); }
        self.request_frame(ManagedSidecarSequenceOperation::McpOffer.wire(), payload, timeout,
            MAX_SEQUENCE_REQUEST_FRAME, MAX_SEQUENCE_REPLY_BYTES, true)
    }

    fn request_frame(
        &self, operation: &'static str, payload: Value, timeout: Duration,
        max_frame: usize, max_result: u32, catalog_read: bool,
    ) -> Result<Value, ManagedSidecarSequenceError> {
        use ManagedSidecarSequenceError as Error;
        if !payload.is_object() || timeout.is_zero() || timeout > Duration::from_secs(3) {
            return Err(Error::InvalidRequest);
        }
        let id = format!("{PRIVATE_SEQUENCE_REQUEST_PREFIX}{}", random_hex(16).map_err(|_| Error::Unavailable)?);
        let trace = TraceContext::root(
            random_hex(16).map_err(|_| Error::Unavailable)?,
            random_hex(8).map_err(|_| Error::Unavailable)?,
        ).map_err(|_| Error::Unavailable)?;
        let frame = SidecarInboundFrame::Request(SidecarRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION, request_id: id.clone(),
            operation: operation.to_owned(), trace, payload,
            max_output_bytes: max_result,
        });
        let bytes = encode_frame(&frame, max_frame).map_err(|_| Error::InvalidRequest)?;
        let (reply, receiver) = sync_channel(1);
        {
            let mut queue = self.pipe.queue.lock().map_err(|_| Error::Unavailable)?;
            if queue.closed || queue.sequence_revoked || !self.witness.is_current() {
                return Err(Error::Unavailable);
            }
            if queue.sequence.is_some() || queue.sequence_pending.is_some() {
                return Err(Error::Busy);
            }
            queue.sequence_pending = Some(SequenceReply { id: id.clone(), catalog_read, reply });
            queue.sequence = Some((id.clone(), WriteFrame { bytes, requires_ready: false, sent: None }));
            self.pipe.queued.notify_one();
        }
        if let Ok(reply) = receiver.recv_timeout(timeout) {
            return if self.is_current() { reply } else { Err(Error::OutcomeUnknown) };
        }
        let mut queue = self.pipe.queue.lock().map_err(|_| Error::OutcomeUnknown)?;
        if queue.sequence_pending.as_ref().is_some_and(|entry| entry.id == id) {
            queue.sequence_pending.take();
        }
        if queue.sequence.as_ref().is_some_and(|(queued, _)| queued == &id) {
            queue.sequence.take();
            return Err(Error::Unavailable); // Never handed to the writer.
        }
        // A timed-out or late frame is absorbed, not fed to another request.
        // There is deliberately no process isolation or stop capability here.
        Err(Error::OutcomeUnknown)
    }
}

/// Reverse mailbox for one live Workbench generation. It cannot dispatch a
/// business operation, wait for an SDK call, or stop either worker.
#[derive(Clone)]
pub struct ManagedSidecarSequenceGatePort(ManagedSidecarSequencePort);

impl ManagedSidecarSequenceGatePort {
    pub(super) fn new(port: ManagedSidecarSequencePort) -> Self {
        Self(port)
    }

    pub fn is_current(&self) -> bool {
        self.0.is_current()
    }

    pub fn is_same_worker(&self, other: &Self) -> bool {
        self.0.is_same_worker(&other.0)
    }

    pub fn request(&self, payload: Value, timeout: Duration) -> Result<Value, ManagedSidecarSequenceError> {
        self.0.request_frame(WORKBENCH_SEQUENCE_MCP_GATE_OPERATION, payload, timeout,
            MAX_SEQUENCE_MCP_GATE_FRAME, MAX_SEQUENCE_MCP_GATE_REPLY_BYTES, false)
    }

    pub fn request_edit(&self, payload: Value, timeout: Duration) -> Result<Value, ManagedSidecarSequenceError> {
        self.0.request_frame(WORKBENCH_SEQUENCE_EDIT_GATE_OPERATION, payload, timeout,
            MAX_SEQUENCE_MCP_GATE_FRAME, MAX_SEQUENCE_MCP_GATE_REPLY_BYTES, false)
    }
}

/// Non-serializable native capability for one authenticated Workbench generation.
#[derive(Clone)]
pub struct ManagedSidecarChannelStatePort {
    pipe: Arc<PriorityPipe>,
    witness: ManagedSidecarRuntimeWitness,
}

impl ManagedSidecarChannelStatePort {
    pub fn is_current(&self) -> bool {
        self.witness.is_current() && self.pipe.queue.lock().is_ok_and(|queue| !queue.closed)
    }

    pub fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pipe, &other.pipe)
    }

    pub fn isolation_complete(&self) -> bool {
        self.witness.ended_proof().is_some() || self.pipe.job.lock().is_ok_and(|job| job.empty)
    }

    /// Close native admission now, including queued-but-not-written business frames.
    pub fn pause_admission(&self, revision: u64) {
        if let Ok(mut queue) = self.pipe.queue.lock() {
            if revision >= queue.admission_floor {
                queue.admission_floor = revision;
                queue.ready = false;
            }
        }
    }

    pub fn publish(&self, payload: Value, timeout: Duration) -> WriteResult {
        if !self.witness.is_current() {
            return Err(disconnected());
        }
        let revision = payload
            .get("state_revision")
            .and_then(Value::as_u64)
            .filter(|value| *value > 0 && *value <= i64::MAX as u64)
            .ok_or_else(|| ManagedSidecarError::new(Kind::ProtocolFailed))?;
        let ready = match payload.get("status").and_then(Value::as_str) {
            Some("ready") => true,
            Some("recovering" | "unavailable") => false,
            _ => return Err(ManagedSidecarError::new(Kind::ProtocolFailed)),
        };
        let request_id = format!("{PRIVATE_CHANNEL_REQUEST_PREFIX}{}", random_hex(16)?);
        let trace = TraceContext::root(random_hex(16)?, random_hex(8)?)
            .map_err(|_| ManagedSidecarError::new(Kind::RandomUnavailable))?;
        let frame = SidecarInboundFrame::Request(SidecarRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: request_id.clone(),
            operation: MANAGED_SIDECAR_CHANNEL_STATE_OPERATION.to_owned(),
            trace,
            payload,
            max_output_bytes: 4096,
        });
        let bytes = encode_frame(&frame, MAX_CONTROL_FRAME)?;
        let (reply, receive) = sync_channel(1);
        {
            let mut queue = self.pipe.queue.lock().map_err(|_| disconnected())?;
            if queue.closed || !self.witness.is_current() {
                return Err(disconnected());
            }
            if revision <= queue.revision
                || revision < queue.admission_floor
                || queue.priority.is_some()
                || queue.pending.is_some()
            {
                return Err(ManagedSidecarError::new(Kind::RequestCancelled));
            }
            queue.ready = false;
            queue.revision = revision;
            queue.pending = Some(PendingReply {
                request_id,
                revision,
                reply,
            });
            queue.priority = Some(WriteFrame {
                bytes,
                requires_ready: false,
                sent: None,
            });
            self.pipe.queued.notify_one();
        }
        Self::read_ack(receive, timeout)?;
        let mut queue = self.pipe.queue.lock().map_err(|_| disconnected())?;
        if queue.closed
            || queue.revision != revision
            || revision < queue.admission_floor
            || !self.witness.is_current()
        {
            return Err(disconnected());
        }
        queue.ready = ready;
        Ok(())
    }

    fn read_ack(reply: Receiver<bool>, timeout: Duration) -> WriteResult {
        match reply.recv_timeout(timeout) {
            Ok(true) => Ok(()),
            Ok(false) => Err(ManagedSidecarError::new(Kind::ProtocolFailed)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err(ManagedSidecarError::new(Kind::ProtocolTimedOut))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(disconnected()),
        }
    }

    /// Stop only the process tree assigned to this exact worker, without the manager lock.
    pub fn isolate(&self, timeout: Duration) -> WriteResult {
        self.pipe.close();
        let owned = {
            let mut state = self.pipe.job.lock().map_err(|_| disconnected())?;
            if state.empty {
                return Ok(());
            }
            if state.isolating {
                return Err(ManagedSidecarError::new(Kind::ShutdownTimedOut));
            }
            let job = state.owned.take();
            state.isolating = job.is_some();
            job
        };
        let Some(job) = owned else {
            return self
                .witness
                .ended_proof()
                .map(|_| ())
                .ok_or_else(disconnected);
        };
        let result = job
            .terminate_and_wait(timeout)
            .map_err(|_| ManagedSidecarError::new(Kind::ShutdownTimedOut));
        if let Ok(mut state) = self.pipe.job.lock() {
            state.isolating = false;
            state.empty = result.is_ok();
        }
        result
    }
}

fn disconnected() -> ManagedSidecarError {
    ManagedSidecarError::new(Kind::ProtocolDisconnected)
}

fn encode_frame(frame: &SidecarInboundFrame, limit: usize) -> Result<Vec<u8>, ManagedSidecarError> {
    frame
        .validate()
        .map_err(|_| ManagedSidecarError::new(Kind::ProtocolFailed))?;
    let mut bytes =
        serde_json::to_vec(frame).map_err(|_| ManagedSidecarError::new(Kind::ProtocolFailed))?;
    if bytes.len() >= limit {
        return Err(ManagedSidecarError::new(Kind::ProtocolFrameTooLarge));
    }
    bytes.push(b'\n');
    Ok(bytes)
}

fn new_channel_effect(operation: &str) -> bool {
    matches!(
        operation,
        "llm.task.submit"
            | "component.llm_workbench.task.submit"
            | "remote_component.llm_workbench.task.submit"
            | "module.llm_workbench.task.submit"
            | "beichen.llm_workbench.task.submit"
            | "resource.llm_workbench.task.submit"
            | "llm.interactive.turn.start"
            | "llm.interactive.turn.queue"
            | "llm.web_search.start"
            | "llm.management.providers.test"
    )
}

#[cfg(test)]
mod catalog_read_tests {
    use super::*;
    use super::super::RuntimeLifetime;
    use yichen_contracts::{BROWSER_SERVICE_TOOL_PACKAGE_DIGEST, SidecarFailure, SidecarResult};

    fn scope() -> Value {
        json!({"owner_person_id":"owner","subject_id":"subject","workspace_id":"workspace","identity_epoch":"epoch",
            "project_id":"1".repeat(32),"conversation_id":"2".repeat(32),"owner_epoch":0,"workbench_worker":"owner:1"})
    }

    #[test]
    fn sequence_catalog_read_is_only_interactive_discovery() {
        for resource in ["guide", "conversation", "schedule"] {
            assert!(is_interactive_catalog_read(&json!({"workbench_control":{"resource":resource,"scope":scope()}})));
        }
        let offer = json!({"scope":scope(),"package_id":null});
        assert!(is_interactive_catalog_read(&offer));
        let mut group = json!({"tool_group":{"package_id":"browser.service","package_sha256":BROWSER_SERVICE_TOOL_PACKAGE_DIGEST,
            "scope":"[\"workbench\",\"workspace\",\"target\"]","owner_person_id":"owner","subject_id":"subject",
            "workspace_id":"workspace","identity_epoch":"epoch","workbench_worker_generation":1,
            "execution_id":null,"attempt_ref":null,"expected_revision":null}});
        assert!(is_interactive_catalog_read(&group));
        group["tool_group"]["package_id"] = json!("workbench.engineering");
        group["tool_group"]["package_sha256"] = json!("");
        assert!(is_interactive_catalog_read(&group));
        for key in ["execution_id", "attempt_ref", "expected_revision", "scope", "package_sha256"] {
            let mut invalid = group.clone();
            invalid["tool_group"][key] = if key == "scope" { Value::Null } else { json!("use-time proof") };
            assert!(!is_interactive_catalog_read(&invalid), "{key}");
        }
        for key in ["execution_id", "attempt_ref", "expected_revision"] {
            let mut missing = group.clone();
            missing["tool_group"].as_object_mut().unwrap().remove(key);
            missing["tool_group"]["extra"] = Value::Null;
            assert!(!is_interactive_catalog_read(&missing), "{key}");
        }
        let mut other_scope = scope();
        other_scope["module_id"] = json!("task");
        for invalid in [
            json!({"tool_group_observation":{"scope":scope()}}),
            json!({"dispatch_id":"original","scope":scope(),"package_id":null}),
            json!({"workbench_control":{"resource":"send","scope":scope()}}),
            json!({"workbench_control":{"resource":"guide","scope":scope(),"arguments":{}}}),
            json!({"scope":scope(),"package_id":"one.package"}), json!({"scope":other_scope,"package_id":null}),
        ] { assert!(!is_interactive_catalog_read(&invalid)); }
    }

    #[test]
    fn sequence_catalog_read_returns_busy_only_for_its_exact_unadmitted_frame() {
        use ManagedSidecarSequenceError::{Busy, InvalidRequest, OutcomeUnknown};
        const CODE: &str = "sidecar.reserved_concurrency_limit_reached";
        let mut lifetime = RuntimeLifetime::default();
        lifetime.advance(1);
        let pipe = Arc::new(PriorityPipe { queue: Mutex::default(), queued: Condvar::new(), job: Mutex::default() });
        let port = ManagedSidecarSequencePort { pipe: Arc::clone(&pipe), witness: lifetime.witness() };
        let wait = Duration::from_secs(3);
        assert_eq!(port.request_catalog_read(json!({"tool_group_observation":{}}), wait), Err(InvalidRequest));
        assert!(pipe.queue.lock().unwrap().sequence_pending.is_none());
        let mut stale = format!("{PRIVATE_SEQUENCE_REQUEST_PREFIX}old");
        for (dedicated, code, retryable, sequence, retry_after_ms, expected) in [
            (true, CODE, true, None, None, Busy), (false, CODE, true, None, None, OutcomeUnknown),
            (true, CODE, true, Some(0), None, OutcomeUnknown), (true, CODE, false, None, None, OutcomeUnknown),
            (true, CODE, true, None, Some(1), OutcomeUnknown), (true, "sidecar.handler_failed", true, None, None, OutcomeUnknown),
        ] {
            thread::scope(|threads| {
                let exchange = threads.spawn(|| {
                    let payload = json!({"scope":scope(),"package_id":null});
                    if dedicated { port.request_catalog_read(payload, wait) }
                    else { port.request(ManagedSidecarSequenceOperation::McpOffer, payload, wait) }
                });
                let (mut queue, _) = pipe.queued.wait_timeout_while(
                    pipe.queue.lock().unwrap(), wait, |queue| queue.sequence.is_none(),
                ).unwrap();
                let (id, frame) = queue.sequence.take().expect("catalog request queued");
                drop(queue);
                let packet: Value = serde_json::from_slice(&frame.bytes).unwrap();
                assert_eq!(packet["request_id"], id);
                assert_eq!(packet["operation"], ManagedSidecarSequenceOperation::McpOffer.wire());
                let mut failure = SidecarFailure { protocol_version: SIDECAR_PROTOCOL_VERSION, request_id: Some(stale.clone()),
                    sequence: None, code: CODE.into(), retryable: true, retry_after_ms: None };
                assert!(pipe.receive_private_reply(&SidecarOutboundFrame::Failure(failure.clone())));
                assert!(pipe.queue.lock().unwrap().sequence_pending.as_ref().is_some_and(|p| p.id == id));
                stale = id.clone();
                failure.request_id = Some(id);
                failure.code = code.into();
                failure.retryable = retryable;
                failure.sequence = sequence;
                failure.retry_after_ms = retry_after_ms;
                assert!(pipe.receive_private_reply(&SidecarOutboundFrame::Failure(failure)));
                assert_eq!(exchange.join().unwrap(), Err(expected));
            });
        }
    }

    #[test]
    fn autonomous_tool_checks_use_exact_sequence_mailbox_and_reject_a_revoked_worker() {
        use ManagedSidecarSequenceError::{InvalidRequest, OutcomeUnknown, Unavailable};
        let mut lifetime = RuntimeLifetime::default();
        lifetime.advance(1);
        let pipe = Arc::new(PriorityPipe { queue: Mutex::default(), queued: Condvar::new(), job: Mutex::default() });
        let port = ManagedSidecarSequencePort { pipe: Arc::clone(&pipe), witness: lifetime.witness() };
        let wait = Duration::from_secs(3);
        let invocation_ref = "ab".repeat(16);
        assert_eq!(port.check_beichen_autonomous_tool("unbound", true, wait), Err(InvalidRequest));
        assert!(pipe.queue.lock().unwrap().sequence_pending.is_none());

        for (take, phase) in [(true, "take"), (false, "current")] {
            thread::scope(|threads| {
                let exchange = threads.spawn(|| port.check_beichen_autonomous_tool(&invocation_ref, take, wait));
                let (mut queue, _) = pipe.queued.wait_timeout_while(
                    pipe.queue.lock().unwrap(), wait, |queue| queue.sequence.is_none(),
                ).unwrap();
                let (id, frame) = queue.sequence.take().expect("autonomous check queued");
                drop(queue);
                let packet: Value = serde_json::from_slice(&frame.bytes).unwrap();
                assert_eq!(packet["request_id"], id);
                assert_eq!(packet["operation"], BEICHEN_AUTONOMOUS_TOOL_CHECK);
                assert_eq!(packet["payload"], json!({"invocation_ref":invocation_ref, "phase":phase}));

                if !take { port.revoke(); }
                let payload = json!({"current":true});
                assert!(pipe.receive_private_reply(&SidecarOutboundFrame::Result(SidecarResult {
                    protocol_version: SIDECAR_PROTOCOL_VERSION, request_id: id, sequence: 0, payload: payload.clone(),
                })));
                assert_eq!(exchange.join().unwrap(), if take { Ok(payload) } else { Err(OutcomeUnknown) });
            });
        }
        assert_eq!(port.check_beichen_autonomous_tool(&invocation_ref, false, wait), Err(Unavailable));
    }
}
