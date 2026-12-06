use super::*;
use crate::{RemoteTlsListener, build_server_config, generate_tls_identity};
use std::sync::atomic::AtomicUsize;

const SERVER: &str = "0123456789abcdef0123456789abcdef";
struct Fixture {
    pinned: PinnedServerCertificate,
    address: String,
    stop: Arc<AtomicBool>,
    accepts: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    worker: std::thread::JoinHandle<()>,
}
impl Fixture {
    fn new(delay: Duration) -> Self {
        let identity = generate_tls_identity(SERVER).expect("synthetic cert");
        let pinned = PinnedServerCertificate::new(
            SERVER,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let listener = RemoteTlsListener::bind(
            "127.0.0.1:0".parse().expect("loopback"),
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("TLS"),
            RemoteTransportTimeouts::new(
                Duration::from_secs(1),
                Duration::from_secs(1),
                Duration::from_secs(1),
            )
            .expect("timeouts"),
        )
        .expect("listener");
        let address = format!("https://{}", listener.local_addr().expect("address"));
        let stop = Arc::new(AtomicBool::new(false));
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let s = Arc::clone(&stop);
        let a = Arc::clone(&accepts);
        let r = Arc::clone(&requests);
        let worker = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while !s.load(Ordering::Acquire) {
                if let Some(pending) = listener.accept_pending().expect("accept") {
                    a.fetch_add(1, Ordering::AcqRel);
                    let signal = Arc::clone(&s);
                    let requests = Arc::clone(&r);
                    workers.push(std::thread::spawn(move || {
                        let Ok(mut connection) = pending.complete_with_cancellation(&signal) else {
                            return;
                        };
                        connection.set_cancellation_signal(Arc::clone(&signal));
                        while !signal.load(Ordering::Acquire) {
                            let Ok(request) = connection.receive::<serde_json::Value>() else {
                                break;
                            };
                            requests.fetch_add(1, Ordering::AcqRel);
                            std::thread::sleep(delay);
                            if connection.send(&request).is_err() {
                                break;
                            }
                        }
                    }));
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            for worker in workers {
                worker.join().expect("worker clean");
            }
        });
        Self {
            pinned,
            address,
            stop,
            accepts,
            requests,
            worker,
        }
    }
    fn finish(self) {
        self.stop.store(true, Ordering::Release);
        self.worker.join().expect("listener clean");
    }
}
fn key(lane: ControlLane) -> RemoteControlKey {
    RemoteControlKey {
        source_id: "source".into(),
        principal_id: "member".into(),
        device_id: "device".into(),
        identity_epoch: "epoch-1".into(),
        session_binding_digest: "session-binding-digest".into(),
        lane,
    }
}
fn exchange(lease: &mut RemoteControlLease) {
    lease
        .send(&serde_json::json!({"request": 1}))
        .expect("send");
    assert_eq!(
        lease.receive::<serde_json::Value>().expect("receive"),
        serde_json::json!({"request": 1})
    );
}

#[test]
fn real_control_connection_is_reused_only_with_exact_scope_and_finite_lifetime() {
    let fixture = Fixture::new(Duration::ZERO);
    let pool = RemoteControlPool::new(ControlPoolLimits {
        max_requests_per_connection: 2,
        ..ControlPoolLimits::default()
    })
    .expect("pool");
    for _ in 0..3 {
        let mut lease = pool
            .checkout(
                key(ControlLane::Control),
                &fixture.pinned,
                std::slice::from_ref(&fixture.address),
            )
            .expect("checkout");
        exchange(&mut lease);
        lease.finish_success();
    }
    assert_eq!(
        fixture.accepts.load(Ordering::Acquire),
        2,
        "two requests reuse, third rotates"
    );
    let mut changed = key(ControlLane::Control);
    changed.identity_epoch = "epoch-2".into();
    let mut lease = pool
        .checkout(
            changed,
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .expect("new epoch");
    exchange(&mut lease);
    lease.finish_success();
    assert_eq!(fixture.accepts.load(Ordering::Acquire), 3);
    pool.clear();
    fixture.finish();
}

#[test]
fn long_poll_and_legacy_resources_cannot_take_control_budget() {
    let fixture = Fixture::new(Duration::ZERO);
    let pool = RemoteControlPool::new(ControlPoolLimits {
        control_connections: 1,
        long_poll_connections: 1,
        legacy_resource_connections: 1,
        ..ControlPoolLimits::default()
    })
    .expect("pool");
    let long = pool
        .checkout(
            key(ControlLane::LongPoll),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .expect("long poll");
    let legacy = pool
        .checkout(
            key(ControlLane::LegacyResource),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .expect("legacy data");
    assert!(matches!(
        pool.checkout(
            key(ControlLane::LongPoll),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address)
        ),
        Err(ControlPoolError::Busy)
    ));
    let mut control = pool
        .checkout(
            key(ControlLane::Control),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .expect("reserved control");
    exchange(&mut control);
    drop(control);
    drop(long);
    drop(legacy);
    pool.clear();
    fixture.finish();
}

#[test]
fn stale_idle_and_revoked_leases_are_closed_and_not_replayed() {
    let fixture = Fixture::new(Duration::ZERO);
    let pool = RemoteControlPool::new(ControlPoolLimits {
        idle_ttl: Duration::from_millis(25),
        ..ControlPoolLimits::default()
    })
    .expect("pool");
    let mut first = pool
        .checkout(
            key(ControlLane::Control),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .expect("first");
    exchange(&mut first);
    first.finish_success();
    std::thread::sleep(Duration::from_millis(35));
    pool.reap_idle();
    let mut second = pool
        .checkout(
            key(ControlLane::Control),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .expect("second");
    exchange(&mut second);
    pool.invalidate_source("source");
    assert!(
        second
            .send(&serde_json::json!({"must_not_send": true}))
            .is_err()
    );
    drop(second);
    assert_eq!(fixture.accepts.load(Ordering::Acquire), 2);
    assert_eq!(fixture.requests.load(Ordering::Acquire), 2);
    pool.clear();
    fixture.finish();
}

#[test]
fn locator_retirement_preserves_borrowed_exchange_but_never_recaches_an_old_lease() {
    let fixture = Fixture::new(Duration::ZERO);
    let pool = RemoteControlPool::default();
    let mut active = pool
        .checkout(
            key(ControlLane::Control),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .unwrap();
    exchange(&mut active);
    // A second leased socket is returned idle before the address edit.
    let mut idle = pool
        .checkout(
            key(ControlLane::Control),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .unwrap();
    exchange(&mut idle);
    idle.finish_success();
    assert_eq!(fixture.accepts.load(Ordering::Acquire), 2);
    pool.retire_source_for_locator_change("source").unwrap();
    assert_eq!(pool.inner.state.lock().unwrap().idle.len(), 0);
    // Editing back to the original address does not unretire a borrowed lease.
    pool.retire_source_for_locator_change("source").unwrap();
    exchange(&mut active);
    active.finish_success();
    assert_eq!(pool.inner.state.lock().unwrap().idle.len(), 0);
    let mut new = pool
        .checkout(
            key(ControlLane::Control),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .unwrap();
    exchange(&mut new);
    new.finish_success();
    assert_eq!(fixture.accepts.load(Ordering::Acquire), 3);
    assert_eq!(
        fixture.requests.load(Ordering::Acquire),
        4,
        "no mutation is retried or cancelled on locator edit"
    );
    pool.clear();
    fixture.finish();
}

#[test]
fn request_deadline_is_absolute_and_failure_never_replays_a_mutation() {
    let fixture = Fixture::new(Duration::from_millis(250));
    let pool = RemoteControlPool::new(ControlPoolLimits {
        request_timeout: Duration::from_millis(140),
        ..ControlPoolLimits::default()
    })
    .expect("pool");
    let mut lease = pool
        .checkout(
            key(ControlLane::Control),
            &fixture.pinned,
            std::slice::from_ref(&fixture.address),
        )
        .expect("checkout");
    lease
        .send(&serde_json::json!({"mutation": true}))
        .expect("accepted bytes");
    assert!(lease.receive::<serde_json::Value>().is_err());
    drop(lease);
    assert_eq!(fixture.requests.load(Ordering::Acquire), 1);
    assert_eq!(fixture.accepts.load(Ordering::Acquire), 1);
    pool.clear();
    fixture.finish();
}

#[test]
fn tls_pin_failure_keeps_original_transport_error_category() {
    let fixture = Fixture::new(Duration::ZERO);
    let identity = generate_tls_identity(SERVER).expect("other certificate");
    let wrong = PinnedServerCertificate::new(
        SERVER,
        identity.certificate_der().to_vec(),
        identity.fingerprint().clone(),
    )
    .expect("wrong pin");
    let pool = RemoteControlPool::default();
    assert!(matches!(
        pool.checkout(
            key(ControlLane::Control),
            &wrong,
            std::slice::from_ref(&fixture.address)
        ),
        Err(ControlPoolError::Connect(
            RemoteTransportErrorKind::TlsHandshakeFailed
        ))
    ));
    assert_eq!(fixture.requests.load(Ordering::Acquire), 0);
    fixture.finish();
}
