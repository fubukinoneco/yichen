use super::*;
use crate::{AllowedRootAccess, FileReferenceLifetime, TrustedAllowedRootRegistration};
use sha2::{Digest, Sha256};
use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    registry: Arc<ControlledFileRegistry>,
    authority: SourceSessionAuthority,
    reference: FileReference,
    service: SourceSessionService,
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("fixture clock")
        .as_millis() as u64
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("staging workspace");
        let mut random = [0u8; 12];
        getrandom::fill(&mut random).expect("fixture entropy");
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let root = workspace
            .join(".notebook-build/source-fixtures")
            .join(suffix);
        fs::create_dir_all(root.join("source")).expect("isolated source fixture");
        assert!(
            root.canonicalize()
                .expect("fixture canonical")
                .starts_with(workspace.join(".notebook-build/source-fixtures"))
        );
        let source = root.join("source/original.txt");
        fs::write(&source, bytes).expect("fixture original");
        let scope = FileAccessScope::new("source-person".into(), None).expect("file scope");
        let registry = Arc::new(ControlledFileRegistry::default());
        let root_id = registry
            .register_root(TrustedAllowedRootRegistration {
                scope: scope.clone(),
                kind: FileReferenceRootKind::Workspace,
                path: root.join("source"),
                access: AllowedRootAccess::ReadWrite,
            })
            .expect("fixture registry root");
        let reference = registry
            .issue_existing(
                &root_id,
                Path::new("original.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: now() + 120_000,
                },
                now(),
            )
            .expect("fixture file reference");
        let authority = SourceSessionAuthority::new(
            scope,
            "source-workspace".into(),
            "source-auth-epoch".into(),
        )
        .expect("authority");
        let service =
            SourceSessionService::new(Arc::clone(&registry), &root).expect("native source service");
        Self {
            root,
            source,
            registry,
            authority,
            reference,
            service,
        }
    }
    fn open(&self) -> NotebookSourceOpenResult {
        self.service
            .open(
                &self.authority,
                &NotebookSourceOpenRequest {
                    read_reference_id: self.reference.reference_id.clone(),
                    write_reference_id: Some(self.reference.reference_id.clone()),
                },
                now(),
            )
            .expect("open original")
    }
    fn read_all(&self, open: &NotebookSourceOpenResult) -> Vec<u8> {
        let mut bytes = Vec::new();
        loop {
            let chunk = self
                .service
                .read(
                    &self.authority,
                    &NotebookSourceReadRequest {
                        session_id: open.session_id.clone(),
                        baseline_id: open.baseline.version_id.clone(),
                        offset: bytes.len() as u64,
                        max_bytes: NOTEBOOK_SOURCE_CHUNK_MAX_BYTES,
                    },
                    now(),
                )
                .expect("stable chunk");
            bytes.extend(chunk.bytes);
            if chunk.end_of_file {
                return bytes;
            }
        }
    }
    fn stage(
        &self,
        open: &NotebookSourceOpenResult,
        operation: &str,
        bytes: &[u8],
    ) -> NotebookSourceSaveCommitRequest {
        let request = NotebookSourceSaveBeginRequest {
            session_id: open.session_id.clone(),
            operation_id: operation.into(),
            expected_baseline_id: open.baseline.version_id.clone(),
            byte_length: bytes.len() as u64,
            sha256: sha(bytes),
        };
        let first = self
            .service
            .save_begin(&self.authority, &request, now())
            .expect("begin bounded save");
        assert_eq!(
            first,
            self.service
                .save_begin(&self.authority, &request, now())
                .expect("idempotent begin")
        );
        for (index, chunk) in bytes
            .chunks(NOTEBOOK_SOURCE_CHUNK_MAX_BYTES as usize)
            .enumerate()
        {
            let chunk = NotebookSourceSaveChunkRequest {
                session_id: open.session_id.clone(),
                operation_id: operation.into(),
                offset: (index * NOTEBOOK_SOURCE_CHUNK_MAX_BYTES as usize) as u64,
                bytes: chunk.to_vec(),
            };
            let receipt = self
                .service
                .save_chunk(&self.authority, &chunk, now())
                .expect("bounded stage chunk");
            assert_eq!(
                receipt,
                self.service
                    .save_chunk(&self.authority, &chunk, now())
                    .expect("idempotent same chunk")
            );
        }
        NotebookSourceSaveCommitRequest {
            session_id: open.session_id.clone(),
            operation_id: operation.into(),
        }
    }
}
#[derive(Default)]
struct Gate {
    calls: usize,
    fail_before: Option<usize>,
    panic_after: Option<usize>,
    terminal_fault_root: Option<PathBuf>,
}
impl SourceCommitGate for Gate {
    fn run(
        &mut self,
        effect: &mut dyn FnMut() -> Result<(), NotebookSourceFailure>,
    ) -> Result<(), NotebookSourceFailure> {
        self.calls += 1;
        if self.fail_before == Some(self.calls) {
            return Err(NotebookSourceFailure::PermissionDenied);
        }
        effect()?;
        if self.calls == 8 {
            if let Some(root) = &self.terminal_fault_root {
                let ledger = root.join("notebook-source-receipts-v1");
                let begin = fs::read_dir(&ledger)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .find(|name| name.to_string_lossy().ends_with("-begin"))
                    .unwrap();
                let terminal = begin
                    .to_string_lossy()
                    .trim_end_matches("-begin")
                    .to_owned()
                    + "-terminal";
                fs::write(ledger.join(terminal), b"injected terminal journal failure").unwrap();
            }
        }
        assert_ne!(
            self.panic_after,
            Some(self.calls),
            "isolated simulated worker loss after native effect"
        );
        Ok(())
    }
}

#[test]
fn streaming_read_holds_one_object_and_rejects_later_same_size_path_replacement() {
    let original = vec![b'a'; NOTEBOOK_SOURCE_CHUNK_MAX_BYTES as usize + 19];
    let fixture = Fixture::new(&original);
    let open = fixture.open();
    assert_eq!(
        fs::read_dir(fixture.source.parent().unwrap())
            .unwrap()
            .count(),
        1,
        "opening does not create native copies"
    );
    let first = fixture
        .service
        .read(
            &fixture.authority,
            &NotebookSourceReadRequest {
                session_id: open.session_id.clone(),
                baseline_id: open.baseline.version_id.clone(),
                offset: 0,
                max_bytes: NOTEBOOK_SOURCE_CHUNK_MAX_BYTES,
            },
            now(),
        )
        .unwrap();
    assert!(!first.end_of_file);
    let binding = NotebookSourceOpenRequest {
        read_reference_id: fixture.reference.reference_id.clone(),
        write_reference_id: Some(fixture.reference.reference_id.clone()),
    };
    assert_eq!(
        fixture
            .service
            .validate_opened_binding(&fixture.authority, &open.session_id, &binding, now())
            .unwrap_err(),
        NotebookSourceFailure::OperationConflict
    );
    assert!(
        fs::write(&fixture.source, b"intruder").is_err(),
        "a streaming read denies external writes rather than mixing chunks"
    );
    let rest = fixture
        .service
        .read(
            &fixture.authority,
            &NotebookSourceReadRequest {
                session_id: open.session_id.clone(),
                baseline_id: open.baseline.version_id.clone(),
                offset: first.bytes.len() as u64,
                max_bytes: NOTEBOOK_SOURCE_CHUNK_MAX_BYTES,
            },
            now(),
        )
        .unwrap();
    assert!(rest.end_of_file);
    assert_eq!([first.bytes, rest.bytes].concat(), original);
    assert_eq!(
        fixture
            .service
            .validate_opened_binding(&fixture.authority, &open.session_id, &binding, now())
            .unwrap()
            .session_id,
        open.session_id
    );
    let alias = fixture
        .registry
        .register_user_selection(
            fixture.authority.file_scope.clone(),
            &fixture.source,
            now(),
            now() + 60_000,
        )
        .unwrap();
    assert_eq!(
        fixture
            .service
            .validate_opened_binding(
                &fixture.authority,
                &open.session_id,
                &NotebookSourceOpenRequest {
                    read_reference_id: alias.reference_id,
                    write_reference_id: Some(fixture.reference.reference_id.clone()),
                },
                now()
            )
            .unwrap()
            .session_id,
        open.session_id
    );
    fs::write(fixture.source.with_extension("replacement"), &original).unwrap();
    fs::remove_file(&fixture.source).unwrap();
    fs::rename(
        fixture.source.with_extension("replacement"),
        &fixture.source,
    )
    .unwrap();
    assert_eq!(
        fixture
            .service
            .validate_opened_binding(&fixture.authority, &open.session_id, &binding, now())
            .unwrap_err(),
        NotebookSourceFailure::SourceChanged
    );
    let error = fixture
        .service
        .save_begin(
            &fixture.authority,
            &NotebookSourceSaveBeginRequest {
                session_id: open.session_id,
                operation_id: "stale-save".into(),
                expected_baseline_id: open.baseline.version_id,
                byte_length: 3,
                sha256: sha(b"new"),
            },
            now(),
        )
        .unwrap_err();
    assert_eq!(error, NotebookSourceFailure::SourceChanged);
    assert_eq!(fs::read(&fixture.source).unwrap(), original);
}

#[test]
fn real_native_save_streams_over_direct_limit_and_persists_idempotent_receipts() {
    let fixture = Fixture::new(b"original");
    let open = fixture.open();
    assert_eq!(fixture.read_all(&open), b"original");
    let bytes = vec![b'z'; NOTEBOOK_SOURCE_CHUNK_MAX_BYTES as usize + 17];
    let operation = fixture.stage(&open, "large-save", &bytes);
    let mut gate = Gate::default();
    let receipt = fixture
        .service
        .save_commit(&fixture.authority, &operation, &mut gate)
        .expect("real held-object overwrite");
    assert_eq!(receipt.state, NotebookSourceSaveState::Saved);
    assert_eq!(receipt.baseline.as_ref().unwrap().sha256, sha(&bytes));
    let calls = gate.calls;
    assert_eq!(
        receipt,
        fixture
            .service
            .save_commit(&fixture.authority, &operation, &mut gate)
            .expect("retry receipt")
    );
    assert_eq!(
        gate.calls, calls,
        "a result retry never performs another original write"
    );
    fixture
        .service
        .close(
            &fixture.authority,
            &NotebookSourceCloseRequest {
                session_id: open.session_id.clone(),
            },
        )
        .unwrap();
    assert_eq!(fs::read(&fixture.source).unwrap(), bytes);
    let reopened = SourceSessionService::new(Arc::clone(&fixture.registry), &fixture.root).unwrap();
    assert_eq!(
        receipt,
        reopened
            .save_status(&fixture.authority, &operation)
            .expect("durable receipt after service restart")
    );
    assert!(
        reopened
            .save_begin(
                &fixture.authority,
                &NotebookSourceSaveBeginRequest {
                    session_id: open.session_id.clone(),
                    operation_id: "large-save".into(),
                    expected_baseline_id: open.baseline.version_id,
                    byte_length: 4,
                    sha256: sha(b"evil"),
                },
                now()
            )
            .is_err()
    );
}

#[test]
fn changed_content_permissions_expiry_and_identity_cannot_overwrite_original() {
    let fixture = Fixture::new(b"original");
    let open = fixture.open();
    fixture.read_all(&open);
    let operation = fixture.stage(&open, "revoked-save", b"changed!");
    let switched = SourceSessionAuthority::new(
        fixture.authority.file_scope.clone(),
        "another-workspace".into(),
        "another-epoch".into(),
    )
    .unwrap();
    assert_eq!(
        fixture
            .service
            .save_commit(&switched, &operation, &mut Gate::default())
            .unwrap_err(),
        NotebookSourceFailure::NotFound
    );
    fixture
        .registry
        .revoke_reference(&fixture.reference.reference_id)
        .unwrap();
    let receipt = fixture
        .service
        .save_commit(&fixture.authority, &operation, &mut Gate::default())
        .unwrap();
    assert_eq!(receipt.state, NotebookSourceSaveState::Failed);
    assert_eq!(fs::read(&fixture.source).unwrap(), b"original");

    let expired = Fixture::new(b"expire");
    let opened = expired.open();
    expired.read_all(&opened);
    assert_eq!(
        expired
            .service
            .read(
                &expired.authority,
                &NotebookSourceReadRequest {
                    session_id: opened.session_id,
                    baseline_id: opened.baseline.version_id,
                    offset: 0,
                    max_bytes: 2,
                },
                now() + 180_000
            )
            .unwrap_err(),
        NotebookSourceFailure::ReferenceExpired
    );

    let changed = Fixture::new(b"original");
    let opened = changed.open();
    changed.read_all(&opened);
    let operation = changed.stage(&opened, "external-save", b"edited");
    fs::write(&changed.source, b"external").unwrap();
    let receipt = changed
        .service
        .save_commit(&changed.authority, &operation, &mut Gate::default())
        .unwrap();
    assert_eq!(receipt.state, NotebookSourceSaveState::Failed);
    assert_eq!(receipt.failure, Some(NotebookSourceFailure::SourceChanged));
    assert_eq!(fs::read(&changed.source).unwrap(), b"external");
}

#[test]
fn denied_admission_before_and_after_first_write_preserves_original_bytes() {
    for failure_call in [5, 6] {
        let fixture = Fixture::new(b"original");
        let open = fixture.open();
        fixture.read_all(&open);
        let operation = fixture.stage(&open, "denied-save", b"changed!");
        let receipt = fixture
            .service
            .save_commit(
                &fixture.authority,
                &operation,
                &mut Gate {
                    fail_before: Some(failure_call),
                    ..Gate::default()
                },
            )
            .unwrap();
        assert_eq!(receipt.state, NotebookSourceSaveState::Failed);
        assert_eq!(
            receipt.failure,
            Some(NotebookSourceFailure::PermissionDenied)
        );
        assert_eq!(
            fs::read(&fixture.source).unwrap(),
            b"original",
            "failure or recovery preserves source"
        );
    }
}

#[test]
fn worker_loss_is_queryable_uncertainty_and_never_replayed_or_overwritten() {
    let fixture = Fixture::new(b"original");
    let open = fixture.open();
    fixture.read_all(&open);
    let operation = fixture.stage(&open, "uncertain-save", b"changed!");
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            fixture.service.save_commit(
                &fixture.authority,
                &operation,
                &mut Gate {
                    panic_after: Some(5),
                    ..Gate::default()
                },
            )
        }))
        .is_err()
    );
    // A real restart rebuilds the registry; poisoned process state must not be
    // recovered merely to bypass the failed worker's conservative boundary.
    let registry = Arc::new(ControlledFileRegistry::default());
    let root_id = registry
        .register_root(TrustedAllowedRootRegistration {
            scope: fixture.authority.file_scope.clone(),
            kind: FileReferenceRootKind::Workspace,
            path: fixture.root.join("source"),
            access: AllowedRootAccess::ReadWrite,
        })
        .unwrap();
    let reference = registry
        .issue_existing(
            &root_id,
            Path::new("original.txt"),
            FileReferenceLifetime::Persistent,
            now(),
        )
        .unwrap();
    let reopened = SourceSessionService::new(registry, &fixture.root).unwrap();
    let receipt = reopened
        .save_status(&fixture.authority, &operation)
        .unwrap();
    assert_eq!(receipt.state, NotebookSourceSaveState::EffectUncertain);
    assert!(receipt.recovery_required);
    let mut gate = Gate::default();
    assert_eq!(
        reopened
            .save_commit(&fixture.authority, &operation, &mut gate)
            .unwrap(),
        receipt
    );
    assert_eq!(gate.calls, 0);
    let opened = reopened
        .open(
            &fixture.authority,
            &NotebookSourceOpenRequest {
                read_reference_id: reference.reference_id.clone(),
                write_reference_id: Some(reference.reference_id.clone()),
            },
            now(),
        )
        .unwrap();
    let before = fs::read_dir(fixture.source.parent().unwrap())
        .unwrap()
        .count();
    assert_eq!(
        reopened
            .save_begin(
                &fixture.authority,
                &NotebookSourceSaveBeginRequest {
                    session_id: opened.session_id,
                    operation_id: "dangerous-retry".into(),
                    expected_baseline_id: opened.baseline.version_id,
                    byte_length: 5,
                    sha256: sha(b"other"),
                },
                now()
            )
            .unwrap_err(),
        NotebookSourceFailure::WriteProtectionUnavailable
    );
    assert_eq!(
        fs::read_dir(fixture.source.parent().unwrap())
            .unwrap()
            .count(),
        before
    );
}

#[test]
fn empty_save_close_and_readonly_gate_are_explicit() {
    let fixture = Fixture::new(b"original");
    let open = fixture.open();
    fixture.read_all(&open);
    let operation = fixture.stage(&open, "empty-save", b"");
    assert_eq!(
        fixture
            .service
            .save_commit(&fixture.authority, &operation, &mut Gate::default())
            .unwrap()
            .state,
        NotebookSourceSaveState::Saved
    );
    fixture
        .service
        .close(
            &fixture.authority,
            &NotebookSourceCloseRequest {
                session_id: open.session_id.clone(),
            },
        )
        .unwrap();
    assert!(
        fixture
            .service
            .close(
                &fixture.authority,
                &NotebookSourceCloseRequest {
                    session_id: open.session_id
                }
            )
            .unwrap()
            .closed
    );
    assert!(fs::read(&fixture.source).unwrap().is_empty());

    let readonly = Fixture::new(b"read only");
    let mut permissions = fs::metadata(&readonly.source).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&readonly.source, permissions).unwrap();
    let opened = readonly.open();
    assert!(!opened.save_supported);
    assert_eq!(
        opened.save_unavailable_reason,
        Some(NotebookSourceFailure::WriteProtectionUnavailable)
    );
    assert_eq!(readonly.read_all(&opened), b"read only");
}

#[test]
fn locked_sources_conflicting_chunks_and_large_originals_fail_before_any_source_effect() {
    let fixture = Fixture::new(b"original");
    let writer = fs::OpenOptions::new()
        .write(true)
        .open(&fixture.source)
        .unwrap();
    assert!(
        fixture
            .service
            .open(
                &fixture.authority,
                &NotebookSourceOpenRequest {
                    read_reference_id: fixture.reference.reference_id.clone(),
                    write_reference_id: Some(fixture.reference.reference_id.clone()),
                },
                now()
            )
            .is_err(),
        "a foreign writer cannot produce an unstable source snapshot"
    );
    drop(writer);
    let opened = fixture.open();
    fixture.read_all(&opened);
    let operation = fixture.stage(&opened, "one-staged-save", b"edited");
    assert_eq!(
        fixture
            .service
            .save_begin(
                &fixture.authority,
                &NotebookSourceSaveBeginRequest {
                    session_id: opened.session_id.clone(),
                    operation_id: "second-staged-save".into(),
                    expected_baseline_id: opened.baseline.version_id,
                    byte_length: 3,
                    sha256: sha(b"two"),
                },
                now()
            )
            .unwrap_err(),
        NotebookSourceFailure::OperationConflict
    );
    assert_eq!(
        fixture
            .service
            .save_chunk(
                &fixture.authority,
                &NotebookSourceSaveChunkRequest {
                    session_id: opened.session_id.clone(),
                    operation_id: operation.operation_id.clone(),
                    offset: 0,
                    bytes: b"wrong!".to_vec(),
                },
                now()
            )
            .unwrap_err(),
        NotebookSourceFailure::OperationConflict
    );
    fixture
        .service
        .close(
            &fixture.authority,
            &NotebookSourceCloseRequest {
                session_id: opened.session_id,
            },
        )
        .unwrap();
    assert_eq!(
        fixture
            .service
            .save_status(&fixture.authority, &operation)
            .unwrap()
            .state,
        NotebookSourceSaveState::Cancelled
    );
    assert_eq!(fs::read(&fixture.source).unwrap(), b"original");

    let oversized = Fixture::new(b"");
    fs::OpenOptions::new()
        .write(true)
        .open(&oversized.source)
        .unwrap()
        .set_len(NOTEBOOK_SOURCE_MAX_BYTES + 1)
        .unwrap();
    assert_eq!(
        oversized
            .service
            .open(
                &oversized.authority,
                &NotebookSourceOpenRequest {
                    read_reference_id: oversized.reference.reference_id.clone(),
                    write_reference_id: None,
                },
                now()
            )
            .unwrap_err(),
        NotebookSourceFailure::LimitExceeded
    );
}

#[test]
fn receipt_metadata_has_no_source_path_and_corrupt_terminal_never_replays_a_save() {
    let fixture = Fixture::new(b"original");
    let opened = fixture.open();
    fixture.read_all(&opened);
    let operation = fixture.stage(&opened, "receipt-save", b"edited");
    assert_eq!(
        fixture
            .service
            .save_commit(&fixture.authority, &operation, &mut Gate::default())
            .unwrap()
            .state,
        NotebookSourceSaveState::Saved
    );
    fixture
        .service
        .close(
            &fixture.authority,
            &NotebookSourceCloseRequest {
                session_id: opened.session_id,
            },
        )
        .unwrap();
    let ledger = fixture.root.join("notebook-source-receipts-v1");
    for entry in fs::read_dir(&ledger).unwrap() {
        let path = entry.unwrap().path();
        let text = String::from_utf8(fs::read(&path).unwrap()).unwrap();
        assert!(!text.contains(&fixture.source.to_string_lossy().to_string()));
        assert!(!text.contains("original.txt"));
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-terminal")
        {
            fs::write(path, b"interrupted journal write").unwrap();
        }
    }
    let restarted =
        SourceSessionService::new(Arc::clone(&fixture.registry), &fixture.root).unwrap();
    let receipt = restarted
        .save_status(&fixture.authority, &operation)
        .unwrap();
    assert_eq!(receipt.state, NotebookSourceSaveState::EffectUncertain);
    let mut gate = Gate::default();
    assert_eq!(
        restarted
            .save_commit(&fixture.authority, &operation, &mut gate)
            .unwrap(),
        receipt
    );
    assert_eq!(gate.calls, 0);
    assert_eq!(fs::read(&fixture.source).unwrap(), b"edited");
}

#[test]
fn terminal_journal_failure_preserves_original_backup_and_blocks_replay() {
    let fixture = Fixture::new(b"original");
    let opened = fixture.open();
    fixture.read_all(&opened);
    let operation = fixture.stage(&opened, "terminal-fault", b"changed!");
    let mut gate = Gate {
        terminal_fault_root: Some(fixture.root.clone()),
        ..Gate::default()
    };
    let receipt = fixture
        .service
        .save_commit(&fixture.authority, &operation, &mut gate)
        .unwrap();
    assert_eq!(receipt.state, NotebookSourceSaveState::EffectUncertain);
    assert!(receipt.recovery_required);
    let calls = gate.calls;
    assert_eq!(
        fixture
            .service
            .save_commit(&fixture.authority, &operation, &mut gate)
            .unwrap(),
        receipt
    );
    assert_eq!(calls, gate.calls);
    let private = fs::read_dir(fixture.source.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".yichen-notebook-source-")
        })
        .unwrap();
    let backup = fs::read_dir(&private)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-backup")
        })
        .expect("unknown retains exact original backup");
    assert_eq!(fs::read(backup).unwrap(), b"original");
    assert!(private.join("pending").is_file());
    assert_eq!(fs::read(&fixture.source).unwrap(), b"changed!");
}
