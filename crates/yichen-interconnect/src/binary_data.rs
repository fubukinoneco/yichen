//! HTTPS/HTTP2 bounded binary ranges. Successful responses acknowledge bytes or
//! staging only, never a domain commit. Authentication and domain work are host
//! ports; no PG, paths, arbitrary URLs or task journals are owned here.
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use rustls::{ProtocolVersion, ServerConfig};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_rustls::TlsAcceptor;
use yichen_contracts::{
    AuthenticatedTransferContext, TransferDirection, TransferObjectRef, UnifiedTransferDescriptor,
    validate_transfer_sha256,
};

use crate::PinnedServerCertificate;

#[path = "binary_client_connection.rs"]
mod client_connection;
use client_connection::ConnectionOwner;
#[path = "binary_transport_observation.rs"]
mod transport_observation;
pub use transport_observation::{BinaryRangeTransportEvent, BinaryRangeTransportObserver};
use transport_observation::{ConnectionObservation, RangeTransportObservation, h2_error};

const PATH: &str = "/yichen-transfer/v1/chunk";
const TICKET: &str = "x-yichen-transfer-ticket";
const DIGEST: &str = "x-yichen-chunk-sha256";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryDataError {
    InvalidRequest,
    Unauthorized,
    Revoked,
    Conflict,
    Integrity,
    Limited,
    Timeout,
    TransportInterrupted,
    Tls,
    Protocol,
    Unavailable,
}
impl std::fmt::Display for BinaryDataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "binary transfer {self:?}")
    }
}
impl std::error::Error for BinaryDataError {}

#[derive(Clone, PartialEq, Eq)]
pub struct BinaryRangeRequest {
    pub transfer_id: String,
    pub object: TransferObjectRef,
    pub direction: TransferDirection,
    pub offset: u64,
    pub length: u32,
}

#[derive(Clone)]
pub struct AuthorizedBinaryTransfer {
    pub context: AuthenticatedTransferContext,
    pub descriptor: UnifiedTransferDescriptor,
    /// Host-owned opaque lookup binding, never a copy of the bearer ticket.
    pub ticket_binding: String,
    pub expires_at: std::time::SystemTime,
}

/// Local execution ownership only. This never qualifies a source or grant.
pub trait BinaryRangeActivity: Send + Sync + 'static {}
impl<T: Send + Sync + 'static> BinaryRangeActivity for T {}

/// Resolve the opaque short-lived ticket against current trusted session/device
/// authority. Header member/person/role claims are never accepted. Bind the
/// ticket to source, task, direction, object/version and current actor/device.
pub trait BinaryTransferAuthority: Send + Sync + 'static {
    /// App owners atomically register before any domain callback. Clones stay
    /// with callbacks that can outlive a canceled range future. App-less
    /// authorities retain the existing accepted-callback drain instead.
    fn begin_range(&self) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        Ok(None)
    }
    fn begin_task_range(&self, _request: &BinaryRangeRequest)
        -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        self.begin_range()
    }
    fn authorize(
        &self,
        ticket: &str,
        request: &BinaryRangeRequest,
    ) -> Result<AuthorizedBinaryTransfer, BinaryDataError>;
    /// Recheck the original ticket's expiry/revocation, source trust, current session/member and
    /// object permissions. Called again for every range and before staging/send.
    fn reauthorize(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError>;
    /// Created only after the original grant has passed full range binding.
    /// No observer is a permission or a replacement for callback ownership.
    fn transport_observer(&self, _grant: &AuthorizedBinaryTransfer, _request: &BinaryRangeRequest)
        -> Result<Option<Arc<dyn BinaryRangeTransportObserver>>, BinaryDataError> {
        Ok(None)
    }
}

/// Native-only result of re-reading this ticket's original appearance purpose
/// and current source admission. It has no wire/serde constructor.
pub struct NativePersonalAppearanceSourceGrant {
    binding: yichen_contracts::PersonalAppearanceTransferBinding,
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
}
impl NativePersonalAppearanceSourceGrant {
    pub fn capture_from_native_task(binding: yichen_contracts::PersonalAppearanceTransferBinding,
        context: AuthenticatedTransferContext, descriptor: UnifiedTransferDescriptor) -> Result<Self, BinaryDataError> {
        binding.validate_task(&descriptor, &context.actor).map_err(|_| BinaryDataError::Unauthorized)?;
        context.validate().map_err(|_| BinaryDataError::Unauthorized)?;
        if context.source_id != descriptor.identity.source_id { return Err(BinaryDataError::Unauthorized); }
        Ok(Self { binding, context, descriptor })
    }
}

pub trait PersonalAppearanceSourceAuthority: Send + Sync + 'static {
    /// Re-read the original journal purpose and native session/source. Never
    /// build this result by deserializing request metadata or a role label.
    fn authorize_personal_source(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest)
        -> Result<NativePersonalAppearanceSourceGrant, BinaryDataError>;
}

#[derive(Clone)]
struct PersonalAppearanceSourceScope {
    host: yichen_contracts::PdiHostSourceRefV1,
    authority: Arc<dyn PersonalAppearanceSourceAuthority>,
}

/// Captured from the native canonical task and its currently authenticated
/// Personal source, never from a JSON object or a role label.
pub struct NativePersonalConversationMediaSourceGrant {
    host: yichen_contracts::PdiHostSourceRefV1,
    source: yichen_contracts::PdiSoftwareSourceRefV1,
    binding: yichen_contracts::ConversationMediaTransferBindingV1,
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
}
impl NativePersonalConversationMediaSourceGrant {
    pub fn capture_from_native_task(host: yichen_contracts::PdiHostSourceRefV1,
        source: yichen_contracts::PdiSoftwareSourceRefV1,
        binding: yichen_contracts::ConversationMediaTransferBindingV1,
        context: AuthenticatedTransferContext, descriptor: UnifiedTransferDescriptor) -> Result<Self, BinaryDataError> {
        host.validate().map_err(|_| BinaryDataError::Unauthorized)?;
        source.validate().map_err(|_| BinaryDataError::Unauthorized)?;
        binding.validate_task(&descriptor, &context.actor).map_err(|_| BinaryDataError::Unauthorized)?;
        context.validate().map_err(|_| BinaryDataError::Unauthorized)?;
        let namespace = binding.source_namespace_for_binding(&host, &source)
            .map_err(|_| BinaryDataError::Unauthorized)?;
        if context.source_id != namespace || descriptor.identity.source_id != namespace
            || !matches!(&context.actor, yichen_contracts::TransferActor::TrustedDevice {owner_id,device_id}
                if owner_id==&source.person_id && device_id==&source.device_id) {
            return Err(BinaryDataError::Unauthorized);
        }
        Ok(Self {host,source,binding,context,descriptor})
    }
}

pub trait ConversationMediaSourceAuthority: Send + Sync + 'static {
    fn authorize_conversation_media_source(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest)
        -> Result<NativePersonalConversationMediaSourceGrant, BinaryDataError>;
}

#[derive(Clone)]
struct ConversationMediaSourceScope {
    host: yichen_contracts::PdiHostSourceRefV1,
    authority: Arc<dyn ConversationMediaSourceAuthority>,
}

/// Callbacks run on Tokio's blocking pool, never on a reactor. Keep domain
/// operations bounded. stage_chunk must be idempotent for identical bytes and
/// reauthorize under its own effect lock; it cannot publish the final object.
pub trait BinaryTransferDomain: Send + Sync + 'static {
    fn read_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<Vec<u8>, BinaryDataError>;
    fn stage_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
        bytes: &[u8],
        sha256: &str,
        authority: &dyn BinaryTransferAuthority,
    ) -> Result<(), BinaryDataError>;
    /// Transport observation only, after the range was handed to H2. This is
    /// neither receiver coverage nor a physical-save acknowledgement.
    fn observe_sent(
        &self,
        _grant: &AuthorizedBinaryTransfer,
        _request: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct BinaryDataLimits {
    pub max_connections: usize,
    pub max_streams_per_connection: u32,
    pub max_active_ranges: usize,
    pub max_chunk_bytes: u32,
    pub max_header_bytes: u32,
    pub max_requests_per_connection: u32,
    pub handshake_timeout: Duration,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub connection_lifetime: Duration,
}
impl Default for BinaryDataLimits {
    fn default() -> Self {
        Self {
            max_connections: 8,
            max_streams_per_connection: 4,
            max_active_ranges: 8,
            max_chunk_bytes: 1_048_576,
            max_header_bytes: 8192,
            max_requests_per_connection: 64,
            handshake_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(5),
            connection_lifetime: Duration::from_secs(30),
        }
    }
}
impl BinaryDataLimits {
    fn validate(self) -> Result<(), BinaryDataError> {
        if self.max_connections == 0
            || self.max_connections > 64
            || self.max_streams_per_connection == 0
            || self.max_streams_per_connection > 32
            || self.max_active_ranges == 0
            || self.max_active_ranges > 256
            || self.max_chunk_bytes == 0
            || self.max_chunk_bytes > 1_048_576
            || self.max_header_bytes < 1024
            || self.max_header_bytes > 16_384
            || self.max_requests_per_connection == 0
            || [
                self.handshake_timeout,
                self.request_timeout,
                self.idle_timeout,
                self.connection_lifetime,
            ]
            .iter()
            .any(Duration::is_zero)
        {
            return Err(BinaryDataError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct BinaryDataServer {
    source_id: String,
    personal_source_scope: Option<PersonalAppearanceSourceScope>,
    conversation_media_source_scope: Option<ConversationMediaSourceScope>,
    server_name: String,
    tls: Arc<ServerConfig>,
    authority: Option<Arc<dyn BinaryTransferAuthority>>,
    domain: Option<Arc<dyn BinaryTransferDomain>>,
    limits: BinaryDataLimits,
    connections: Arc<Semaphore>,
    ranges: Arc<Semaphore>,
    blocking_callbacks: Arc<Semaphore>,
    established_connections: Arc<AtomicU64>,
    accepted_callbacks: Option<Arc<AcceptedCallbackLifetime>>,
}

#[derive(Default)]
struct AcceptedCallbackLifetime {
    active: AtomicUsize,
    wake: Notify,
}

impl AcceptedCallbackLifetime {
    async fn drain(&self) {
        while self.active.load(Ordering::Acquire) != 0 {
            self.wake.notified().await;
        }
    }
}

struct AcceptedCallbackGuard(Arc<AcceptedCallbackLifetime>);
impl Drop for AcceptedCallbackGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
        self.0.wake.notify_one();
    }
}
impl BinaryDataServer {
    pub fn new(
        source_id: String,
        server_name: String,
        tls: Arc<ServerConfig>,
        authority: Option<Arc<dyn BinaryTransferAuthority>>,
        domain: Option<Arc<dyn BinaryTransferDomain>>,
        limits: BinaryDataLimits,
    ) -> Result<Self, BinaryDataError> {
        limits.validate()?;
        if source_id.is_empty()
            || source_id.len() > 128
            || server_name.is_empty()
            || server_name.len() > 253
            || !(tls.alpn_protocols == [b"h2".to_vec()]
                || tls.alpn_protocols == [crate::tls::ALPN_PROTOCOL.to_vec(), b"h2".to_vec()])
            || tls.max_early_data_size != 0
        {
            return Err(BinaryDataError::InvalidRequest);
        }
        Ok(Self {
            source_id,
            personal_source_scope: None,
            conversation_media_source_scope: None,
            server_name,
            tls,
            authority,
            domain,
            limits,
            connections: Arc::new(Semaphore::new(limits.max_connections)),
            ranges: Arc::new(Semaphore::new(limits.max_active_ranges)),
            blocking_callbacks: Arc::new(Semaphore::new(limits.max_active_ranges)),
            established_connections: Arc::new(AtomicU64::new(0)),
            accepted_callbacks: None,
        })
    }

    pub fn new_personal_appearance<A>(host: yichen_contracts::PdiHostSourceRefV1,
        server_name: String, tls: Arc<ServerConfig>, authority: Arc<A>,
        domain: Option<Arc<dyn BinaryTransferDomain>>, limits: BinaryDataLimits) -> Result<Self, BinaryDataError>
        where A: BinaryTransferAuthority + PersonalAppearanceSourceAuthority {
        host.validate().map_err(|_| BinaryDataError::InvalidRequest)?;
        let bytes = serde_json::to_vec(&("personal-appearance-listener.v1", &host))
            .map_err(|_| BinaryDataError::InvalidRequest)?;
        let listener_id = format!("personal-host-{}", digest(&bytes));
        let mut server = Self::new(listener_id, server_name, tls, Some(authority.clone()), domain, limits)?;
        server.personal_source_scope = Some(PersonalAppearanceSourceScope { host, authority });
        Ok(server)
    }

    /// Adds one domain to the original mixed-ALPN listener, not another server.
    pub fn with_personal_conversation_media(mut self, host: yichen_contracts::PdiHostSourceRefV1,
        authority: Arc<dyn ConversationMediaSourceAuthority>) -> Result<Self, BinaryDataError> {
        host.validate().map_err(|_| BinaryDataError::InvalidRequest)?;
        if !self.personal_source_scope.as_ref().is_some_and(|scope| scope.host == host) {
            return Err(BinaryDataError::InvalidRequest);
        }
        self.conversation_media_source_scope = Some(ConversationMediaSourceScope {host,authority});
        Ok(self)
    }

    #[must_use]
    pub fn established_connections(&self) -> u64 {
        self.established_connections.load(Ordering::Acquire)
    }

    /// Runs on the original listener's worker after standard ALPN negotiation.
    /// No socket bind, detached connection task, or new TLS session is created.
    /// The caller retains its global admission and shutdown socket for this
    /// whole await, including already-running blocking domain callbacks.
    pub async fn serve_accepted(
        &self,
        tls: tokio_rustls::server::TlsStream<TcpStream>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(), BinaryDataError> {
        let _permit = Arc::clone(&self.connections)
            .try_acquire_owned()
            .map_err(|_| BinaryDataError::Limited)?;
        let mut connection = self.clone();
        let lifetime = Arc::new(AcceptedCallbackLifetime::default());
        connection.accepted_callbacks = Some(Arc::clone(&lifetime));
        let result = connection.serve_h2(tls, Some(cancelled)).await;
        lifetime.drain().await;
        result
    }

    /// Caller owns bind/publication. Tests pass 127.0.0.1:0 listeners. Shutdown
    /// drops the listener and aborts bounded network tasks, not domain commits.
    pub async fn serve(
        self,
        listener: TcpListener,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), BinaryDataError> {
        let mut tasks = JoinSet::new();
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                changed = shutdown.changed() => { if changed.is_err() || *shutdown.borrow() { break; } },
                joined = tasks.join_next(), if !tasks.is_empty() => { let _ = joined; },
                accepted = listener.accept() => {
                    let (socket, _) = accepted.map_err(|_| BinaryDataError::Unavailable)?;
                    let Ok(permit) = Arc::clone(&self.connections).try_acquire_owned() else { drop(socket); continue; };
                    let server = self.clone();
                    tasks.spawn(async move {
                        let _permit = permit;
                        let _ = timeout(server.limits.connection_lifetime, server.serve_connection(socket)).await;
                    });
                }
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }

    async fn serve_connection(&self, socket: TcpStream) -> Result<(), BinaryDataError> {
        socket
            .set_nodelay(true)
            .map_err(|_| BinaryDataError::Unavailable)?;
        let tls = timeout(
            self.limits.handshake_timeout,
            TlsAcceptor::from(Arc::clone(&self.tls)).accept(socket),
        )
        .await
        .map_err(|_| BinaryDataError::Timeout)?
        .map_err(|_| BinaryDataError::Tls)?;
        self.serve_h2(tls, None).await
    }

    async fn serve_h2(
        &self,
        tls: tokio_rustls::server::TlsStream<TcpStream>,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> Result<(), BinaryDataError> {
        if tls.get_ref().1.alpn_protocol() != Some(b"h2")
            || tls.get_ref().1.protocol_version() != Some(ProtocolVersion::TLSv1_3)
        {
            return Err(BinaryDataError::Tls);
        }
        let mut builder = h2::server::Builder::new();
        builder
            .max_concurrent_streams(self.limits.max_streams_per_connection)
            .max_frame_size(16_384)
            .initial_window_size(65_536)
            .initial_connection_window_size(131_072)
            .max_header_list_size(self.limits.max_header_bytes)
            .header_table_size(4096)
            .max_send_buffer_size(65_536)
            .max_concurrent_reset_streams(32)
            .max_pending_accept_reset_streams(16)
            .max_local_error_reset_streams(Some(64));
        let mut connection = timeout(
            self.limits.handshake_timeout,
            builder.handshake::<_, Bytes>(tls),
        )
        .await
        .map_err(|_| BinaryDataError::Timeout)?
        .map_err(|_| BinaryDataError::Protocol)?;
        self.established_connections.fetch_add(1, Ordering::AcqRel);
        let mut requests = 0;
        let mut tasks = JoinSet::new();
        let mut idle_deadline = Instant::now() + self.limits.idle_timeout;
        let lifetime_deadline = Instant::now() + self.limits.connection_lifetime;
        let mut connection_error = None;
        let observations = ConnectionObservation::new(cancelled.clone());
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(lifetime_deadline), if cancelled.is_some() => break,
                _ = tokio::time::sleep(Duration::from_millis(20)), if cancelled.is_some() => {
                    if cancelled.as_ref().is_some_and(|stop| stop.load(Ordering::Acquire)) { break; }
                },
                _ = tokio::time::sleep_until(idle_deadline), if tasks.is_empty() => break,
                joined = tasks.join_next(), if !tasks.is_empty() => { let _ = joined; idle_deadline = Instant::now() + self.limits.idle_timeout; },
                accepted = connection.accept() => {
                    let Some(accepted) = accepted else {
                        observations.lost(std::time::SystemTime::now());
                        break;
                    };
                    let (request, mut response) = match accepted {
                        Ok(value) => value,
                        Err(error) => {
                            if error.is_io() { observations.lost(std::time::SystemTime::now()); }
                            connection_error = Some(h2_error(error)); break;
                        }
                    };
                    requests += 1;
                    if requests > self.limits.max_requests_per_connection { connection.graceful_shutdown(); reject(&mut response, StatusCode::TOO_MANY_REQUESTS); continue; }
                    let Ok(permit) = Arc::clone(&self.ranges).try_acquire_owned() else { reject(&mut response, StatusCode::TOO_MANY_REQUESTS); continue; };
                    let server = self.clone();
                    let observation = observations.range();
                    tasks.spawn(async move {
                        let _permit = permit;
                        let deadline = Instant::now() + server.limits.request_timeout;
                        // On timeout dropping the response/stream resets it. No retry or publication occurs here.
                        let result = timeout_at(deadline, server.handle_range(request, response, &observation)).await;
                        if result.is_err() { observation.deadline(); }
                        observation.settled();
                    });
                }
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        connection_error.map_or(Ok(()), Err)
    }

    async fn handle_range(
        &self,
        request: Request<h2::RecvStream>,
        mut respond: h2::server::SendResponse<Bytes>,
        observation: &RangeTransportObservation,
    ) -> Result<(), BinaryDataError> {
        // Fail closed before parsing object/task details or touching the domain.
        let (Some(authority), Some(domain)) = (&self.authority, &self.domain) else {
            reject(&mut respond, StatusCode::FORBIDDEN);
            return Err(BinaryDataError::Unauthorized);
        };
        let ticket = match singleton(request.headers(), TICKET) {
            Ok(ticket) if !ticket.is_empty() && ticket.len() <= 2048 => ticket.to_owned(),
            _ => {
                reject(&mut respond, StatusCode::FORBIDDEN);
                return Err(BinaryDataError::Unauthorized);
            }
        };
        let range = match parse_range(&request, self.limits, &self.server_name) {
            Ok(range) => range,
            Err(error) => {
                reject(&mut respond, StatusCode::BAD_REQUEST);
                return Err(error);
            }
        };
        let expected_digest = if range.direction == TransferDirection::Upload {
            let digest = singleton(request.headers(), DIGEST)?.to_owned();
            validate_transfer_sha256(&digest).map_err(|_| BinaryDataError::InvalidRequest)?;
            Some(digest)
        } else {
            if !request.body().is_end_stream() {
                reject(&mut respond, StatusCode::BAD_REQUEST);
                return Err(BinaryDataError::InvalidRequest);
            }
            None
        };
        let a = Arc::clone(authority);
        let r = range.clone();
        let source_id = self.source_id.clone();
        let personal_source_scope = self.personal_source_scope.clone();
        let conversation_media_source_scope = self.conversation_media_source_scope.clone();
        let (grant, activity, observer) = match self
            .blocking(move || {
                let activity = a.begin_task_range(&r)?;
                let grant = a.authorize(&ticket, &r)?;
                if r.object.domain == "conversation.media" && personal_source_scope.is_some() {
                    let scope = conversation_media_source_scope.as_ref().ok_or(BinaryDataError::Unauthorized)?;
                    validate_personal_conversation_media_grant(&grant, &r, scope)?;
                } else if let Some(scope) = &personal_source_scope {
                    validate_personal_appearance_grant(&grant, &r, scope)?;
                } else {
                    validate_grant(&grant, &r, &source_id)?;
                }
                let observer = a.transport_observer(&grant, &r)?;
                Ok((grant, activity, observer))
            })
            .await?
        {
            Ok(admitted) => admitted,
            Err(error) => {
                reject(&mut respond, status(error));
                return Err(error);
            }
        };
        observation.attach(observer, activity.clone());
        let result = if range.direction == TransferDirection::Download {
            let a = Arc::clone(authority);
            let d = Arc::clone(domain);
            let g = grant.clone();
            let r = range.clone();
            let activity = activity.clone();
            self.blocking(move || {
                let _activity = activity;
                ensure_grant_alive(&g)?;
                a.reauthorize(&g, &r)?;
                let bytes = d.read_chunk(&g, &r)?;
                if bytes.len() != r.length as usize {
                    return Err(BinaryDataError::Integrity);
                }
                let digest = digest(&bytes);
                ensure_grant_alive(&g)?;
                a.reauthorize(&g, &r)?;
                Ok((bytes, digest))
            })
            .await?
        } else {
            let expected_digest = expected_digest.ok_or(BinaryDataError::InvalidRequest)?;
            observation.waiting_network(true);
            let bytes = observation.network_result(receive_bytes(request.into_body(), range.length as usize).await)?;
            let a = Arc::clone(authority);
            let d = Arc::clone(domain);
            let g = grant.clone();
            let r = range.clone();
            let activity = activity.clone();
            self.blocking(move || {
                let _activity = activity;
                let actual = digest(&bytes);
                if actual != expected_digest {
                    return Err(BinaryDataError::Integrity);
                }
                ensure_grant_alive(&g)?;
                a.reauthorize(&g, &r)?;
                d.stage_chunk(&g, &r, &bytes, &actual, &*a)?;
                Ok((Vec::new(), actual))
            })
            .await?
        };
        match result {
            Ok((bytes, digest)) => {
                let download = range.direction == TransferDirection::Download;
                let mut response = Response::builder()
                    .status(if download {
                        StatusCode::PARTIAL_CONTENT
                    } else {
                        StatusCode::NO_CONTENT
                    })
                    .header("content-type", "application/octet-stream")
                    .header("content-length", bytes.len().to_string())
                    .header("cache-control", "no-store")
                    .header(DIGEST, digest);
                if download {
                    response = response.header(
                        "content-range",
                        format!(
                            "bytes {}-{}/{}",
                            range.offset,
                            range.offset + u64::from(range.length) - 1,
                            grant.descriptor.total_bytes
                        ),
                    );
                }
                let response = response.body(()).map_err(|_| BinaryDataError::Protocol)?;
                let mut stream = observation.network_result(respond
                    .send_response(response, !download)
                    .map_err(h2_error))?;
                if download {
                    observation.waiting_network(true);
                    observation.network_result(send_bytes(&mut stream, Bytes::from(bytes)).await)?;
                    observation.network_complete();
                    let domain =
                        Arc::clone(self.domain.as_ref().ok_or(BinaryDataError::Unavailable)?);
                    let grant = grant.clone();
                    let range = range.clone();
                    let activity = activity.clone();
                    self.blocking(move || {
                        let _activity = activity;
                        domain.observe_sent(&grant, &range)
                    })
                    .await??;
                }
                Ok(())
            }
            Err(error) => {
                reject(&mut respond, status(error));
                Err(error)
            }
        }
    }

    async fn blocking<T: Send + 'static>(
        &self,
        callback: impl FnOnce() -> Result<T, BinaryDataError> + Send + 'static,
    ) -> Result<Result<T, BinaryDataError>, BinaryDataError> {
        let permit = Arc::clone(&self.blocking_callbacks)
            .try_acquire_owned()
            .map_err(|_| BinaryDataError::Limited)?;
        let lifetime = self.accepted_callbacks.as_ref().map(|lifetime| {
            lifetime.active.fetch_add(1, Ordering::AcqRel);
            AcceptedCallbackGuard(Arc::clone(lifetime))
        });
        // Retain admission inside the callback: an async deadline cannot cancel
        // a running blocking operation or free its resource budget prematurely.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _lifetime = lifetime;
            callback()
        })
        .await
        .map_err(|_| BinaryDataError::Unavailable)
    }
}

fn validate_grant(
    grant: &AuthorizedBinaryTransfer,
    range: &BinaryRangeRequest,
    source: &str,
) -> Result<(), BinaryDataError> {
    ensure_grant_alive(grant)?;
    grant
        .context
        .validate()
        .map_err(|_| BinaryDataError::Unauthorized)?;
    grant
        .descriptor
        .validate()
        .map_err(|_| BinaryDataError::Unauthorized)?;
    let object = if range.direction == TransferDirection::Download {
        &grant.descriptor.source
    } else {
        &grant.descriptor.sink
    };
    if grant.context.source_id != source
        || grant.descriptor.identity.source_id != source
        || grant.descriptor.identity.transfer_id != range.transfer_id
        || object != &range.object
        || grant.descriptor.direction != range.direction
        || grant.descriptor.chunk_length(range.offset).ok() != Some(range.length)
    {
        return Err(BinaryDataError::Unauthorized);
    }
    Ok(())
}

fn validate_personal_appearance_grant(grant: &AuthorizedBinaryTransfer, range: &BinaryRangeRequest,
    scope: &PersonalAppearanceSourceScope) -> Result<(), BinaryDataError> {
    let captured = scope.authority.authorize_personal_source(grant, range)?;
    if captured.binding.host_source_ref != scope.host || captured.context != grant.context
        || captured.descriptor != grant.descriptor {
        return Err(BinaryDataError::Unauthorized);
    }
    captured.binding.validate_task(&grant.descriptor, &grant.context.actor)
        .map_err(|_| BinaryDataError::Unauthorized)?;
    let exact_source = captured.binding.source_id().map_err(|_| BinaryDataError::Unauthorized)?;
    validate_grant(grant, range, &exact_source)
}

fn validate_personal_conversation_media_grant(grant: &AuthorizedBinaryTransfer, range: &BinaryRangeRequest,
    scope: &ConversationMediaSourceScope) -> Result<(), BinaryDataError> {
    let captured = scope.authority.authorize_conversation_media_source(grant,range)?;
    if captured.host != scope.host || captured.context != grant.context || captured.descriptor != grant.descriptor {
        return Err(BinaryDataError::Unauthorized);
    }
    captured.binding.validate_task(&grant.descriptor,&grant.context.actor).map_err(|_| BinaryDataError::Unauthorized)?;
    let source = captured.binding.source_namespace_for_binding(&captured.host,&captured.source)
        .map_err(|_| BinaryDataError::Unauthorized)?;
    validate_grant(grant,range,&source)
}

fn ensure_grant_alive(grant: &AuthorizedBinaryTransfer) -> Result<(), BinaryDataError> {
    if grant.ticket_binding.is_empty()
        || grant.ticket_binding.len() > 128
        || std::time::SystemTime::now() >= grant.expires_at
    {
        return Err(BinaryDataError::Unauthorized);
    }
    Ok(())
}

fn singleton<'a>(headers: &'a http::HeaderMap, name: &str) -> Result<&'a str, BinaryDataError> {
    let mut all = headers.get_all(name).iter();
    let value = all.next().ok_or(BinaryDataError::InvalidRequest)?;
    if all.next().is_some() {
        return Err(BinaryDataError::InvalidRequest);
    }
    value.to_str().map_err(|_| BinaryDataError::InvalidRequest)
}
fn parse_range(
    request: &Request<h2::RecvStream>,
    limits: BinaryDataLimits,
    server_name: &str,
) -> Result<BinaryRangeRequest, BinaryDataError> {
    if request.uri().scheme_str() != Some("https")
        || request.uri().host() != Some(server_name)
        || request.uri().path() != PATH
        || request.uri().query().is_some()
        || request.headers().contains_key("content-encoding")
        || request
            .headers()
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len() + 32)
            .sum::<usize>()
            > limits.max_header_bytes as usize
    {
        return Err(BinaryDataError::InvalidRequest);
    }
    let direction = match *request.method() {
        Method::GET => TransferDirection::Download,
        Method::PUT => TransferDirection::Upload,
        _ => return Err(BinaryDataError::InvalidRequest),
    };
    let length: u32 = singleton(request.headers(), "x-yichen-length")?
        .parse()
        .map_err(|_| BinaryDataError::InvalidRequest)?;
    let offset: u64 = singleton(request.headers(), "x-yichen-offset")?
        .parse()
        .map_err(|_| BinaryDataError::InvalidRequest)?;
    if length == 0
        || length > limits.max_chunk_bytes
        || offset.checked_add(u64::from(length)).is_none()
    {
        return Err(BinaryDataError::InvalidRequest);
    }
    let object = TransferObjectRef {
        domain: singleton(request.headers(), "x-yichen-domain")?.into(),
        object_id: singleton(request.headers(), "x-yichen-object")?.into(),
        version: singleton(request.headers(), "x-yichen-version")?.into(),
        binding_generation: singleton(request.headers(), "x-yichen-binding-generation")?
            .parse()
            .map_err(|_| BinaryDataError::InvalidRequest)?,
    };
    object
        .validate()
        .map_err(|_| BinaryDataError::InvalidRequest)?;
    let transfer_id = singleton(request.headers(), "x-yichen-transfer")?.to_owned();
    if transfer_id.is_empty()
        || transfer_id.len() > 128
        || !transfer_id.is_ascii()
        || transfer_id.chars().any(char::is_whitespace)
    {
        return Err(BinaryDataError::InvalidRequest);
    }
    let content_length: u64 = singleton(request.headers(), "content-length")?
        .parse()
        .map_err(|_| BinaryDataError::InvalidRequest)?;
    if content_length
        != if direction == TransferDirection::Upload {
            u64::from(length)
        } else {
            0
        }
    {
        return Err(BinaryDataError::InvalidRequest);
    }
    if direction == TransferDirection::Upload
        && singleton(request.headers(), "content-type")? != "application/octet-stream"
    {
        return Err(BinaryDataError::InvalidRequest);
    }
    Ok(BinaryRangeRequest {
        transfer_id,
        object,
        direction,
        offset,
        length,
    })
}

fn status(error: BinaryDataError) -> StatusCode {
    match error {
        BinaryDataError::Unauthorized | BinaryDataError::Revoked => StatusCode::FORBIDDEN,
        BinaryDataError::Conflict => StatusCode::CONFLICT,
        BinaryDataError::Limited => StatusCode::TOO_MANY_REQUESTS,
        BinaryDataError::InvalidRequest | BinaryDataError::Integrity => StatusCode::BAD_REQUEST,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}
fn reject(response: &mut h2::server::SendResponse<Bytes>, status: StatusCode) {
    if let Ok(message) = Response::builder()
        .status(status)
        .header("content-length", "0")
        .header("cache-control", "no-store")
        .body(())
    {
        let _ = response.send_response(message, true);
    }
}
async fn receive_bytes(
    mut body: h2::RecvStream,
    expected: usize,
) -> Result<Vec<u8>, BinaryDataError> {
    let mut bytes = Vec::with_capacity(expected);
    while let Some(frame) = body.data().await {
        let frame = frame.map_err(h2_error)?;
        if bytes
            .len()
            .checked_add(frame.len())
            .is_none_or(|length| length > expected)
        {
            return Err(BinaryDataError::Integrity);
        }
        bytes.extend_from_slice(&frame);
        body.flow_control()
            .release_capacity(frame.len())
            .map_err(h2_error)?;
    }
    if bytes.len() != expected
        || body
            .trailers()
            .await
            .map_err(h2_error)?
            .is_some()
    {
        return Err(BinaryDataError::Integrity);
    }
    Ok(bytes)
}
async fn send_bytes(
    stream: &mut h2::SendStream<Bytes>,
    mut bytes: Bytes,
) -> Result<(), BinaryDataError> {
    while !bytes.is_empty() {
        stream.reserve_capacity(bytes.len().min(16_384));
        let capacity = std::future::poll_fn(|cx| stream.poll_capacity(cx))
            .await
            .ok_or(BinaryDataError::Protocol)?
            .map_err(h2_error)?;
        if capacity == 0 {
            continue;
        }
        let chunk = bytes.split_to(capacity.min(bytes.len()).min(16_384));
        stream
            .send_data(chunk, bytes.is_empty())
            .map_err(h2_error)?;
    }
    Ok(())
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub struct BinaryChunkResponse {
    pub bytes: Vec<u8>,
    pub sha256: String,
}
struct ClientInner {
    connection: Arc<ConnectionOwner>,
    origin: String,
    limits: BinaryDataLimits,
    permits: Semaphore,
}
#[derive(Clone)]
pub struct BinaryDataClient {
    inner: Arc<ClientInner>,
}
impl BinaryDataClient {
    /// Endpoint is resolved from the trusted publication, not a caller URL.
    pub async fn connect(
        endpoint: SocketAddr,
        pinned: &PinnedServerCertificate,
        limits: BinaryDataLimits,
    ) -> Result<Self, BinaryDataError> {
        limits.validate()?;
        let connection = ConnectionOwner::connect(endpoint, pinned, limits).await?;
        Ok(Self {
            inner: Arc::new(ClientInner {
                connection,
                origin: format!("https://{}:{}", pinned.server_name(), endpoint.port()),
                limits,
                permits: Semaphore::new(limits.max_streams_per_connection as usize),
            }),
        })
    }

    /// Clones must release their request ownership first. A deadline or canceled
    /// close retains the original pump for another bounded drain on this client.
    pub async fn close_until(&mut self, deadline: Instant) -> Result<(), BinaryDataError> {
        let inner = Arc::get_mut(&mut self.inner).ok_or(BinaryDataError::Limited)?;
        inner.connection.close_until(deadline).await
    }

    pub async fn download(
        &self,
        ticket: &str,
        range: &BinaryRangeRequest,
    ) -> Result<BinaryChunkResponse, BinaryDataError> {
        if range.direction != TransferDirection::Download {
            return Err(BinaryDataError::InvalidRequest);
        }
        self.request(ticket, range, None).await
    }
    /// Returns staging SHA only. A 204 cannot mark a transfer Completed.
    pub async fn upload(
        &self,
        ticket: &str,
        range: &BinaryRangeRequest,
        bytes: &[u8],
        sha256: &str,
    ) -> Result<String, BinaryDataError> {
        if range.length > self.inner.limits.max_chunk_bytes {
            return Err(BinaryDataError::InvalidRequest);
        }
        if range.direction != TransferDirection::Upload
            || bytes.len() != range.length as usize
            || digest(bytes) != sha256
        {
            return Err(BinaryDataError::Integrity);
        }
        self.request(ticket, range, Some((bytes, sha256)))
            .await
            .map(|response| response.sha256)
    }
    async fn request(
        &self,
        ticket: &str,
        range: &BinaryRangeRequest,
        upload: Option<(&[u8], &str)>,
    ) -> Result<BinaryChunkResponse, BinaryDataError> {
        if range.length == 0
            || range.length > self.inner.limits.max_chunk_bytes
            || ticket.len() > 2048
            || range.offset.checked_add(u64::from(range.length)).is_none()
            || range.transfer_id.is_empty()
            || range.transfer_id.len() > 128
            || !range.transfer_id.is_ascii()
            || range.transfer_id.chars().any(char::is_whitespace)
        {
            return Err(BinaryDataError::InvalidRequest);
        }
        range
            .object
            .validate()
            .map_err(|_| BinaryDataError::InvalidRequest)?;
        let _permit = self
            .inner
            .permits
            .try_acquire()
            .map_err(|_| BinaryDataError::Limited)?;
        let deadline = Instant::now() + self.inner.limits.request_timeout;
        let waiting_network = AtomicBool::new(false);
        timeout_at(deadline, async {
            let mut request = Request::builder()
                .method(if upload.is_some() {
                    Method::PUT
                } else {
                    Method::GET
                })
                .uri(format!("{}{PATH}", self.inner.origin))
                .header("x-yichen-transfer", &range.transfer_id)
                .header("x-yichen-domain", &range.object.domain)
                .header("x-yichen-object", &range.object.object_id)
                .header("x-yichen-version", &range.object.version)
                .header(
                    "x-yichen-binding-generation",
                    range.object.binding_generation.to_string(),
                )
                .header("x-yichen-offset", range.offset.to_string())
                .header("x-yichen-length", range.length.to_string())
                .header(
                    "content-length",
                    upload.map_or(0, |(bytes, _)| bytes.len()).to_string(),
                );
            if let Some((_, digest)) = upload {
                request = request
                    .header("content-type", "application/octet-stream")
                    .header(DIGEST, digest);
            }
            let mut request = request
                .body(())
                .map_err(|_| BinaryDataError::InvalidRequest)?;
            if !ticket.is_empty() {
                let mut value = http::HeaderValue::from_str(ticket)
                    .map_err(|_| BinaryDataError::InvalidRequest)?;
                value.set_sensitive(true);
                request.headers_mut().insert(TICKET, value);
            }
            let (lease, mut sender) = {
                let mut rebuilt = false;
                loop {
                    let lease = self.inner.connection.checkout(deadline).await?;
                    let ready = timeout_at(lease.deadline, lease.sender.clone().ready())
                        .await
                        .map_err(|_| BinaryDataError::Timeout)?;
                    match ready {
                        Ok(sender) => break (lease, sender),
                        Err(error) => {
                            // No stream has been sent. Retire only this captured
                            // connection and rebuild once, without replaying IO.
                            lease.refuse_before_send();
                            drop(lease);
                            if rebuilt {
                                return Err(h2_error(error));
                            }
                            rebuilt = true;
                        }
                    }
                }
            };
            timeout_at(lease.deadline, async {
                if Instant::now() >= lease.deadline {
                    return Err(BinaryDataError::Timeout);
                }
                // From send_request onward every error belongs to the original
                // range. Its canonical owner decides recovery; transport never replays it.
                let (response, mut stream) = sender
                    .send_request(request, upload.is_none())
                    .map_err(h2_error)?;
                waiting_network.store(true, Ordering::Release);
                if let Some((bytes, _)) = upload {
                    send_bytes(&mut stream, Bytes::copy_from_slice(bytes)).await?;
                }
                let response = response.await.map_err(h2_error)?;
                if !response.status().is_success() {
                    return Err(match response.status() {
                        StatusCode::FORBIDDEN => BinaryDataError::Unauthorized,
                        StatusCode::TOO_MANY_REQUESTS => BinaryDataError::Limited,
                        StatusCode::CONFLICT => BinaryDataError::Conflict,
                        StatusCode::BAD_REQUEST => BinaryDataError::InvalidRequest,
                        _ => BinaryDataError::Unavailable,
                    });
                }
                if response.headers().contains_key("content-encoding")
                    || singleton(response.headers(), "content-type")? != "application/octet-stream"
                {
                    return Err(BinaryDataError::Protocol);
                }
                let hash = singleton(response.headers(), DIGEST)?.to_owned();
                validate_transfer_sha256(&hash).map_err(|_| BinaryDataError::Integrity)?;
                let expected = if upload.is_some() {
                    0
                } else {
                    range.length as usize
                };
                let length: usize = singleton(response.headers(), "content-length")?
                    .parse()
                    .map_err(|_| BinaryDataError::Protocol)?;
                if length != expected
                    || response.status()
                        != if upload.is_some() {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::PARTIAL_CONTENT
                        }
                {
                    return Err(BinaryDataError::Protocol);
                }
                if upload.is_none() {
                    let expected_prefix = format!(
                        "bytes {}-{}/",
                        range.offset,
                        range.offset + u64::from(range.length) - 1
                    );
                    let total: u64 = singleton(response.headers(), "content-range")?
                        .strip_prefix(&expected_prefix)
                        .ok_or(BinaryDataError::Protocol)?
                        .parse()
                        .map_err(|_| BinaryDataError::Protocol)?;
                    if total < range.offset + u64::from(range.length) {
                        return Err(BinaryDataError::Protocol);
                    }
                }
                let bytes = receive_bytes(response.into_body(), expected).await?;
                if upload.is_none() && digest(&bytes) != hash {
                    return Err(BinaryDataError::Integrity);
                }
                if let Some((_, expected)) = upload {
                    if hash != expected {
                        return Err(BinaryDataError::Integrity);
                    }
                }
                Ok(BinaryChunkResponse {
                    bytes,
                    sha256: hash,
                })
            })
            .await
            .map_err(|_| if waiting_network.load(Ordering::Acquire) {
                BinaryDataError::TransportInterrupted
            } else { BinaryDataError::Timeout })?
        })
        .await
        .map_err(|_| if waiting_network.load(Ordering::Acquire) {
            BinaryDataError::TransportInterrupted
        } else { BinaryDataError::Timeout })?
    }
}

#[cfg(test)]
#[path = "binary_data_tests.rs"]
mod tests;
pub use rustls::ServerConfig as BinaryServerTlsConfig;
