use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, ServerConfig, ServerConnection, StreamOwned};
use serde::Serialize;
use serde::de::DeserializeOwned;
use yichen_contracts::REMOTE_CONTROL_MAX_FRAME_BYTES;

use crate::tls::ALPN_PROTOCOL;
use crate::{PinnedServerCertificate, build_pinned_client_config};

#[path = "resolver_budget.rs"]
mod resolver_budget;
use resolver_budget::ResolverBudget;
static RESOLVER_BUDGET: OnceLock<Arc<ResolverBudget>> = OnceLock::new();

const FRAME_PREFIX_BYTES: usize = 4;
const MAX_RESOLVED_ADDRESSES_PER_CANDIDATE: usize = 16;
const CONNECT_CANDIDATES_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const CANDIDATE_RESOLUTION_TIMEOUT: Duration = Duration::from_secs(5);
const CANDIDATE_ATTEMPT_STAGGER: Duration = Duration::from_millis(200);
const MAX_CONCURRENT_CANDIDATE_ATTEMPTS: usize = 2;

/// An observation of existing I/O, never a request or response payload.
#[derive(Clone)]
pub struct RemoteTransportDiagnostic {
    pub stage: &'static str,
    pub error: Option<RemoteTransportErrorKind>,
    pub os_error: Option<i32>,
    pub candidate_index: Option<usize>,
    pub endpoint: Option<SocketAddr>,
    pub target: Option<(String, u16)>,
    pub elapsed_ms: u64,
}

static TRANSPORT_OBSERVER: OnceLock<fn(&RemoteTransportDiagnostic)> = OnceLock::new();

pub fn install_transport_observer(observer: fn(&RemoteTransportDiagnostic)) {
    let _ = TRANSPORT_OBSERVER.set(observer);
}

fn observe_transport(event: RemoteTransportDiagnostic) {
    if let Some(observer) = TRANSPORT_OBSERVER.get() {
        observer(&event);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteTransportTimeouts {
    pub connect: Duration,
    pub read: Duration,
    pub write: Duration,
}

impl RemoteTransportTimeouts {
    pub fn new(
        connect: Duration,
        read: Duration,
        write: Duration,
    ) -> Result<Self, RemoteTransportError> {
        let value = Self {
            connect,
            read,
            write,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(self) -> Result<(), RemoteTransportError> {
        if self.connect.is_zero() || self.read.is_zero() || self.write.is_zero() {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::InvalidTimeout,
                None,
            ));
        }
        Ok(())
    }
}

impl Default for RemoteTransportTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(5),
            read: Duration::from_secs(15),
            write: Duration::from_secs(15),
        }
    }
}

pub fn write_json_frame<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), RemoteFrameError> {
    let mut payload = BoundedJsonBuffer::new();
    if serde_json::to_writer(&mut payload, value).is_err() {
        return Err(RemoteFrameError::new(if payload.exceeded_limit {
            RemoteFrameErrorKind::FrameTooLarge
        } else {
            RemoteFrameErrorKind::InvalidJson
        }));
    }
    let payload = payload.bytes;
    if payload.is_empty() {
        return Err(RemoteFrameError::new(RemoteFrameErrorKind::FrameTooLarge));
    }
    let length = u32::try_from(payload.len())
        .map_err(|_| RemoteFrameError::new(RemoteFrameErrorKind::FrameTooLarge))?;
    write_all(writer, &length.to_be_bytes())?;
    write_all(writer, &payload)?;
    writer.flush().map_err(map_io_frame_error)
}

struct BoundedJsonBuffer {
    bytes: Vec<u8>,
    exceeded_limit: bool,
}

impl BoundedJsonBuffer {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(8 * 1024),
            exceeded_limit: false,
        }
    }
}

impl Write for BoundedJsonBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .bytes
            .len()
            .checked_add(bytes.len())
            .is_none_or(|length| length > REMOTE_CONTROL_MAX_FRAME_BYTES)
        {
            self.exceeded_limit = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "remote JSON frame exceeds its fixed limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn read_json_frame<R: Read, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<T, RemoteFrameError> {
    read_json_frame_with_size(reader).map(|(value, _)| value)
}

fn read_json_frame_with_size<R: Read, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<(T, usize), RemoteFrameError> {
    let mut prefix = [0_u8; FRAME_PREFIX_BYTES];
    read_exact_frame(reader, &mut prefix, true)?;
    let length = usize::try_from(u32::from_be_bytes(prefix))
        .map_err(|_| RemoteFrameError::new(RemoteFrameErrorKind::FrameTooLarge))?;
    if length == 0 || length > REMOTE_CONTROL_MAX_FRAME_BYTES {
        return Err(RemoteFrameError::new(RemoteFrameErrorKind::FrameTooLarge));
    }
    let mut payload = vec![0_u8; length];
    read_exact_frame(reader, &mut payload, false)?;
    crate::decode_strict_json(&payload)
        .map(|value| (value, FRAME_PREFIX_BYTES + length))
        .map_err(|_| RemoteFrameError::new(RemoteFrameErrorKind::InvalidJson))
}

fn write_all<W: Write>(writer: &mut W, mut bytes: &[u8]) -> Result<(), RemoteFrameError> {
    while !bytes.is_empty() {
        match writer.write(bytes) {
            Ok(0) => {
                return Err(RemoteFrameError::new(RemoteFrameErrorKind::TruncatedFrame));
            }
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(map_io_frame_error(error)),
        }
    }
    Ok(())
}

fn read_exact_frame<R: Read>(
    reader: &mut R,
    bytes: &mut [u8],
    frame_boundary: bool,
) -> Result<(), RemoteFrameError> {
    let mut offset = 0;
    while offset < bytes.len() {
        match reader.read(&mut bytes[offset..]) {
            Ok(0) => {
                return Err(RemoteFrameError::new(if frame_boundary && offset == 0 {
                    RemoteFrameErrorKind::ConnectionClosed
                } else {
                    RemoteFrameErrorKind::TruncatedFrame
                }));
            }
            Ok(read) => offset += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(RemoteFrameError::new(if frame_boundary && offset == 0 {
                    RemoteFrameErrorKind::ConnectionClosed
                } else {
                    RemoteFrameErrorKind::TruncatedFrame
                }));
            }
            Err(error) => return Err(map_io_frame_error(error)),
        }
    }
    Ok(())
}

fn map_io_frame_error(error: io::Error) -> RemoteFrameError {
    RemoteFrameError::new(
        if matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ) {
            RemoteFrameErrorKind::TimedOut
        } else {
            RemoteFrameErrorKind::Io(error.kind())
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteFrameErrorKind {
    ConnectionClosed,
    FrameTooLarge,
    TruncatedFrame,
    InvalidJson,
    TimedOut,
    Io(io::ErrorKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteFrameReceivePhase {
    Idle,
    Frame,
}

pub struct RemoteFrameError {
    kind: RemoteFrameErrorKind,
    receive_phase: Option<RemoteFrameReceivePhase>,
}

impl RemoteFrameError {
    const fn new(kind: RemoteFrameErrorKind) -> Self {
        Self { kind, receive_phase: None }
    }

    #[must_use]
    pub const fn kind(&self) -> RemoteFrameErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn receive_phase(&self) -> Option<RemoteFrameReceivePhase> {
        self.receive_phase
    }

    fn at_receive_phase(mut self, phase: RemoteFrameReceivePhase) -> Self {
        self.receive_phase = Some(phase);
        self
    }
}

impl fmt::Debug for RemoteFrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteFrameError")
            .field("kind", &self.kind)
            .field("receive_phase", &self.receive_phase)
            .finish()
    }
}

impl fmt::Display for RemoteFrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "remote JSON frame failed ({:?})", self.kind)
    }
}

impl Error for RemoteFrameError {}

#[derive(Clone)]
pub struct RemoteTlsClient {
    client_config: Arc<ClientConfig>,
    server_name: String,
    timeouts: RemoteTransportTimeouts,
}

impl RemoteTlsClient {
    pub fn new(
        pinned: &PinnedServerCertificate,
        timeouts: RemoteTransportTimeouts,
    ) -> Result<Self, RemoteTransportError> {
        timeouts.validate()?;
        let client_config = build_pinned_client_config(pinned).map_err(|_| {
            RemoteTransportError::new(RemoteTransportErrorKind::TlsConfigurationFailed, None)
        })?;
        Ok(Self {
            client_config,
            server_name: pinned.server_name().to_owned(),
            timeouts,
        })
    }

    pub fn connect_candidates(
        &self,
        candidate_addresses: &[String],
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        for (index, candidate) in candidate_addresses.iter().enumerate() {
            observe_transport(RemoteTransportDiagnostic {
                stage: "client.target",
                error: None,
                os_error: None,
                candidate_index: Some(index),
                endpoint: None,
                target: parse_candidate(candidate).ok(),
                elapsed_ms: 0,
            });
        }
        self.connect_candidates_with_timeout(
            candidate_addresses,
            CONNECT_CANDIDATES_TOTAL_TIMEOUT,
            CANDIDATE_RESOLUTION_TIMEOUT,
        )
    }

    /// A caller's whole-request budget also bounds DNS, racing and TLS setup.
    pub fn connect_candidates_before(
        &self,
        candidates: &[String],
        deadline: Instant,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::InvalidTimeout,
                None,
            ));
        }
        self.connect_candidates_with_timeout(
            candidates,
            remaining.min(CONNECT_CANDIDATES_TOTAL_TIMEOUT),
            remaining.min(CANDIDATE_RESOLUTION_TIMEOUT),
        )
    }

    /// An explicitly edited locator has a separate strict destination policy.
    /// It never falls back to the signed address list or scans resolved peers.
    pub fn connect_locator(
        &self,
        locator: &str,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        let deadline = Instant::now()
            + self.timeouts.connect.min(Duration::from_secs(5))
            + self.timeouts.read.min(Duration::from_secs(15));
        self.connect_locator_before(locator, deadline)
    }

    pub fn connect_locator_before(
        &self,
        locator: &str,
        deadline: Instant,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        self.connect_locator_with_resolver(locator, deadline, Arc::new(resolve_host))
    }

    fn connect_locator_with_resolver(
        &self,
        locator: &str,
        deadline: Instant,
        resolver: CandidateResolver,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        let parsed = yichen_contracts::parse_workspace_target_locator(locator).map_err(|_| {
            RemoteTransportError::new(RemoteTransportErrorKind::InvalidCandidateAddress, None)
        })?;
        let started = Instant::now();
        let connect_deadline =
            (started + self.timeouts.connect.min(Duration::from_secs(5))).min(deadline);
        let address = resolve_strict_locator(&parsed, connect_deadline, resolver)?;
        // Validate the captured endpoint again at the actual dial boundary, not a new DNS answer.
        yichen_contracts::validate_workspace_target_ip(address.ip()).map_err(|_| {
            RemoteTransportError::new(RemoteTransportErrorKind::InvalidCandidateAddress, None)
        })?;
        let remaining = connect_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::ConnectTimedOut,
                None,
            ));
        }
        let mut client = self.clone();
        client.timeouts.connect = remaining;
        let mut attempted = false;
        client.connect_address_until(
            address,
            0,
            deadline,
            &mut attempted,
            &AtomicBool::new(false),
            observe_transport,
        )
    }

    fn connect_candidates_with_timeout(
        &self,
        candidate_addresses: &[String],
        total_timeout: Duration,
        resolution_timeout: Duration,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        self.connect_candidates_with_timeout_and_resolver(
            candidate_addresses,
            total_timeout,
            resolution_timeout,
            Arc::new(resolve_host),
        )
    }

    fn connect_candidates_with_timeout_and_resolver(
        &self,
        candidate_addresses: &[String],
        total_timeout: Duration,
        resolution_timeout: Duration,
        resolver: CandidateResolver,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        if candidate_addresses.is_empty() {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::NoCandidateAddresses,
                None,
            ));
        }
        let started_at = Instant::now();
        let deadline = started_at.checked_add(total_timeout).ok_or_else(|| {
            RemoteTransportError::new(RemoteTransportErrorKind::InvalidTimeout, None)
        })?;
        let resolution_deadline = started_at
            .checked_add(resolution_timeout)
            .map_or(deadline, |value| value.min(deadline));
        let mut errors = CandidateConnectionErrors::default();
        // Numeric candidates and DNS aliases can resolve to the same peer.
        // Retrying that endpoint in this connection attempt only repeats its wait.
        let mut seen_addresses = Vec::new();
        let mut unique_candidates = |mut candidates: Vec<ResolvedCandidateAddress>| {
            candidates.retain(|candidate| {
                if seen_addresses.contains(&candidate.address) {
                    false
                } else {
                    seen_addresses.push(candidate.address);
                    true
                }
            });
            candidates
        };
        let (mut resolved, resolution_errors, pending) =
            begin_candidate_resolution(candidate_addresses, resolver);
        for error in resolution_errors {
            observe_transport(RemoteTransportDiagnostic {
                stage: "client.resolve",
                error: Some(error.kind()),
                os_error: error.os_error,
                candidate_index: error.candidate_index(),
                endpoint: None,
                target: None,
                elapsed_ms: started_at.elapsed().as_millis() as u64,
            });
            errors.record_unattributed(error);
        }
        prioritize_non_loopback(&mut resolved);
        if let Some(connection) =
            self.connect_resolved_candidates(unique_candidates(resolved), deadline, &mut errors)
        {
            return Ok(connection);
        }

        let (resolved, resolution_errors) = pending.finish(resolution_deadline);
        for error in resolution_errors {
            observe_transport(RemoteTransportDiagnostic {
                stage: "client.resolve",
                error: Some(error.kind()),
                os_error: error.os_error,
                candidate_index: error.candidate_index(),
                endpoint: None,
                target: None,
                elapsed_ms: started_at.elapsed().as_millis() as u64,
            });
            errors.record_unattributed(error);
        }
        if let Some(connection) =
            self.connect_resolved_candidates(unique_candidates(resolved), deadline, &mut errors)
        {
            return Ok(connection);
        }
        Err(errors.into_error().unwrap_or_else(|| {
            RemoteTransportError::new(RemoteTransportErrorKind::ConnectFailed, None)
        }))
    }

    fn connect_resolved_candidates(
        &self,
        candidates: Vec<ResolvedCandidateAddress>,
        deadline: Instant,
        errors: &mut CandidateConnectionErrors,
    ) -> Option<RemoteTlsConnection> {
        let mut pending = VecDeque::from(candidates);
        let mut active: Vec<(ResolvedCandidateAddress, Instant, bool)> = Vec::new();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let mut next_attempt = Instant::now();
        let connection = loop {
            let now = Instant::now();
            if now >= deadline {
                for (candidate, started, tcp_connected) in &active {
                    let kind = if *tcp_connected {
                        RemoteTransportErrorKind::TlsHandshakeTimedOut
                    } else {
                        RemoteTransportErrorKind::ConnectTimedOut
                    };
                    let error = RemoteTransportError::new(kind, Some(candidate.candidate_index));
                    observe_candidate_result(*candidate, *started, Some(&error));
                    errors.record_connection(error, candidate.address);
                }
                if let Some(candidate) = pending.front() {
                    errors.record_unattributed(RemoteTransportError::new(
                        RemoteTransportErrorKind::ConnectTimedOut,
                        Some(candidate.candidate_index),
                    ));
                }
                break None;
            }
            // Loopback remains a fallback, not a competitor to a remote peer.
            let can_launch = pending.front().is_some_and(|candidate| {
                active.len() < MAX_CONCURRENT_CANDIDATE_ATTEMPTS
                    && (active.is_empty()
                        || !is_loopback_address(candidate.address.ip())
                        || is_loopback_address(active[0].0.address.ip()))
            });
            if can_launch && (active.is_empty() || now >= next_attempt) {
                let candidate = pending.pop_front().expect("pending candidate");
                let client = self.clone();
                let sender = sender.clone();
                let cancelled = cancelled.clone();
                let started = Instant::now();
                let worker = std::thread::Builder::new()
                    .name("yichen-candidate-connect".to_owned())
                    .spawn(move || {
                        let mut attempt_started = false;
                        let result = client.connect_address_until(
                            candidate.address,
                            candidate.candidate_index,
                            deadline,
                            &mut attempt_started,
                            &cancelled,
                            |event| {
                                let _ = sender.send(CandidateAttemptEvent::TcpConnected(event));
                            },
                        );
                        let _ = sender.send(CandidateAttemptEvent::Finished(
                            candidate,
                            attempt_started,
                            Box::new(result),
                        ));
                    });
                if worker.is_ok() {
                    active.push((candidate, started, false));
                    next_attempt = started + CANDIDATE_ATTEMPT_STAGGER;
                } else {
                    errors.record_unattributed(RemoteTransportError::new(
                        RemoteTransportErrorKind::ConnectFailed,
                        Some(candidate.candidate_index),
                    ));
                }
                continue;
            }
            if active.is_empty() {
                break None;
            }
            let wake_at = if can_launch {
                next_attempt.min(deadline)
            } else {
                deadline
            };
            match receiver.recv_timeout(wake_at.saturating_duration_since(Instant::now())) {
                Ok(CandidateAttemptEvent::TcpConnected(event)) => {
                    if let Some((_, _, connected)) = active.iter_mut().find(|(candidate, _, _)| {
                        Some(candidate.candidate_index) == event.candidate_index
                            && Some(candidate.address) == event.endpoint
                    }) {
                        *connected = true;
                    }
                    // Keep observations on the caller's diagnostic operation context.
                    observe_transport(event);
                }
                Ok(CandidateAttemptEvent::Finished(candidate, attempt_started, result)) => {
                    let result = *result;
                    let position = active
                        .iter()
                        .position(|(value, _, _)| *value == candidate)
                        .expect("active candidate result");
                    let (_, started, _) = active.remove(position);
                    observe_candidate_result(candidate, started, result.as_ref().err());
                    match result {
                        Ok(connection) => break Some(connection),
                        Err(error) if attempt_started => {
                            errors.record_connection(error, candidate.address)
                        }
                        Err(error) => errors.record_unattributed(error),
                    }
                    next_attempt = Instant::now();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        cancelled.store(true, Ordering::Release);
        connection
    }

    fn connect_address_until(
        &self,
        address: SocketAddr,
        candidate_index: usize,
        deadline: Instant,
        attempt_started: &mut bool,
        cancelled: &AtomicBool,
        mut tcp_connected: impl FnMut(RemoteTransportDiagnostic),
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::ConnectTimedOut,
                Some(candidate_index),
            ));
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::OperationCancelled,
                Some(candidate_index),
            ));
        }
        *attempt_started = true;
        let tcp_started = Instant::now();
        let mut socket = TcpStream::connect_timeout(&address, self.timeouts.connect.min(remaining))
            .map_err(|error| {
                let mut mapped = RemoteTransportError::new(
                    if error.kind() == io::ErrorKind::TimedOut {
                        RemoteTransportErrorKind::ConnectTimedOut
                    } else {
                        RemoteTransportErrorKind::ConnectFailed
                    },
                    Some(candidate_index),
                );
                mapped.os_error = error.raw_os_error();
                mapped
            })?;
        if cancelled.load(Ordering::Acquire) {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::OperationCancelled,
                Some(candidate_index),
            ));
        }
        tcp_connected(RemoteTransportDiagnostic {
            stage: "client.tcp_connected",
            error: None,
            os_error: None,
            candidate_index: Some(candidate_index),
            endpoint: Some(address),
            target: None,
            elapsed_ms: tcp_started.elapsed().as_millis() as u64,
        });
        socket.set_nodelay(true).map_err(|_| {
            RemoteTransportError::new(
                RemoteTransportErrorKind::SocketConfigurationFailed,
                Some(candidate_index),
            )
        })?;
        socket.set_nonblocking(true).map_err(|_| {
            RemoteTransportError::new(
                RemoteTransportErrorKind::SocketConfigurationFailed,
                Some(candidate_index),
            )
        })?;
        let server_name = ServerName::try_from(self.server_name.clone()).map_err(|_| {
            RemoteTransportError::new(
                RemoteTransportErrorKind::TlsConfigurationFailed,
                Some(candidate_index),
            )
        })?;
        let mut connection = ClientConnection::new(self.client_config.clone(), server_name)
            .map_err(|_| {
                RemoteTransportError::new(
                    RemoteTransportErrorKind::TlsConfigurationFailed,
                    Some(candidate_index),
                )
            })?;
        complete_client_handshake(&mut connection, &mut socket, deadline, cancelled)
            .map_err(|kind| RemoteTransportError::new(kind, Some(candidate_index)))?;
        socket.set_nonblocking(false).map_err(|_| {
            RemoteTransportError::new(
                RemoteTransportErrorKind::SocketConfigurationFailed,
                Some(candidate_index),
            )
        })?;
        configure_socket(&socket, self.timeouts)
            .map_err(|kind| RemoteTransportError::new(kind, Some(candidate_index)))?;
        Ok(RemoteTlsConnection {
            last_received_frame_bytes: 0,
            peer_addr: address,
            stream: RemoteTlsStream::Client(StreamOwned::new(
                connection,
                DeadlineTcpStream::new(socket, self.timeouts),
            )),
            usable: true,
        })
    }
}

enum CandidateAttemptEvent {
    TcpConnected(RemoteTransportDiagnostic),
    Finished(
        ResolvedCandidateAddress,
        bool,
        Box<Result<RemoteTlsConnection, RemoteTransportError>>,
    ),
}

fn observe_candidate_result(
    candidate: ResolvedCandidateAddress,
    started: Instant,
    error: Option<&RemoteTransportError>,
) {
    observe_transport(RemoteTransportDiagnostic {
        stage: "client.candidate",
        error: error.map(RemoteTransportError::kind),
        os_error: error.and_then(|error| error.os_error),
        candidate_index: Some(candidate.candidate_index),
        endpoint: Some(candidate.address),
        target: None,
        elapsed_ms: started.elapsed().as_millis() as u64,
    });
}

#[derive(Default)]
struct CandidateConnectionErrors {
    best: Option<RemoteTransportError>,
    without_loopback: Option<RemoteTransportError>,
    non_loopback_attempt_failed: bool,
}

impl CandidateConnectionErrors {
    fn record_unattributed(&mut self, error: RemoteTransportError) {
        let non_local_error = RemoteTransportError::new(error.kind(), error.candidate_index());
        remember_more_informative_error(&mut self.best, error);
        remember_more_informative_error(&mut self.without_loopback, non_local_error);
    }

    fn record_connection(&mut self, error: RemoteTransportError, address: SocketAddr) {
        if !is_loopback_address(address.ip()) {
            self.non_loopback_attempt_failed = true;
            self.record_unattributed(error);
        } else {
            remember_more_informative_error(&mut self.best, error);
        }
    }

    fn into_error(self) -> Option<RemoteTransportError> {
        // A local fallback's certificate says nothing about the unreachable remote peer.
        if self.non_loopback_attempt_failed {
            self.without_loopback
        } else {
            self.best
        }
    }
}

fn remember_more_informative_error(
    current: &mut Option<RemoteTransportError>,
    candidate: RemoteTransportError,
) {
    if current.as_ref().is_none_or(|observed| {
        transport_error_priority(candidate.kind) > transport_error_priority(observed.kind)
    }) {
        *current = Some(candidate);
    }
}

const fn transport_error_priority(kind: RemoteTransportErrorKind) -> u8 {
    match kind {
        RemoteTransportErrorKind::TlsHandshakeFailed
        | RemoteTransportErrorKind::AlpnMismatch
        | RemoteTransportErrorKind::TlsConfigurationFailed => 5,
        RemoteTransportErrorKind::TlsHandshakeTimedOut
        | RemoteTransportErrorKind::ConnectTimedOut
        | RemoteTransportErrorKind::SocketConfigurationFailed => 4,
        RemoteTransportErrorKind::AddressResolutionFailed
        | RemoteTransportErrorKind::TooManyResolvedAddresses => 3,
        RemoteTransportErrorKind::InvalidCandidateAddress => 2,
        RemoteTransportErrorKind::ConnectFailed => 1,
        _ => 0,
    }
}

pub struct RemoteTlsListener {
    listener: TcpListener,
    server_config: Arc<ServerConfig>,
    timeouts: RemoteTransportTimeouts,
}

impl RemoteTlsListener {
    pub fn bind(
        bind_address: SocketAddr,
        server_config: Arc<ServerConfig>,
        timeouts: RemoteTransportTimeouts,
    ) -> Result<Self, RemoteTransportError> {
        timeouts.validate()?;
        let started = Instant::now();
        let listener = TcpListener::bind(bind_address).map_err(|error| {
            observe_transport(RemoteTransportDiagnostic {
                stage: "host.bind",
                error: Some(RemoteTransportErrorKind::BindFailed),
                os_error: error.raw_os_error(),
                candidate_index: None,
                endpoint: Some(bind_address),
                target: None,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
            RemoteTransportError::new(RemoteTransportErrorKind::BindFailed, None)
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|_| RemoteTransportError::new(RemoteTransportErrorKind::BindFailed, None))?;
        observe_transport(RemoteTransportDiagnostic {
            stage: "host.bind",
            error: None,
            os_error: None,
            candidate_index: None,
            endpoint: Some(listener.local_addr().unwrap_or(bind_address)),
            target: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
        Ok(Self {
            listener,
            server_config,
            timeouts,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, RemoteTransportError> {
        self.listener.local_addr().map_err(|_| {
            RemoteTransportError::new(RemoteTransportErrorKind::ListenerStateUnavailable, None)
        })
    }

    /// Performs a non-blocking TCP accept and then completes the TLS handshake.
    ///
    /// Servers which must keep accepting while a peer handshakes should use
    /// [`Self::accept_pending`] and complete the pending connection on a worker.
    pub fn accept(&self) -> Result<Option<RemoteTlsConnection>, RemoteTransportError> {
        self.accept_pending()?
            .map(RemoteTlsPendingConnection::complete)
            .transpose()
    }

    /// Accepts only the TCP socket. No peer-controlled TLS work is performed on
    /// the listener thread.
    pub fn accept_pending(
        &self,
    ) -> Result<Option<RemoteTlsPendingConnection>, RemoteTransportError> {
        let (socket, peer_addr) = match self.listener.accept() {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(_) => {
                return Err(RemoteTransportError::new(
                    RemoteTransportErrorKind::AcceptFailed,
                    None,
                ));
            }
        };
        socket.set_nonblocking(true).map_err(|_| {
            RemoteTransportError::new(RemoteTransportErrorKind::SocketConfigurationFailed, None)
        })?;
        socket.set_nodelay(true).map_err(|_| {
            RemoteTransportError::new(RemoteTransportErrorKind::SocketConfigurationFailed, None)
        })?;
        Ok(Some(RemoteTlsPendingConnection {
            peer_addr,
            socket,
            server_config: self.server_config.clone(),
            timeouts: self.timeouts,
        }))
    }
}

pub struct RemoteTlsPendingConnection {
    peer_addr: SocketAddr,
    socket: TcpStream,
    server_config: Arc<ServerConfig>,
    timeouts: RemoteTransportTimeouts,
}

pub enum RemoteNegotiatedConnection {
    Control(RemoteTlsConnection),
    Binary(tokio_rustls::server::TlsStream<tokio::net::TcpStream>),
}

impl RemoteTlsPendingConnection {
    #[must_use]
    pub const fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// Retains a socket handle solely to interrupt this connection's blocking I/O
    /// during listener shutdown, including after TLS negotiation completes.
    pub fn shutdown_socket(&self) -> Result<TcpStream, RemoteTransportError> {
        self.socket.try_clone().map_err(|_| {
            RemoteTransportError::new(RemoteTransportErrorKind::SocketConfigurationFailed, None)
        })
    }

    /// Completes a TLS handshake with an absolute deadline, so a peer cannot
    /// extend it indefinitely by slowly dripping handshake bytes.
    pub fn complete(self) -> Result<RemoteTlsConnection, RemoteTransportError> {
        self.complete_inner(|| false)
    }

    /// As [`Self::complete`], but also observes a listener shutdown flag.
    pub fn complete_with_cancellation(
        self,
        cancelled: &AtomicBool,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        self.complete_inner(|| cancelled.load(Ordering::Acquire))
    }

    /// Complete standard TLS on the already accepted socket. The caller keeps
    /// its listener admission/socket-shutdown guard until either branch ends.
    pub async fn complete_negotiated_with_cancellation(
        self,
        cancelled: &AtomicBool,
    ) -> Result<RemoteNegotiatedConnection, RemoteTransportError> {
        let started = Instant::now();
        let endpoint = self.peer_addr;
        let result = self.complete_negotiated_inner(cancelled).await;
        observe_transport(RemoteTransportDiagnostic {
            stage: "host.tls_handshake",
            error: result.as_ref().err().map(RemoteTransportError::kind),
            os_error: result.as_ref().err().and_then(|error| error.os_error),
            candidate_index: None,
            endpoint: Some(endpoint),
            target: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
        result
    }

    async fn complete_negotiated_inner(
        self,
        cancelled: &AtomicBool,
    ) -> Result<RemoteNegotiatedConnection, RemoteTransportError> {
        let error = |kind| RemoteTransportError::new(kind, None);
        if cancelled.load(Ordering::Acquire) {
            return Err(error(RemoteTransportErrorKind::OperationCancelled));
        }
        if self.server_config.max_early_data_size != 0 {
            return Err(error(RemoteTransportErrorKind::TlsConfigurationFailed));
        }
        let socket = tokio::net::TcpStream::from_std(self.socket)
            .map_err(|_| error(RemoteTransportErrorKind::SocketConfigurationFailed))?;
        let acceptor = tokio_rustls::TlsAcceptor::from(self.server_config);
        let handshake = acceptor.accept(socket);
        tokio::pin!(handshake);
        let deadline = tokio::time::Instant::now() + self.timeouts.read;
        let tls = loop {
            tokio::select! {
                result = &mut handshake => break result.map_err(|_| error(RemoteTransportErrorKind::TlsHandshakeFailed))?,
                _ = tokio::time::sleep_until(deadline) => return Err(error(RemoteTransportErrorKind::TlsHandshakeTimedOut)),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {
                    if cancelled.load(Ordering::Acquire) {
                        return Err(error(RemoteTransportErrorKind::OperationCancelled));
                    }
                }
            }
        };
        if cancelled.load(Ordering::Acquire) {
            return Err(error(RemoteTransportErrorKind::OperationCancelled));
        }
        if tls.get_ref().1.protocol_version() != Some(rustls::ProtocolVersion::TLSv1_3) {
            return Err(error(RemoteTransportErrorKind::TlsHandshakeFailed));
        }
        match tls.get_ref().1.alpn_protocol() {
            Some(protocol) if protocol == ALPN_PROTOCOL => {
                // Preserve the very same rustls connection, including encrypted
                // and plaintext records already read during the async handshake.
                let (socket, connection) = tls.into_inner();
                let socket = socket
                    .into_std()
                    .map_err(|_| error(RemoteTransportErrorKind::SocketConfigurationFailed))?;
                socket
                    .set_nonblocking(false)
                    .map_err(|_| error(RemoteTransportErrorKind::SocketConfigurationFailed))?;
                configure_socket(&socket, self.timeouts).map_err(error)?;
                Ok(RemoteNegotiatedConnection::Control(RemoteTlsConnection {
                    last_received_frame_bytes: 0,
                    peer_addr: self.peer_addr,
                    stream: RemoteTlsStream::Server(StreamOwned::new(
                        connection,
                        DeadlineTcpStream::new(socket, self.timeouts),
                    )),
                    usable: true,
                }))
            }
            Some(b"h2") => Ok(RemoteNegotiatedConnection::Binary(tls)),
            _ => Err(error(RemoteTransportErrorKind::TlsHandshakeFailed)),
        }
    }

    pub fn shutdown(&self) -> Result<(), RemoteTransportError> {
        self.socket
            .shutdown(Shutdown::Both)
            .map_err(|_| RemoteTransportError::new(RemoteTransportErrorKind::ShutdownFailed, None))
    }

    fn complete_inner(
        mut self,
        cancelled: impl Fn() -> bool,
    ) -> Result<RemoteTlsConnection, RemoteTransportError> {
        let started = Instant::now();
        let endpoint = self.peer_addr;
        let result = (|| {
            let mut connection = ServerConnection::new(self.server_config).map_err(|_| {
                RemoteTransportError::new(RemoteTransportErrorKind::TlsConfigurationFailed, None)
            })?;
            complete_server_handshake(
                &mut connection,
                &mut self.socket,
                self.timeouts.read,
                cancelled,
            )
            .map_err(|kind| RemoteTransportError::new(kind, None))?;
            self.socket.set_nonblocking(false).map_err(|_| {
                RemoteTransportError::new(RemoteTransportErrorKind::SocketConfigurationFailed, None)
            })?;
            configure_socket(&self.socket, self.timeouts)
                .map_err(|kind| RemoteTransportError::new(kind, None))?;
            Ok(RemoteTlsConnection {
                last_received_frame_bytes: 0,
                peer_addr: self.peer_addr,
                stream: RemoteTlsStream::Server(StreamOwned::new(
                    connection,
                    DeadlineTcpStream::new(self.socket, self.timeouts),
                )),
                usable: true,
            })
        })();
        observe_transport(RemoteTransportDiagnostic {
            stage: "host.tls_handshake",
            error: result.as_ref().err().map(RemoteTransportError::kind),
            os_error: result.as_ref().err().and_then(|error| error.os_error),
            candidate_index: None,
            endpoint: Some(endpoint),
            target: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
        result
    }
}

pub struct RemoteTlsConnection {
    last_received_frame_bytes: usize,
    peer_addr: SocketAddr,
    stream: RemoteTlsStream,
    usable: bool,
}

impl RemoteTlsConnection {
    /// Exact last successfully received wire frame, including prefix and JSON whitespace.
    #[must_use]
    pub const fn last_received_frame_bytes(&self) -> usize {
        self.last_received_frame_bytes
    }

    /// Bounds send + receive together, independently of each frame's timeout.
    pub fn set_request_deadline(&mut self, deadline: Option<Instant>) {
        match &mut self.stream {
            RemoteTlsStream::Client(stream) => stream.sock.request_deadline = deadline,
            RemoteTlsStream::Server(stream) => stream.sock.request_deadline = deadline,
        }
    }

    pub fn receive_with_deadlines<T: DeserializeOwned>(
        &mut self,
        idle: Duration,
        partial: Duration,
    ) -> Result<T, RemoteFrameError> {
        self.ensure_usable()?;
        self.last_received_frame_bytes = 0;
        if idle.is_zero() || partial.is_zero() {
            return Err(RemoteFrameError::new(RemoteFrameErrorKind::TimedOut));
        }
        self.stream.begin_frame_timeout(idle)?;
        let mut phase = RemoteFrameReceivePhase::Idle;
        let mut result = (|| {
            let mut prefix = [0_u8; FRAME_PREFIX_BYTES];
            read_exact_frame(&mut self.stream, &mut prefix[..1], true)?;
            phase = RemoteFrameReceivePhase::Frame;
            self.stream.begin_frame_timeout(partial)?;
            read_exact_frame(&mut self.stream, &mut prefix[1..], false)?;
            let length = u32::from_be_bytes(prefix) as usize;
            if length == 0 || length > REMOTE_CONTROL_MAX_FRAME_BYTES {
                return Err(RemoteFrameError::new(RemoteFrameErrorKind::FrameTooLarge));
            }
            let mut payload = vec![0; length];
            read_exact_frame(&mut self.stream, &mut payload, false)?;
            crate::decode_strict_json(&payload)
                .map(|value| (value, FRAME_PREFIX_BYTES + length))
                .map_err(|_| RemoteFrameError::new(RemoteFrameErrorKind::InvalidJson))
        })();
        if result.is_ok() && self.stream.frame_deadline_expired() {
            result = Err(RemoteFrameError::new(RemoteFrameErrorKind::TimedOut));
        }
        self.stream.end_frame();
        if result.is_err() {
            self.invalidate();
        }
        let result = result.map_err(|error| error.at_receive_phase(phase));
        result.map(|(value, bytes)| {
            self.last_received_frame_bytes = bytes;
            value
        })
    }
    /// Bounds shutdown latency even where shutting down a socket clone does not
    /// interrupt an already-blocked read or write on the original handle.
    pub fn set_cancellation_signal(&mut self, cancelled: Arc<AtomicBool>) {
        match &mut self.stream {
            RemoteTlsStream::Client(stream) => stream.sock.cancelled = Some(cancelled),
            RemoteTlsStream::Server(stream) => stream.sock.cancelled = Some(cancelled),
        }
    }

    #[must_use]
    pub const fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    pub fn send<T: Serialize>(&mut self, value: &T) -> Result<(), RemoteFrameError> {
        self.ensure_usable()?;
        self.stream.begin_frame(FrameDirection::Write)?;
        let mut result = write_json_frame(&mut self.stream, value);
        if result.is_ok() && self.stream.frame_deadline_expired() {
            result = Err(RemoteFrameError::new(RemoteFrameErrorKind::TimedOut));
        }
        self.stream.end_frame();
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    pub fn receive<T: DeserializeOwned>(&mut self) -> Result<T, RemoteFrameError> {
        self.ensure_usable()?;
        self.last_received_frame_bytes = 0;
        self.stream.begin_frame(FrameDirection::Read)?;
        let mut result = read_json_frame_with_size(&mut self.stream);
        if result.is_ok() && self.stream.frame_deadline_expired() {
            result = Err(RemoteFrameError::new(RemoteFrameErrorKind::TimedOut));
        }
        self.stream.end_frame();
        if result.is_err() {
            self.invalidate();
        }
        result.map(|(value, bytes)| {
            self.last_received_frame_bytes = bytes;
            value
        })
    }

    pub fn shutdown(&mut self) -> Result<(), RemoteTransportError> {
        self.stream
            .shutdown()
            .map_err(|_| RemoteTransportError::new(RemoteTransportErrorKind::ShutdownFailed, None))
    }

    fn ensure_usable(&self) -> Result<(), RemoteFrameError> {
        if self.usable {
            Ok(())
        } else {
            Err(RemoteFrameError::new(RemoteFrameErrorKind::Io(
                io::ErrorKind::NotConnected,
            )))
        }
    }

    fn invalidate(&mut self) {
        self.usable = false;
        let _ = self.stream.shutdown();
    }
}

enum RemoteTlsStream {
    Client(StreamOwned<ClientConnection, DeadlineTcpStream>),
    Server(StreamOwned<ServerConnection, DeadlineTcpStream>),
}

impl RemoteTlsStream {
    fn begin_frame_timeout(&mut self, timeout: Duration) -> Result<(), RemoteFrameError> {
        match self {
            Self::Client(stream) => stream.sock.begin_frame_timeout(timeout),
            Self::Server(stream) => stream.sock.begin_frame_timeout(timeout),
        }
    }
    fn begin_frame(&mut self, direction: FrameDirection) -> Result<(), RemoteFrameError> {
        match self {
            Self::Client(stream) => stream.sock.begin_frame(direction),
            Self::Server(stream) => stream.sock.begin_frame(direction),
        }
    }

    fn frame_deadline_expired(&self) -> bool {
        match self {
            Self::Client(stream) => stream.sock.frame_deadline_expired(),
            Self::Server(stream) => stream.sock.frame_deadline_expired(),
        }
    }

    fn end_frame(&mut self) {
        match self {
            Self::Client(stream) => stream.sock.end_frame(),
            Self::Server(stream) => stream.sock.end_frame(),
        }
    }

    fn shutdown(&mut self) -> io::Result<()> {
        match self {
            Self::Client(stream) => stream.sock.shutdown(),
            Self::Server(stream) => stream.sock.shutdown(),
        }
    }
}

#[derive(Clone, Copy)]
enum FrameDirection {
    Read,
    Write,
}

struct DeadlineTcpStream {
    socket: TcpStream,
    timeouts: RemoteTransportTimeouts,
    frame_deadline: Option<Instant>,
    request_deadline: Option<Instant>,
    cancelled: Option<Arc<AtomicBool>>,
}

impl DeadlineTcpStream {
    const fn new(socket: TcpStream, timeouts: RemoteTransportTimeouts) -> Self {
        Self {
            socket,
            timeouts,
            frame_deadline: None,
            request_deadline: None,
            cancelled: None,
        }
    }

    fn begin_frame(&mut self, direction: FrameDirection) -> Result<(), RemoteFrameError> {
        let timeout = match direction {
            FrameDirection::Read => self.timeouts.read,
            FrameDirection::Write => self.timeouts.write,
        };
        self.begin_frame_timeout(timeout)
    }

    fn begin_frame_timeout(&mut self, timeout: Duration) -> Result<(), RemoteFrameError> {
        let frame_deadline = Instant::now().checked_add(timeout).ok_or_else(|| {
            RemoteFrameError::new(RemoteFrameErrorKind::Io(io::ErrorKind::InvalidInput))
        })?;
        self.frame_deadline = Some(
            self.request_deadline
                .map_or(frame_deadline, |deadline| deadline.min(frame_deadline)),
        );
        Ok(())
    }

    fn frame_deadline_expired(&self) -> bool {
        self.frame_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn end_frame(&mut self) {
        self.frame_deadline = None;
    }

    fn remaining(&self) -> io::Result<Duration> {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|signal| signal.load(Ordering::Acquire))
        {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let Some(deadline) = self.frame_deadline else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "remote TLS I/O attempted outside a frame operation",
            ));
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "remote JSON frame deadline elapsed",
            ))
        } else {
            Ok(if self.cancelled.is_some() {
                remaining.min(Duration::from_millis(100))
            } else {
                remaining
            })
        }
    }

    fn shutdown(&self) -> io::Result<()> {
        self.socket.shutdown(Shutdown::Both)
    }
}

impl Read for DeadlineTcpStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let remaining = self.remaining()?;
            self.socket.set_read_timeout(Some(remaining))?;
            match self.socket.read(buffer) {
                Err(error)
                    if self.cancelled.is_some()
                        && matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) => {}
                result => return result,
            }
        }
    }
}

impl Write for DeadlineTcpStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        loop {
            let remaining = self.remaining()?;
            self.socket.set_write_timeout(Some(remaining))?;
            match self.socket.write(buffer) {
                Err(error)
                    if self.cancelled.is_some()
                        && matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let remaining = self.remaining()?;
        self.socket.set_write_timeout(Some(remaining))?;
        self.socket.flush()
    }
}

impl Read for RemoteTlsStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Client(stream) => stream.read(buffer),
            Self::Server(stream) => stream.read(buffer),
        }
    }
}

impl Write for RemoteTlsStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self {
            Self::Client(stream) => stream.write(buffer),
            Self::Server(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Client(stream) => stream.flush(),
            Self::Server(stream) => stream.flush(),
        }
    }
}

fn configure_socket(
    socket: &TcpStream,
    timeouts: RemoteTransportTimeouts,
) -> Result<(), RemoteTransportErrorKind> {
    socket
        .set_read_timeout(Some(timeouts.read))
        .map_err(|_| RemoteTransportErrorKind::SocketConfigurationFailed)?;
    socket
        .set_write_timeout(Some(timeouts.write))
        .map_err(|_| RemoteTransportErrorKind::SocketConfigurationFailed)?;
    socket
        .set_nodelay(true)
        .map_err(|_| RemoteTransportErrorKind::SocketConfigurationFailed)
}

fn complete_client_handshake(
    connection: &mut ClientConnection,
    socket: &mut TcpStream,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<(), RemoteTransportErrorKind> {
    while connection.is_handshaking() || connection.wants_write() {
        if cancelled.load(Ordering::Acquire) {
            return Err(RemoteTransportErrorKind::OperationCancelled);
        }
        if Instant::now() >= deadline {
            return Err(RemoteTransportErrorKind::TlsHandshakeTimedOut);
        }

        let mut progressed = false;
        while connection.wants_write() {
            match connection.write_tls(socket) {
                Ok(0) => break,
                Ok(_) => progressed = true,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return Err(RemoteTransportErrorKind::TlsHandshakeFailed),
            }
        }
        if connection.is_handshaking() && connection.wants_read() {
            match connection.read_tls(socket) {
                Ok(0) => return Err(RemoteTransportErrorKind::TlsHandshakeFailed),
                Ok(_) => {
                    connection
                        .process_new_packets()
                        .map_err(|_| RemoteTransportErrorKind::TlsHandshakeFailed)?;
                    progressed = true;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return Err(RemoteTransportErrorKind::TlsHandshakeFailed),
            }
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if connection.alpn_protocol() != Some(ALPN_PROTOCOL) {
        return Err(RemoteTransportErrorKind::AlpnMismatch);
    }
    Ok(())
}

fn complete_server_handshake(
    connection: &mut ServerConnection,
    socket: &mut TcpStream,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<(), RemoteTransportErrorKind> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(RemoteTransportErrorKind::InvalidTimeout)?;
    while connection.is_handshaking() {
        if cancelled() {
            return Err(RemoteTransportErrorKind::OperationCancelled);
        }
        if Instant::now() >= deadline {
            return Err(RemoteTransportErrorKind::TlsHandshakeTimedOut);
        }

        let mut progressed = false;
        while connection.wants_write() {
            match connection.write_tls(socket) {
                Ok(0) => break,
                Ok(_) => progressed = true,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return Err(RemoteTransportErrorKind::TlsHandshakeFailed),
            }
        }
        if connection.wants_read() {
            match connection.read_tls(socket) {
                Ok(0) => return Err(RemoteTransportErrorKind::TlsHandshakeFailed),
                Ok(_) => {
                    connection
                        .process_new_packets()
                        .map_err(|_| RemoteTransportErrorKind::TlsHandshakeFailed)?;
                    progressed = true;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return Err(RemoteTransportErrorKind::TlsHandshakeFailed),
            }
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if connection.alpn_protocol() != Some(ALPN_PROTOCOL) {
        return Err(RemoteTransportErrorKind::AlpnMismatch);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedCandidateAddress {
    candidate_index: usize,
    address: SocketAddr,
}

type CandidateResolver =
    Arc<dyn Fn(&str, u16) -> Result<Vec<SocketAddr>, RemoteTransportErrorKind> + Send + Sync>;

fn resolve_strict_locator(
    locator: &yichen_contracts::WorkspaceTargetLocator,
    deadline: Instant,
    resolver: CandidateResolver,
) -> Result<SocketAddr, RemoteTransportError> {
    let error = |kind| RemoteTransportError::new(kind, None);
    if Instant::now() >= deadline {
        return Err(error(RemoteTransportErrorKind::AddressResolutionFailed));
    }
    let addresses = if let Ok(ip) = locator.host().parse::<IpAddr>() {
        vec![SocketAddr::new(ip, locator.port())]
    } else {
        let budget = RESOLVER_BUDGET.get_or_init(|| Arc::new(ResolverBudget::default()));
        let slot = budget
            .acquire()
            .ok_or_else(|| error(RemoteTransportErrorKind::AddressResolutionFailed))?;
        let (sender, receiver) = mpsc::sync_channel(1);
        let host = locator.host().to_owned();
        let port = locator.port();
        std::thread::Builder::new()
            .name("yichen-locator-resolver".into())
            .spawn(move || {
                let _slot = slot;
                let outcome = resolver(&host, port);
                let _ = sender.send((Instant::now(), outcome));
            })
            .map_err(|_| error(RemoteTransportErrorKind::AddressResolutionFailed))?;
        let (started, outcome) = receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| error(RemoteTransportErrorKind::AddressResolutionFailed))?;
        if started > deadline || Instant::now() > deadline {
            return Err(error(RemoteTransportErrorKind::AddressResolutionFailed));
        }
        outcome.map_err(error)?
    };
    if addresses.is_empty() {
        return Err(error(RemoteTransportErrorKind::AddressResolutionFailed));
    }
    if addresses.len() > 8 {
        return Err(error(RemoteTransportErrorKind::TooManyResolvedAddresses));
    }
    if addresses.iter().any(|address| {
        address.port() != locator.port()
            || yichen_contracts::validate_workspace_target_ip(address.ip()).is_err()
    }) {
        return Err(error(RemoteTransportErrorKind::InvalidCandidateAddress));
    }
    Ok(addresses[0])
}

type ResolutionOutcome = Result<Vec<SocketAddr>, RemoteTransportErrorKind>;
type ResolutionMessage = (usize, Instant, ResolutionOutcome);

struct PendingCandidateResolutions {
    candidate_indexes: Vec<usize>,
    outcomes: Vec<Option<ResolutionOutcome>>,
    receiver: mpsc::Receiver<ResolutionMessage>,
}

impl PendingCandidateResolutions {
    fn finish(
        mut self,
        deadline: Instant,
    ) -> (Vec<ResolvedCandidateAddress>, Vec<RemoteTransportError>) {
        let mut received = vec![false; self.outcomes.len()];
        let mut remaining_count = self.candidate_indexes.len();
        while remaining_count > 0 {
            let message = match self.receiver.try_recv() {
                Ok(message) => Some(message),
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    match self.receiver.recv_timeout(remaining) {
                        Ok(message) => Some(message),
                        Err(
                            mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected,
                        ) => break,
                    }
                }
            };
            let Some((candidate_index, completed_at, outcome)) = message else {
                break;
            };
            if !received[candidate_index] {
                received[candidate_index] = true;
                remaining_count -= 1;
                if completed_at <= deadline {
                    self.outcomes[candidate_index] = Some(outcome);
                }
            }
        }

        let mut resolved = Vec::new();
        let mut errors = Vec::new();
        for candidate_index in self.candidate_indexes {
            match self.outcomes[candidate_index]
                .take()
                .unwrap_or(Err(RemoteTransportErrorKind::AddressResolutionFailed))
            {
                Ok(addresses) => {
                    resolved.extend(
                        addresses
                            .into_iter()
                            .map(|address| ResolvedCandidateAddress {
                                candidate_index,
                                address,
                            }),
                    )
                }
                Err(kind) => errors.push(RemoteTransportError::new(kind, Some(candidate_index))),
            }
        }
        prioritize_non_loopback(&mut resolved);
        (resolved, errors)
    }
}

fn begin_candidate_resolution(
    candidates: &[String],
    resolver: CandidateResolver,
) -> (
    Vec<ResolvedCandidateAddress>,
    Vec<RemoteTransportError>,
    PendingCandidateResolutions,
) {
    begin_candidate_resolution_with_budget(
        candidates,
        resolver,
        RESOLVER_BUDGET.get_or_init(|| Arc::new(ResolverBudget::default())),
    )
}

fn begin_candidate_resolution_with_budget(
    candidates: &[String],
    resolver: CandidateResolver,
    budget: &Arc<ResolverBudget>,
) -> (
    Vec<ResolvedCandidateAddress>,
    Vec<RemoteTransportError>,
    PendingCandidateResolutions,
) {
    let mut resolved = Vec::new();
    let mut errors = Vec::new();
    let outcomes = (0..candidates.len())
        .map(|_| None)
        .collect::<Vec<Option<ResolutionOutcome>>>();
    let mut candidate_indexes = Vec::new();
    let (sender, receiver) = mpsc::channel();

    for (candidate_index, candidate) in candidates.iter().enumerate() {
        let (host, port) = match parse_candidate(candidate) {
            Ok(value) => value,
            Err(error) => {
                errors.push(RemoteTransportError::new(
                    error.kind(),
                    Some(candidate_index),
                ));
                continue;
            }
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            resolved.push(ResolvedCandidateAddress {
                candidate_index,
                address: SocketAddr::new(ip, port),
            });
            continue;
        }

        let Some(slot) = budget.acquire() else {
            errors.push(RemoteTransportError::new(
                RemoteTransportErrorKind::AddressResolutionFailed,
                Some(candidate_index),
            ));
            continue;
        };

        let sender = sender.clone();
        let resolver = resolver.clone();
        if std::thread::Builder::new()
            .name("yichen-address-resolver".to_owned())
            .spawn(move || {
                // Waiting timeout only discards a reply; the OS call owns this slot until it returns.
                let _slot = slot;
                let outcome = resolver(&host, port);
                let _ = sender.send((candidate_index, Instant::now(), outcome));
            })
            .is_err()
        {
            errors.push(RemoteTransportError::new(
                RemoteTransportErrorKind::AddressResolutionFailed,
                Some(candidate_index),
            ));
        } else {
            candidate_indexes.push(candidate_index);
        }
    }
    drop(sender);
    (
        resolved,
        errors,
        PendingCandidateResolutions {
            candidate_indexes,
            outcomes,
            receiver,
        },
    )
}

fn prioritize_non_loopback(addresses: &mut [ResolvedCandidateAddress]) {
    addresses.sort_by_key(|candidate| is_loopback_address(candidate.address.ip()));
}

fn is_loopback_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_loopback(),
        IpAddr::V6(address) => {
            address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| mapped.is_loopback())
        }
    }
}

fn resolve_host(host: &str, port: u16) -> Result<Vec<SocketAddr>, RemoteTransportErrorKind> {
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|_| RemoteTransportErrorKind::AddressResolutionFailed)?
        .take(MAX_RESOLVED_ADDRESSES_PER_CANDIDATE + 1)
        .collect::<Vec<_>>();
    if addresses.is_empty() {
        return Err(RemoteTransportErrorKind::AddressResolutionFailed);
    }
    if addresses.len() > MAX_RESOLVED_ADDRESSES_PER_CANDIDATE {
        return Err(RemoteTransportErrorKind::TooManyResolvedAddresses);
    }
    Ok(addresses)
}

fn parse_candidate(candidate: &str) -> Result<(String, u16), RemoteTransportError> {
    let authority = candidate.strip_prefix("https://").ok_or_else(|| {
        RemoteTransportError::new(RemoteTransportErrorKind::InvalidCandidateAddress, None)
    })?;
    if authority.is_empty()
        || !authority.is_ascii()
        || authority.len() > 512
        || authority.contains(['/', '?', '#', '@'])
        || authority.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(RemoteTransportError::new(
            RemoteTransportErrorKind::InvalidCandidateAddress,
            None,
        ));
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, port) = rest.split_once("]:").ok_or_else(|| {
            RemoteTransportError::new(RemoteTransportErrorKind::InvalidCandidateAddress, None)
        })?;
        (host, port)
    } else {
        let (host, port) = authority.rsplit_once(':').ok_or_else(|| {
            RemoteTransportError::new(RemoteTransportErrorKind::InvalidCandidateAddress, None)
        })?;
        if host.contains(':') {
            return Err(RemoteTransportError::new(
                RemoteTransportErrorKind::InvalidCandidateAddress,
                None,
            ));
        }
        (host, port)
    };
    if host.is_empty() || port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(RemoteTransportError::new(
            RemoteTransportErrorKind::InvalidCandidateAddress,
            None,
        ));
    }
    let port = port.parse::<u16>().map_err(|_| {
        RemoteTransportError::new(RemoteTransportErrorKind::InvalidCandidateAddress, None)
    })?;
    if port == 0 {
        return Err(RemoteTransportError::new(
            RemoteTransportErrorKind::InvalidCandidateAddress,
            None,
        ));
    }
    Ok((host.to_owned(), port))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteTransportErrorKind {
    InvalidTimeout,
    NoCandidateAddresses,
    InvalidCandidateAddress,
    AddressResolutionFailed,
    TooManyResolvedAddresses,
    ConnectTimedOut,
    ConnectFailed,
    TlsConfigurationFailed,
    TlsHandshakeTimedOut,
    TlsHandshakeFailed,
    AlpnMismatch,
    BindFailed,
    AcceptFailed,
    ListenerStateUnavailable,
    SocketConfigurationFailed,
    OperationCancelled,
    ShutdownFailed,
}

pub struct RemoteTransportError {
    kind: RemoteTransportErrorKind,
    candidate_index: Option<usize>,
    os_error: Option<i32>,
}

impl RemoteTransportError {
    const fn new(kind: RemoteTransportErrorKind, candidate_index: Option<usize>) -> Self {
        Self {
            kind,
            candidate_index,
            os_error: None,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> RemoteTransportErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn candidate_index(&self) -> Option<usize> {
        self.candidate_index
    }
}

impl fmt::Debug for RemoteTransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteTransportError")
            .field("kind", &self.kind)
            .field("candidate_index", &self.candidate_index)
            .finish()
    }
}

impl fmt::Display for RemoteTransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "remote transport failed ({:?})", self.kind)
    }
}

impl Error for RemoteTransportError {}

#[cfg(test)]
#[path = "mixed_transport_tests.rs"]
mod mixed_tests;

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::net::{IpAddr, Ipv4Addr, TcpStream};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Barrier};
    use std::thread;

    use serde_json::{Value, json};

    use crate::{PinnedServerCertificate, build_server_config, generate_tls_identity};

    #[test]
    fn expired_candidate_deadline_does_not_count_as_an_attempted_remote_connection() {
        let server_id = "a".repeat(32);
        let identity = generate_tls_identity(&server_id).expect("identity");
        let pinned = PinnedServerCertificate::new(
            &server_id,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pinned identity");
        let client =
            RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).expect("client");
        let mut attempt_started = false;
        let error = client
            .connect_address_until(
                "192.0.2.5:28450".parse().expect("remote address"),
                1,
                Instant::now(),
                &mut attempt_started,
                &AtomicBool::new(false),
                observe_transport,
            )
            .err()
            .expect("deadline expired");
        assert!(!attempt_started);
        assert_eq!(error.kind(), RemoteTransportErrorKind::ConnectTimedOut);
        assert_eq!(error.candidate_index(), Some(1));
    }

    #[test]
    fn candidate_errors_do_not_let_local_tls_failure_hide_remote_connection_failure() {
        for local_first in [false, true] {
            for local_kind in [
                RemoteTransportErrorKind::TlsHandshakeFailed,
                RemoteTransportErrorKind::AlpnMismatch,
            ] {
                let mut errors = CandidateConnectionErrors::default();
                let remote = "192.0.2.5:28450".parse().expect("remote address");
                let local = "127.0.0.1:28450".parse().expect("local address");
                let attempts = if local_first {
                    [local, remote]
                } else {
                    [remote, local]
                };
                for address in attempts {
                    let (kind, index) = if address == local {
                        (local_kind, 0)
                    } else {
                        (RemoteTransportErrorKind::ConnectFailed, 1)
                    };
                    errors.record_connection(RemoteTransportError::new(kind, Some(index)), address);
                }
                let error = errors.into_error().expect("connection failure");
                assert_eq!(error.kind(), RemoteTransportErrorKind::ConnectFailed);
                assert_eq!(error.candidate_index(), Some(1));
            }
        }
    }

    #[test]
    fn candidate_errors_classify_resolved_addresses_not_hostname_indexes() {
        let mut errors = CandidateConnectionErrors::default();
        for (address, kind) in [
            (
                "127.0.0.1:28450",
                RemoteTransportErrorKind::TlsHandshakeFailed,
            ),
            ("192.0.2.5:28450", RemoteTransportErrorKind::ConnectFailed),
            ("[::1]:28450", RemoteTransportErrorKind::AlpnMismatch),
            (
                "[::ffff:127.0.0.1]:28450",
                RemoteTransportErrorKind::AlpnMismatch,
            ),
        ] {
            errors.record_connection(
                RemoteTransportError::new(kind, Some(0)),
                address.parse().expect("address"),
            );
        }
        let error = errors.into_error().expect("connection failure");
        assert_eq!(error.kind(), RemoteTransportErrorKind::ConnectFailed);
        assert_eq!(error.candidate_index(), Some(0));
    }

    #[test]
    fn candidate_errors_preserve_local_only_and_unattempted_deadline_failures() {
        let mut errors = CandidateConnectionErrors::default();
        errors.record_connection(
            RemoteTransportError::new(RemoteTransportErrorKind::TlsHandshakeFailed, Some(0)),
            "127.0.0.1:28450".parse().expect("local address"),
        );
        // A pending remote candidate not tried before the deadline is not remote evidence.
        errors.record_unattributed(RemoteTransportError::new(
            RemoteTransportErrorKind::ConnectTimedOut,
            Some(1),
        ));
        let error = errors.into_error().expect("local TLS failure");
        assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeFailed);
        assert_eq!(error.candidate_index(), Some(0));
    }

    #[test]
    fn candidate_errors_keep_remote_priority_and_first_equal_priority() {
        let mut errors = CandidateConnectionErrors::default();
        for (index, kind) in [
            (0, RemoteTransportErrorKind::ConnectFailed),
            (1, RemoteTransportErrorKind::ConnectTimedOut),
            (2, RemoteTransportErrorKind::ConnectTimedOut),
        ] {
            errors.record_connection(
                RemoteTransportError::new(kind, Some(index)),
                "192.0.2.5:28450".parse().expect("remote address"),
            );
        }
        let error = errors.into_error().expect("remote timeout");
        assert_eq!(error.kind(), RemoteTransportErrorKind::ConnectTimedOut);
        assert_eq!(error.candidate_index(), Some(1));
    }

    #[test]
    fn mapped_ipv4_loopback_is_local_for_candidate_priority() {
        let mut candidates = vec![
            ResolvedCandidateAddress {
                candidate_index: 0,
                address: "[::ffff:127.0.0.1]:28450".parse().expect("mapped loopback"),
            },
            ResolvedCandidateAddress {
                candidate_index: 1,
                address: "[::ffff:192.0.2.1]:28450".parse().expect("mapped remote"),
            },
            ResolvedCandidateAddress {
                candidate_index: 2,
                address: "[::1]:28450".parse().expect("loopback"),
            },
        ];
        prioritize_non_loopback(&mut candidates);
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.candidate_index)
                .collect::<Vec<_>>(),
            [1, 0, 2]
        );
    }

    #[test]
    fn candidate_error_aggregation_keeps_the_most_actionable_failure() {
        let mut observed = None;
        remember_more_informative_error(
            &mut observed,
            RemoteTransportError::new(RemoteTransportErrorKind::ConnectTimedOut, Some(0)),
        );
        remember_more_informative_error(
            &mut observed,
            RemoteTransportError::new(RemoteTransportErrorKind::ConnectFailed, Some(1)),
        );
        let error = observed.expect("aggregated error");
        assert_eq!(error.kind(), RemoteTransportErrorKind::ConnectTimedOut);
        assert_eq!(error.candidate_index(), Some(0));
    }

    #[test]
    fn resolved_candidates_prefer_non_loopback_without_changing_source_indexes() {
        let mut candidates = vec![
            ResolvedCandidateAddress {
                candidate_index: 0,
                address: "127.0.0.1:28451".parse().expect("IPv4 loopback"),
            },
            ResolvedCandidateAddress {
                candidate_index: 1,
                address: "192.168.1.8:28451".parse().expect("LAN address"),
            },
            ResolvedCandidateAddress {
                candidate_index: 2,
                address: "[::1]:28451".parse().expect("IPv6 loopback"),
            },
            ResolvedCandidateAddress {
                candidate_index: 3,
                address: "10.0.0.8:28451".parse().expect("LAN address"),
            },
        ];

        prioritize_non_loopback(&mut candidates);

        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.candidate_index)
                .collect::<Vec<_>>(),
            vec![1, 3, 0, 2]
        );
    }

    #[test]
    fn hostname_resolution_wait_is_bounded_by_the_absolute_deadline() {
        let started_at = Instant::now();
        let (immediate, initial_errors, pending) = begin_candidate_resolution(
            &["https://slow.example:28451".to_owned()],
            Arc::new(|_, _| {
                thread::sleep(Duration::from_millis(750));
                Ok(vec!["192.0.2.8:28451".parse().expect("test address")])
            }),
        );
        assert!(immediate.is_empty());
        assert!(initial_errors.is_empty());
        let (resolved, errors) = pending.finish(started_at + Duration::from_millis(40));

        assert!(resolved.is_empty());
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].kind(),
            RemoteTransportErrorKind::AddressResolutionFailed
        );
        assert_eq!(errors[0].candidate_index(), Some(0));
        assert!(started_at.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn slow_hostname_resolution_does_not_delay_a_ready_numeric_candidate() {
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config"),
            RemoteTransportTimeouts::default(),
        )
        .expect("listener");
        let address = listener.local_addr().expect("listener address");
        let server = thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok(Some(_)) => break,
                    Ok(None) => thread::sleep(Duration::from_millis(2)),
                    Err(error) => panic!("server accept: {error:?}"),
                }
            }
        });
        let release_resolver = Arc::new(AtomicBool::new(false));
        let resolver_release = release_resolver.clone();
        let resolver: CandidateResolver = Arc::new(move |_, _| {
            while !resolver_release.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
            Ok(vec!["192.0.2.8:28451".parse().expect("test address")])
        });
        let client =
            RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).expect("client");
        let started_at = Instant::now();
        let connection = client
            .connect_candidates_with_timeout_and_resolver(
                &[
                    "https://slow.example:28451".to_owned(),
                    format!("https://{address}"),
                ],
                Duration::from_secs(3),
                Duration::from_millis(1_500),
                resolver,
            )
            .expect("numeric candidate connects without waiting for DNS");
        release_resolver.store(true, Ordering::Release);

        assert_eq!(connection.peer_addr(), address);
        assert!(started_at.elapsed() < Duration::from_millis(750));
        server.join().expect("server thread");
    }

    #[test]
    fn candidate_budget_also_bounds_a_stalled_tls_handshake() {
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("TCP listener");
        let address = listener.local_addr().expect("listener address");
        let server = thread::spawn(move || {
            let (_socket, _) = listener.accept().expect("accept client");
            thread::sleep(Duration::from_millis(750));
        });
        let client =
            RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).expect("client");
        let started_at = Instant::now();
        let error = match client.connect_candidates_with_timeout(
            &[format!("https://{address}")],
            Duration::from_millis(60),
            Duration::from_millis(20),
        ) {
            Ok(_) => panic!("silent TCP peer must not complete pinned TLS"),
            Err(error) => error,
        };

        assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeTimedOut);
        assert_eq!(error.candidate_index(), Some(0));
        assert!(started_at.elapsed() < Duration::from_millis(500));
        server.join().expect("server thread");
    }

    use super::*;

    const SERVER_ID: &str = "0123456789abcdef0123456789abcdef";

    fn candidate_test_client_and_config() -> (RemoteTlsClient, Arc<ServerConfig>) {
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        (
            RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).expect("client"),
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config"),
        )
    }

    fn candidate_test_server(config: Arc<ServerConfig>) -> (SocketAddr, thread::JoinHandle<bool>) {
        let listener = RemoteTlsListener::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            config,
            RemoteTransportTimeouts::default(),
        )
        .expect("TLS listener");
        let address = listener.local_addr().expect("listener address");
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok(Some(_)) => return true,
                    Ok(None) => thread::sleep(Duration::from_millis(2)),
                    Err(_) => return false,
                }
            }
            panic!("candidate was not contacted");
        });
        (address, server)
    }

    #[test]
    fn duplicate_numeric_and_dns_candidates_only_attempt_an_endpoint_once() {
        let (client, _) = candidate_test_client_and_config();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listener");
        listener.set_nonblocking(true).expect("nonblocking");
        let address = listener.local_addr().expect("address");
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut accepted = 0;
            while !server_stop.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((socket, _)) => {
                        accepted += 1;
                        drop(socket);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("accept: {error}"),
                }
            }
            accepted
        });
        let result = client.connect_candidates_with_timeout_and_resolver(
            &[
                format!("https://{address}"),
                format!("https://{address}"),
                format!("https://alias.example:{}", address.port()),
            ],
            Duration::from_secs(2),
            Duration::from_millis(500),
            Arc::new(move |_, _| Ok(vec![address, address])),
        );
        stop.store(true, Ordering::Release);
        let attempts = server.join().expect("server");
        let error = result.err().expect("closed peer cannot authenticate");
        assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeFailed);
        assert_eq!(error.candidate_index(), Some(0));
        assert_eq!(
            attempts, 1,
            "aliases must not repeat TCP/TLS or its timeout"
        );
    }

    #[test]
    fn stalled_first_candidate_does_not_block_pinned_fallback_and_is_cancelled() {
        let (client, config) = candidate_test_client_and_config();
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("silent listener");
        let silent_address = silent.local_addr().expect("silent address");
        let silent_server = thread::spawn(move || {
            let (mut socket, _) = silent.accept().expect("silent accept");
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let mut client_hello = Vec::new();
            // EOF proves the losing handshake closes promptly, not at its 15s deadline.
            socket.read_to_end(&mut client_hello).expect("loser closed");
            assert!(!client_hello.is_empty());
        });
        let (ready_address, ready_server) = candidate_test_server(config);
        let started = Instant::now();
        let connection = client
            .connect_candidates(&[
                format!("https://{silent_address}"),
                format!("https://{ready_address}"),
            ])
            .expect("second candidate wins while first is silent");
        assert_eq!(connection.peer_addr(), ready_address);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(ready_server.join().expect("ready server"));
        silent_server.join().expect("silent server");
    }

    #[test]
    fn wrong_pin_candidate_cannot_win_and_failure_retains_tls_error() {
        for include_valid_fallback in [false, true] {
            let (client, valid_config) = candidate_test_client_and_config();
            let (_, wrong_config) = candidate_test_client_and_config();
            let (wrong_address, wrong_server) = candidate_test_server(wrong_config);
            let unavailable = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("reserve port");
            let unavailable_address = unavailable.local_addr().expect("reserved address");
            drop(unavailable);
            let valid = include_valid_fallback.then(|| candidate_test_server(valid_config));
            let mut candidates = vec![
                format!("https://{wrong_address}"),
                format!("https://{unavailable_address}"),
            ];
            if let Some((address, _)) = &valid {
                candidates.push(format!("https://{address}"));
            }
            let result = client.connect_candidates(&candidates);
            assert!(!wrong_server.join().expect("wrong server"));
            if let Some((address, server)) = valid {
                assert_eq!(result.expect("valid fallback").peer_addr(), address);
                assert!(server.join().expect("valid server"));
            } else {
                let error = result.err().expect("no verified peer");
                assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeFailed);
                assert_eq!(error.candidate_index(), Some(0));
            }
        }
    }

    #[test]
    fn failed_non_loopback_candidate_still_allows_loopback_fallback() {
        let (client, config) = candidate_test_client_and_config();
        let (address, server) = candidate_test_server(config);
        let mut errors = CandidateConnectionErrors::default();
        let connection = client
            .connect_resolved_candidates(
                vec![
                    ResolvedCandidateAddress {
                        candidate_index: 1,
                        address: "0.0.0.0:0".parse().expect("unconnectable address"),
                    },
                    ResolvedCandidateAddress {
                        candidate_index: 0,
                        address,
                    },
                ],
                Instant::now() + Duration::from_secs(3),
                &mut errors,
            )
            .expect("loopback fallback");
        assert_eq!(connection.peer_addr(), address);
        assert!(errors.non_loopback_attempt_failed);
        assert!(server.join().expect("server"));
    }

    #[test]
    fn candidate_race_never_exceeds_two_attempts_or_extends_total_deadline() {
        let (client, _) = candidate_test_client_and_config();
        let listeners = (0..3)
            .map(|_| {
                let listener =
                    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("silent listener");
                listener
                    .set_nonblocking(true)
                    .expect("nonblocking listener");
                listener
            })
            .collect::<Vec<_>>();
        let candidates = listeners
            .iter()
            .map(|listener| format!("https://{}", listener.local_addr().expect("address")))
            .collect::<Vec<_>>();
        let started = Instant::now();
        let error = client
            .connect_candidates_with_timeout(
                &candidates,
                Duration::from_millis(600),
                Duration::from_millis(20),
            )
            .err()
            .expect("silent peers cannot complete TLS");
        assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeTimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(listeners[0].accept().is_ok());
        assert!(listeners[1].accept().is_ok());
        assert_eq!(
            listeners[2]
                .accept()
                .expect_err("third attempt must not launch")
                .kind(),
            io::ErrorKind::WouldBlock,
        );
    }

    #[test]
    fn frame_boundary_eof_is_not_a_truncated_request() {
        assert_eq!(
            read_json_frame::<_, Value>(&mut io::empty())
                .expect_err("empty stream has no frame")
                .kind(),
            RemoteFrameErrorKind::ConnectionClosed,
        );
        struct TlsEof;
        impl Read for TlsEof {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::UnexpectedEof.into())
            }
        }
        assert_eq!(
            read_json_frame::<_, Value>(&mut TlsEof)
                .expect_err("TLS EOF has no frame")
                .kind(),
            RemoteFrameErrorKind::ConnectionClosed,
        );
        let mut partial = Cursor::new([0, 0]).chain(TlsEof);
        assert_eq!(
            read_json_frame::<_, Value>(&mut partial)
                .expect_err("partial prefix is truncated")
                .kind(),
            RemoteFrameErrorKind::TruncatedFrame,
        );
    }

    #[test]
    fn shutdown_socket_interrupts_idle_and_partial_tls_frames() {
        for fragment in [
            vec![],
            vec![0, 0],
            [20_u32.to_be_bytes().as_slice(), b"{"].concat(),
        ] {
            let (client, config) = candidate_test_client_and_config();
            let listener = RemoteTlsListener::bind(
                "127.0.0.1:0".parse().expect("loopback socket address"),
                config,
                RemoteTransportTimeouts::default(),
            )
            .expect("TLS listener");
            let address = listener.local_addr().expect("listener address");
            let (socket_tx, socket_rx) = mpsc::channel();
            let (result_tx, result_rx) = mpsc::channel();
            let cancelled = Arc::new(AtomicBool::new(false));
            let worker_cancelled = cancelled.clone();
            let server = thread::spawn(move || {
                let pending = loop {
                    if let Some(pending) = listener.accept_pending().expect("pending connection") {
                        break pending;
                    }
                    thread::sleep(Duration::from_millis(2));
                };
                let socket = pending.shutdown_socket().expect("shutdown socket");
                let mut connection = pending.complete().expect("TLS handshake");
                connection.set_cancellation_signal(worker_cancelled);
                socket_tx.send(socket).expect("send shutdown socket");
                let error = connection
                    .receive::<Value>()
                    .expect_err("shutdown interrupts frame read");
                result_tx.send(error.kind()).expect("send read failure");
            });
            let mut connection = client
                .connect_candidates(&[format!("https://{address}")])
                .expect("connect to test listener");
            if !fragment.is_empty() {
                let RemoteTlsStream::Client(stream) = &mut connection.stream else {
                    unreachable!()
                };
                stream
                    .sock
                    .begin_frame(FrameDirection::Write)
                    .expect("begin partial frame");
                stream.write_all(&fragment).expect("write partial frame");
                stream.flush().expect("flush partial frame");
                stream.sock.end_frame();
            }
            let socket = socket_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("receive shutdown socket");
            assert!(matches!(
                result_rx.recv_timeout(Duration::from_millis(250)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            let started = Instant::now();
            cancelled.store(true, Ordering::Release);
            socket
                .shutdown(Shutdown::Both)
                .expect("shutdown test socket");
            result_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("shutdown must wake a 15-second frame read");
            server.join().expect("server thread");
            assert!(started.elapsed() < Duration::from_secs(2));
        }
    }

    #[test]
    fn length_prefixed_frames_reject_truncation_and_oversize_before_allocation() {
        let mut valid = Vec::new();
        write_json_frame(&mut valid, &json!({"ok": true})).expect("write frame");
        let decoded: Value = read_json_frame(&mut valid.as_slice()).expect("read frame");
        assert_eq!(decoded, json!({"ok": true}));

        let mut short_prefix = Cursor::new(vec![0, 0, 0]);
        assert_eq!(
            read_json_frame::<_, Value>(&mut short_prefix)
                .expect_err("truncated prefix")
                .kind(),
            RemoteFrameErrorKind::TruncatedFrame
        );

        let mut short_body = Cursor::new([4_u32.to_be_bytes().as_slice(), b"{}"].concat());
        assert_eq!(
            read_json_frame::<_, Value>(&mut short_body)
                .expect_err("truncated body")
                .kind(),
            RemoteFrameErrorKind::TruncatedFrame
        );

        let too_large = u32::try_from(REMOTE_CONTROL_MAX_FRAME_BYTES + 1)
            .expect("bounded test length")
            .to_be_bytes();
        assert_eq!(
            read_json_frame::<_, Value>(&mut too_large.as_slice())
                .expect_err("oversized frame")
                .kind(),
            RemoteFrameErrorKind::FrameTooLarge
        );
        let huge = "x".repeat(REMOTE_CONTROL_MAX_FRAME_BYTES + 1);
        assert_eq!(
            write_json_frame(&mut Vec::new(), &huge)
                .expect_err("oversized JSON")
                .kind(),
            RemoteFrameErrorKind::FrameTooLarge
        );
    }

    #[test]
    fn frame_parser_preserves_actual_byte_charge_and_rejects_duplicate_json() {
        let payload = b"  { \"ok\" : true } \r\n";
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(payload);
        let (value, bytes): (Value, usize) =
            read_json_frame_with_size(&mut frame.as_slice()).unwrap();
        assert_eq!(value, json!({"ok":true}));
        assert_eq!(bytes, payload.len() + 4);
        assert!(bytes > serde_json::to_vec(&value).unwrap().len() + 4);
        let duplicate = br#"{"request":{"authenticated":false,"authenticated":true}}"#;
        let mut frame = (duplicate.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(duplicate);
        assert_eq!(
            read_json_frame::<_, Value>(&mut frame.as_slice())
                .unwrap_err()
                .kind(),
            RemoteFrameErrorKind::InvalidJson
        );
    }

    #[test]
    fn strict_locator_checks_all_resolved_ips_and_uses_only_the_captured_first_endpoint() {
        let locator =
            yichen_contracts::parse_workspace_target_locator("https://source.example:28450")
                .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        for forbidden in [
            "127.0.0.1:28450",
            "0.0.0.0:28450",
            "224.0.0.1:28450",
            "[::ffff:127.0.0.1]:28450",
            "[::]:28450",
            "[ff02::1]:28450",
        ] {
            let forbidden: SocketAddr = forbidden.parse().unwrap();
            let resolver: CandidateResolver =
                Arc::new(move |_, _| Ok(vec!["192.168.1.8:28450".parse().unwrap(), forbidden]));
            assert_eq!(
                resolve_strict_locator(&locator, deadline, resolver)
                    .unwrap_err()
                    .kind(),
                RemoteTransportErrorKind::InvalidCandidateAddress
            );
        }
        let resolver: CandidateResolver = Arc::new(|_, _| {
            Ok(vec![
                "192.168.1.8:28450".parse().unwrap(),
                "192.168.1.9:28450".parse().unwrap(),
            ])
        });
        assert_eq!(
            resolve_strict_locator(&locator, deadline, resolver).unwrap(),
            "192.168.1.8:28450".parse().unwrap()
        );
        let resolver: CandidateResolver =
            Arc::new(|_, _| Ok(vec!["192.168.1.8:28450".parse().unwrap(); 9]));
        assert_eq!(
            resolve_strict_locator(&locator, deadline, resolver)
                .unwrap_err()
                .kind(),
            RemoteTransportErrorKind::TooManyResolvedAddresses
        );
        let resolver: CandidateResolver =
            Arc::new(|_, _| Ok(vec!["192.168.1.8:99".parse().unwrap()]));
        assert_eq!(
            resolve_strict_locator(&locator, deadline, resolver)
                .unwrap_err()
                .kind(),
            RemoteTransportErrorKind::InvalidCandidateAddress
        );
    }

    #[test]
    fn pinned_tls13_socket_transports_multiple_json_frames() {
        static EVENTS: std::sync::Mutex<Vec<RemoteTransportDiagnostic>> =
            std::sync::Mutex::new(Vec::new());
        install_transport_observer(|event| {
            let mut events = EVENTS.lock().expect("transport diagnostic events lock");
            if events.len() >= 4096 {
                events.remove(0);
            }
            events.push(event.clone());
        });
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let server_config =
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            server_config,
            RemoteTransportTimeouts::default(),
        )
        .expect("listener");
        let address = listener.local_addr().expect("local address");
        let server = thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok(Some(mut connection)) => {
                        for sequence in 1..=3 {
                            let request: Value = connection.receive().expect("server receive");
                            assert_eq!(request, json!({"ping": sequence}));
                            connection
                                .send(&json!({"pong": sequence}))
                                .expect("server send");
                        }
                        break;
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(2)),
                    Err(error) => panic!("server accept: {error:?}"),
                }
            }
        });
        let client =
            RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).expect("client");
        let mut connection = client
            .connect_candidates(&[format!("https://{address}")])
            .expect("connect");
        for sequence in 1..=3 {
            connection.send(&json!({"ping": sequence})).expect("send");
            let response: Value = connection.receive().expect("receive");
            assert_eq!(response, json!({"pong": sequence}));
        }
        server.join().expect("server thread");
        let invalid = client.connect_candidates(&[
            "https://user:must-not-leak@127.0.0.1:1/path?token=must-not-leak".into(),
        ]);
        assert!(invalid.is_err());
        let events = EVENTS.lock().expect("transport diagnostic events lock");
        assert!(events.iter().any(|event| event.stage == "client.candidate"
            && event.endpoint == Some(address)
            && event.error.is_none()));
        assert!(
            events
                .iter()
                .any(|event| event.stage == "host.tls_handshake" && event.error.is_none())
        );
        assert!(events.iter().any(|event| event.stage == "client.resolve"
            && event.error == Some(RemoteTransportErrorKind::InvalidCandidateAddress)));
        assert!(events.iter().all(|event| {
            event
                .target
                .as_ref()
                .is_none_or(|(host, _)| !host.contains("must-not-leak"))
        }));
    }

    #[test]
    fn round2_tls_receive_diagnostics_distinguish_idle_from_partial_without_changing_error_kind() {
        for partial in [false, true] {
            let identity = generate_tls_identity(SERVER_ID).unwrap();
            let pinned = PinnedServerCertificate::new(SERVER_ID, identity.certificate_der().to_vec(), identity.fingerprint().clone()).unwrap();
            let timeouts = RemoteTransportTimeouts::new(Duration::from_secs(1), Duration::from_secs(1), Duration::from_secs(1)).unwrap();
            let listener = RemoteTlsListener::bind("127.0.0.1:0".parse().unwrap(),
                build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der()).unwrap(), timeouts).unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let mut connection = loop {
                    match listener.accept().unwrap() {
                        Some(connection) => break connection,
                        None => thread::sleep(Duration::from_millis(2)),
                    }
                };
                if partial {
                    // One decrypted prefix byte starts assembly, but cannot be a frame.
                    connection.stream.begin_frame(FrameDirection::Write).unwrap();
                    connection.stream.write_all(&[0]).unwrap();
                    connection.stream.flush().unwrap();
                    connection.stream.end_frame();
                }
                thread::sleep(Duration::from_millis(300));
                let _ = connection.shutdown();
            });
            let mut connection = RemoteTlsClient::new(&pinned, timeouts).unwrap()
                .connect_candidates(&[format!("https://{address}")]).unwrap();
            let error = connection.receive_with_deadlines::<Value>(Duration::from_millis(100), Duration::from_millis(80)).unwrap_err();
            assert_eq!(error.kind(), RemoteFrameErrorKind::TimedOut);
            assert_eq!(error.receive_phase(), Some(if partial { RemoteFrameReceivePhase::Frame } else { RemoteFrameReceivePhase::Idle }));
            assert_eq!(connection.receive::<Value>().unwrap_err().kind(), RemoteFrameErrorKind::Io(io::ErrorKind::NotConnected));
            server.join().unwrap();
        }
    }

    #[test]
    fn receive_partial_frame_deadline_bounds_slow_drip_and_invalidates_connection() {
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let server_config =
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            server_config,
            RemoteTransportTimeouts::new(
                Duration::from_secs(1),
                Duration::from_secs(1),
                Duration::from_secs(1),
            )
            .expect("server timeouts"),
        )
        .expect("listener");
        let address = listener.local_addr().expect("local address");
        let server = thread::spawn(move || {
            let mut connection = loop {
                match listener.accept() {
                    Ok(Some(connection)) => break connection,
                    Ok(None) => thread::sleep(Duration::from_millis(2)),
                    Err(error) => panic!("server accept: {error:?}"),
                }
            };
            let mut frame = Vec::new();
            write_json_frame(&mut frame, &json!({"slow": "frame"})).expect("encode frame");
            let (first_fragment, remainder) = frame.split_at(FRAME_PREFIX_BYTES + 1);
            let RemoteTlsStream::Server(stream) = &mut connection.stream else {
                panic!("accepted connection must use a server stream");
            };

            stream
                .conn
                .writer()
                .write_all(first_fragment)
                .expect("buffer first plaintext fragment");
            let mut first_tls_fragment = Vec::new();
            while stream.conn.wants_write() {
                stream
                    .conn
                    .write_tls(&mut first_tls_fragment)
                    .expect("encode first TLS fragment");
            }
            stream
                .sock
                .socket
                .write_all(&first_tls_fragment)
                .expect("send first TLS fragment");

            stream
                .conn
                .writer()
                .write_all(remainder)
                .expect("buffer remaining plaintext");
            let mut remaining_tls = Vec::new();
            while stream.conn.wants_write() {
                stream
                    .conn
                    .write_tls(&mut remaining_tls)
                    .expect("encode remaining TLS fragment");
            }
            for byte in remaining_tls.iter().take(16) {
                thread::sleep(Duration::from_millis(20));
                if stream
                    .sock
                    .socket
                    .write_all(std::slice::from_ref(byte))
                    .is_err()
                {
                    break;
                }
            }
        });
        let client_timeouts = RemoteTransportTimeouts::new(
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .expect("client timeouts");
        let mut connection = RemoteTlsClient::new(&pinned, client_timeouts)
            .expect("client")
            .connect_candidates(&[format!("https://{address}")])
            .expect("connect");

        let started_at = Instant::now();
        let error = connection
            .receive_with_deadlines::<Value>(Duration::from_secs(1), Duration::from_millis(100))
            .expect_err("slow frame must reach its absolute deadline");
        assert_eq!(error.kind(), RemoteFrameErrorKind::TimedOut);
        assert!(started_at.elapsed() < Duration::from_secs(1));

        let retry_started_at = Instant::now();
        assert_eq!(
            connection
                .receive::<Value>()
                .expect_err("timed-out partial frame must poison the connection")
                .kind(),
            RemoteFrameErrorKind::Io(io::ErrorKind::NotConnected)
        );
        assert!(retry_started_at.elapsed() < Duration::from_millis(50));
        server.join().expect("server thread");
    }

    #[test]
    fn send_frame_deadline_bounds_backpressure_and_invalidates_connection() {
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let server_config =
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            server_config,
            RemoteTransportTimeouts::default(),
        )
        .expect("listener");
        let address = listener.local_addr().expect("local address");
        let release_server = Arc::new(AtomicBool::new(false));
        let server_release = release_server.clone();
        let server = thread::spawn(move || {
            let _connection = loop {
                match listener.accept() {
                    Ok(Some(connection)) => break connection,
                    Ok(None) => thread::sleep(Duration::from_millis(2)),
                    Err(error) => panic!("server accept: {error:?}"),
                }
            };
            while !server_release.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(2));
            }
        });
        let client_timeouts = RemoteTransportTimeouts::new(
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_millis(100),
        )
        .expect("client timeouts");
        let mut connection = RemoteTlsClient::new(&pinned, client_timeouts)
            .expect("client")
            .connect_candidates(&[format!("https://{address}")])
            .expect("connect");
        let payload = "x".repeat(REMOTE_CONTROL_MAX_FRAME_BYTES - 2);

        let mut timed_out = None;
        for _ in 0..256 {
            let started_at = Instant::now();
            if let Err(error) = connection.send(&payload) {
                timed_out = Some((error, started_at.elapsed()));
                break;
            }
        }
        release_server.store(true, Ordering::Release);
        let (error, elapsed) = timed_out.expect("an unread loopback peer must apply backpressure");
        assert_eq!(error.kind(), RemoteFrameErrorKind::TimedOut);
        assert!(elapsed < Duration::from_secs(1));

        let retry_started_at = Instant::now();
        assert_eq!(
            connection
                .send(&json!({"retry": true}))
                .expect_err("timed-out write must poison the connection")
                .kind(),
            RemoteFrameErrorKind::Io(io::ErrorKind::NotConnected)
        );
        assert!(retry_started_at.elapsed() < Duration::from_millis(50));
        server.join().expect("server thread");
    }

    #[test]
    fn two_loopback_listeners_serve_two_pinned_clients_without_port_crossover() {
        let personal_id = "11111111111111111111111111111111";
        let server_id = "22222222222222222222222222222222";
        let personal_tls = generate_tls_identity(personal_id).expect("personal TLS identity");
        let server_tls = generate_tls_identity(server_id).expect("server TLS identity");
        let personal_pin = PinnedServerCertificate::new(
            personal_id,
            personal_tls.certificate_der().to_vec(),
            personal_tls.fingerprint().clone(),
        )
        .expect("personal pin");
        let server_pin = PinnedServerCertificate::new(
            server_id,
            server_tls.certificate_der().to_vec(),
            server_tls.fingerprint().clone(),
        )
        .expect("server pin");
        let personal_listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            build_server_config(
                personal_tls.certificate_der(),
                personal_tls.private_key_pkcs8_der(),
            )
            .expect("personal server config"),
            RemoteTransportTimeouts::default(),
        )
        .expect("personal listener");
        let server_listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            build_server_config(
                server_tls.certificate_der(),
                server_tls.private_key_pkcs8_der(),
            )
            .expect("server config"),
            RemoteTransportTimeouts::default(),
        )
        .expect("server listener");
        let personal_address = personal_listener.local_addr().expect("personal address");
        let server_address = server_listener.local_addr().expect("server address");
        assert_ne!(personal_address.port(), server_address.port());

        let serve = |listener: RemoteTlsListener, service: &'static str| {
            thread::spawn(move || {
                loop {
                    match listener.accept() {
                        Ok(Some(mut connection)) => {
                            let request: Value = connection.receive().expect("receive request");
                            assert_eq!(request, json!({"service": service}));
                            connection
                                .send(&json!({"served_by": service}))
                                .expect("send response");
                            break;
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(2)),
                        Err(error) => panic!("{service} listener failed: {error:?}"),
                    }
                }
            })
        };
        let personal_server = serve(personal_listener, "personal_device");
        let circle_server = serve(server_listener, "server");

        let barrier = Arc::new(Barrier::new(2));
        let connect = |pin: PinnedServerCertificate,
                       address: SocketAddr,
                       service: &'static str,
                       barrier: Arc<Barrier>| {
            thread::spawn(move || {
                barrier.wait();
                let client =
                    RemoteTlsClient::new(&pin, RemoteTransportTimeouts::default()).expect("client");
                let mut connection = client
                    .connect_candidates(&[format!("https://{address}")])
                    .expect("connect correct listener");
                connection
                    .send(&json!({"service": service}))
                    .expect("send request");
                let response: Value = connection.receive().expect("receive response");
                assert_eq!(response, json!({"served_by": service}));
            })
        };
        let personal_client = connect(
            personal_pin,
            personal_address,
            "personal_device",
            barrier.clone(),
        );
        let server_client = connect(server_pin, server_address, "server", barrier);
        personal_client.join().expect("personal client");
        server_client.join().expect("server client");
        personal_server.join().expect("personal listener");
        circle_server.join().expect("server listener");
    }

    #[test]
    fn a_server_with_another_certificate_fails_the_pinned_handshake() {
        let actual = generate_tls_identity(SERVER_ID).expect("actual TLS identity");
        let expected = generate_tls_identity(SERVER_ID).expect("expected TLS identity");
        let server_config =
            build_server_config(actual.certificate_der(), actual.private_key_pkcs8_der())
                .expect("server config");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            expected.certificate_der().to_vec(),
            expected.fingerprint().clone(),
        )
        .expect("pin expected");
        let listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            server_config,
            RemoteTransportTimeouts::default(),
        )
        .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok(None) => thread::sleep(Duration::from_millis(2)),
                    Ok(Some(_)) => panic!("wrongly pinned client must not connect"),
                    Err(error) => {
                        assert!(matches!(
                            error.kind(),
                            RemoteTransportErrorKind::TlsHandshakeFailed
                                | RemoteTransportErrorKind::TlsHandshakeTimedOut
                        ));
                        break;
                    }
                }
            }
        });
        let client =
            RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).expect("client");
        let error = match client.connect_candidates(&[format!("https://{address}")]) {
            Ok(_) => panic!("certificate mismatch must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeFailed);
        server.join().expect("server thread");
    }

    #[test]
    fn malformed_pending_handshake_does_not_poison_the_listener() {
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let server_config =
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            server_config,
            RemoteTransportTimeouts::default(),
        )
        .expect("listener");
        let address = listener.local_addr().expect("address");

        let mut malformed = TcpStream::connect(address).expect("malformed TCP client");
        malformed
            .write_all(b"not a TLS client")
            .expect("write garbage");
        let pending = loop {
            match listener.accept_pending().expect("TCP accept") {
                Some(pending) => break pending,
                None => thread::sleep(Duration::from_millis(2)),
            }
        };
        let error = match pending.complete() {
            Ok(_) => panic!("garbage handshake must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeFailed);
        drop(malformed);

        let server = thread::spawn(move || {
            loop {
                match listener.accept_pending().expect("second TCP accept") {
                    Some(pending) => {
                        pending.complete().expect("valid TLS handshake");
                        break;
                    }
                    None => thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .expect("client")
            .connect_candidates(&[format!("https://{address}")])
            .expect("listener remains usable");
        server.join().expect("server thread");
    }

    #[test]
    fn pending_handshake_observes_listener_cancellation() {
        let identity = generate_tls_identity(SERVER_ID).expect("TLS identity");
        let server_config =
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config");
        let listener = RemoteTlsListener::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            server_config,
            RemoteTransportTimeouts::new(
                Duration::from_secs(1),
                Duration::from_secs(30),
                Duration::from_secs(1),
            )
            .expect("timeouts"),
        )
        .expect("listener");
        let address = listener.local_addr().expect("address");
        let _slow_client = TcpStream::connect(address).expect("slow TCP client");
        let pending = loop {
            match listener.accept_pending().expect("TCP accept") {
                Some(pending) => break pending,
                None => thread::sleep(Duration::from_millis(2)),
            }
        };
        let cancelled = AtomicBool::new(true);
        let started = Instant::now();
        let error = match pending.complete_with_cancellation(&cancelled) {
            Ok(_) => panic!("cancelled handshake must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), RemoteTransportErrorKind::OperationCancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn candidates_require_an_https_host_and_explicit_port() {
        for invalid in [
            "http://127.0.0.1:28451",
            "https://127.0.0.1",
            "https://host:0",
            "https://host:28451/path",
        ] {
            assert_eq!(
                parse_candidate(invalid)
                    .expect_err("invalid candidate")
                    .kind(),
                RemoteTransportErrorKind::InvalidCandidateAddress
            );
        }
    }
}
