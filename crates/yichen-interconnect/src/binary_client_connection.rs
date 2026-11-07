//! One captured TLS/H2 connection owner. This owns transport admission and
//! rotation only; it cannot create, resume or commit a canonical task.
use super::{BinaryDataError, BinaryDataLimits};
use bytes::Bytes;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ProtocolVersion};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};
use tokio_rustls::TlsConnector;

use crate::{PinnedServerCertificate, build_h2_pinned_client_config};

struct Connection {
    generation: u64,
    sender: Option<h2::client::SendRequest<Bytes>>,
    driver: JoinHandle<()>,
    started_at: Instant,
    last_request_started_at: Option<Instant>,
    requests: u32,
    in_flight: usize,
    retire: bool,
}
impl Connection {
    fn needs_rotation(&self, limits: BinaryDataLimits, now: Instant) -> bool {
        self.retire
            || self.driver.is_finished()
            || self.requests >= limits.max_requests_per_connection
            || now >= self.last_request_started_at.unwrap_or(self.started_at) + limits.idle_timeout
            || now >= self.started_at + limits.connection_lifetime
            || self.requests > 0
                && now + limits.request_timeout >= self.started_at + limits.connection_lifetime
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

#[derive(Default)]
struct OwnerState {
    current: Option<Connection>,
    retired: Option<Connection>,
    creating: bool,
    closed: bool,
    generation: u64,
}

pub(super) struct ConnectionOwner {
    endpoint: SocketAddr,
    tls: Arc<ClientConfig>,
    name: ServerName<'static>,
    limits: BinaryDataLimits,
    state: Mutex<OwnerState>,
    changed: Notify,
    #[cfg(test)]
    pub(super) waiting: Notify,
}

impl ConnectionOwner {
    pub(super) async fn connect(
        endpoint: SocketAddr,
        pinned: &PinnedServerCertificate,
        limits: BinaryDataLimits,
    ) -> Result<Arc<Self>, BinaryDataError> {
        let owner = Arc::new(Self {
            endpoint,
            tls: build_h2_pinned_client_config(pinned).map_err(|_| BinaryDataError::Tls)?,
            name: ServerName::try_from(pinned.server_name().to_owned())
                .map_err(|_| BinaryDataError::Tls)?,
            limits,
            state: Mutex::new(OwnerState::default()),
            changed: Notify::new(),
            #[cfg(test)]
            waiting: Notify::new(),
        });
        let creation = {
            let mut state = owner
                .state
                .lock()
                .map_err(|_| BinaryDataError::Unavailable)?;
            state.creating = true;
            Creation {
                owner: owner.clone(),
                retired: None,
                completed: false,
                abort_on_drop: false,
            }
        };
        owner
            .install(creation, Instant::now() + limits.handshake_timeout)
            .await?;
        Ok(owner)
    }

    pub(super) async fn checkout(
        self: &Arc<Self>,
        deadline: Instant,
    ) -> Result<RangeLease, BinaryDataError> {
        loop {
            if Instant::now() >= deadline {
                return Err(BinaryDataError::Timeout);
            }
            // Register the wake before inspecting state. Neither this short lock
            // nor a task/App/domain lock is held across connection or network IO.
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let creation = {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| BinaryDataError::Unavailable)?;
                if state.closed {
                    return Err(BinaryDataError::Unavailable);
                }
                if state.creating {
                    None
                } else if state.current.as_ref().is_some_and(|connection| {
                    !connection.needs_rotation(self.limits, Instant::now())
                }) {
                    let connection = state.current.as_mut().ok_or(BinaryDataError::Unavailable)?;
                    let sender = connection
                        .sender
                        .as_ref()
                        .ok_or(BinaryDataError::Unavailable)?
                        .clone();
                    connection.requests += 1;
                    connection.in_flight += 1;
                    connection.last_request_started_at = Some(Instant::now());
                    return Ok(RangeLease {
                        owner: self.clone(),
                        generation: connection.generation,
                        sender,
                        deadline: deadline
                            .min(connection.started_at + self.limits.connection_lifetime),
                    });
                } else if state
                    .current
                    .as_ref()
                    .is_some_and(|connection| connection.in_flight != 0)
                {
                    None
                } else {
                    state.creating = true;
                    let retired = state.current.take().or_else(|| state.retired.take());
                    Some(Creation {
                        owner: self.clone(),
                        retired,
                        completed: false,
                        abort_on_drop: false,
                    })
                }
            };
            match creation {
                Some(creation) => self.install(creation, deadline).await?,
                None => {
                    #[cfg(test)]
                    self.waiting.notify_one();
                    timeout_at(deadline, changed)
                        .await
                        .map_err(|_| BinaryDataError::Timeout)?;
                }
            }
        }
    }

    async fn install(
        self: &Arc<Self>,
        mut creation: Creation,
        deadline: Instant,
    ) -> Result<(), BinaryDataError> {
        creation.join_retired(deadline).await?;
        let started_at = Instant::now();
        let (sender, driver) = self.establish(started_at, deadline).await?;
        let mut connection = Connection {
            generation: 0,
            sender: Some(sender),
            driver,
            started_at,
            last_request_started_at: None,
            requests: 0,
            in_flight: 0,
            retire: false,
        };
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| BinaryDataError::Unavailable)?;
            state.generation = state
                .generation
                .checked_add(1)
                .ok_or(BinaryDataError::Unavailable)?;
            connection.generation = state.generation;
            state.current = Some(connection);
            state.creating = false;
            creation.completed = true;
        }
        self.changed.notify_waiters();
        Ok(())
    }

    pub(super) async fn close_until(
        self: &Arc<Self>,
        deadline: Instant,
    ) -> Result<(), BinaryDataError> {
        let mut closing = {
            let mut state = self.state.lock().map_err(|_| BinaryDataError::Unavailable)?;
            if state.creating || state.current.as_ref().is_some_and(|connection| connection.in_flight != 0) {
                return Err(BinaryDataError::Limited);
            }
            state.closed = true;
            state.creating = true;
            let retired = state.current.take().or_else(|| state.retired.take());
            Creation { owner: self.clone(), retired, completed: false, abort_on_drop: true }
        };
        self.changed.notify_waiters();
        closing.join_retired(deadline).await?;
        {
            let mut state = self.state.lock().map_err(|_| BinaryDataError::Unavailable)?;
            state.creating = false;
            closing.completed = true;
        }
        self.changed.notify_waiters();
        Ok(())
    }

    async fn establish(
        &self,
        started_at: Instant,
        deadline: Instant,
    ) -> Result<(h2::client::SendRequest<Bytes>, JoinHandle<()>), BinaryDataError> {
        let connecting_tcp = AtomicBool::new(true);
        timeout_at(
            deadline
                .min(started_at + self.limits.handshake_timeout)
                .min(started_at + self.limits.connection_lifetime),
            async {
                let socket = TcpStream::connect(self.endpoint)
                    .await
                    .map_err(|_| BinaryDataError::TransportInterrupted)?;
                connecting_tcp.store(false, Ordering::Release);
                socket
                    .set_nodelay(true)
                    .map_err(|_| BinaryDataError::Unavailable)?;
                let tls = TlsConnector::from(self.tls.clone())
                    .connect(self.name.clone(), socket)
                    .await
                    .map_err(|_| BinaryDataError::Tls)?;
                if tls.get_ref().1.alpn_protocol() != Some(b"h2")
                    || tls.get_ref().1.protocol_version() != Some(ProtocolVersion::TLSv1_3)
                {
                    return Err(BinaryDataError::Tls);
                }
                let mut builder = h2::client::Builder::new();
                builder
                    .initial_window_size(65_536)
                    .initial_connection_window_size(131_072)
                    .max_frame_size(16_384)
                    .max_header_list_size(self.limits.max_header_bytes)
                    .max_send_buffer_size(65_536)
                    .enable_push(false);
                let (sender, connection) = builder
                    .handshake::<_, Bytes>(tls)
                    .await
                    .map_err(super::h2_error)?;
                let expires = started_at + self.limits.connection_lifetime;
                let driver = tokio::spawn(async move {
                    let _ = timeout_at(expires, connection).await;
                });
                Ok((sender, driver))
            },
        )
        .await
        .map_err(|_| if connecting_tcp.load(Ordering::Acquire) {
            BinaryDataError::TransportInterrupted
        } else { BinaryDataError::Timeout })?
    }

    #[cfg(test)]
    pub(super) fn snapshot(&self) -> ConnectionSnapshot {
        let state = self.state.lock().expect("connection owner snapshot");
        ConnectionSnapshot {
            generation: state.generation,
            started_at: state.current.as_ref().map(|current| current.started_at),
            requests: state.current.as_ref().map_or(0, |current| current.requests),
            in_flight: state
                .current
                .as_ref()
                .map_or(0, |current| current.in_flight),
            driver_finished: state
                .current
                .as_ref()
                .is_some_and(|current| current.driver.is_finished()),
            creating: state.creating,
            closed: state.closed,
            current: state.current.is_some(),
            retired: state.retired.is_some(),
        }
    }

    #[cfg(test)]
    pub(super) fn raw_sender(&self) -> h2::client::SendRequest<Bytes> {
        self.state
            .lock()
            .expect("connection owner sender")
            .current
            .as_ref()
            .expect("installed connection")
            .sender
            .as_ref()
            .expect("connection admission sender")
            .clone()
    }
}

#[cfg(test)]
pub(super) struct ConnectionSnapshot {
    pub(super) generation: u64,
    pub(super) started_at: Option<Instant>,
    pub(super) requests: u32,
    pub(super) in_flight: usize,
    pub(super) driver_finished: bool,
    pub(super) creating: bool,
    pub(super) closed: bool,
    pub(super) current: bool,
    pub(super) retired: bool,
}

// Creation is the sole rotation lease. Its cancellation cannot detach the old
// driver or leave waiters stuck behind a permanent creating flag.
struct Creation {
    owner: Arc<ConnectionOwner>,
    retired: Option<Connection>,
    completed: bool,
    abort_on_drop: bool,
}
impl Creation {
    async fn join_retired(&mut self, deadline: Instant) -> Result<(), BinaryDataError> {
        if let Some(retired) = self.retired.as_mut() {
            // With range owners gone, the final sender closes H2 normally. The
            // original handle remains owned if this future times out or is canceled.
            drop(retired.sender.take());
            let joined = timeout_at(deadline, &mut retired.driver)
                .await
                .map_err(|_| BinaryDataError::Timeout)?;
            let panicked = joined.as_ref().is_err_and(|error| error.is_panic());
            self.retired.take();
            if panicked { return Err(BinaryDataError::Unavailable); }
        }
        Ok(())
    }
}
impl Drop for Creation {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if self.abort_on_drop && let Some(retired) = &self.retired {
            retired.driver.abort();
        }
        {
            let mut state = self
                .owner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.retired = self.retired.take();
            state.creating = false;
        }
        self.owner.changed.notify_waiters();
    }
}

pub(super) struct RangeLease {
    owner: Arc<ConnectionOwner>,
    generation: u64,
    pub(super) sender: h2::client::SendRequest<Bytes>,
    pub(super) deadline: Instant,
}
impl RangeLease {
    pub(super) fn refuse_before_send(&self) {
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(connection) = state
            .current
            .as_mut()
            .filter(|connection| connection.generation == self.generation)
        {
            connection.retire = true;
        }
    }
}
impl Drop for RangeLease {
    fn drop(&mut self) {
        {
            let mut state = self
                .owner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(connection) = state
                .current
                .as_mut()
                .filter(|connection| connection.generation == self.generation)
            {
                connection.in_flight = connection.in_flight.saturating_sub(1);
            }
        }
        self.owner.changed.notify_waiters();
    }
}
