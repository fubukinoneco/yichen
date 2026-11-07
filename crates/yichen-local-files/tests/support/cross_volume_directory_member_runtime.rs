use super::*;

pub(super) struct PhysicalVolumes {
    pub source: StoredSnapshot,
    pub destination: StoredSnapshot,
    pub evidence: serde_json::Value,
}

pub(super) fn physical_volume_preflight() -> PhysicalVolumes {
    let inspect = |letter| {
        let drive = yichen_file_native::LogicalDrive::new(letter).unwrap();
        let connected = yichen_file_native::resolve_logical_drive(drive)
            .expect("the exact physical drive must classify before any external create");
        assert!(!connected.network, "network drives are outside this actual");
        assert_eq!(connected.path, PathBuf::from(drive.label()));
        assert_eq!(connected.source.as_os_str(), connected.path.as_os_str());
        let native = yichen_file_native::NativeDirectory::open_connected(&connected)
            .expect("strict metadata-only native drive open, never a grafted subtree");
        let snapshot = native.snapshot().unwrap();
        let continuity = native.continuity_evidence().unwrap();
        assert!(snapshot.directory && snapshot.creation_time > 0);
        assert!(snapshot.identity.id128_parts().is_some(),
            "the current production directory Move requires real local Windows FileId128");
        assert!(matches!(continuity.profile.provider,
            yichen_file_native::WindowsSourceProvider::LocalKernelVolume));
        assert_eq!(continuity.directories.len(), 1, "literal drive-root entry only");
        assert_eq!(continuity.directories[0].identity, snapshot.identity);
        assert_eq!(continuity.directories[0].creation_time, snapshot.creation_time);
        let yichen_file_native::WindowsApiEvidence::Available(volume) = continuity.profile.volume else {
            panic!("the actual native volume must supply supported local metadata");
        };
        assert!(volume.filesystem_name.to_string_lossy().eq_ignore_ascii_case("NTFS"),
            "the current production move-stream/directory implementation requires local NTFS");
        let record = serde_json::json!({
            "path": connected.path, "network": false,
            "provider": "local_kernel_volume", "snapshot": StoredSnapshot::from(snapshot),
            "filesystem": volume.filesystem_name.to_string_lossy(),
            "volume_serial": volume.volume_serial, "flags": volume.flags,
            "maximum_component_length": volume.maximum_component_length,
        });
        (StoredSnapshot::from(snapshot), record)
    };
    // No filesystem enumeration, external file content, directory create, ACL
    // operation, PostgreSQL start, or worker start precedes this decision.
    let (source, source_record) = inspect(b'I');
    let (destination, destination_record) = inspect(b'D');
    assert_ne!(source.identity.volume(), destination.identity.volume(),
        "I: and D: must be real distinct local volumes; stop without an alias fallback");
    PhysicalVolumes { source, destination, evidence: serde_json::json!({
        "actual_distinct_local_volumes": true, "source": source_record,
        "destination": destination_record, "aliases_created": false,
    }) }
}

pub(super) struct RetainedResources {
    path: PathBuf,
    value: serde_json::Value,
}

pub(super) struct OriginalReceiptArchive<'a> {
    pub fixture: &'a fixture::Fixture,
    pub journal: Arc<PostgresTransferStore>,
    pub context: AuthenticatedTransferContext,
}
pub(super) fn task_evidence(task: &yichen_transfer::CanonicalTransferTask) -> serde_json::Value {
    serde_json::json!({"descriptor": task.descriptor, "actor": task.actor,
        "request_sha256": task.request_sha256, "staging_id": task.staging_id,
        "expires_at_unix_ms": task.expires_at_unix_ms, "progress": task.progress,
        "visibility": task.visibility, "display_name": task.display_name,
        "accepted_sequence": task.accepted_sequence, "revision": task.revision,
        "sent_bytes": task.sent_bytes, "receipt": task.receipt,
        "purpose_present": task.purpose.is_some(), "receiver_intent_present": task.receiver_intent.is_some(),
        "receiver_acceptance_present": task.receiver_acceptance.is_some(),
        "userdata_finalization_present": task.userdata_finalization.is_some(),
        "created_at_unix_ms": task.created_at_unix_ms, "updated_at_unix_ms": task.updated_at_unix_ms})
}
impl Drop for OriginalReceiptArchive<'_> {
    fn drop(&mut self) {
        // Read-only after return, including panic unwinding. The isolated
        // cluster remains the authoritative original when diagnostics fail.
        let archived = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut sql = self.fixture.connect_file();
            let mut rows = |query: &str| -> Vec<serde_json::Value> {
                sql.query(query, &[]).unwrap().into_iter().map(|row| row.get(0)).collect()
            };
            let roots = rows("SELECT to_jsonb(r) FROM yichen_local_files.roots r ORDER BY root_id");
            let entity_anchors = rows("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a ORDER BY anchor_id");
            let canonical_intakes = rows("SELECT to_jsonb(i) FROM yichen_transfer.canonical_intakes i ORDER BY source_id,idempotency_key");
            let effects = rows("SELECT to_jsonb(e) FROM yichen_local_files.effects e ORDER BY actor_binding,operation_id");
            let directories = rows("SELECT to_jsonb(d) FROM yichen_local_files.directory_effects d ORDER BY actor_binding,operation_id");
            let phases = rows("SELECT to_jsonb(i) FROM yichen_local_files.directory_effect_items i ORDER BY actor_binding,operation_id,ordinal");
            let reservations = rows("SELECT to_jsonb(r) FROM yichen_local_files.private_control_reservations r ORDER BY actor_binding,operation_id");
            let tasks: Vec<_> = [DENIED_OPERATION, ALLOWED_OPERATION].into_iter().map(|operation| {
                let identity = canonical_transfer_identity(&self.context.source_id, &self.context.actor, operation).unwrap();
                match self.journal.canonical_task_by_operation(&identity) {
                    Ok(task) => serde_json::json!({"identity": identity, "task": task.as_ref().map(task_evidence)}),
                    Err(error) => serde_json::json!({"identity": identity, "lookup_error": format!("{error:?}")}),
                }
            }).collect();
            serde_json::json!({"version": 1, "diagnostic_only": true,
                "cleanup_performed": false, "original_context": self.context,
                "roots": roots, "effects": effects, "directory_plans": directories, "phases": phases,
                "entity_anchors": entity_anchors, "canonical_intakes": canonical_intakes,
                "private_reservations": reservations, "canonical_tasks": tasks})
        }));
        match archived {
            Ok(value) => {
                let path = self.fixture.root.join("cross-volume-directory-original-facts-at-return.json");
                let saved = (|| -> std::io::Result<()> {
                    let bytes = serde_json::to_vec_pretty(&value).map_err(std::io::Error::other)?;
                    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
                    file.write_all(&bytes)?;
                    file.sync_all()
                })();
                if let Err(error) = saved {
                    eprintln!("original receipt diagnostic archive failed; retained isolated PG is authoritative: {error}");
                }
            }
            Err(_) => eprintln!("original receipt diagnostic query failed; retained isolated PG is authoritative"),
        }
    }
}
impl RetainedResources {
    pub fn new(fixture: &fixture::Fixture, preflight: &PhysicalVolumes,
        source: &Path, destination: &Path) -> Self {
        let path = fixture.root.join("cross-volume-directory-retained-resources.json");
        let result = Self { path, value: serde_json::json!({
            "version": 1, "cleanup_authorized": false, "cleanup_performed": false,
            "preflight": preflight.evidence, "resources": [
                {"role": "source_synthetic_root", "path": source, "state": "planned"},
                {"role": "destination_synthetic_root", "path": destination, "state": "planned"},
            ], "bound_roots": {}, "private_reservations": [],
        }) };
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&result.path).unwrap();
        file.write_all(&serde_json::to_vec_pretty(&result.value).unwrap()).unwrap();
        file.sync_all().unwrap();
        result
    }
    fn save(&self) {
        let mut file = fs::OpenOptions::new().write(true).truncate(true).open(&self.path).unwrap();
        file.write_all(&serde_json::to_vec_pretty(&self.value).unwrap()).unwrap();
        file.sync_all().unwrap();
    }
    pub fn created(&mut self, role: &str, path: &Path, snapshot: StoredSnapshot) {
        let resources = self.value["resources"].as_array_mut().unwrap();
        if let Some(record) = resources.iter_mut().find(|record| record["role"] == role) {
            assert_eq!(record["path"], serde_json::json!(path));
            *record = serde_json::json!({"role": role, "path": path,
                "state": "retained", "snapshot": snapshot});
        } else {
            resources.push(serde_json::json!({"role": role, "path": path,
                "state": "retained", "snapshot": snapshot}));
        }
        self.save();
        println!("retained new actual resource: role={role} path={} identity={:?} birth={}",
            path.display(), snapshot.identity, snapshot.creation_time);
    }
    pub fn reservations(&mut self, fixture: &fixture::Fixture) {
        let rows = fixture.connect_file().query(
            "SELECT operation_id,root_id,binding_json,state FROM yichen_local_files.private_control_reservations ORDER BY operation_id", &[]).unwrap();
        self.value["private_reservations"] = serde_json::json!(rows.iter().map(|row| {
            let binding: serde_json::Value = row.get(2);
            let names: Vec<u16> = serde_json::from_value(binding["name_utf16"].clone()).unwrap();
            let root_id: Option<String> = row.get(1);
            let path = root_id.as_deref().and_then(|id|
                self.value["bound_roots"][id]["path"].as_str())
                .map(|path| PathBuf::from(path).join(OsString::from_wide(&names)));
            serde_json::json!({"operation_id": row.get::<_, String>(0),
                "root_id": root_id, "path": path, "binding": binding,
                "name": OsString::from_wide(&names).to_string_lossy(),
                "state": row.get::<_, String>(3)})
        }).collect::<Vec<_>>());
        self.save();
    }
    pub fn bound_root(&mut self, root_id: &str, path: &Path) {
        self.value["bound_roots"][root_id] = serde_json::json!({"path": path});
        self.save();
    }
}

pub(super) struct MoveAuthorization {
    pub current: Arc<authorization::RealAuthorization>,
    in_move_fence: AtomicBool,
    pub move_fences: AtomicUsize,
    pub reentries: AtomicUsize,
}
impl MoveAuthorization {
    pub fn new(current: Arc<authorization::RealAuthorization>) -> Self {
        Self { current, in_move_fence: AtomicBool::new(false),
            move_fences: AtomicUsize::new(0), reentries: AtomicUsize::new(0) }
    }
    fn outside_fence(&self) -> Result<(), FileError> {
        if self.in_move_fence.load(Ordering::SeqCst) {
            self.reentries.fetch_add(1, Ordering::SeqCst);
            return Err(FileError::Unavailable);
        }
        Ok(())
    }
}
struct FenceExit<'a>(&'a AtomicBool);
impl Drop for FenceExit<'_> {
    fn drop(&mut self) { self.0.store(false, Ordering::SeqCst); }
}
impl LocalFileAuthorizationPort for MoveAuthorization {
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget,
        action: ServerFileAction) -> Result<FileAuthorizationStamp, FileError> {
        self.outside_fence()?;
        self.current.authorize(actor, target, action)
    }
    fn action_snapshot(&self, actor: &TrustedFileActor)
        -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.outside_fence()?;
        self.current.action_snapshot(actor)
    }
    fn fenced_effect(&self, actor: &TrustedFileActor,
        checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.outside_fence()?;
        self.current.fenced_effect(actor, checks, effect)
    }
    fn fenced_directory_move(&self, actor: &TrustedFileActor,
        source: &FileAuthorizationTarget, parent: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot) -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.outside_fence()?;
        self.current.fenced_directory_move(actor, source, parent, stamp, &mut |snapshot| {
            assert!(!self.in_move_fence.swap(true, Ordering::SeqCst));
            let _exit = FenceExit(&self.in_move_fence);
            let captures = self.current.captures.load(Ordering::SeqCst);
            self.move_fences.fetch_add(1, Ordering::SeqCst);
            let result = effect(snapshot);
            assert_eq!(self.current.captures.load(Ordering::SeqCst), captures,
                "the real A1 S-fenced callback must consume its supplied pure snapshot");
            result
        })
    }
    fn fenced_root_change(&self, actor: &TrustedFileActor, published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.outside_fence()?;
        self.current.fenced_root_change(actor, published, effect)
    }
    fn fenced_shared_source_attach(&self, actor: &TrustedFileActor, workspace: &str,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.outside_fence()?;
        self.current.fenced_shared_source_attach(actor, workspace, effect)
    }
    fn fenced_directory_binding_reconciliation(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.outside_fence()?;
        self.current.fenced_directory_binding_reconciliation(actor, effect)
    }
    fn fenced_directory_publication_ack(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>)
        -> Result<(), FileError> {
        self.outside_fence()?;
        self.current.fenced_directory_publication_ack(actor, effect)
    }
    fn fenced_directory_catalog(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>)
        -> Result<(), FileError> {
        self.outside_fence()?;
        self.current.fenced_directory_catalog(actor, effect)
    }
}

pub(super) struct OriginalMoveGuard {
    pub manager: Arc<LocalFileManager>,
    pub actor: TrustedFileActor,
    pub context: AuthenticatedTransferContext,
    pub descriptor: UnifiedTransferDescriptor,
    pub journal: Arc<PostgresTransferStore>,
    pub lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
    pub authorization: LocalFileMoveAuthorization,
}
impl AuthorizationGuard for OriginalMoveGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor, point: AuthorizationPoint)
        -> Result<(), CoreError> {
        self.lease.lock().map_err(|_| CoreError::EffectUncertain)?
            .check_original_identity(&descriptor.identity)?;
        if context != &self.context || descriptor != &self.descriptor
            || !matches!(context.actor, TransferActor::ServerMember { .. }) {
            return Err(CoreError::AuthorizationDenied);
        }
        let task = self.journal.canonical_task(&descriptor.identity)?;
        if let Some(task) = &task {
            if task.actor != context.actor || task.descriptor != *descriptor
                || task.visibility != TaskVisibility::Shared {
                return Err(CoreError::AuthorizationDenied);
            }
            if point != AuthorizationPoint::RecoverReceipt {
                if now() >= task.expires_at_unix_ms { return Err(CoreError::Expired); }
                if matches!(task.progress.state, UnifiedTransferState::Completed
                    | UnifiedTransferState::Failed | UnifiedTransferState::Cancelled
                    | UnifiedTransferState::Revoked | UnifiedTransferState::EffectUncertain)
                    || matches!(task.progress.state, UnifiedTransferState::Paused
                        | UnifiedTransferState::Disconnected) && point != AuthorizationPoint::Resume
                    || task.progress.state == UnifiedTransferState::Committing
                        && point != AuthorizationPoint::Commit {
                    return Err(CoreError::InvalidState);
                }
            }
        } else if point != AuthorizationPoint::Enqueue {
            return Err(CoreError::Conflict);
        }
        self.manager.authorize_bound_cross_volume_move(&self.actor, &self.authorization,
            descriptor, context, task.as_ref(), point).map_err(core_file_error)
    }
}

pub(super) fn core_file_error(error: FileError) -> CoreError {
    match error {
        FileError::Denied => CoreError::AuthorizationDenied,
        FileError::Unavailable | FileError::NotFound => CoreError::SourceUnavailable,
        FileError::EffectUncertain | FileError::IntakeUncertain => CoreError::EffectUncertain,
        FileError::StorageIntegrity => CoreError::Integrity,
        FileError::LimitExceeded => CoreError::LimitExceeded,
        FileError::InvalidRequest => CoreError::InvalidContract,
        _ => CoreError::Conflict,
    }
}

pub(super) struct LeasedSink<'a> {
    pub inner: &'a mut LocalFileMoveTransferSink,
    pub lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
}
impl LeasedSink<'_> {
    fn check(&self) -> Result<(), CoreError> {
        self.lease.lock().map_err(|_| CoreError::EffectUncertain)?.check_connection()
    }
}
impl TransferSink for LeasedSink<'_> {
    fn expected_storage_owner(&self, d: &UnifiedTransferDescriptor, c: &AuthenticatedTransferContext)
        -> Result<String, CoreError> { self.check()?; self.inner.expected_storage_owner(d, c) }
    fn write_chunk(&mut self, d: &UnifiedTransferDescriptor, id: &str, offset: u64, bytes: &[u8])
        -> Result<(), CoreError> { self.check()?; self.inner.write_chunk(d, id, offset, bytes) }
    fn read_chunk(&mut self, d: &UnifiedTransferDescriptor, id: &str, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> { self.check()?; self.inner.read_chunk(d, id, offset, length) }
    fn read_resume_chunk(&mut self, d: &UnifiedTransferDescriptor, id: &str, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> { self.check()?; self.inner.read_resume_chunk(d, id, offset, length) }
    fn qualify_resume(&self, d: &UnifiedTransferDescriptor, id: &str, c: &AuthenticatedTransferContext)
        -> Result<(), CoreError> { self.check()?; self.inner.qualify_resume(d, id, c) }
    fn qualify_current_write(&self, d: &UnifiedTransferDescriptor, id: &str, c: &AuthenticatedTransferContext)
        -> Result<(), CoreError> { self.check()?; self.inner.qualify_current_write(d, id, c) }
    fn commit(&mut self, request: CommitRequest<'_>, c: &AuthenticatedTransferContext,
        g: &dyn AuthorizationGuard) -> Result<TransferCommitReceipt, CoreError> {
        self.check()?; self.inner.commit(request, c, g)
    }
    fn lookup_receipt(&mut self, d: &UnifiedTransferDescriptor, c: &AuthenticatedTransferContext)
        -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.check()?; self.inner.lookup_receipt(d, c)
    }
}
