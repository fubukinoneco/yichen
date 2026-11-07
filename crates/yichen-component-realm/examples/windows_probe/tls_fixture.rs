use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, Stream, StreamOwned,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName},
    server::Acceptor,
};
use sha2::{Digest, Sha256};

use super::ProbeThreads;

pub(super) struct TlsFixture {
    server: Arc<ServerConfig>,
    certificate: CertificateDer<'static>,
}

struct Attempt {
    started: Instant,
    phase: &'static str,
}

impl Attempt {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            phase: "created",
        }
    }

    fn run<T>(
        &mut self,
        phase: &'static str,
        operation: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        self.phase = phase;
        operation()
    }

    fn failure(&self, error: &io::Error) -> serde_json::Value {
        // Error text may contain payloads/addresses; retain only bounded typed facts.
        serde_json::json!({"phase":self.phase,"kind":format!("{:?}",error.kind()),
            "raw_os_error":error.raw_os_error(),"elapsed_ms":self.started.elapsed().as_millis()})
    }
}

#[derive(Default)]
struct ServerEvidence {
    connections: AtomicUsize,
    client_hellos: AtomicUsize,
    handshakes: AtomicUsize,
    frames_read: AtomicUsize,
    ack_plaintext_accepted: AtomicUsize,
    ack_flushes_completed: AtomicUsize,
    handshake_errors: AtomicUsize,
    errors_omitted: AtomicUsize,
    errors: Mutex<Vec<serde_json::Value>>,
    methods: Mutex<Vec<u16>>,
}

impl ServerEvidence {
    fn error(&self, attempt: &Attempt, error: &io::Error) {
        self.handshake_errors.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut errors) = self.errors.lock() {
            if errors.len() < 8 {
                errors.push(attempt.failure(error));
            } else {
                self.errors_omitted.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "connections":self.connections.load(Ordering::Acquire),
            "client_hellos":self.client_hellos.load(Ordering::Acquire),
            "handshakes":self.handshakes.load(Ordering::Acquire),
            "frames_read":self.frames_read.load(Ordering::Acquire),
            "ack_plaintext_accepted":self.ack_plaintext_accepted.load(Ordering::Acquire),
            "ack_flushes_completed":self.ack_flushes_completed.load(Ordering::Acquire),
            "handshake_errors":self.handshake_errors.load(Ordering::Acquire),
            "errors":self.errors.lock().map(|value|value.clone()).ok(),
            "errors_omitted":self.errors_omitted.load(Ordering::Acquire),
            "methods":self.methods.lock().map(|value|value.clone()).ok(),
        })
    }
}

pub(super) struct NativeTlsControlEvidence {
    client: Mutex<serde_json::Value>,
    server: Arc<ServerEvidence>,
}

impl NativeTlsControlEvidence {
    pub(super) fn json(&self) -> serde_json::Value {
        serde_json::json!({"client":self.client.lock().map(|value|value.clone()).ok(),
            "server":self.server.json()})
    }
}

impl TlsFixture {
    pub(super) fn new() -> Result<Self, String> {
        let rcgen::CertifiedKey { cert, key_pair } =
            rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
                .map_err(|error| error.to_string())?;
        let certificate = cert.der().clone();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.clone()],
                PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into(),
            )
            .map_err(|error| error.to_string())?;
        Ok(Self {
            server: Arc::new(server),
            certificate,
        })
    }

    pub(super) fn certificate_digest(&self) -> String {
        format!("{:x}", Sha256::digest(self.certificate.as_ref()))
    }

    /// An in-memory trust store containing only this ephemeral fixture cert.
    /// Neither Windows nor WebView2 certificate policy is changed.
    pub(super) fn native_roundtrip(
        &self,
        port: u16,
        evidence: &NativeTlsControlEvidence,
    ) -> Result<(), String> {
        let mut attempt = Attempt::new();
        let result = (|| -> io::Result<()> {
            let mut roots = RootCertStore::empty();
            attempt.run("client.root_pin", || {
                roots.add(self.certificate.clone()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "fixture certificate rejected")
                })
            })?;
            let config = attempt
                .run("client.config", || {
                    ClientConfig::builder_with_provider(Arc::new(
                        rustls::crypto::ring::default_provider(),
                    ))
                    .with_safe_default_protocol_versions()
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidInput, "fixture TLS versions rejected")
                    })
                })?
                .with_root_certificates(roots)
                .with_no_client_auth();
            let name = attempt.run("client.server_name", || {
                ServerName::try_from("localhost").map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "fixture name rejected")
                })
            })?;
            let connection = attempt.run("client.connection", || {
                ClientConnection::new(Arc::new(config), name).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "fixture TLS config rejected")
                })
            })?;
            let socket = attempt.run("client.tcp_connect", || {
                TcpStream::connect_timeout(
                    &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                    Duration::from_millis(500),
                )
            })?;
            attempt.run("client.read_timeout", || {
                socket.set_read_timeout(Some(Duration::from_secs(1)))
            })?;
            attempt.run("client.write_timeout", || {
                socket.set_write_timeout(Some(Duration::from_secs(1)))
            })?;
            let mut tls = StreamOwned::new(connection, socket);
            let mut allocate = [0_u8; 20];
            allocate[0..2].copy_from_slice(&0x0003_u16.to_be_bytes());
            allocate[4..8].copy_from_slice(&[0x21, 0x12, 0xa4, 0x42]);
            attempt.run("client.allocate_write_drives_tls", || {
                tls.write_all(&allocate)
            })?;
            attempt.run("client.allocate_flush", || tls.flush())?;
            let mut reply = [0_u8; 2];
            attempt.run("client.ack_read", || tls.read_exact(&mut reply))?;
            attempt.run("client.pin_and_ack_verify", || {
                if reply != *b"ok"
                    || tls
                        .conn
                        .peer_certificates()
                        .and_then(|certs| certs.first())
                        .is_none_or(|cert| cert != &self.certificate)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "fixture pin/ack mismatch",
                    ));
                }
                Ok(())
            })
        })();
        let client = match &result {
            Ok(()) => serde_json::json!({"phase":"client.complete","complete":true,
                "elapsed_ms":attempt.started.elapsed().as_millis()}),
            Err(error) => {
                let mut value = attempt.failure(error);
                value["complete"] = serde_json::json!(false);
                value
            }
        };
        if let Ok(mut recorded) = evidence.client.lock() {
            *recorded = client;
        }
        result.map_err(|error| {
            format!(
                "{}: {:?} (os {:?})",
                attempt.phase,
                error.kind(),
                error.raw_os_error()
            )
        })
    }
}

pub(super) struct TlsTurnProbe {
    pub(super) port: u16,
    evidence: Arc<ServerEvidence>,
}

impl TlsTurnProbe {
    pub(super) fn start(workers: &mut ProbeThreads, fixture: &TlsFixture) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| error.to_string())?;
        listener
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let evidence = Arc::new(ServerEvidence::default());
        let seen = Arc::clone(&evidence);
        let running = Arc::clone(&workers.running);
        let config = Arc::clone(&fixture.server);
        workers.spawn("realm-loopback-tls-turn", move || {
            while running.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, source)) if source.ip().is_loopback() => {
                        seen.connections.fetch_add(1, Ordering::AcqRel);
                        let mut attempt = Attempt::new();
                        let result =
                            accept_owned_tls(socket, &running, &config, &seen, &mut attempt);
                        if let Err(error) = result {
                            seen.error(&attempt, &error);
                        }
                    }
                    _ => thread::sleep(Duration::from_millis(10)),
                }
            }
        })?;
        Ok(Self { port, evidence })
    }

    pub(super) fn connections(&self) -> usize {
        self.evidence.connections.load(Ordering::Acquire)
    }
    pub(super) fn client_hellos(&self) -> usize {
        self.evidence.client_hellos.load(Ordering::Acquire)
    }
    pub(super) fn json(&self) -> serde_json::Value {
        self.evidence.json()
    }

    pub(super) fn control_evidence(&self) -> Arc<NativeTlsControlEvidence> {
        Arc::new(NativeTlsControlEvidence {
            client: Mutex::new(serde_json::json!({"phase":"client.not_started","complete":false})),
            server: Arc::clone(&self.evidence),
        })
    }
}

struct BoundedSocket<'a> {
    socket: TcpStream,
    running: &'a AtomicBool,
    deadline: Instant,
}

impl BoundedSocket<'_> {
    fn check(&self) -> io::Result<()> {
        check_owned_io(self.running, self.deadline)
    }
}

fn check_owned_io(running: &AtomicBool, deadline: Instant) -> io::Result<()> {
    if !running.load(Ordering::Acquire) || Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "owned TLS fixture ended",
        ));
    }
    Ok(())
}

impl Read for BoundedSocket<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.socket.read(bytes)
    }
}
impl Write for BoundedSocket<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check()?;
        self.socket.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.check()?;
        self.socket.flush()
    }
}

fn configure_accepted_tls_socket(socket: &TcpStream, attempt: &mut Attempt) -> io::Result<()> {
    // Winsock accept inherits the nonblocking listener mode. This synchronous
    // TLS driver needs a blocking stream with the original bounded timeouts.
    attempt.run("server.blocking_mode", || socket.set_nonblocking(false))?;
    attempt.run("server.read_timeout", || {
        socket.set_read_timeout(Some(Duration::from_millis(200)))
    })?;
    attempt.run("server.write_timeout", || {
        socket.set_write_timeout(Some(Duration::from_millis(200)))
    })
}

fn accept_owned_tls(
    socket: TcpStream,
    running: &AtomicBool,
    config: &Arc<ServerConfig>,
    evidence: &ServerEvidence,
    attempt: &mut Attempt,
) -> io::Result<()> {
    configure_accepted_tls_socket(&socket, attempt)?;
    let mut socket = BoundedSocket {
        socket,
        running,
        deadline: Instant::now() + Duration::from_secs(1),
    };
    let mut acceptor = Acceptor::default();
    let accepted = loop {
        if attempt.run("server.client_hello_read", || {
            acceptor.read_tls(&mut socket)
        })? == 0
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        attempt.phase = "server.client_hello_parse";
        match acceptor.accept() {
            Ok(Some(accepted)) => break accepted,
            Ok(None) => {}
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "TLS ClientHello rejected",
                ));
            }
        }
    };
    // Acceptor parsed a complete ClientHello; a TCP connect alone is not counted.
    let _ = accepted.client_hello();
    evidence.client_hellos.fetch_add(1, Ordering::AcqRel);
    let mut connection = attempt.run("server.tls_config", || {
        accepted
            .into_connection(Arc::clone(config))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "TLS fixture config rejected"))
    })?;
    attempt.run("server.handshake_io", || {
        connection.complete_io(&mut socket)
    })?;
    attempt.phase = "server.handshake_complete";
    if connection.is_handshaking() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    evidence.handshakes.fetch_add(1, Ordering::AcqRel);
    let mut tls = Stream::new(&mut connection, &mut socket);
    let mut header = [0_u8; 20];
    attempt.run("server.allocate_read", || tls.read_exact(&mut header))?;
    evidence.frames_read.fetch_add(1, Ordering::AcqRel);
    if header[4..8] == [0x21, 0x12, 0xa4, 0x42]
        && let Ok(mut seen) = evidence.methods.lock()
        && seen.len() < 128
    {
        seen.push(u16::from_be_bytes([header[0], header[1]]));
    }
    attempt.run("server.ack_write", || tls.write_all(b"ok"))?;
    evidence
        .ack_plaintext_accepted
        .fetch_add(1, Ordering::AcqRel);
    attempt.run("server.ack_flush", || tls.flush())?;
    evidence
        .ack_flushes_completed
        .fetch_add(1, Ordering::AcqRel);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_io_is_revoked_before_any_socket_read_when_owner_stops() {
        let running = AtomicBool::new(false);
        assert_eq!(
            check_owned_io(&running, Instant::now() + Duration::from_secs(1))
                .expect_err("stopped owner")
                .kind(),
            io::ErrorKind::TimedOut
        );
        running.store(true, Ordering::Release);
        assert_eq!(
            check_owned_io(&running, Instant::now() - Duration::from_secs(1))
                .expect_err("expired fixture")
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(check_owned_io(&running, Instant::now() + Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn tls_failure_evidence_keeps_typed_code_but_not_error_contents() {
        let mut attempt = Attempt::new();
        attempt.phase = "client.ack_read";
        let value = attempt.failure(&io::Error::from_raw_os_error(10053));
        assert_eq!(value["phase"], "client.ack_read");
        assert_eq!(value["raw_os_error"], 10053);
        assert!(value["kind"].is_string());
        assert!(value["elapsed_ms"].is_number());
        let error = io::Error::other("private payload and endpoint must not be logged");
        assert!(
            !attempt
                .failure(&error)
                .to_string()
                .contains("private payload")
        );
        let server = ServerEvidence::default();
        for _ in 0..9 {
            server.error(&attempt, &error);
        }
        let logged = server.json();
        assert_eq!(
            logged["errors"].as_array().expect("bounded errors").len(),
            8
        );
        assert_eq!(logged["errors_omitted"], 1);
    }

    #[test]
    fn native_exact_pin_tls_self_control_with_owned_stage_evidence() {
        let teardown = Arc::new(super::super::TeardownEvidence::default());
        let mut workers = ProbeThreads::new(Arc::clone(&teardown));
        let fixture = TlsFixture::new().expect("owned ephemeral certificate");
        let listener =
            TlsTurnProbe::start(&mut workers, &fixture).expect("owned loopback listener");
        let evidence = listener.control_evidence();
        let result = fixture.native_roundtrip(listener.port, &evidence);
        workers.stop_join();
        let report = serde_json::json!({"native_tls_self_control":evidence.json(),
            "teardown":teardown.json(),"complete":result.is_ok()});
        println!("{report}");
        assert!(teardown.complete(), "{report}");
        assert!(
            result.is_ok(),
            "native exact-pin self-control failed: {report}"
        );
    }

    #[test]
    fn tls_self_control_resets_accepted_nonblocking_without_changing_listener_or_timeouts() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("owned listener");
        listener
            .set_nonblocking(true)
            .expect("nonblocking accept polling");
        let address = listener.local_addr().expect("owned endpoint");
        let _client = TcpStream::connect_timeout(&address, Duration::from_millis(500))
            .expect("owned idle peer");
        let (mut accepted, _) = listener.accept().expect("queued owned connection");
        accepted
            .set_nonblocking(true)
            .expect("explicit original failing mode");
        let mut byte = [0_u8; 1];
        let before = accepted.read(&mut byte).expect_err("idle nonblocking read");
        assert_eq!(before.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(before.raw_os_error(), Some(10035));
        let mut attempt = Attempt::new();
        configure_accepted_tls_socket(&accepted, &mut attempt).expect("bounded accepted stream");
        assert_eq!(
            accepted.read_timeout().expect("read timeout"),
            Some(Duration::from_millis(200))
        );
        assert_eq!(
            accepted.write_timeout().expect("write timeout"),
            Some(Duration::from_millis(200))
        );
        let started = Instant::now();
        let after = accepted
            .read(&mut byte)
            .expect_err("idle blocking read reaches original timeout");
        assert!(matches!(
            after.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ));
        assert_ne!(after.raw_os_error(), Some(10035));
        assert!(started.elapsed() >= Duration::from_millis(10));
        match listener.accept() {
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock),
            Ok(_) => panic!("unexpected extra fixture connection"),
        }
    }
}
