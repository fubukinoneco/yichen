use super::*;
use std::fs;
use yichen_contracts::{
    FileReferenceCapability, NOTEBOOK_SOURCE_CHUNK_MAX_BYTES, NotebookSourceCloseRequest,
    NotebookSourceFailure, NotebookSourceOpenRequest, NotebookSourceOpenResult,
    NotebookSourceReadRequest, NotebookSourceSaveBeginRequest, NotebookSourceSaveChunkRequest,
    NotebookSourceSaveCommitRequest, NotebookSourceSaveState,
};
use yichen_files::{
    ControlledFileRegistry, FileErrorKind,
    source_session::{SourceCommitGate, SourceSessionAuthority, SourceSessionService},
};

struct Fixture {
    parent: PathBuf,
    root: PathBuf,
    source: ResourceUseLocalModuleSource,
    scope: FileAccessScope,
    registry: Arc<ControlledFileRegistry>,
    manager: DesktopResourceManagerState,
    authority: SourceSessionAuthority,
    service: SourceSessionService,
}

impl Fixture {
    fn new() -> Self {
        let parent = std::env::current_dir().unwrap().join(".tmp");
        fs::create_dir_all(&parent).unwrap();
        let parent = parent.canonicalize().unwrap();
        let root = parent.join(format!("resource-module-ticket-{}", random_hex(8).unwrap()));
        let package_root = root.join("source");
        fs::create_dir_all(&package_root).unwrap();
        let path = package_root.join("original.txt");
        fs::write(&path, b"original").unwrap();
        fs::write(package_root.join("sibling.txt"), b"sibling").unwrap();
        let source = ResourceUseLocalModuleSource {
            package_root,
            target_path: path.clone(),
            display_name: "original.txt".to_owned(),
            mime_type: "text/plain".to_owned(),
            source_fence: local_source_fence(&path).unwrap(),
        };
        let scope = FileAccessScope::new("person".to_owned(), None).unwrap();
        let registry = Arc::new(ControlledFileRegistry::default());
        let manager = DesktopResourceManagerState::new(Arc::clone(&registry), root.join("managed"));
        let authority = SourceSessionAuthority::new(
            scope.clone(),
            "workspace".to_owned(),
            "authentication-epoch".to_owned(),
        )
        .unwrap();
        let service = SourceSessionService::new(Arc::clone(&registry), &root).unwrap();
        Self {
            parent,
            root,
            source,
            scope,
            registry,
            manager,
            authority,
            service,
        }
    }

    fn ticket(&self, module_id: &str) -> ResourceUseModuleOpenTicket {
        materialize_module_ticket(
            &self.manager,
            "person",
            module_id,
            "source-original",
            "use-original",
            ResourceUseInstancePolicy::ReuseOrCreate,
            &None,
            &self.source,
        )
        .unwrap()
    }

    fn read(&self, opened: &NotebookSourceOpenResult) -> Vec<u8> {
        let result = self
            .service
            .read(
                &self.authority,
                &NotebookSourceReadRequest {
                    session_id: opened.session_id.clone(),
                    baseline_id: opened.baseline.version_id.clone(),
                    offset: 0,
                    max_bytes: NOTEBOOK_SOURCE_CHUNK_MAX_BYTES,
                },
                unix_time_ms().unwrap(),
            )
            .unwrap();
        assert!(result.end_of_file);
        result.bytes
    }

    fn cleanup(self) {
        let Self {
            parent,
            root,
            source,
            service,
            ..
        } = self;
        drop(service);
        let mut permissions = fs::metadata(&source.target_path).unwrap().permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            fs::set_permissions(&source.target_path, permissions).unwrap();
        }
        assert!(root.is_absolute());
        assert_eq!(
            root.canonicalize().unwrap().parent(),
            Some(parent.as_path())
        );
        fs::remove_dir_all(&root).unwrap();
    }
}

fn open_request(ticket: &ResourceUseModuleOpenTicket) -> NotebookSourceOpenRequest {
    let ResourceUseModuleSource::OriginalFile {
        read_reference_id,
        write_reference_id,
        ..
    } = &ticket.source
    else {
        panic!("expected an original-file ticket");
    };
    NotebookSourceOpenRequest {
        read_reference_id: read_reference_id.clone(),
        write_reference_id: write_reference_id.clone(),
    }
}

fn save_request(opened: &NotebookSourceOpenResult, bytes: &[u8]) -> NotebookSourceSaveBeginRequest {
    NotebookSourceSaveBeginRequest {
        session_id: opened.session_id.clone(),
        operation_id: "save-original".to_owned(),
        expected_baseline_id: opened.baseline.version_id.clone(),
        byte_length: bytes.len() as u64,
        sha256: format!("{:x}", Sha256::digest(bytes)),
    }
}

#[derive(Default)]
struct AdmittedGate(usize);

impl SourceCommitGate for AdmittedGate {
    fn run(
        &mut self,
        effect: &mut dyn FnMut() -> Result<(), NotebookSourceFailure>,
    ) -> Result<(), NotebookSourceFailure> {
        self.0 += 1;
        effect()
    }
}

#[test]
fn opens_and_saves_the_original_without_upgrading_its_read_root() {
    let fixture = Fixture::new();
    let ticket = fixture.ticket(NOTEBOOK_MODULE_ID);
    let request = open_request(&ticket);
    let write = request.write_reference_id.as_ref().unwrap();
    let now = unix_time_ms().unwrap();
    assert_ne!(write, &request.read_reference_id);
    let read = fixture
        .registry
        .refresh_existing(&request.read_reference_id, &fixture.scope, now)
        .unwrap();
    assert_eq!(read.capabilities, vec![FileReferenceCapability::Read]);
    assert_eq!(
        fixture
            .registry
            .resolve(write, &fixture.scope, FileReferenceCapability::Write, now)
            .unwrap()
            .as_path(),
        fixture.source.target_path
    );
    let opened = fixture
        .service
        .open(&fixture.authority, &request, now)
        .expect("a bounded Write reference must also pass native root checks");
    assert!(opened.save_supported);
    assert_eq!(opened.save_unavailable_reason, None);
    assert_eq!(fixture.read(&opened), b"original");
    let bytes = b"edited original";
    let begin = save_request(&opened, bytes);
    fixture
        .service
        .save_begin(&fixture.authority, &begin, now)
        .unwrap();
    fixture
        .service
        .save_chunk(
            &fixture.authority,
            &NotebookSourceSaveChunkRequest {
                session_id: opened.session_id.clone(),
                operation_id: begin.operation_id.clone(),
                offset: 0,
                bytes: bytes.to_vec(),
            },
            now,
        )
        .unwrap();
    let mut gate = AdmittedGate::default();
    let receipt = fixture
        .service
        .save_commit(
            &fixture.authority,
            &NotebookSourceSaveCommitRequest {
                session_id: opened.session_id.clone(),
                operation_id: begin.operation_id,
            },
            &mut gate,
        )
        .unwrap();
    assert_eq!(receipt.state, NotebookSourceSaveState::Saved);
    assert_eq!(receipt.failure, None);
    assert!(gate.0 > 0);
    fixture
        .service
        .close(
            &fixture.authority,
            &NotebookSourceCloseRequest {
                session_id: opened.session_id,
            },
        )
        .unwrap();
    assert_eq!(fs::read(&fixture.source.target_path).unwrap(), bytes);
    assert_eq!(
        fs::read(fixture.source.package_root.join("sibling.txt")).unwrap(),
        b"sibling"
    );
    revoke_module_ticket(&fixture.manager, &ticket).unwrap();
    fixture.cleanup();
}

#[test]
fn write_authority_cannot_be_used_for_the_directory_or_a_sibling() {
    let fixture = Fixture::new();
    let now = unix_time_ms().unwrap();
    let expires_at = now + REFERENCE_LEASE_MS;
    let lifetime = FileReferenceLifetime::Session {
        expires_at_unix_ms: expires_at,
    };
    let directory = fixture
        .registry
        .register_user_selection(
            fixture.scope.clone(),
            &fixture.source.package_root,
            now,
            expires_at,
        )
        .unwrap();
    let ticket = fixture.ticket(NOTEBOOK_MODULE_ID);
    let request = open_request(&ticket);
    let write = request.write_reference_id.as_ref().unwrap();
    let directory = fixture
        .registry
        .refresh_existing(&directory.reference_id, &fixture.scope, now)
        .unwrap();
    assert!(
        !directory
            .capabilities
            .contains(&FileReferenceCapability::Write)
    );
    assert_eq!(
        fixture
            .registry
            .resolve(
                &directory.reference_id,
                &fixture.scope,
                FileReferenceCapability::Write,
                now,
            )
            .unwrap_err()
            .kind(),
        FileErrorKind::AccessDenied
    );
    assert_eq!(
        fixture
            .registry
            .issue_confirmed_write_descendant(
                write,
                &fixture.scope,
                Path::new("sibling.txt"),
                lifetime,
                now,
            )
            .unwrap_err()
            .kind(),
        FileErrorKind::AccessDenied
    );
    let sibling_read = fixture
        .registry
        .issue_readonly_descendant(
            &directory.reference_id,
            &fixture.scope,
            Path::new("sibling.txt"),
            lifetime,
            now,
        )
        .unwrap();
    let sibling_request = NotebookSourceOpenRequest {
        read_reference_id: sibling_read.reference_id,
        write_reference_id: Some(write.clone()),
    };
    assert_eq!(
        fixture
            .service
            .open(&fixture.authority, &sibling_request, now)
            .unwrap_err(),
        NotebookSourceFailure::SourceChanged
    );
    // A Write-labelled descendant of the original read-only directory stays unusable.
    let sibling_write = fixture
        .registry
        .issue_confirmed_write_descendant(
            &directory.reference_id,
            &fixture.scope,
            Path::new("sibling.txt"),
            lifetime,
            now,
        )
        .unwrap();
    assert_eq!(
        fixture
            .service
            .open(
                &fixture.authority,
                &NotebookSourceOpenRequest {
                    write_reference_id: Some(sibling_write.reference_id),
                    ..sibling_request
                },
                now,
            )
            .unwrap_err(),
        NotebookSourceFailure::PermissionDenied
    );
    assert!(
        open_request(&fixture.ticket(MULTIMEDIA_MODULE_ID))
            .write_reference_id
            .is_none()
    );
    fixture.cleanup();
}

#[test]
fn readonly_source_still_opens_and_reads_without_save_authority() {
    let mut fixture = Fixture::new();
    let mut permissions = fs::metadata(&fixture.source.target_path)
        .unwrap()
        .permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&fixture.source.target_path, permissions).unwrap();
    fixture.source.source_fence = local_source_fence(&fixture.source.target_path).unwrap();
    let request = open_request(&fixture.ticket(NOTEBOOK_MODULE_ID));
    assert!(request.write_reference_id.is_none());
    let now = unix_time_ms().unwrap();
    let opened = fixture
        .service
        .open(&fixture.authority, &request, now)
        .unwrap();
    assert!(!opened.save_supported);
    assert_eq!(
        opened.save_unavailable_reason,
        Some(NotebookSourceFailure::PermissionDenied)
    );
    assert_eq!(fixture.read(&opened), b"original");
    assert_eq!(
        fixture
            .service
            .save_begin(&fixture.authority, &save_request(&opened, b"edited"), now)
            .unwrap_err(),
        NotebookSourceFailure::PermissionDenied
    );
    fixture.cleanup();
}

#[test]
fn write_lease_preserves_scope_expiry_and_source_version_rejection() {
    let fixture = Fixture::new();
    let request = open_request(&fixture.ticket(NOTEBOOK_MODULE_ID));
    let now = unix_time_ms().unwrap();
    let other = SourceSessionAuthority::new(
        FileAccessScope::new("other-person".to_owned(), None).unwrap(),
        "workspace".to_owned(),
        "authentication-epoch".to_owned(),
    )
    .unwrap();
    assert_eq!(
        fixture.service.open(&other, &request, now).unwrap_err(),
        NotebookSourceFailure::PermissionDenied
    );
    let expired = now + REFERENCE_LEASE_MS + 1_000;
    let fresh_read = fixture
        .registry
        .register_user_selection(
            fixture.scope.clone(),
            &fixture.source.target_path,
            now,
            expired + 1_000,
        )
        .unwrap();
    assert_eq!(
        fixture
            .service
            .open(
                &fixture.authority,
                &NotebookSourceOpenRequest {
                    read_reference_id: fresh_read.reference_id,
                    write_reference_id: request.write_reference_id.clone(),
                },
                expired,
            )
            .unwrap_err(),
        NotebookSourceFailure::ReferenceExpired,
        "even a fresh read lease cannot outlive the ticket's Write lease"
    );
    let opened = fixture
        .service
        .open(&fixture.authority, &request, now)
        .unwrap();
    assert_eq!(fixture.read(&opened), b"original");
    let save = save_request(&opened, b"edited");
    assert_eq!(
        fixture.service.save_begin(&other, &save, now).unwrap_err(),
        NotebookSourceFailure::PermissionDenied
    );
    assert_eq!(
        fixture
            .service
            .save_begin(&fixture.authority, &save, expired)
            .unwrap_err(),
        NotebookSourceFailure::ReferenceExpired
    );
    fs::write(&fixture.source.target_path, b"external version").unwrap();
    assert_eq!(
        fixture
            .service
            .save_begin(&fixture.authority, &save, now)
            .unwrap_err(),
        NotebookSourceFailure::SourceChanged
    );
    assert_eq!(
        fs::read(&fixture.source.target_path).unwrap(),
        b"external version"
    );
    fixture.cleanup();
}
