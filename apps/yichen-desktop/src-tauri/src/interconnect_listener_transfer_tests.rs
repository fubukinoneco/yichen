use super::*;
use crate::interconnect_runtime::{create_listener_thread, spawn_listener_with_transfer};
use serde_json::{Value, json};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;
use std::time::Instant;
use yichen_contracts::{
    AuthenticatedTransferContext, TransferActor, TransferChecksumAlgorithm, TransferDirection,
    TransferObjectRef, UnifiedTransferDescriptor, UnifiedTransferIdentity,
};
use yichen_interconnect::binary_data::{
    AuthorizedBinaryTransfer, BinaryDataClient, BinaryDataError, BinaryDataLimits,
    BinaryRangeRequest, BinaryTransferAuthority, BinaryTransferDomain,
};
use yichen_interconnect::{
    PinnedServerCertificate, RemoteTlsClient, RemoteTlsListener, RemoteTransportTimeouts,
    build_multiplexed_server_config, generate_tls_identity,
};

const SERVER: &str = "0123456789abcdef0123456789abcdef";
struct Domain {
    descriptor: UnifiedTransferDescriptor,
    hold: AtomicBool,
    entered: mpsc::Sender<()>,
    released: Mutex<bool>,
    wake: Condvar,
}
impl BinaryTransferAuthority for Domain {
    fn authorize(
        &self,
        ticket: &str,
        _: &BinaryRangeRequest,
    ) -> Result<AuthorizedBinaryTransfer, BinaryDataError> {
        if ticket != "synthetic-ticket" {
            return Err(BinaryDataError::Unauthorized);
        }
        Ok(AuthorizedBinaryTransfer {
            descriptor: self.descriptor.clone(),
            ticket_binding: "ticket-id".into(),
            context: AuthenticatedTransferContext {
                source_id: "synthetic-source".into(),
                actor: TransferActor::ServerMember {
                    member_id: "member".into(),
                    device_id: "device".into(),
                },
                session_binding: "session".into(),
                connection_epoch: 1,
            },
            expires_at: std::time::SystemTime::now() + Duration::from_secs(30),
        })
    }
    fn reauthorize(
        &self,
        _: &AuthorizedBinaryTransfer,
        _: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        Ok(())
    }
}
impl BinaryTransferDomain for Domain {
    fn read_chunk(
        &self,
        _: &AuthorizedBinaryTransfer,
        _: &BinaryRangeRequest,
    ) -> Result<Vec<u8>, BinaryDataError> {
        let _ = self.entered.send(());
        if self.hold.load(Ordering::Acquire) {
            let released = self.released.lock().expect("gate");
            let (_released, timed) = self
                .wake
                .wait_timeout_while(released, Duration::from_secs(4), |done| !*done)
                .expect("bounded gate");
            if timed.timed_out() {
                return Err(BinaryDataError::Timeout);
            }
        }
        Ok(b"abc".to_vec())
    }
    fn stage_chunk(
        &self,
        _: &AuthorizedBinaryTransfer,
        _: &BinaryRangeRequest,
        _: &[u8],
        _: &str,
        _: &dyn BinaryTransferAuthority,
    ) -> Result<(), BinaryDataError> {
        Err(BinaryDataError::Unauthorized)
    }
}
struct Fixture {
    handle: Option<crate::interconnect_runtime::ListenerHandle>,
    endpoint: SocketAddr,
    pin: Arc<PinnedServerCertificate>,
    admission: Arc<ListenerAdmission>,
    domain: Arc<Domain>,
    entered: mpsc::Receiver<()>,
}
impl Fixture {
    fn new(capacity: u16) -> Self {
        let identity = generate_tls_identity(SERVER).expect("synthetic TLS");
        let config = build_multiplexed_server_config(
            identity.certificate_der(),
            identity.private_key_pkcs8_der(),
        )
        .expect("TLS13 mixed config");
        let listener = RemoteTlsListener::bind(
            "127.0.0.1:0".parse().expect("loopback"),
            config.clone(),
            RemoteTransportTimeouts {
                read: Duration::from_millis(200),
                ..RemoteTransportTimeouts::default()
            },
        )
        .expect("sole existing listener");
        let endpoint = listener.local_addr().expect("endpoint");
        let pin = Arc::new(
            PinnedServerCertificate::new(
                SERVER,
                identity.certificate_der().to_vec(),
                identity.fingerprint().clone(),
            )
            .expect("pin"),
        );
        let (entered, receive) = mpsc::channel();
        let object = |id: &str| TransferObjectRef {
            domain: "pixel.appearance".into(),
            object_id: id.into(),
            version: "v1".into(),
            binding_generation: 1,
        };
        let domain = Arc::new(Domain {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity {
                    protocol_version: 1,
                    source_id: "synthetic-source".into(),
                    transfer_id: "task".into(),
                    idempotency_key: "request".into(),
                },
                direction: TransferDirection::Download,
                source: object("source"),
                sink: object("sink"),
                total_bytes: 3,
                chunk_bytes: 3,
                checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                expected_sha256: None,
            },
            hold: AtomicBool::new(true),
            entered,
            released: Mutex::new(false),
            wake: Condvar::new(),
        });
        let binary = BinaryDataServer::new(
            "synthetic-source".into(),
            identity.server_name().into(),
            config,
            Some(domain.clone()),
            Some(domain.clone()),
            BinaryDataLimits::default(),
        )
        .expect("actual accepted-stream callback service");
        let admission = Arc::new(ListenerAdmission::new(capacity));
        let transfer = ListenerTransferServices::new(binary, admission.clone())
            .expect("shared bounded runtime");
        let handle = spawn_listener_with_transfer(
            listener,
            admission.clone(),
            "server_host",
            Some(transfer),
            None,
            None,
            |mut connection, _| {
                while let Ok(request) = connection.receive::<Value>() {
                    if connection.send(&request).is_err() {
                        break;
                    }
                }
            },
            create_listener_thread,
        )
        .expect("original tracked ListenerChild path");
        Self {
            handle: Some(handle),
            endpoint,
            pin,
            admission,
            domain,
            entered: receive,
        }
    }
    fn range(&self) -> BinaryRangeRequest {
        BinaryRangeRequest {
            transfer_id: "task".into(),
            object: self.domain.descriptor.source.clone(),
            direction: TransferDirection::Download,
            offset: 0,
            length: 3,
        }
    }
    fn unblock(&self) {
        *self.domain.released.lock().expect("release") = true;
        self.domain.wake.notify_all();
    }
    fn stop(&mut self) {
        self.unblock();
        if let Some(handle) = self.handle.take() {
            handle.stop();
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
    }
}
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("client runtime")
}
fn wait_active(admission: &ListenerAdmission, expected: u32) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while admission.snapshot().active_connections != expected {
        assert!(
            Instant::now() < deadline,
            "active connection lifetime: {:?}",
            admission.snapshot()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn bulk_connection_and_range_saturation_leave_the_same_listener_control_budget() {
    let mut fixture = Fixture::new(3);
    let runtime = runtime();
    let first = runtime
        .block_on(BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pin,
            BinaryDataLimits::default(),
        ))
        .expect("first bulk");
    let second = runtime
        .block_on(BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pin,
            BinaryDataLimits::default(),
        ))
        .expect("second bulk");
    wait_active(&fixture.admission, 2);
    let third = runtime.block_on(BinaryDataClient::connect(
        fixture.endpoint,
        &fixture.pin,
        BinaryDataLimits::default(),
    ));
    if let Ok(third) = third {
        assert!(
            runtime
                .block_on(third.download("synthetic-ticket", &fixture.range()))
                .is_err(),
            "bulk cannot consume the reserved control slot"
        );
        drop(third);
    }
    wait_active(&fixture.admission, 2);
    let mut requests = Vec::new();
    for client in [first.clone(), second.clone()] {
        for _ in 0..4 {
            let client = client.clone();
            let range = fixture.range();
            requests.push(
                runtime.spawn(async move { client.download("synthetic-ticket", &range).await }),
            );
        }
    }
    for _ in 0..8 {
        fixture
            .entered
            .recv_timeout(Duration::from_secs(2))
            .expect("all actual range callbacks saturated");
    }
    let started = Instant::now();
    let mut control = RemoteTlsClient::new(&fixture.pin, RemoteTransportTimeouts::default())
        .expect("pinned control")
        .connect_candidates(&[format!("https://{}", fixture.endpoint)])
        .expect("same-port control");
    control
        .send(&json!({"control":"independent"}))
        .expect("control send");
    assert_eq!(
        control
            .receive::<Value>()
            .expect("control served while all bulk callbacks wait"),
        json!({"control":"independent"})
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(fixture.admission.snapshot().active_connections, 3);
    let _ = control.shutdown();
    drop(control);
    fixture.unblock();
    runtime.block_on(async {
        for request in requests {
            assert_eq!(
                request
                    .await
                    .expect("range task")
                    .expect("range after release")
                    .bytes,
                b"abc"
            );
        }
    });
    drop(first);
    drop(second);
    fixture.stop();
    assert_eq!(fixture.admission.snapshot().active_connections, 0);
}

#[test]
fn mixed_listener_releases_bind_before_join_but_retains_live_bulk_admission() {
    let mut fixture = Fixture::new(3);
    let runtime = runtime();
    let client = runtime
        .block_on(BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pin,
            BinaryDataLimits::default(),
        ))
        .expect("bulk");
    let range = fixture.range();
    let request_client = client.clone();
    let request =
        runtime.spawn(async move { request_client.download("synthetic-ticket", &range).await });
    fixture
        .entered
        .recv_timeout(Duration::from_secs(2))
        .expect("real domain callback active");
    let mut handle = fixture.handle.take().expect("tracked listener");
    let join = handle.begin_stop().expect("listener thread");
    let finished = Arc::new(AtomicBool::new(false));
    let joined = finished.clone();
    let waiter = thread::spawn(move || {
        join.join().expect("all ListenerChild workers joined");
        joined.store(true, Ordering::Release);
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let rebound = loop {
        if let Ok(rebound) = TcpListener::bind(fixture.endpoint) {
            break rebound;
        }
        assert!(
            Instant::now() < deadline,
            "bind must release before waiting for real callback"
        );
        thread::sleep(Duration::from_millis(5));
    };
    thread::sleep(Duration::from_millis(100));
    assert_eq!(fixture.admission.snapshot().active_connections, 1);
    assert!(
        !finished.load(Ordering::Acquire),
        "global admission lives until the actual bulk callback exits"
    );
    fixture.unblock();
    waiter.join().expect("join waiter");
    assert_eq!(fixture.admission.snapshot().active_connections, 0);
    assert!(finished.load(Ordering::Acquire));
    let _ = runtime.block_on(request).expect("cancelled client task");
    drop(client);
    drop(rebound);
}
