use super::*;
use std::sync::{Condvar, mpsc};

#[derive(Default)]
pub(super) struct EffectBlock {
    armed: AtomicBool,
    entered: Mutex<Option<mpsc::SyncSender<()>>>,
    released: Mutex<bool>,
    changed: Condvar,
}
impl EffectBlock {
    pub fn arm(&self) -> mpsc::Receiver<()> {
        let (send, receive) = mpsc::sync_channel(1);
        *self.entered.lock().unwrap() = Some(send);
        *self.released.lock().unwrap() = false;
        assert!(!self.armed.swap(true, Ordering::SeqCst));
        receive
    }
    fn before_original_fence(&self) -> Result<(), FileError> {
        if !self.armed.swap(false, Ordering::SeqCst) { return Ok(()); }
        self.entered.lock().map_err(|_| FileError::Unavailable)?.take()
            .ok_or(FileError::Unavailable)?.send(()).map_err(|_| FileError::Unavailable)?;
        let released = self.released.lock().map_err(|_| FileError::Unavailable)?;
        let (released, _) = self.changed.wait_timeout_while(released, Duration::from_secs(15), |done| !*done)
            .map_err(|_| FileError::Unavailable)?;
        if *released { Ok(()) } else { Err(FileError::Unavailable) }
    }
    pub fn release(&self) {
        *self.released.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        self.changed.notify_all();
    }
}
pub(super) struct ReleaseOnDrop(pub Arc<EffectBlock>);
impl Drop for ReleaseOnDrop { fn drop(&mut self) { self.0.release(); } }

pub(super) struct OwnedThread<T> {
    handle: Option<std::thread::JoinHandle<T>>,
    release: Arc<EffectBlock>,
}
impl<T> OwnedThread<T> {
    pub fn new(handle: std::thread::JoinHandle<T>, release: Arc<EffectBlock>) -> Self {
        Self { handle: Some(handle), release }
    }
    pub fn join(mut self) -> std::thread::Result<T> { self.handle.take().unwrap().join() }
}
impl<T> Drop for OwnedThread<T> {
    fn drop(&mut self) {
        // An assertion failure must not detach either owned runner or drop its
        // PG underneath it. Release timing only, then retain/join the original.
        self.release.release();
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() { eprintln!("original owned FIFO runner panicked; its original evidence is retained"); }
        }
    }
}

pub(super) struct RevocationAuthorization {
    pub current: Arc<MoveAuthorization>,
    pub block: Arc<EffectBlock>,
}
impl LocalFileAuthorizationPort for RevocationAuthorization {
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> { self.current.authorize(actor, target, action) }
    fn action_snapshot(&self, actor: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.current.action_snapshot(actor)
    }
    fn fenced_effect(&self, actor: &TrustedFileActor,
        checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        // Only the admitted real member predecessor pauses. Forward the exact
        // original checks and callback after release, without holding A1's S lease.
        if matches!(actor, TrustedFileActor::ServerMember { .. }) { self.block.before_original_fence()?; }
        self.current.fenced_effect(actor, checks, effect)
    }
    fn fenced_directory_move(&self, actor: &TrustedFileActor, source: &FileAuthorizationTarget,
        parent: &FileAuthorizationTarget, stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot) -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_directory_move(actor, source, parent, stamp, effect)
    }
    fn fenced_root_change(&self, actor: &TrustedFileActor, published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_root_change(actor, published, effect)
    }
    fn fenced_shared_source_attach(&self, actor: &TrustedFileActor, workspace: &str,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_shared_source_attach(actor, workspace, effect)
    }
    fn fenced_directory_binding_reconciliation(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_directory_binding_reconciliation(actor, effect)
    }
    fn fenced_directory_publication_ack(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.current.fenced_directory_publication_ack(actor, effect)
    }
    fn fenced_directory_catalog(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.current.fenced_directory_catalog(actor, effect)
    }
}

pub(super) struct ObservedGuard {
    inner: OriginalMoveGuard,
    denied: Mutex<Vec<serde_json::Value>>,
}
impl ObservedGuard {
    pub fn denied_observations(&self) -> Vec<serde_json::Value> { self.denied.lock().unwrap().clone() }
}
impl AuthorizationGuard for ObservedGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        let (result, work) = yichen_file_worker::observe_worker_reads(|| self.inner.authorize(context, descriptor, point));
        if result == Err(CoreError::AuthorizationDenied) {
            self.denied.lock().unwrap().push(serde_json::json!({
                "point":format!("{point:?}"),"identity":descriptor.identity,
                "ipc_requests":work.ipc_requests,"completed_host_commands":work.commands,
                "real_guard_forwarded_unchanged":true,"child_os_telemetry_available":false,
            }));
        }
        result
    }
}

pub(super) struct ObservedSource {
    inner: LocalFileMoveTransferSource,
    pub reads: Vec<serde_json::Value>,
}
impl TransferSource for ObservedSource {
    fn describe(&self) -> Result<yichen_transfer::core::SourceSnapshot, CoreError> { self.inner.describe() }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        // Forward the exact real directory source call and preserve its bytes
        // or error. The existing host range_reads classifies ordinary Read,
        // not this path's genuine ReadMoveFileSource command.
        let result = self.inner.read_chunk(object, offset, length);
        let observation = match &result {
            Ok(bytes) => serde_json::json!({"object":object,"offset":offset,
                "requested_length":length,"returned_length":bytes.len(),"sha256":sha(bytes),
                "real_source_forwarded_unchanged":true}),
            Err(error) => serde_json::json!({"object":object,"offset":offset,
                "requested_length":length,"error":format!("{error:?}"),
                "real_source_forwarded_unchanged":true}),
        };
        self.reads.push(observation);
        result
    }
}

pub(super) struct TestTransfer {
    pub descriptor: UnifiedTransferDescriptor,
    pub session: PersistedTransferSession,
    pub source: ObservedSource,
    pub sink: LocalFileMoveTransferSink,
    pub guard: ObservedGuard,
    pub lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
}
impl TestTransfer {
    pub fn next(&mut self) -> Result<bool, CoreError> {
        let mut sink = LeasedSink { inner: &mut self.sink, lease: self.lease.clone() };
        self.session.transfer_next(now(), Instant::now() + Duration::from_secs(10), &AtomicBool::new(false),
            &self.guard, &mut self.source, &mut sink)
    }
    pub fn verify(&mut self) -> String {
        let mut sink = LeasedSink { inner: &mut self.sink, lease: self.lease.clone() };
        self.session.verify_received(now(), &self.guard, &self.source, &mut sink).unwrap()
    }
    pub fn commit(&mut self) -> Result<TransferCommitReceipt, CoreError> {
        let mut sink = LeasedSink { inner: &mut self.sink, lease: self.lease.clone() };
        self.session.commit(now(), &self.guard, &self.source, &mut sink)
    }
}

pub(super) struct Scenario {
    pub name: &'static str,
    pub manager: Arc<LocalFileManager>,
    pub authority: Arc<RevocationAuthorization>,
    pub journal: Arc<PostgresTransferStore>,
    pub owner: TrustedFileActor,
    pub actor: TrustedFileActor,
    pub context: AuthenticatedTransferContext,
    pub request: LocalFileMutationRequest,
    pub identity: UnifiedTransferIdentity,
    pub digest: String,
    pub limits: FileTransferLimits,
    pub payload_bytes: u64,
    pub unregistered_child: LocalFileEntryView,
    pub destination: LocalFileEntryView,
    pub predecessor_entry: LocalFileEntryView,
    source_path: PathBuf,
    destination_path: PathBuf,
    policy: ServerAuthorizationSnapshot,
    started: Instant,
    // Fields drop in declaration order: manager/journal before the owned PG.
    pub fixture: fixture::Fixture,
}
impl Scenario {
    pub fn new(name: &'static str) -> Self {
        assert!(!cfg!(debug_assertions), "match the admitted normal release worker, never relax its profile");
        let preflight = physical_volume_preflight();
        let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("fixed admitted A04 normal release worker"));
        let manifest: serde_json::Value = serde_json::from_slice(&fs::read(
            executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
        let build: yichen_file_worker::FileWorkerBuildInfo = serde_json::from_value(manifest["build"].clone()).unwrap();
        assert!(build.matches_host(true)); assert_eq!(build.profile, "release");
        assert!(!build.worker_proof && !build.read_diagnostics);
        let fixture = fixture::Fixture::for_directory_move_dual();
        let started = Instant::now();
        let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
        let context = context(&fixture.authorization); context.validate().unwrap();
        let journal = Arc::new(PostgresTransferStore::new(fixture.connect_file()));
        let nonce = unique();
        let source_owned = PathBuf::from(format!("I:\\yichen-r10-directory-revocation-{nonce}"));
        let destination_owned = PathBuf::from(format!("D:\\yichen-r10-directory-revocation-{nonce}"));
        let payload_bytes = (ROOT_BODY.len() + CHILD_BODY.len()) as u64;
        // Across all three independent cases, include source, potential copy,
        // staging and the original tiny Fixture seed, not just source bytes.
        assert!(3 * (payload_bytes * 3 + 1024) <= 16 * 1024 * 1024);
        let limits = FileTransferLimits { max_object_bytes: payload_bytes, max_chunk_bytes: 8,
            ..FileTransferLimits::default() };
        let mut retained = RetainedResources::new(&fixture, &preflight, &source_owned, &destination_owned);
        fs::create_dir(&source_owned).expect("fresh exact I: synthetic root, no retry");
        let source_snapshot = snapshot(&source_owned);
        assert_eq!(source_snapshot.identity.volume(), preflight.source.identity.volume());
        retained.created("source_synthetic_root", &source_owned, source_snapshot);
        fs::create_dir(&destination_owned).expect("fresh exact D: synthetic root, no retry");
        let destination_snapshot = snapshot(&destination_owned);
        assert_eq!(destination_snapshot.identity.volume(), preflight.destination.identity.volume());
        retained.created("destination_synthetic_root", &destination_owned, destination_snapshot);
        let source_path = source_owned.join("source"); let destination_path = destination_owned.join("destination");
        fs::create_dir(&source_path).unwrap(); fs::create_dir(source_path.join("protected")).unwrap();
        fs::create_dir(source_path.join("unregistered")).unwrap(); fs::create_dir(&destination_path).unwrap();
        write_new(&destination_path.join("predecessor-source.bin"), b"p");
        write_new(&source_path.join("body.bin"), ROOT_BODY);
        write_new(&source_path.join("protected/secret.bin"), CHILD_BODY);
        let authority = Arc::new(RevocationAuthorization {
            current: Arc::new(MoveAuthorization::new(fixture.authorization.clone())),
            block: Arc::new(EffectBlock::default()),
        });
        let mut host = fixture.binding(); host.shared_server_workspace_id = None;
        let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authority.clone(),
            host, FileWorkerConfig::production(executable)).unwrap());
        *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
        let unattached = manager.shared_source_binding().unwrap();
        assert!(unattached.workspace_id.is_none()); assert_eq!(unattached.version, 0);
        let attached = manager.attach_shared_source(&owner, "dual.revoke.attach-source",
            &fixture.authorization.workspace, unattached.version).unwrap();
        assert_eq!(attached.workspace_id.as_deref(), Some(fixture.authorization.workspace.as_str()));
        assert_eq!(attached.version, 1);
        let (source_root, source_drive) = enter_physical_drive(&manager, &owner, b'I', preflight.source, &fixture, &mut retained);
        let (destination_root, destination_drive) = enter_physical_drive(&manager, &owner, b'D', preflight.destination, &fixture, &mut retained);
        assert_ne!(source_root.identity.volume(), destination_root.identity.volume());
        let source_container = child(&manager, &owner, &source_drive, source_owned.file_name().unwrap().to_str().unwrap());
        let source = child(&manager, &owner, &source_container, "source");
        let protected = child(&manager, &owner, &source, "protected");
        let unregistered_child = child(&manager, &owner, &source, "unregistered");
        let destination_container = child(&manager, &owner, &destination_drive, destination_owned.file_name().unwrap().to_str().unwrap());
        let destination = child(&manager, &owner, &destination_container, "destination");
        let source_target = bind(&manager, &owner, &source, "dual.revoke.bind-source");
        let protected_target = bind(&manager, &owner, &protected, "dual.revoke.bind-protected");
        let destination_target = bind(&manager, &owner, &destination, "dual.revoke.bind-destination");
        let policy = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![],
            file_rules: vec![rule("source", &source_target), rule("destination", &destination_target)] };
        fixture.authorization.set_member_policy(policy.clone(), "dual.revoke.initial-policy");
        let source = manager.enter_published_directory(&actor, &source_target.directory_anchor, now()).unwrap();
        let destination = manager.enter_published_directory(&actor, &destination_target.directory_anchor, now()).unwrap();
        for entry in [&source, &destination] {
            assert_eq!(entry.allowed_actions.len(), 2);
            assert!(entry.allowed_actions.contains(&ServerFileAction::List));
            assert!(entry.allowed_actions.contains(&ServerFileAction::MoveRename));
        }
        let predecessor_entry = child(&manager, &actor, &destination, "predecessor-source.bin");
        let request = request(&source, &destination);
        assert!(manager.is_cross_volume_move_request(&actor, &request, now()).unwrap());
        let identity = canonical_transfer_identity(&context.source_id, &context.actor, ALLOWED_OPERATION).unwrap();
        let digest = sha(&serde_json::to_vec(&request).unwrap());
        journal.check_canonical_intake(&identity, &context.actor, &digest).unwrap();
        write_evidence(&fixture.root, "directory-revocation-owned-inputs.json", &serde_json::json!({
            "version":1,"scenario":name,"request":request,"context":context,"identity":identity,
            "request_sha256":digest,"source_owned":source_owned,"destination_owned":destination_owned,
            "payload_bytes":payload_bytes,"chunk_bytes":8,"all_three_conservative_payload_bytes":3*(payload_bytes*3+1024),
            "source_target":source_target,"registered_child_target":protected_target,
            "destination_target":destination_target,"policy":policy,"new_unregistered_child":unregistered_child,
            "normal_worker_build":manifest["build"],"cleanup_authorized":false,
        }));
        fixture.phase("revocation-independent-owned-fixture-and-real-policy");
        Self { name, fixture, manager, authority, journal, owner, actor, context, request, identity,
            digest, limits, payload_bytes, unregistered_child, destination, predecessor_entry,
            source_path, destination_path, policy, started }
    }
    pub fn archive(&self) -> OriginalReceiptArchive<'_> {
        OriginalReceiptArchive { fixture: &self.fixture, journal: self.journal.clone(), context: self.context.clone() }
    }
    pub fn acquire_lease(&self) -> Arc<Mutex<CanonicalTransferWorkerLease>> {
        Arc::new(Mutex::new(CanonicalTransferWorkerLease::try_acquire(self.fixture.connect_file(), &self.identity)
            .unwrap().expect("the exact independent original worker lease, never a replacement identity")))
    }
    pub fn claim(&self, descriptor: &UnifiedTransferDescriptor,
        lease: &Arc<Mutex<CanonicalTransferWorkerLease>>) -> Result<(), FileError> {
        assert_eq!(descriptor.identity, self.identity);
        lease.lock().unwrap().check_original_identity(&self.identity).map_err(|_| FileError::EffectUncertain)?;
        self.journal.claim_canonical_intake(&self.identity, &self.context.actor, &self.digest)
            .map_err(|error| if error == CoreError::Conflict { FileError::Conflict } else { FileError::IntakeUncertain })
    }
    pub fn prepare_transfer(&self) -> TestTransfer {
        let lease = self.acquire_lease(); let mut claims = 0;
        let (admission, work) = yichen_file_worker::observe_worker_reads(||
            self.manager.prepare_cross_volume_move_receipted(&self.actor, &self.request, &self.context,
                self.limits, now(), |descriptor| { claims += 1; self.claim(descriptor, &lease) }));
        let LocalFileMoveAdmission::Prepared(prepared) = admission.unwrap() else {
            panic!("this independent all-allow setup must reach the real original preparation");
        };
        assert_eq!(claims, 1); assert!(work.commands.list_requests > 0);
        assert_eq!(prepared.effect.state, LocalFileEffectState::Prepared);
        assert!(prepared.effect.accepted_sequence.is_some());
        assert!(matches!(&prepared.source, LocalFileMoveTransferSource::Directory(_)));
        assert!(matches!(&prepared.sink, LocalFileMoveTransferSink::Directory(_)));
        assert_eq!(prepared.descriptor.total_bytes, self.payload_bytes);
        assert_eq!(prepared.descriptor.chunk_bytes, 8);
        let descriptor = prepared.descriptor.clone();
        let authorization = self.manager.capture_cross_volume_move_authorization(&self.actor, &descriptor, &self.context).unwrap();
        let guard = ObservedGuard { inner: OriginalMoveGuard { manager: self.manager.clone(), actor: self.actor.clone(),
            context: self.context.clone(), descriptor: descriptor.clone(), journal: self.journal.clone(),
            lease: lease.clone(), authorization }, denied: Mutex::new(Vec::new()) };
        let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();
        let mut session = PersistedTransferSession::enqueue(self.journal.clone(), scheduler, descriptor.clone(),
            self.context.clone(), &self.digest, None, prepared.staging_id.clone(), now() + 120_000,
            now(), CoreLimits::default(), &guard, TaskVisibility::Shared, Some("moved")).unwrap();
        self.manager.validate_cross_volume_file_move_task(&self.actor, &self.context, session.task()).unwrap();
        session.admit(now(), &guard).unwrap();
        write_evidence(&self.fixture.root, "directory-revocation-prepared-original.json", &serde_json::json!({
            "effect":prepared.effect,"task":task_evidence(session.task()),"claims":claims,
            "preparation_ipc_requests":work.ipc_requests,"completed_host_commands":work.commands,
            "a1_callback_reentries":self.authority.current.reentries.load(Ordering::SeqCst),
        }));
        TestTransfer { descriptor, session, source: ObservedSource { inner: prepared.source, reads: Vec::new() },
            sink: prepared.sink, guard, lease }
    }
    pub fn revoke_move(&self, operation: &str) -> serde_json::Value {
        let actor = ServerAuthorizationActor::LocalOwner(self.fixture.authorization.owner.clone());
        let before = self.fixture.authorization.store.load_member_authorization(&actor, &self.fixture.authorization.member, 100).unwrap();
        assert_eq!(before.snapshot, self.policy);
        let mut revoked = self.policy.clone();
        let source = revoked.file_rules.iter_mut().find(|rule| rule.rule_id == "source").unwrap();
        source.allow.retain(|action| *action != ServerFileAction::MoveRename);
        source.deny.push(ServerFileAction::MoveRename);
        self.fixture.authorization.set_member_policy(revoked.clone(), operation);
        let after = self.fixture.authorization.store.load_member_authorization(&actor, &self.fixture.authorization.member, 100).unwrap();
        assert_eq!(after.revision, before.revision + 1); assert_eq!(after.snapshot, revoked);
        serde_json::json!({"entry":"PostgresServerAuthorizationStore::write/EditMember",
            "operation_id":operation,"member_id":self.fixture.authorization.member,
            "before_revision":before.revision,"after_revision":after.revision,
            "before_snapshot":before.snapshot,"after_snapshot":after.snapshot,
            "source_move_revoked":true,"destination_move_retained":true,"sql_authority_writes":false})
    }
    pub fn anchors(&self) -> Vec<serde_json::Value> {
        self.fixture.connect_file().query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a ORDER BY anchor_id", &[])
            .unwrap().into_iter().map(|row| row.get(0)).collect()
    }
    pub fn intakes(&self) -> Vec<serde_json::Value> {
        self.fixture.connect_file().query("SELECT to_jsonb(i) FROM yichen_transfer.canonical_intakes i ORDER BY source_id,idempotency_key", &[])
            .unwrap().into_iter().map(|row| row.get(0)).collect()
    }
    pub fn verified_chunks(&self) -> Vec<serde_json::Value> {
        self.fixture.connect_file().query("SELECT jsonb_build_object('offset',chunk_offset,'length',chunk_length,'sha256',sha256) FROM yichen_transfer.canonical_verified_chunks WHERE source_id=$1 AND transfer_id=$2 ORDER BY chunk_offset",
            &[&self.identity.source_id, &self.identity.transfer_id]).unwrap().into_iter().map(|row| row.get(0)).collect()
    }
    pub fn phases(&self) -> Vec<serde_json::Value> {
        self.fixture.connect_file().query("SELECT to_jsonb(i) FROM yichen_local_files.directory_effect_items i WHERE operation_id=$1 ORDER BY ordinal", &[&ALLOWED_OPERATION])
            .unwrap().into_iter().map(|row| row.get(0)).collect()
    }
    pub fn operation_row(&self, operation: &str) -> serde_json::Value {
        self.fixture.connect_file().query_one("SELECT jsonb_build_object('effect',to_jsonb(e),'queue',to_jsonb(q)) FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.operation_id=$1", &[&operation]).unwrap().get(0)
    }
    pub fn original_rows(&self) -> serde_json::Value {
        self.fixture.connect_file().query_one("SELECT jsonb_build_object('effect',to_jsonb(e),'queue',to_jsonb(q),'directory',to_jsonb(d)) FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) LEFT JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE e.operation_id=$1", &[&ALLOWED_OPERATION]).unwrap().get(0)
    }
    pub fn descriptor_from_rows(&self) -> UnifiedTransferDescriptor {
        serde_json::from_value(self.original_rows()["directory"]["manifest_json"]["descriptor"].clone()).unwrap()
    }
    pub fn wait_for_real_queued_phase(&self, predecessor: u64) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let row = self.fixture.connect_file().query_opt("SELECT jsonb_build_object('effect',to_jsonb(e),'queue',to_jsonb(q)) FROM yichen_local_files.effects e JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.intent_json->>'move_operation'=$1 AND q.state='queued' ORDER BY q.sequence LIMIT 1", &[&ALLOWED_OPERATION]).unwrap();
            if let Some(row) = row {
                let value: serde_json::Value = row.get(0);
                assert!(value["queue"]["sequence"].as_u64().unwrap() > predecessor);
                assert_eq!(value["effect"]["state"], "prepared");
                assert!(value["effect"]["receipt_json"].is_null() && value["effect"]["evidence_json"].is_null());
                assert_eq!(self.operation_row(PREDECESSOR_OPERATION)["queue"]["state"], "running");
                let original = self.journal.canonical_task_by_operation(&self.identity).unwrap().unwrap();
                assert_eq!(original.progress.state, UnifiedTransferState::Committing);
                return value;
            }
            assert!(Instant::now() < deadline, "no real queued Move phase observed; release barrier on unwind, no invented queue proof");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn assert_no_publication(&self, result: &LocalFileMoveResult) {
        assert_eq!(result.effect.state, LocalFileEffectState::Rejected);
        assert!(!result.destination_applied && !result.source_recycled && !result.source_restorable);
        assert!(result.effect.entry.is_none() && result.effect.recycle_id.is_none());
        assert_eq!(fs::read(self.source_path.join("body.bin")).unwrap(), ROOT_BODY);
        assert_eq!(fs::read(self.source_path.join("protected/secret.bin")).unwrap(), CHILD_BODY);
        assert!(matches!(fs::symlink_metadata(self.destination_path.join("moved")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound));
        let phases = self.phases();
        for role in ["destination", "source", "post_manifest"] {
            let matching: Vec<_> = phases.iter().filter(|row| row["item_json"]["role"] == role).collect();
            assert_eq!(matching.len(), 1, "the exact original plan must retain its {role} phase");
            assert!(matching[0]["evidence_json"].is_null());
        }
        let row = self.original_rows();
        assert!(row["effect"]["evidence_json"]["transfer_receipt"].is_null());
        let descriptor = self.descriptor_from_rows();
        let (receipt, work) = yichen_file_worker::observe_worker_reads(||
            self.manager.lookup_cross_volume_file_move_receipt(&self.actor, &descriptor, &self.context));
        assert_eq!(receipt, Err(FileError::Conflict), "Rejected is a known failed original move, never a committed receipt");
        assert_eq!(work.ipc_requests, 0, "original receipt projection must not reopen source or stage");
        write_evidence(&self.fixture.root, "directory-revocation-original-no-receipt.json", &serde_json::json!({
            "identity":descriptor.identity,"domain_result":result,"receipt_lookup_error":"Conflict",
            "receipt_lookup_ipc":work.ipc_requests,"cleanup_performed":false,
        }));
    }
    pub fn finish(self) {
        assert_eq!(self.authority.current.reentries.load(Ordering::SeqCst), 0);
        assert!(!self.authority.block.armed.load(Ordering::SeqCst));
        let root = self.fixture.root.clone();
        let (lifecycle, elapsed) = stop(self.manager);
        write_evidence(&root, "directory-revocation-natural-worker-exit.json", &serde_json::json!({
            "version":1,"scenario":self.name,"actual_worker_exit":lifecycle.actual_exit(),
            "host_io_threads":lifecycle.snapshot().map(|value| value.host_io_threads),
            "host_supervisor_threads":lifecycle.snapshot().map(|value| value.host_supervisor_threads),
            "worker_exit_us":elapsed,"business_elapsed_ms":self.started.elapsed().as_millis(),
            "a1_callback_reentries":0,"cleanup_performed":false,"native_replay_performed":false,
        }));
        self.fixture.phase("revocation-original-evidence-and-natural-worker-host-exit");
    }
}
