//! Mixed-ALPN work stays on the existing listener's tracked connection worker.
//! Bulk connections leave one slot in that listener's current total capacity.
use super::{ListenerAdmission, RemoteTlsConnection};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::Duration;
use yichen_interconnect::binary_data::BinaryDataServer;
use yichen_interconnect::{RemoteNegotiatedConnection, RemoteTlsPendingConnection};

const HANDSHAKES: u32 = 8;
const BULK_CONNECTIONS: u32 = 8;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct ListenerTransferServices {
    runtime: tokio::runtime::Runtime,
    binary: BinaryDataServer,
    admission: Arc<ListenerAdmission>,
    handshakes: Arc<AtomicU32>,
    bulk: Arc<AtomicU32>,
}
impl ListenerTransferServices {
    pub(super) fn new(
        binary: BinaryDataServer,
        admission: Arc<ListenerAdmission>,
    ) -> Result<Arc<Self>, &'static str> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(8)
            .enable_all()
            .build()
            .map_err(|_| "transfer.runtime_unavailable")?;
        Ok(Arc::new(Self {
            runtime,
            binary,
            admission,
            handshakes: Arc::new(AtomicU32::new(0)),
            bulk: Arc::new(AtomicU32::new(0)),
        }))
    }
    pub(super) fn run(
        &self,
        pending: RemoteTlsPendingConnection,
        stop: Arc<AtomicBool>,
        handler: &(dyn Fn(RemoteTlsConnection, Arc<AtomicBool>) + Send + Sync),
    ) {
        self.run_with_handshake_permit(pending, stop, handler, None);
    }

    pub(super) fn run_with_handshake_permit(
        &self,
        pending: RemoteTlsPendingConnection,
        stop: Arc<AtomicBool>,
        handler: &(dyn Fn(RemoteTlsConnection, Arc<AtomicBool>) + Send + Sync),
        handshake_permit: Option<yichen_interconnect::RemoteHandshakePermit>,
    ) {
        let Some(handshake) = PhaseGuard::acquire(&self.handshakes, self.handshake_limit()) else {
            let _ = pending.shutdown();
            return;
        };
        let connection = self.runtime.block_on(async {
            tokio::time::timeout(
                HANDSHAKE_TIMEOUT,
                pending.complete_negotiated_with_cancellation(&stop),
            )
            .await
        });
        drop(handshake);
        drop(handshake_permit);
        let Ok(Ok(connection)) = connection else {
            return;
        };
        match connection {
            RemoteNegotiatedConnection::Control(mut connection) => {
                connection.set_cancellation_signal(stop.clone());
                handler(connection, stop);
            }
            RemoteNegotiatedConnection::Binary(tls) => {
                let Some(_bulk) = PhaseGuard::acquire(&self.bulk, self.bulk_limit()) else {
                    return;
                };
                // Never detach or wrap this await in an aborting outer timeout:
                // serve_accepted drains real blocking domain callbacks on stop.
                let _ = self.runtime.block_on(self.binary.serve_accepted(tls, stop));
            }
        }
    }
    fn handshake_limit(&self) -> u32 {
        HANDSHAKES.min(u32::from(self.admission.snapshot().connection_capacity))
    }
    fn bulk_limit(&self) -> u32 {
        BULK_CONNECTIONS
            .min(u32::from(self.admission.snapshot().connection_capacity).saturating_sub(1))
    }
}

struct PhaseGuard(Arc<AtomicU32>);
impl PhaseGuard {
    fn acquire(active: &Arc<AtomicU32>, limit: u32) -> Option<Self> {
        active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < limit).then_some(current + 1)
            })
            .ok()?;
        Some(Self(Arc::clone(active)))
    }
}
impl Drop for PhaseGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phase_budgets_are_bounded_and_capacity_one_has_no_bulk_slot() {
        let counter = Arc::new(AtomicU32::new(0));
        assert!(PhaseGuard::acquire(&counter, 0).is_none());
        let first = PhaseGuard::acquire(&counter, 1).expect("first phase");
        assert!(PhaseGuard::acquire(&counter, 1).is_none());
        drop(first);
        assert_eq!(counter.load(Ordering::Acquire), 0);
        for capacity in [1u32, 2, 3, 16, 256] {
            let bulk = BULK_CONNECTIONS.min(capacity.saturating_sub(1));
            assert!(bulk < capacity);
            assert!(bulk <= BULK_CONNECTIONS);
        }
    }
}

#[cfg(test)]
#[path = "interconnect_listener_transfer_tests.rs"]
mod lifetime_tests;
