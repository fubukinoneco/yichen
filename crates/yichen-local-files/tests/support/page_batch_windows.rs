use super::*;
use std::os::windows::ffi::OsStringExt;
use yichen_file_native::NativeDirectory;

struct RevocableAuthorization {
    inner: Arc<Authorization>,
    revoke_after_capture: AtomicBool,
}

impl LocalFileAuthorizationPort for RevocableAuthorization {
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        self.inner.authorize(actor, target, action)
    }

    fn action_snapshot(
        &self,
        actor: &TrustedFileActor,
    ) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        let snapshot = self.inner.action_snapshot(actor)?;
        if self.revoke_after_capture.swap(false, Ordering::SeqCst) {
            let mut policy = self.inner.policy.lock().unwrap();
            policy.shared_enabled = false;
            policy.revision += 1;
        }
        Ok(snapshot)
    }

    fn fenced_effect(
        &self,
        actor: &TrustedFileActor,
        checks: &[(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.inner.fenced_effect(actor, checks, effect)
    }

    fn fenced_root_change(
        &self,
        actor: &TrustedFileActor,
        published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.inner.fenced_root_change(actor, published, effect)
    }
}

#[test]
#[ignore = "isolated synthetic NTFS/PG page batch security gate; no user or network files"]
fn synthetic_page_batch_keeps_current_authority_private_entity_and_reference_isolation() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap();
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).unwrap();
    let fixture = approved.join(format!("page-batch-{}", unique()));
    fs::create_dir(&fixture).unwrap();
    let fixture = fixture.canonicalize().unwrap();
    assert_eq!(
        fixture.parent(),
        Some(approved.canonicalize().unwrap().as_path())
    );
    println!(
        "F3 page batch security fixture retained: {}",
        fixture.display()
    );
    let files = fixture.join("files");
    fs::create_dir(&files).unwrap();
    NativeDirectory::open_trusted(&files).expect("strict native fixture access before PG");
    for index in 0..8 {
        fs::write(
            files.join(format!("synthetic-{index}.bin")),
            b"synthetic-only",
        )
        .unwrap();
    }
    fs::create_dir(files.join("public-child")).unwrap();
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = fixture.join("cluster");
    let credential = BootstrapCredential::from_secret("9".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut postgres = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    postgres.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = postgres.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new(unique()).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let db = DatabaseTarget::workspace(&key);
        catalog
            .apply_migrations(&db, &local_files_migration_set().unwrap())
            .unwrap();
        let inner = Arc::new(Authorization {
            policy: Mutex::new(Policy {
                revision: 1,
                root_anchor: String::new(),
                session: "old-session".into(),
                shared_enabled: true,
                parent_list: true,
                child_visible: true,
            }),
            captures: AtomicUsize::new(0),
            direct_calls: AtomicUsize::new(0),
            change_after_capture: AtomicBool::new(false),
        });
        let authorization = Arc::new(RevocableAuthorization {
            inner: inner.clone(),
            revoke_after_capture: AtomicBool::new(false),
        });
        let manager = LocalFileManager::new(
            Arc::new(PostgresLocalFileStore::new(
                catalog.connect(&db).unwrap(),
                catalog.connect(&db).unwrap(),
            )),
            authorization.clone(),
            LocalFileHostBinding {
                owner_person_id: "actual-person".into(),
                personal_workspace_id: "actual-personal-workspace".into(),
                shared_server_workspace_id: Some("actual-owned-server".into()),
            },
        )
        .unwrap();
        let owner = local_actor();
        let connected = ConnectedRoot {
            path: files.clone(),
            source: files.as_os_str().into(),
            label: "Synthetic".into(),
            network: false,
        };
        let root = manager
            .configure_root(&owner, "configure", "root", &connected, false, None, false)
            .unwrap();
        inner.policy.lock().unwrap().root_anchor = identity_anchor(root.identity);
        let private = manager
            .configure_private_control(&owner, "private", "root")
            .unwrap();
        let published = manager
            .configure_root(
                &owner,
                "publish",
                "root",
                &connected,
                true,
                Some(private.security_generation),
                false,
            )
            .unwrap();
        let root_view = manager.enter_root(&owner, "root", 1).unwrap();
        let request = LocalFileListRequest {
            directory_ref: root_view.entry_ref.clone(),
            cursor: None,
            page_size: 16,
        };
        let (page, trace) = observe_local_file_reads(|| manager.list(&owner, &request, 2));
        let page = page.unwrap();
        assert_eq!(
            page.entries.len(),
            9,
            "public current layer only, not the durable private slot/entity"
        );
        assert_eq!(trace.entry_expiry_sweeps, 1);
        assert_eq!(trace.entry_leases_issued, 9);
        let file = page
            .entries
            .iter()
            .find(|entry| entry.kind == LocalFileEntryKind::File)
            .unwrap();
        assert_eq!(
            manager
                .read_preview(&owner, &file.entry_ref, &file.revision, 32, 3)
                .unwrap(),
            b"synthetic-only"
        );
        let other_device = TrustedFileActor::LocalOwner {
            owner_id: "actual-person".into(),
            personal_workspace_id: "actual-personal-workspace".into(),
            device_id: "different-device".into(),
        };
        assert_eq!(
            manager.read_preview(&other_device, &file.entry_ref, &file.revision, 32, 3),
            Err(FileError::Denied)
        );
        assert_eq!(
            manager.read_preview(
                &member("old-session", "other-member"),
                &file.entry_ref,
                &file.revision,
                32,
                3
            ),
            Err(FileError::Denied)
        );
        let first = manager
            .list(
                &owner,
                &LocalFileListRequest {
                    page_size: 4,
                    ..request.clone()
                },
                3,
            )
            .unwrap();
        let other_root = manager.enter_root(&other_device, "root", 4).unwrap();
        assert_eq!(
            manager
                .list(
                    &other_device,
                    &LocalFileListRequest {
                        directory_ref: other_root.entry_ref,
                        cursor: first.next_cursor,
                        page_size: 4,
                    },
                    5
                )
                .unwrap_err(),
            FileError::Conflict
        );
        let control = private.private_control.unwrap();
        fs::rename(
            files.join(std::ffi::OsString::from_wide(&control.name_utf16)),
            files.join("renamed-private-entity"),
        )
        .unwrap();
        let (renamed, trace) = observe_local_file_reads(|| manager.list(&owner, &request, 6));
        let renamed = renamed.unwrap();
        assert_eq!(renamed.entries.len(), 9);
        assert!(
            !renamed
                .entries
                .iter()
                .any(|entry| entry.display_name == "renamed-private-entity")
        );
        assert_eq!(trace.entry_expiry_sweeps, 1);
        assert_eq!(trace.entry_leases_issued, 9);
        let actor = member("old-session", "source-member");
        let member_root = manager.enter_root(&actor, "root", 7).unwrap();
        authorization
            .revoke_after_capture
            .store(true, Ordering::SeqCst);
        let (revoked, trace) = observe_local_file_reads(|| {
            manager.list(
                &actor,
                &LocalFileListRequest {
                    directory_ref: member_root.entry_ref,
                    cursor: None,
                    page_size: 16,
                },
                8,
            )
        });
        assert_eq!(
            revoked.unwrap_err(),
            FileError::Denied,
            "the end qualification observes real synthetic source revocation"
        );
        assert_eq!(
            trace.entry_expiry_sweeps, 0,
            "failed qualification never enters page issue"
        );
        assert_eq!(trace.entry_leases_issued, 0);
        inner.policy.lock().unwrap().shared_enabled = true;
        manager
            .configure_root(
                &owner,
                "unpublish",
                "root",
                &connected,
                false,
                Some(published.security_generation),
                false,
            )
            .unwrap();
        let (stale, trace) = observe_local_file_reads(|| manager.list(&owner, &request, 9));
        assert_eq!(stale.unwrap_err(), FileError::StaleReference);
        assert_eq!(trace.entry_expiry_sweeps, 0);
        assert_eq!(trace.entry_leases_issued, 0);
        assert_eq!(
            manager.read_preview(&owner, &file.entry_ref, &file.revision, 32, 300_002),
            Err(FileError::StaleReference)
        );
        println!(
            "F3_PAGE_BATCH: 9 visible entries, one expiry sweep/page; cross-device/member/cursor rejected; terminal revocation/stale generation issued zero refs; renamed private entity stayed hidden; exact TTL boundary rejected"
        );
    }));
    postgres
        .stop(StopReason::UserRequest)
        .expect("stop only owned synthetic page batch cluster");
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
