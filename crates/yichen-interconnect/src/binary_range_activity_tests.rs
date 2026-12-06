use super::*;
use std::sync::Weak;

#[derive(Default)]
struct ActivityOwner {
    admission: Mutex<(bool, usize)>,
    current: Mutex<Option<Weak<dyn BinaryRangeActivity>>>,
}

impl ActivityOwner {
    fn begin(self: &Arc<Self>) -> Result<Arc<dyn BinaryRangeActivity>, BinaryDataError> {
        let mut admission = self.admission.lock().unwrap();
        if admission.0 {
            return Err(BinaryDataError::Unavailable);
        }
        admission.1 += 1;
        let activity: Arc<dyn BinaryRangeActivity> = Arc::new(Activity(self.clone()));
        *self.current.lock().unwrap() = Some(Arc::downgrade(&activity));
        Ok(activity)
    }

    fn stop(&self) {
        self.admission.lock().unwrap().0 = true;
    }
    fn active(&self) -> usize {
        self.admission.lock().unwrap().1
    }
    fn holders(&self) -> usize {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, Weak::strong_count)
    }
}

struct Activity(Arc<ActivityOwner>);
impl Drop for Activity {
    fn drop(&mut self) {
        self.0.admission.lock().unwrap().1 -= 1;
    }
}

struct OwnedAuthority {
    current: Arc<Authority>,
    activity: Arc<ActivityOwner>,
}
impl BinaryTransferAuthority for OwnedAuthority {
    fn begin_range(&self) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        self.activity.begin().map(Some)
    }
    fn authorize(
        &self,
        ticket: &str,
        request: &BinaryRangeRequest,
    ) -> Result<AuthorizedBinaryTransfer, BinaryDataError> {
        self.current.authorize(ticket, request)
    }
    fn reauthorize(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        self.current.reauthorize(grant, request)
    }
}

#[derive(Default)]
struct Tail {
    entered: Notify,
    released: Mutex<bool>,
    wake: Condvar,
    calls: AtomicUsize,
}
impl Tail {
    fn unblock(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

struct OwnedDomain {
    current: Arc<Domain>,
    activity: Arc<ActivityOwner>,
    tail: Arc<Tail>,
}
impl BinaryTransferDomain for OwnedDomain {
    fn read_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<Vec<u8>, BinaryDataError> {
        assert_eq!(self.activity.active(), 1);
        self.current.read_chunk(grant, request)
    }
    fn stage_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
        bytes: &[u8],
        sha256: &str,
        authority: &dyn BinaryTransferAuthority,
    ) -> Result<(), BinaryDataError> {
        self.current
            .stage_chunk(grant, request, bytes, sha256, authority)
    }
    fn observe_sent(
        &self,
        _: &AuthorizedBinaryTransfer,
        _: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        assert_eq!(
            self.activity.active(),
            1,
            "the original range owns its completion tail"
        );
        assert!(
            self.activity.admission.lock().unwrap().0,
            "new admission is already stopped"
        );
        self.tail.calls.fetch_add(1, Ordering::AcqRel);
        self.tail.entered.notify_one();
        let released = self.tail.released.lock().unwrap();
        let (_released, timed) = self
            .tail
            .wake
            .wait_timeout_while(released, Duration::from_secs(2), |released| !*released)
            .unwrap();
        if timed.timed_out() {
            Err(BinaryDataError::Timeout)
        } else {
            Ok(())
        }
    }
}

struct Fixture {
    client: BinaryDataClient,
    authority: Arc<Authority>,
    domain: Arc<Domain>,
    activity: Arc<ActivityOwner>,
    tail: Arc<Tail>,
    cancelled: Arc<AtomicBool>,
    child: JoinHandle<Result<(), BinaryDataError>>,
}
impl Fixture {
    async fn new(request_timeout: Duration) -> Self {
        let identity = generate_tls_identity(SERVER).unwrap();
        let pinned = PinnedServerCertificate::new(
            SERVER,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .unwrap();
        let config =
            build_h2_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .unwrap();
        let object = |domain: &str| TransferObjectRef {
            domain: domain.into(),
            object_id: "asset".into(),
            version: "immutable-v1".into(),
            binding_generation: 1,
        };
        let authority = Arc::new(Authority {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity {
                    protocol_version: 1,
                    source_id: "trusted-source".into(),
                    transfer_id: "task".into(),
                    idempotency_key: "request".into(),
                },
                direction: TransferDirection::Download,
                source: object("pixel.asset"),
                sink: object("file.staging"),
                total_bytes: 4,
                chunk_bytes: 4,
                checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                expected_sha256: Some(digest(b"data")),
            },
            revoked: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            checks: AtomicUsize::new(0),
        });
        let domain = Arc::new(Domain {
            bytes: b"data".to_vec(),
            staged: Mutex::new(BTreeMap::new()),
            reads: AtomicUsize::new(0),
            stage_calls: AtomicUsize::new(0),
            lose_stage_ack: AtomicBool::new(false),
            hold: AtomicBool::new(true),
            released: Mutex::new(false),
            release: Condvar::new(),
            entered: Notify::new(),
        });
        let activity = Arc::new(ActivityOwner::default());
        let tail = Arc::new(Tail::default());
        let server = BinaryDataServer::new(
            "trusted-source".into(),
            identity.server_name().into(),
            config.clone(),
            Some(Arc::new(OwnedAuthority {
                current: authority.clone(),
                activity: activity.clone(),
            })),
            Some(Arc::new(OwnedDomain {
                current: domain.clone(),
                activity: activity.clone(),
                tail: tail.clone(),
            })),
            BinaryDataLimits {
                request_timeout,
                ..BinaryDataLimits::default()
            },
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let child_cancelled = cancelled.clone();
        let child = tokio::spawn(async move {
            let (socket, _) = listener
                .accept()
                .await
                .map_err(|_| BinaryDataError::Unavailable)?;
            let tls = TlsAcceptor::from(config)
                .accept(socket)
                .await
                .map_err(|_| BinaryDataError::Tls)?;
            server.serve_accepted(tls, child_cancelled).await
        });
        let client = BinaryDataClient::connect(endpoint, &pinned, BinaryDataLimits::default())
            .await
            .unwrap();
        Self {
            client,
            authority,
            domain,
            activity,
            tail,
            cancelled,
            child,
        }
    }

    fn read(&self) -> JoinHandle<Result<Vec<u8>, BinaryDataError>> {
        let client = self.client.clone();
        let descriptor = self.authority.descriptor.clone();
        tokio::spawn(async move {
            let range = BinaryRangeRequest {
                transfer_id: descriptor.identity.transfer_id.clone(),
                object: descriptor.source.clone(),
                direction: TransferDirection::Download,
                offset: 0,
                length: descriptor.chunk_length(0).unwrap(),
            };
            client
                .download("synthetic-download", &range)
                .await
                .map(|chunk| chunk.bytes)
        })
    }

    async fn only_actual_callback_remains(&self) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.activity.holders() != 1 {
            assert!(
                Instant::now() < deadline,
                "canceled range must release its own clone"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(self.activity.active(), 1);
        assert!(
            !self.child.is_finished(),
            "accepted service still drains the actual callback"
        );
    }

    async fn finish(self) {
        self.domain.unblock();
        self.tail.unblock();
        self.cancelled.store(true, Ordering::Release);
        timeout(Duration::from_secs(1), self.child)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(self.activity.active(), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accepted_range_completion_tail_survives_stop_and_future_cancellation() {
    let fixture = Fixture::new(Duration::from_secs(1)).await;
    assert_eq!(
        fixture.activity.active(),
        0,
        "an idle H2 connection owns no domain activity"
    );
    let reading = fixture.read();
    timeout(Duration::from_secs(1), fixture.domain.entered.notified())
        .await
        .unwrap();
    fixture.activity.stop();
    let refused = fixture.read().await.unwrap();
    assert_eq!(refused, Err(BinaryDataError::Unavailable));
    assert_eq!(fixture.domain.reads.load(Ordering::Acquire), 1);
    fixture.domain.unblock();
    assert_eq!(reading.await.unwrap().unwrap(), b"data");
    timeout(Duration::from_secs(1), fixture.tail.entered.notified())
        .await
        .unwrap();
    assert!(
        fixture.authority.checks.load(Ordering::Acquire) >= 2,
        "current qualification still runs after stop"
    );
    fixture.cancelled.store(true, Ordering::Release);
    fixture.only_actual_callback_remains().await;
    assert_eq!(
        fixture.tail.calls.load(Ordering::Acquire),
        1,
        "completion tail is not new admission or receiver acceptance"
    );
    fixture.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_out_range_retains_running_callback_but_never_overrides_real_revocation() {
    let fixture = Fixture::new(Duration::from_millis(100)).await;
    let reading = fixture.read();
    timeout(Duration::from_secs(1), fixture.domain.entered.notified())
        .await
        .unwrap();
    fixture.activity.stop();
    fixture.authority.revoked.store(true, Ordering::Release);
    fixture.only_actual_callback_remains().await;
    assert!(reading.await.unwrap().is_err());
    let authority = fixture.authority.clone();
    let tail = fixture.tail.clone();
    fixture.finish().await;
    assert!(
        authority.checks.load(Ordering::Acquire) >= 2,
        "post-read current qualification still rejects the revoked source"
    );
    assert_eq!(
        tail.calls.load(Ordering::Acquire),
        0,
        "a timed-out/revoked read produces no send observation"
    );
}
