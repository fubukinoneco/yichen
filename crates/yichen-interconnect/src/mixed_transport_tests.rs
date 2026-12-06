use super::*;
use crate::binary_data::{
    AuthorizedBinaryTransfer, BinaryDataClient, BinaryDataError, BinaryDataLimits,
    BinaryDataServer, BinaryRangeRequest, BinaryTransferAuthority, BinaryTransferDomain,
};
use crate::{build_multiplexed_server_config, build_pinned_client_config, generate_tls_identity};
use serde_json::{Value, json};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;
use yichen_contracts::{
    AuthenticatedTransferContext, TransferActor, TransferChecksumAlgorithm, TransferDirection,
    TransferObjectRef, UnifiedTransferDescriptor, UnifiedTransferIdentity,
};

const SERVER: &str = "0123456789abcdef0123456789abcdef";
struct Domain {
    descriptor: UnifiedTransferDescriptor,
    entered: mpsc::Sender<()>,
    hold: AtomicBool,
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
            expires_at: std::time::SystemTime::now() + Duration::from_secs(30),
            context: AuthenticatedTransferContext {
                source_id: "synthetic-source".into(),
                actor: TransferActor::ServerMember {
                    member_id: "member".into(),
                    device_id: "device".into(),
                },
                session_binding: "session".into(),
                connection_epoch: 1,
            },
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
        range: &BinaryRangeRequest,
    ) -> Result<Vec<u8>, BinaryDataError> {
        let _ = self.entered.send(());
        if self.hold.load(Ordering::Acquire) {
            let released = self.released.lock().expect("gate");
            let (_released, timed) = self
                .wake
                .wait_timeout_while(released, Duration::from_secs(3), |ready| !*ready)
                .expect("bounded gate");
            if timed.timed_out() {
                return Err(BinaryDataError::Timeout);
            }
        }
        Ok(b"abc"[range.offset as usize..range.offset as usize + range.length as usize].to_vec())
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
    listener: RemoteTlsListener,
    pin: Arc<PinnedServerCertificate>,
    binary: BinaryDataServer,
    domain: Arc<Domain>,
    entered: mpsc::Receiver<()>,
}
impl Fixture {
    fn new(timeouts: RemoteTransportTimeouts) -> Self {
        let identity = generate_tls_identity(SERVER).expect("synthetic TLS material");
        let config = build_multiplexed_server_config(
            identity.certificate_der(),
            identity.private_key_pkcs8_der(),
        )
        .expect("standard mixed ALPN");
        let pin = Arc::new(
            PinnedServerCertificate::new(
                SERVER,
                identity.certificate_der().to_vec(),
                identity.fingerprint().clone(),
            )
            .expect("pin"),
        );
        let listener = RemoteTlsListener::bind(
            "127.0.0.1:0".parse().expect("loopback"),
            config.clone(),
            timeouts,
        )
        .expect("sole listener");
        let (entered, receive) = mpsc::channel();
        let object = |id: &str| TransferObjectRef {
            domain: "pixel.appearance".into(),
            object_id: id.into(),
            version: "immutable-v1".into(),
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
            entered,
            hold: AtomicBool::new(false),
            released: Mutex::new(false),
            wake: Condvar::new(),
        });
        let binary = BinaryDataServer::new(
            "synthetic-source".into(),
            identity.server_name().into(),
            config,
            Some(domain.clone()),
            Some(domain.clone()),
            BinaryDataLimits {
                request_timeout: Duration::from_millis(100),
                ..BinaryDataLimits::default()
            },
        )
        .expect("accepted-stream service");
        Self {
            listener,
            pin,
            binary,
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
}
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("bounded runtime")
}
fn pending(listener: &RemoteTlsListener) -> RemoteTlsPendingConnection {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(pending) = listener.accept_pending().expect("accept only TCP") {
            return pending;
        }
        assert!(Instant::now() < deadline, "bounded accept");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn same_port_alpn_preserves_buffered_native_flight_and_standard_h2() {
    let fixture = Fixture::new(RemoteTransportTimeouts {
        read: Duration::from_millis(300),
        ..RemoteTransportTimeouts::default()
    });
    let endpoint = fixture.listener.local_addr().expect("address");
    let pin = fixture.pin.clone();
    let native = thread::spawn(move || {
        let mut client = ClientConnection::new(
            build_pinned_client_config(&pin).expect("pin config"),
            ServerName::try_from(pin.server_name().to_owned()).expect("server name"),
        )
        .expect("client");
        let first = serde_json::to_vec(&json!({"flight":"buffered"})).expect("frame");
        client
            .writer()
            .write_all(&(first.len() as u32).to_be_bytes())
            .expect("prefix before handshake");
        client
            .writer()
            .write_all(&first)
            .expect("plaintext buffered before handshake");
        let mut socket = TcpStream::connect(endpoint).expect("TCP");
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("read timeout");
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("write timeout");
        while client.is_handshaking() || client.wants_write() {
            client.complete_io(&mut socket).expect("TLS flight");
        }
        let mut stream = StreamOwned::new(client, socket);
        thread::sleep(Duration::from_millis(40));
        write_json_frame(&mut stream, &json!({"flight":"delayed"})).expect("second control frame");
        let reply: Value = read_json_frame(&mut stream).expect("control response");
        assert_eq!(reply, json!({"native":true}));
    });
    let negotiated = runtime()
        .block_on(
            pending(&fixture.listener)
                .complete_negotiated_with_cancellation(&AtomicBool::new(false)),
        )
        .expect("standard TLS classification");
    let RemoteNegotiatedConnection::Control(mut control) = negotiated else {
        panic!("native ALPN")
    };
    let RemoteTlsStream::Server(stream) = &control.stream else {
        panic!("same server connection")
    };
    assert_eq!(stream.conn.alpn_protocol(), Some(ALPN_PROTOCOL));
    assert!(
        stream
            .sock
            .socket
            .read_timeout()
            .expect("native blocking timeout")
            .is_some()
    );
    assert_eq!(
        control.receive::<Value>().expect("buffered data preserved"),
        json!({"flight":"buffered"})
    );
    assert_eq!(
        control
            .receive::<Value>()
            .expect("blocking handoff waits for delayed frame"),
        json!({"flight":"delayed"})
    );
    control.send(&json!({"native":true})).expect("native reply");
    native.join().expect("native client");
    let server = fixture.binary.clone();
    let range = fixture.range();
    let pin = fixture.pin.clone();
    let client = thread::spawn(move || {
        runtime().block_on(async {
            let client = BinaryDataClient::connect(endpoint, &pin, BinaryDataLimits::default())
                .await
                .expect("same port pinned H2");
            assert_eq!(
                client
                    .download("synthetic-ticket", &range)
                    .await
                    .expect("binary range")
                    .bytes,
                b"abc"
            );
            drop(client);
        })
    });
    let runtime = runtime();
    let tls = runtime
        .block_on(
            pending(&fixture.listener)
                .complete_negotiated_with_cancellation(&AtomicBool::new(false)),
        )
        .expect("H2 ALPN");
    let RemoteNegotiatedConnection::Binary(tls) = tls else {
        panic!("H2 branch")
    };
    let served = runtime.block_on(server.serve_accepted(tls, Arc::new(AtomicBool::new(false))));
    assert!(
        matches!(served, Ok(()) | Err(BinaryDataError::Protocol)),
        "client driver drop closes this H2 connection: {served:?}"
    );
    client.join().expect("binary client");
    assert_eq!(server.established_connections(), 1);
}

#[test]
fn mixed_handshake_has_an_absolute_deadline_and_observes_listener_cancellation() {
    let fixture = Fixture::new(RemoteTransportTimeouts {
        read: Duration::from_millis(80),
        ..RemoteTransportTimeouts::default()
    });
    let endpoint = fixture.listener.local_addr().expect("address");
    let _slow = TcpStream::connect(endpoint).expect("slow client");
    let start = Instant::now();
    let error = runtime()
        .block_on(
            pending(&fixture.listener)
                .complete_negotiated_with_cancellation(&AtomicBool::new(false)),
        )
        .err()
        .expect("no handshake");
    assert_eq!(error.kind(), RemoteTransportErrorKind::TlsHandshakeTimedOut);
    assert!(start.elapsed() < Duration::from_secs(1));
    let _second = TcpStream::connect(endpoint).expect("cancel client");
    let stop = AtomicBool::new(true);
    assert_eq!(
        runtime()
            .block_on(pending(&fixture.listener).complete_negotiated_with_cancellation(&stop))
            .err()
            .expect("cancelled")
            .kind(),
        RemoteTransportErrorKind::OperationCancelled
    );
}

#[test]
fn accepted_h2_shutdown_waits_for_domain_callback_instead_of_detaching_it() {
    let fixture = Fixture::new(RemoteTransportTimeouts::default());
    fixture.domain.hold.store(true, Ordering::Release);
    let endpoint = fixture.listener.local_addr().expect("address");
    let pin = fixture.pin.clone();
    let range = fixture.range();
    let client = thread::spawn(move || {
        runtime().block_on(async {
            let client = BinaryDataClient::connect(endpoint, &pin, BinaryDataLimits::default())
                .await
                .expect("H2");
            let _ = client.download("synthetic-ticket", &range).await;
            drop(client);
        })
    });
    let pending = pending(&fixture.listener);
    let socket = pending.shutdown_socket().expect("same shutdown handle");
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = finished.clone();
    let server = fixture.binary.clone();
    let worker = thread::spawn(move || {
        let runtime = runtime();
        let RemoteNegotiatedConnection::Binary(tls) = runtime
            .block_on(pending.complete_negotiated_with_cancellation(&worker_stop))
            .expect("negotiate")
        else {
            panic!("H2")
        };
        let _ = runtime.block_on(server.serve_accepted(tls, worker_stop));
        worker_finished.store(true, Ordering::Release);
    });
    fixture
        .entered
        .recv_timeout(Duration::from_secs(2))
        .expect("actual domain callback running");
    stop.store(true, Ordering::Release);
    let _ = socket.shutdown(Shutdown::Both);
    thread::sleep(Duration::from_millis(160));
    assert!(
        !finished.load(Ordering::Acquire),
        "request timeout/shutdown cannot release a live domain lifetime"
    );
    *fixture.domain.released.lock().expect("release") = true;
    fixture.domain.wake.notify_all();
    worker.join().expect("worker drained");
    client.join().expect("client closed");
    assert!(finished.load(Ordering::Acquire));
}
