use super::*;
use crate::{build_h2_server_config, generate_tls_identity};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Condvar, Mutex};
use tokio::task::JoinHandle;
use yichen_contracts::{TransferActor, TransferChecksumAlgorithm, UnifiedTransferIdentity};

const SERVER: &str = "0123456789abcdef0123456789abcdef";

#[path = "binary_range_activity_tests.rs"]
mod activity_tests;

struct Authority {
    descriptor: UnifiedTransferDescriptor,
    revoked: AtomicBool,
    expired: AtomicBool,
    checks: AtomicUsize,
}

struct PersonalAuthority {
    binding:yichen_contracts::PersonalAppearanceTransferBinding,
    context:AuthenticatedTransferContext,descriptor:UnifiedTransferDescriptor,revoked:AtomicBool,
}
impl BinaryTransferAuthority for PersonalAuthority {
    fn authorize(&self,ticket:&str,range:&BinaryRangeRequest)->Result<AuthorizedBinaryTransfer,BinaryDataError>{
        if ticket!="personal-fixture-ticket"{return Err(BinaryDataError::Unauthorized);}
        let mut descriptor=self.descriptor.clone();descriptor.direction=range.direction;
        let grant=AuthorizedBinaryTransfer {context:self.context.clone(),descriptor,ticket_binding:"personal-original-task-ticket".into(),
            expires_at:std::time::SystemTime::now()+Duration::from_secs(30)};
        self.reauthorize(&grant,range)?;Ok(grant)
    }
    fn reauthorize(&self,grant:&AuthorizedBinaryTransfer,_:&BinaryRangeRequest)->Result<(),BinaryDataError>{
        if self.revoked.load(Ordering::Acquire){return Err(BinaryDataError::Revoked);}
        if grant.context!=self.context{return Err(BinaryDataError::Unauthorized);}
        self.binding.validate_task(&grant.descriptor,&grant.context.actor).map_err(|_|BinaryDataError::Unauthorized)
    }
}
impl PersonalAppearanceSourceAuthority for PersonalAuthority {
    fn authorize_personal_source(&self,grant:&AuthorizedBinaryTransfer,range:&BinaryRangeRequest)->Result<NativePersonalAppearanceSourceGrant,BinaryDataError>{
        self.reauthorize(grant,range)?;
        NativePersonalAppearanceSourceGrant::capture_from_native_task(self.binding.clone(),grant.context.clone(),grant.descriptor.clone())
    }
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn personal_appearance_source_scoped_h2_bytes_and_cross_scope_fail_closed(){
    use yichen_contracts::{PdiHostSourceRefV1,PdiSoftwareSourceRefV1,PersonalAppearanceTransferAsset,PersonalAppearanceTransferBinding};
    let bytes=include_bytes!("../../../apps/yichen-desktop/src-tauri/icons/32x32.png").to_vec();
    let host=PdiHostSourceRefV1 {person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"original-host/workspace".into()};
    let binding=PersonalAppearanceTransferBinding {host_source_ref:host.clone(),source_ref:PdiSoftwareSourceRefV1 {person_id:"a".repeat(64),
        device_id:"c".repeat(32),source_workspace_id:"original-source/workspace".into(),software_id:"beichen".into()},content_version:"d".repeat(64),
        asset:PersonalAppearanceTransferAsset {asset_id:"e".repeat(32),sha256:digest(&bytes),byte_length:bytes.len() as u64,mime_type:"image/png".into()}};
    let context=AuthenticatedTransferContext {source_id:binding.source_id().unwrap(),actor:TransferActor::TrustedDevice {owner_id:"a".repeat(64),
        device_id:"c".repeat(32)},session_binding:"original-pdi-authenticated-session".into(),connection_epoch:7};
    let descriptor=UnifiedTransferDescriptor {identity:yichen_contracts::canonical_transfer_identity(&context.source_id,&context.actor,"original-operation").unwrap(),
        direction:TransferDirection::Download,source:binding.object().unwrap(),sink:binding.object().unwrap(),total_bytes:bytes.len() as u64,
        chunk_bytes:4096,checksum_algorithm:TransferChecksumAlgorithm::Sha256,expected_sha256:Some(digest(&bytes))};
    let authority=Arc::new(PersonalAuthority {binding:binding.clone(),context:context.clone(),descriptor:descriptor.clone(),revoked:AtomicBool::new(false)});
    let domain=Arc::new(Domain {bytes:bytes.clone(),staged:Mutex::new(BTreeMap::new()),reads:AtomicUsize::new(0),stage_calls:AtomicUsize::new(0),
        lose_stage_ack:AtomicBool::new(false),hold:AtomicBool::new(false),released:Mutex::new(false),release:Condvar::new(),entered:Notify::new()});
    let identity=generate_tls_identity(SERVER).unwrap();
    let tls=build_h2_server_config(identity.certificate_der(),identity.private_key_pkcs8_der()).unwrap();
    let pinned=PinnedServerCertificate::new(SERVER,identity.certificate_der().to_vec(),identity.fingerprint().clone()).unwrap();
    let server=BinaryDataServer::new_personal_appearance(host.clone(),identity.server_name().into(),tls,authority.clone(),Some(domain.clone()),BinaryDataLimits::default()).unwrap();
    let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();let endpoint=listener.local_addr().unwrap();
    let (shutdown,signal)=watch::channel(false);let serving=server.clone();let task=tokio::spawn(async move{serving.serve(listener,signal).await});
    let mut client=BinaryDataClient::connect(endpoint,&pinned,BinaryDataLimits::default()).await.unwrap();
    let mut received=Vec::new();let mut offset=0;
    while offset<descriptor.total_bytes {
        let length=descriptor.chunk_length(offset).unwrap();
        let mut range=BinaryRangeRequest {transfer_id:descriptor.identity.transfer_id.clone(),object:descriptor.source.clone(),direction:TransferDirection::Download,offset,length};
        let chunk=client.download("personal-fixture-ticket",&range).await.unwrap();received.extend(chunk.bytes);
        range.direction=TransferDirection::Upload;
        let chunk=&bytes[offset as usize..offset as usize+length as usize];
        assert_eq!(client.upload("personal-fixture-ticket",&range,chunk,&digest(chunk)).await.unwrap(),digest(chunk));offset+=u64::from(length);
    }
    assert_eq!(received,bytes);assert_eq!(domain.staged.lock().unwrap().values().flatten().copied().collect::<Vec<_>>(),bytes);
    let range=BinaryRangeRequest {transfer_id:descriptor.identity.transfer_id.clone(),object:descriptor.source.clone(),direction:TransferDirection::Download,
        offset:0,length:descriptor.chunk_length(0).unwrap()};
    let grant=authority.authorize("personal-fixture-ticket",&range).unwrap();
    let scope=server.personal_source_scope.as_ref().unwrap();
    validate_personal_appearance_grant(&grant,&range,scope).unwrap();
    assert!(validate_grant(&grant,&range,"fixed-server-source").is_err());
    let mut other_host=host;other_host.device_id="f".repeat(32);
    let wrong_scope=PersonalAppearanceSourceScope {host:other_host,authority:authority.clone()};
    assert!(validate_personal_appearance_grant(&grant,&range,&wrong_scope).is_err());
    let mut changed=grant.clone();changed.context.source_id="other-source".into();assert!(validate_personal_appearance_grant(&changed,&range,scope).is_err());
    let mut changed=grant.clone();changed.context.actor=TransferActor::TrustedDevice {owner_id:"a".repeat(64),device_id:"f".repeat(32)};
    assert!(validate_personal_appearance_grant(&changed,&range,scope).is_err());
    let mut changed=grant.clone();changed.descriptor.source.domain="component.file_asset".into();assert!(validate_personal_appearance_grant(&changed,&range,scope).is_err());
    authority.revoked.store(true,Ordering::Release);assert!(client.download("personal-fixture-ticket",&range).await.is_err());
    client.close_until(Instant::now()+Duration::from_secs(2)).await.unwrap();shutdown.send(true).unwrap();task.await.unwrap().unwrap();
}
impl BinaryTransferAuthority for Authority {
    fn authorize(
        &self,
        ticket: &str,
        _: &BinaryRangeRequest,
    ) -> Result<AuthorizedBinaryTransfer, BinaryDataError> {
        let direction = match ticket {
            "synthetic-download" => TransferDirection::Download,
            "synthetic-upload" => TransferDirection::Upload,
            _ => return Err(BinaryDataError::Unauthorized),
        };
        if self.revoked.load(Ordering::Acquire) {
            return Err(BinaryDataError::Revoked);
        }
        let mut descriptor = self.descriptor.clone();
        descriptor.direction = direction;
        Ok(AuthorizedBinaryTransfer {
            descriptor,
            ticket_binding: "host-ticket-reference".into(),
            expires_at: if self.expired.load(Ordering::Acquire) {
                std::time::SystemTime::UNIX_EPOCH
            } else {
                std::time::SystemTime::now() + Duration::from_secs(30)
            },
            context: AuthenticatedTransferContext {
                source_id: "trusted-source".into(),
                actor: TransferActor::ServerMember {
                    member_id: "canonical-member".into(),
                    device_id: "device-1".into(),
                },
                session_binding: "current-session".into(),
                connection_epoch: 1,
            },
        })
    }
    fn reauthorize(
        &self,
        _: &AuthorizedBinaryTransfer,
        _: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        self.checks.fetch_add(1, Ordering::AcqRel);
        if self.revoked.load(Ordering::Acquire) {
            Err(BinaryDataError::Revoked)
        } else {
            Ok(())
        }
    }
}
struct Domain {
    bytes: Vec<u8>,
    staged: Mutex<BTreeMap<u64, Vec<u8>>>,
    reads: AtomicUsize,
    stage_calls: AtomicUsize,
    lose_stage_ack: AtomicBool,
    hold: AtomicBool,
    released: Mutex<bool>,
    release: Condvar,
    entered: tokio::sync::Notify,
}
impl Domain {
    fn unblock(&self) {
        *self.released.lock().expect("release") = true;
        self.release.notify_all();
    }
}
impl BinaryTransferDomain for Domain {
    fn read_chunk(
        &self,
        _: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<Vec<u8>, BinaryDataError> {
        self.reads.fetch_add(1, Ordering::AcqRel);
        self.entered.notify_one();
        if self.hold.load(Ordering::Acquire) {
            let released = self.released.lock().expect("gate");
            let (_released, timed) = self
                .release
                .wait_timeout_while(released, Duration::from_secs(2), |released| !*released)
                .expect("bounded gate");
            if timed.timed_out() {
                return Err(BinaryDataError::Timeout);
            }
        }
        Ok(
            self.bytes[request.offset as usize..request.offset as usize + request.length as usize]
                .to_vec(),
        )
    }
    fn stage_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
        bytes: &[u8],
        _: &str,
        authority: &dyn BinaryTransferAuthority,
    ) -> Result<(), BinaryDataError> {
        let mut staged = self.staged.lock().expect("effect lock");
        authority.reauthorize(grant, request)?;
        if let Some(previous) = staged.get(&request.offset) {
            if previous != bytes {
                return Err(BinaryDataError::Conflict);
            }
        }
        staged.insert(request.offset, bytes.to_vec());
        self.stage_calls.fetch_add(1, Ordering::AcqRel);
        if self.lose_stage_ack.load(Ordering::Acquire) {
            Err(BinaryDataError::Unavailable)
        } else {
            Ok(())
        }
    }
}

struct Fixture {
    server: BinaryDataServer,
    endpoint: SocketAddr,
    pinned: PinnedServerCertificate,
    authority: Arc<Authority>,
    domain: Arc<Domain>,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<Result<(), BinaryDataError>>,
    handshake_gate: Option<Arc<HandshakeGate>>,
}

#[derive(Default)]
struct HandshakeGate {
    entered: Notify,
    release: Notify,
}

async fn serve_with_rotation_handshake_gate(
    server: BinaryDataServer,
    listener: TcpListener,
    mut shutdown: watch::Receiver<bool>,
    gate: Arc<HandshakeGate>,
) -> Result<(), BinaryDataError> {
    let mut accepted_count = 0;
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            changed = shutdown.changed() => { if changed.is_err() || *shutdown.borrow() { break; } },
            joined = tasks.join_next(), if !tasks.is_empty() => { let _ = joined; },
            accepted = listener.accept() => {
                let (socket, _) = accepted.map_err(|_| BinaryDataError::Unavailable)?;
                accepted_count += 1;
                let Ok(permit) = server.connections.clone().try_acquire_owned() else { drop(socket); continue; };
                let server = server.clone();
                let gate = gate.clone();
                let hold = accepted_count == 2;
                tasks.spawn(async move {
                    let _permit = permit;
                    if hold {
                        gate.entered.notify_one();
                        gate.release.notified().await;
                    }
                    let _ = timeout(server.limits.connection_lifetime, server.serve_connection(socket)).await;
                });
            }
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

impl Fixture {
    async fn new(bytes: Vec<u8>, chunk_bytes: u32, limits: BinaryDataLimits, closed: bool) -> Self {
        Self::with_handshake_gate(bytes, chunk_bytes, limits, closed, None).await
    }

    async fn with_handshake_gate(
        bytes: Vec<u8>,
        chunk_bytes: u32,
        limits: BinaryDataLimits,
        closed: bool,
        handshake_gate: Option<Arc<HandshakeGate>>,
    ) -> Self {
        let identity = generate_tls_identity(SERVER).expect("synthetic identity");
        let pinned = PinnedServerCertificate::new(
            SERVER,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin");
        let source = TransferObjectRef {
            domain: "pixel.asset".into(),
            object_id: "asset".into(),
            version: "immutable-v1".into(),
            binding_generation: 4,
        };
        let sink = TransferObjectRef {
            domain: "file.staging".into(),
            object_id: "target".into(),
            version: "target-v1".into(),
            binding_generation: 8,
        };
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: 1,
                source_id: "trusted-source".into(),
                transfer_id: "task".into(),
                idempotency_key: "request".into(),
            },
            direction: TransferDirection::Download,
            source,
            sink,
            total_bytes: bytes.len() as u64,
            chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(digest(&bytes)),
        };
        let authority = Arc::new(Authority {
            descriptor,
            revoked: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            checks: AtomicUsize::new(0),
        });
        let domain = Arc::new(Domain {
            bytes,
            staged: Mutex::new(BTreeMap::new()),
            reads: AtomicUsize::new(0),
            stage_calls: AtomicUsize::new(0),
            lose_stage_ack: AtomicBool::new(false),
            hold: AtomicBool::new(false),
            released: Mutex::new(false),
            release: Condvar::new(),
            entered: tokio::sync::Notify::new(),
        });
        let server = BinaryDataServer::new(
            "trusted-source".into(),
            identity.server_name().into(),
            build_h2_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("H2 TLS"),
            if closed {
                None
            } else {
                Some(authority.clone())
            },
            if closed { None } else { Some(domain.clone()) },
            limits,
        )
        .expect("server");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let endpoint = listener.local_addr().expect("address");
        let (shutdown, signal) = watch::channel(false);
        let serving = server.clone();
        let gate = handshake_gate.clone();
        let task = tokio::spawn(async move {
            if let Some(gate) = gate {
                serve_with_rotation_handshake_gate(serving, listener, signal, gate).await
            } else {
                serving.serve(listener, signal).await
            }
        });
        Self {
            server,
            endpoint,
            pinned,
            authority,
            domain,
            shutdown,
            task,
            handshake_gate,
        }
    }
    fn range(&self, offset: u64, direction: TransferDirection) -> BinaryRangeRequest {
        BinaryRangeRequest {
            transfer_id: "task".into(),
            object: if direction == TransferDirection::Download {
                self.authority.descriptor.source.clone()
            } else {
                self.authority.descriptor.sink.clone()
            },
            direction,
            offset,
            length: self
                .authority
                .descriptor
                .chunk_length(offset)
                .expect("chunk"),
        }
    }
    async fn stop(self) {
        self.domain.unblock();
        if let Some(gate) = &self.handshake_gate {
            gate.release.notify_one();
        }
        self.shutdown.send(true).expect("shutdown");
        timeout(Duration::from_secs(2), self.task)
            .await
            .expect("bounded shutdown")
            .expect("server task")
            .expect("serve");
    }
}
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime")
}

#[test]
fn binary_owned_close_joins_the_original_pump_and_never_reopens_admission() {
    runtime().block_on(async {
        let fixture = Fixture::new(b"abcdefgh".to_vec(), 4, BinaryDataLimits::default(), false).await;
        let mut client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, BinaryDataLimits::default())
            .await.unwrap();
        for offset in [0, 4] {
            client.download("synthetic-download", &fixture.range(offset, TransferDirection::Download)).await.unwrap();
        }
        let reads = fixture.domain.reads.load(Ordering::Acquire);
        assert_eq!(fixture.server.established_connections(), 1);
        client.close_until(Instant::now() + Duration::from_secs(2)).await.unwrap();
        let state = client.inner.connection.snapshot();
        assert!(state.closed && !state.current && !state.retired && !state.creating);
        assert_eq!(state.generation, 1);
        assert!(matches!(client.download("synthetic-download", &fixture.range(0, TransferDirection::Download)).await,
            Err(BinaryDataError::Unavailable)));
        client.close_until(Instant::now()).await.unwrap();
        assert_eq!(fixture.domain.reads.load(Ordering::Acquire), reads);
        assert_eq!(fixture.server.established_connections(), 1);
        fixture.stop().await;
    });
}

#[test]
fn binary_owned_close_refuses_shared_clients_and_live_ranges_without_canceling_them() {
    runtime().block_on(async {
        let fixture = Fixture::new(b"abcd".to_vec(), 4, BinaryDataLimits::default(), false).await;
        let mut client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, BinaryDataLimits::default())
            .await.unwrap();
        let other = client.clone();
        assert_eq!(client.close_until(Instant::now() + Duration::from_secs(2)).await, Err(BinaryDataError::Limited));
        assert!(!client.inner.connection.snapshot().closed);
        other.download("synthetic-download", &fixture.range(0, TransferDirection::Download)).await.unwrap();
        drop(other);
        let lease = client.inner.connection.checkout(Instant::now() + Duration::from_secs(2)).await.unwrap();
        assert_eq!(client.close_until(Instant::now() + Duration::from_secs(2)).await, Err(BinaryDataError::Limited));
        let state = client.inner.connection.snapshot();
        assert!(!state.closed && state.current && state.in_flight == 1);
        drop(lease);
        client.close_until(Instant::now() + Duration::from_secs(2)).await.unwrap();
        assert!(!client.inner.connection.snapshot().current);
        fixture.stop().await;
    });
}

#[test]
fn binary_owned_close_timeout_or_cancellation_keeps_the_exact_tail_until_join() {
    use std::{future::Future, task::Poll};
    runtime().block_on(async {
        for cancel in [false, true] {
            let fixture = Fixture::new(b"abcd".to_vec(), 4, BinaryDataLimits::default(), false).await;
            let mut client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, BinaryDataLimits::default())
                .await.unwrap();
            // Client handshake completion does not prove that the server has
            // observed the H2 preface before an immediate close aborts the pump.
            timeout(Duration::from_secs(2), async {
                while fixture.server.established_connections() == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.expect("the original server connection is established before close");
            assert_eq!(fixture.server.established_connections(), 1);
            let owner = client.inner.connection.clone();
            // This test-only sender keeps normal shutdown pending without an
            // active range, so cancellation exercises the owned close guard.
            let sender = owner.raw_sender();
            if cancel {
                let mut closing = Box::pin(client.close_until(Instant::now() + Duration::from_secs(2)));
                std::future::poll_fn(|cx| {
                    assert!(closing.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                }).await;
                drop(closing);
            } else {
                assert_eq!(client.close_until(Instant::now()).await, Err(BinaryDataError::Timeout));
            }
            let state = owner.snapshot();
            assert!(state.closed && state.retired && !state.current && !state.creating);
            drop(sender);
            client.close_until(Instant::now() + Duration::from_secs(2)).await.unwrap();
            let state = owner.snapshot();
            assert!(state.closed && !state.retired && !state.current && !state.creating);
            assert_eq!(state.generation, 1);
            assert_eq!(fixture.domain.reads.load(Ordering::Acquire), 0);
            assert_eq!(fixture.server.established_connections(), 1);
            fixture.stop().await;
        }
    });
}

#[test]
fn idle_closed_binary_sender_reconnects_same_pinned_range_without_new_stage() {
    runtime().block_on(async {
        let limits = BinaryDataLimits {
            idle_timeout: Duration::from_millis(100),
            ..BinaryDataLimits::default()
        };
        let fixture = Fixture::new(b"abcd".to_vec(), 4, limits, false).await;
        let client = BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pinned,
            BinaryDataLimits::default(),
        )
        .await
        .unwrap();
        let range = fixture.range(0, TransferDirection::Upload);
        let hash = digest(b"abcd");
        assert_eq!(
            client
                .upload("synthetic-upload", &range, b"abcd", &hash)
                .await
                .unwrap(),
            hash
        );
        let checks = fixture.authority.checks.load(Ordering::Acquire);
        // Observe actual H2 driver completion from the short server idle budget;
        // the client retains its unchanged 30s lifetime, so no guessed sleep is proof.
        timeout(Duration::from_secs(2), async {
            while !client.inner.connection.snapshot().driver_finished {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("normal idle close reaches the client driver");
        assert!(
            client.inner.connection.raw_sender().ready().await.is_err(),
            "the actual Protocol refusal is sender_ready after close"
        );
        assert_eq!(
            fixture.authority.checks.load(Ordering::Acquire),
            checks,
            "the raw closed sender never reaches the domain"
        );
        assert_eq!(
            client
                .upload("synthetic-upload", &range, b"abcd", &hash)
                .await
                .unwrap(),
            hash
        );
        assert_eq!(fixture.server.established_connections(), 2);
        assert_eq!(client.inner.connection.snapshot().generation, 2);
        assert_eq!(
            *fixture.domain.staged.lock().unwrap(),
            BTreeMap::from([(0, b"abcd".to_vec())])
        );
        drop(client);
        fixture.stop().await;
    });
}

#[test]
fn binary_owner_rotates_129_verified_ranges_without_changing_the_default_budget() {
    runtime().block_on(async {
        let bytes: Vec<u8> = (0..129 * 4).map(|index| (index % 251) as u8).collect();
        let limits = BinaryDataLimits::default();
        assert_eq!(limits.max_requests_per_connection, 64);
        assert_eq!(limits.connection_lifetime, Duration::from_secs(30));
        assert_eq!(limits.request_timeout, Duration::from_secs(10));
        let fixture = Fixture::new(bytes.clone(), 4, limits, false).await;
        let client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, limits)
            .await
            .unwrap();
        for offset in (0..bytes.len()).step_by(4) {
            let range = fixture.range(offset as u64, TransferDirection::Upload);
            let chunk = &bytes[offset..offset + 4];
            assert_eq!(
                client
                    .upload("synthetic-upload", &range, chunk, &digest(chunk))
                    .await
                    .unwrap(),
                digest(chunk)
            );
        }
        assert_eq!(
            fixture.server.established_connections(),
            3,
            "64 + 64 + 1 on the same captured pin/endpoint"
        );
        assert_eq!(
            fixture.domain.stage_calls.load(Ordering::Acquire),
            129,
            "no connection-level range replay"
        );
        let expected: BTreeMap<u64, Vec<u8>> = bytes
            .chunks(4)
            .enumerate()
            .map(|(index, chunk)| ((index * 4) as u64, chunk.to_vec()))
            .collect();
        assert_eq!(*fixture.domain.staged.lock().unwrap(), expected);
        let state = client.inner.connection.snapshot();
        assert_eq!(
            (state.generation, state.requests, state.in_flight),
            (3, 1, 0)
        );
        assert!(!state.creating && !state.retired);
        drop(client);
        fixture.stop().await;
    });
}

#[test]
fn binary_owner_rotation_waits_for_inflight_completion_or_cancelled_range_raii() {
    runtime().block_on(async {
        for cancel in [false, true] {
            let limits = BinaryDataLimits {
                max_requests_per_connection: 1,
                ..BinaryDataLimits::default()
            };
            let fixture = Fixture::new(b"abcdefgh".to_vec(), 4, limits, false).await;
            let client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, limits)
                .await
                .unwrap();
            fixture.domain.hold.store(true, Ordering::Release);
            let first_client = client.clone();
            let first_range = fixture.range(0, TransferDirection::Download);
            let first = tokio::spawn(async move {
                first_client
                    .download("synthetic-download", &first_range)
                    .await
            });
            timeout(Duration::from_secs(1), fixture.domain.entered.notified())
                .await
                .expect("real range entered its domain");
            let second_client = client.clone();
            let second_range = fixture.range(4, TransferDirection::Download);
            let second = tokio::spawn(async move {
                second_client
                    .download("synthetic-download", &second_range)
                    .await
            });
            timeout(
                Duration::from_secs(1),
                client.inner.connection.waiting.notified(),
            )
            .await
            .expect("rotation has an actual in-flight waiter");
            let state = client.inner.connection.snapshot();
            assert_eq!(
                (state.generation, state.requests, state.in_flight),
                (1, 1, 1)
            );
            assert!(!state.creating && !state.retired);
            assert_eq!(
                fixture.server.established_connections(),
                1,
                "no replacement while the accepted range is held"
            );
            if cancel {
                // Cancel only this owned Tokio range future, not a native task
                // or process. Cancellation is resource release, not a receipt.
                first.abort();
                let Err(error) = first.await else {
                    panic!("the owned range future must be canceled");
                };
                assert!(error.is_cancelled());
                fixture.domain.unblock();
            } else {
                fixture.domain.unblock();
                assert_eq!(first.await.unwrap().unwrap().bytes, b"abcd");
            }
            assert_eq!(
                timeout(Duration::from_secs(1), second)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
                    .bytes,
                b"efgh"
            );
            assert_eq!(fixture.server.established_connections(), 2);
            let state = client.inner.connection.snapshot();
            assert_eq!(
                (state.generation, state.requests, state.in_flight),
                (2, 1, 0)
            );
            assert!(
                !state.creating && !state.retired,
                "old driver is joined and cancellation leaves no rotation lease"
            );
            drop(client);
            fixture.stop().await;
        }
    });
}

#[test]
fn binary_owner_cancelled_connection_creation_releases_the_gate_without_replaying_a_range() {
    runtime().block_on(async {
        let limits = BinaryDataLimits {
            max_requests_per_connection: 1,
            ..BinaryDataLimits::default()
        };
        let gate = Arc::new(HandshakeGate::default());
        let fixture = Fixture::with_handshake_gate(
            b"abcdefgh".to_vec(),
            4,
            limits,
            false,
            Some(gate.clone()),
        )
        .await;
        let client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, limits)
            .await
            .unwrap();
        assert_eq!(
            client
                .download(
                    "synthetic-download",
                    &fixture.range(0, TransferDirection::Download)
                )
                .await
                .unwrap()
                .bytes,
            b"abcd"
        );
        let checks = fixture.authority.checks.load(Ordering::Acquire);
        let rotating_client = client.clone();
        let range = fixture.range(4, TransferDirection::Download);
        let original_range = range.clone();
        let rotating =
            tokio::spawn(
                async move { rotating_client.download("synthetic-download", &range).await },
            );
        timeout(Duration::from_secs(1), gate.entered.notified())
            .await
            .expect("replacement TCP accepted before its real TLS handshake");
        assert!(client.inner.connection.snapshot().creating);
        assert_eq!(fixture.server.established_connections(), 1);
        assert_eq!(
            fixture.authority.checks.load(Ordering::Acquire),
            checks,
            "canceled creation has sent no range"
        );
        rotating.abort();
        let Err(error) = rotating.await else {
            panic!("the owned connection creation must be canceled");
        };
        assert!(error.is_cancelled());
        let state = client.inner.connection.snapshot();
        assert_eq!(state.generation, 1);
        assert_eq!(state.in_flight, 0);
        assert!(
            !state.creating && !state.retired,
            "old driver was actually joined before the new TCP connection"
        );
        gate.release.notify_one();
        // An explicit caller may continue its identical original range. No
        // canceled request, task or effect was automatically replayed.
        assert_eq!(
            client
                .download("synthetic-download", &original_range)
                .await
                .unwrap()
                .bytes,
            b"efgh"
        );
        assert_eq!(
            fixture.server.established_connections(),
            2,
            "only two actual TLS/H2 connections, not a duplicate stage"
        );
        assert_eq!(fixture.domain.reads.load(Ordering::Acquire), 2);
        assert!(!client.inner.connection.snapshot().creating);
        drop(client);
        fixture.stop().await;
    });
}

#[test]
fn binary_owner_does_not_replay_a_sent_range_when_the_stage_ack_is_unknown() {
    runtime().block_on(async {
        let fixture = Fixture::new(b"abcd".to_vec(), 4, BinaryDataLimits::default(), false).await;
        let client = BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pinned,
            BinaryDataLimits::default(),
        )
        .await
        .unwrap();
        fixture.domain.lose_stage_ack.store(true, Ordering::Release);
        let range = fixture.range(0, TransferDirection::Upload);
        assert_eq!(
            client
                .upload("synthetic-upload", &range, b"abcd", &digest(b"abcd"))
                .await,
            Err(BinaryDataError::Unavailable)
        );
        assert_eq!(
            fixture.domain.stage_calls.load(Ordering::Acquire),
            1,
            "one real stage and no send-after-error replay"
        );
        assert_eq!(fixture.server.established_connections(), 1);
        assert_eq!(
            *fixture.domain.staged.lock().unwrap(),
            BTreeMap::from([(0, b"abcd".to_vec())])
        );
        let state = client.inner.connection.snapshot();
        assert_eq!((state.requests, state.in_flight), (1, 0));
        assert!(!state.creating && !state.retired);
        drop(client);
        fixture.stop().await;
    });
}

#[test]
fn binary_owner_range_deadline_is_bounded_by_request_and_conservative_connection_start() {
    runtime().block_on(async {
        for connection_lifetime in [Duration::from_secs(30), Duration::from_secs(1)] {
            let limits = BinaryDataLimits {
                connection_lifetime,
                ..BinaryDataLimits::default()
            };
            let fixture = Fixture::new(b"abcd".to_vec(), 4, limits, false).await;
            let before_connect = Instant::now();
            let client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, limits)
                .await
                .unwrap();
            let after_connect = Instant::now();
            let started_at = client.inner.connection.snapshot().started_at.unwrap();
            assert!(before_connect <= started_at && started_at <= after_connect);
            let request_deadline = Instant::now() + limits.request_timeout;
            let lease = client
                .inner
                .connection
                .checkout(request_deadline)
                .await
                .unwrap();
            assert_eq!(
                lease.deadline,
                request_deadline.min(started_at + limits.connection_lifetime)
            );
            assert_eq!(client.inner.connection.snapshot().in_flight, 1);
            drop(lease);
            assert_eq!(client.inner.connection.snapshot().in_flight, 0);
            assert!(matches!(
                client.inner.connection.checkout(Instant::now()).await,
                Err(BinaryDataError::Timeout)
            ));
            assert_eq!(
                client.inner.connection.snapshot().requests,
                1,
                "expired request never reserves or sends"
            );
            assert_eq!(fixture.domain.stage_calls.load(Ordering::Acquire), 0);
            drop(client);
            fixture.stop().await;
        }
    });
}

#[test]
fn tls13_h2_binary_flow_reuses_connection_and_stages_idempotently() {
    runtime().block_on(async {
        let bytes: Vec<u8> = (0..65_539).map(|index| (index % 251) as u8).collect();
        let fixture = Fixture::new(bytes.clone(), 65_536, BinaryDataLimits::default(), false).await;
        let client = BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pinned,
            BinaryDataLimits::default(),
        )
        .await
        .expect("real TLS/H2");
        let first = client
            .download(
                "synthetic-download",
                &fixture.range(0, TransferDirection::Download),
            )
            .await
            .expect("first binary range");
        let tail = client
            .download(
                "synthetic-download",
                &fixture.range(65_536, TransferDirection::Download),
            )
            .await
            .expect("tail range");
        assert_eq!([first.bytes, tail.bytes].concat(), bytes);
        assert_eq!(
            fixture.server.established_connections(),
            1,
            "multiple streams share a real TLS/H2 connection"
        );
        assert_eq!(
            fixture.authority.checks.load(Ordering::Acquire),
            4,
            "current authorization around each domain read"
        );
        let upload = fixture.range(65_536, TransferDirection::Upload);
        for _ in 0..2 {
            assert_eq!(
                client
                    .upload(
                        "synthetic-upload",
                        &upload,
                        &bytes[65_536..],
                        &digest(&bytes[65_536..])
                    )
                    .await
                    .expect("staging ACK"),
                digest(&bytes[65_536..])
            );
        }
        assert_eq!(fixture.domain.staged.lock().expect("staging").len(), 1);
        // No network API here exposes final publication or creates a commit receipt.
        drop(client);
        fixture.stop().await;
    });
}

#[test]
fn wrong_pin_anonymous_default_expired_and_wrong_ticket_are_rejected_without_domain_reads() {
    runtime().block_on(async {
        let fixture = Fixture::new(b"abcd".to_vec(), 4, BinaryDataLimits::default(), false).await;
        let rogue = generate_tls_identity(SERVER).expect("wrong synthetic certificate");
        let wrong_pin = PinnedServerCertificate::new(
            SERVER,
            rogue.certificate_der().to_vec(),
            rogue.fingerprint().clone(),
        )
        .expect("different pin");
        assert!(matches!(
            BinaryDataClient::connect(fixture.endpoint, &wrong_pin, BinaryDataLimits::default())
                .await,
            Err(BinaryDataError::Tls)
        ));
        let client = BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pinned,
            BinaryDataLimits::default(),
        )
        .await
        .expect("client");
        let range = fixture.range(0, TransferDirection::Download);
        for ticket in ["", "bad-ticket", "synthetic-upload"] {
            assert!(matches!(
                client.download(ticket, &range).await,
                Err(BinaryDataError::Unauthorized)
            ));
        }
        fixture.authority.expired.store(true, Ordering::Release);
        assert!(matches!(
            client.download("synthetic-download", &range).await,
            Err(BinaryDataError::Unauthorized)
        ));
        assert_eq!(fixture.domain.reads.load(Ordering::Acquire), 0);
        drop(client);
        fixture.stop().await;
        let closed = Fixture::new(b"abcd".to_vec(), 4, BinaryDataLimits::default(), true).await;
        let client =
            BinaryDataClient::connect(closed.endpoint, &closed.pinned, BinaryDataLimits::default())
                .await
                .expect("TLS is not auth");
        assert!(matches!(
            client
                .download(
                    "synthetic-download",
                    &closed.range(0, TransferDirection::Download)
                )
                .await,
            Err(BinaryDataError::Unauthorized)
        ));
        assert_eq!(closed.domain.reads.load(Ordering::Acquire), 0);
        drop(client);
        closed.stop().await;
    });
}

#[test]
fn malformed_ranges_versions_and_bad_local_upload_digest_never_reach_domain() {
    runtime().block_on(async {
        let fixture =
            Fixture::new(b"abcdefgh".to_vec(), 4, BinaryDataLimits::default(), false).await;
        let client = BinaryDataClient::connect(
            fixture.endpoint,
            &fixture.pinned,
            BinaryDataLimits::default(),
        )
        .await
        .expect("client");
        for case in 0..4 {
            let mut range = fixture.range(0, TransferDirection::Download);
            match case {
                0 => range.offset = 1,
                1 => range.length = 3,
                2 => range.object.version = "wrong".into(),
                _ => range.object.binding_generation += 1,
            }
            assert!(client.download("synthetic-download", &range).await.is_err());
        }
        assert!(matches!(
            client
                .upload(
                    "synthetic-upload",
                    &fixture.range(0, TransferDirection::Upload),
                    b"abcd",
                    &digest(b"DIFF")
                )
                .await,
            Err(BinaryDataError::Integrity)
        ));
        assert_eq!(fixture.domain.reads.load(Ordering::Acquire), 0);
        assert!(fixture.domain.staged.lock().expect("staging").is_empty());
        drop(client);
        fixture.stop().await;
    });
}

#[test]
fn revocation_after_read_and_global_range_limit_are_enforced_on_same_connection() {
    runtime().block_on(async {
        let limits = BinaryDataLimits {
            max_active_ranges: 1,
            ..BinaryDataLimits::default()
        };
        let fixture = Fixture::new(b"abcdefgh".to_vec(), 4, limits, false).await;
        let client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, limits)
            .await
            .expect("client");
        fixture.domain.hold.store(true, Ordering::Release);
        let first_client = client.clone();
        let first_range = fixture.range(0, TransferDirection::Download);
        let first = tokio::spawn(async move {
            first_client
                .download("synthetic-download", &first_range)
                .await
        });
        timeout(Duration::from_secs(1), fixture.domain.entered.notified())
            .await
            .expect("entered domain");
        assert!(matches!(
            client
                .download(
                    "synthetic-download",
                    &fixture.range(4, TransferDirection::Download)
                )
                .await,
            Err(BinaryDataError::Limited)
        ));
        fixture.authority.revoked.store(true, Ordering::Release);
        fixture.domain.unblock();
        assert!(matches!(
            first.await.expect("task"),
            Err(BinaryDataError::Unauthorized)
        ));
        assert!(matches!(
            client
                .download(
                    "synthetic-download",
                    &fixture.range(4, TransferDirection::Download)
                )
                .await,
            Err(BinaryDataError::Unauthorized)
        ));
        assert_eq!(fixture.server.established_connections(), 1);
        drop(client);
        fixture.stop().await;
    });
}

fn raw_upload_request(
    client: &BinaryDataClient,
    range: &BinaryRangeRequest,
    content_length: usize,
) -> Request<()> {
    Request::builder()
        .method(Method::PUT)
        .uri(format!("{}{PATH}", client.inner.origin))
        .header(TICKET, "synthetic-upload")
        .header("x-yichen-transfer", "task")
        .header("x-yichen-domain", &range.object.domain)
        .header("x-yichen-object", &range.object.object_id)
        .header("x-yichen-version", &range.object.version)
        .header(
            "x-yichen-binding-generation",
            range.object.binding_generation.to_string(),
        )
        .header("x-yichen-offset", "0")
        .header("x-yichen-length", "4")
        .header("content-length", content_length.to_string())
        .header("content-type", "application/octet-stream")
        .header(DIGEST, digest(b"abcd"))
        .body(())
        .expect("raw request")
}

#[test]
fn encoded_oversized_short_and_slow_bodies_are_not_staged() {
    runtime().block_on(async {
        let limits = BinaryDataLimits {
            request_timeout: Duration::from_millis(150),
            ..BinaryDataLimits::default()
        };
        let fixture = Fixture::new(b"abcd".to_vec(), 4, limits, false).await;
        let client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, limits)
            .await
            .expect("client");
        let range = fixture.range(0, TransferDirection::Upload);
        for case in 0..4 {
            let mut request = raw_upload_request(&client, &range, 4);
            if case == 0 {
                request
                    .headers_mut()
                    .insert("content-encoding", http::HeaderValue::from_static("gzip"));
            }
            let lease = client
                .inner
                .connection
                .checkout(Instant::now() + Duration::from_secs(1))
                .await
                .expect("raw lease");
            let mut sender = lease.sender.clone().ready().await.expect("ready");
            let (response, mut body) = sender.send_request(request, false).expect("raw stream");
            if case < 3 {
                let _ = body.send_data(
                    Bytes::from_static(if case == 1 {
                        b"abcde"
                    } else if case == 2 {
                        b"abc"
                    } else {
                        b"abcd"
                    }),
                    true,
                );
            } else {
                body.send_data(Bytes::from_static(b"a"), false)
                    .expect("partial body");
            }
            match timeout(Duration::from_secs(1), response)
                .await
                .expect("bounded response")
            {
                Ok(response) => {
                    assert!(!response.status().is_success());
                    assert!(response.body().is_end_stream());
                }
                Err(_) => {}
            }
        }
        assert!(fixture.domain.staged.lock().expect("staging").is_empty());
        drop(client);
        fixture.stop().await;
    });
}

#[test]
fn bulk_domain_work_does_not_hold_native_control_capacity() {
    runtime().block_on(async {
        let limits = BinaryDataLimits {
            max_active_ranges: 1,
            ..BinaryDataLimits::default()
        };
        let fixture = Fixture::new(b"abcd".to_vec(), 4, limits, false).await;
        let client = BinaryDataClient::connect(fixture.endpoint, &fixture.pinned, limits)
            .await
            .expect("bulk client");
        fixture.domain.hold.store(true, Ordering::Release);
        let range = fixture.range(0, TransferDirection::Download);
        let pending =
            tokio::spawn(async move { client.download("synthetic-download", &range).await });
        timeout(Duration::from_secs(1), fixture.domain.entered.notified())
            .await
            .expect("bulk occupied");
        let identity = generate_tls_identity(SERVER).expect("control identity");
        let pinned = PinnedServerCertificate::new(
            SERVER,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("control pin");
        let listener = crate::RemoteTlsListener::bind(
            "127.0.0.1:0".parse().expect("address"),
            crate::build_server_config(
                identity.certificate_der(),
                identity.private_key_pkcs8_der(),
            )
            .expect("control TLS"),
            crate::RemoteTransportTimeouts::default(),
        )
        .expect("listener");
        let address = listener.local_addr().expect("control address");
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(mut connection) = listener.accept().expect("accept") {
                    let request: serde_json::Value = connection.receive().expect("control request");
                    connection.send(&request).expect("control response");
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let pool = crate::RemoteControlPool::default();
        let key = crate::RemoteControlKey {
            source_id: "control-source".into(),
            principal_id: "member".into(),
            device_id: "device".into(),
            identity_epoch: "epoch".into(),
            session_binding_digest: digest(b"session"),
            lane: crate::ControlLane::Control,
        };
        let started = std::time::Instant::now();
        let mut control = pool
            .checkout(key, &pinned, &[format!("https://{address}")])
            .expect("reserved control");
        control.send(&serde_json::json!({"ping": 1})).expect("send");
        assert_eq!(
            control.receive::<serde_json::Value>().expect("receive"),
            serde_json::json!({"ping": 1})
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(control);
        server.join().expect("control listener clean");
        fixture.domain.unblock();
        assert!(pending.await.expect("bulk task").is_ok());
        fixture.stop().await;
    });
}
