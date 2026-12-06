use super::tests::NativeFixture;
use super::*;

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let base =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.validation/cu-finalization");
        fs::create_dir_all(&base).unwrap();
        let root = base
            .canonicalize()
            .unwrap()
            .join(ipc::random_hex(12).unwrap());
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn path(&self) -> String {
        finalization_record_path("store", &"a".repeat(64)).unwrap()
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.validation/cu-finalization")
            .canonicalize()
            .unwrap();
        let root = self.0.canonicalize().unwrap();
        assert!(root.starts_with(&base) && root != base);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn finalization_path_is_one_exact_store_record_not_a_general_file_port() {
    let path = finalization_record_path("instance/store", &"a".repeat(64)).unwrap();
    assert_eq!(finalization_store_path(&path).unwrap(), "instance/store");
    for store in [
        "",
        "../store",
        "store/../outside",
        "/absolute",
        "store/__yichen_hidden",
    ] {
        assert!(finalization_record_path(store, &"a".repeat(64)).is_err());
    }
    for id in ["", "aa", &"A".repeat(64), &"g".repeat(64)] {
        assert!(finalization_record_path("store", id).is_err());
    }
    for path in [
        "handoff-finalization/file.json",
        "store/file.json",
        "store/handoff-finalization/a.json",
    ] {
        assert!(finalization_store_path(path).is_err());
    }
}

#[test]
fn exact_existing_finalization_is_read_back_without_another_publication() {
    let files = Files::new();
    let path = files.path();
    let target = files.0.join(&path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, b"immutable record").unwrap();
    let attempted = Cell::new(false);
    let calls = Cell::new(0);
    let readback = finalization_record_io(
        &files.0,
        &path,
        b"immutable record",
        PrivateToolOwnerFinalizationMode::FirstPublish,
        false,
        &attempted,
        || {
            calls.set(calls.get() + 1);
            Ok(())
        },
        || Ok(()),
    )
    .unwrap();
    assert_eq!(readback.relative_path, path);
    assert_eq!(readback.bytes, b"immutable record");
    assert_eq!(readback.size_bytes, 16);
    assert_eq!(
        readback.sha256,
        format!("{:x}", Sha256::digest(b"immutable record"))
    );
    assert!(!attempted.get());
    assert_eq!(calls.get(), 0);
    assert!(confirmed_finalization_bytes(&path, b"different", readback.bytes).is_err());
}

#[test]
fn unknown_missing_record_is_only_read_and_never_automatically_replayed() {
    let files = Files::new();
    let attempted = Cell::new(false);
    let calls = Cell::new(0);
    let result = finalization_record_io(
        &files.0,
        &files.path(),
        b"immutable record",
        PrivateToolOwnerFinalizationMode::ReadOnlyReconcile,
        true,
        &attempted,
        || {
            calls.set(calls.get() + 1);
            Ok(())
        },
        || Ok(()),
    );
    assert!(matches!(
        result,
        Err("component.user_data_finalization_missing")
    ));
    assert_eq!(calls.get(), 0);
    assert!(!attempted.get());
    assert_eq!(fs::read_dir(&files.0).unwrap().count(), 0);
    let readonly = finalization_record_io(
        &files.0,
        &files.path(),
        b"immutable record",
        PrivateToolOwnerFinalizationMode::FirstPublish,
        false,
        &attempted,
        || {
            calls.set(calls.get() + 1);
            Ok(())
        },
        || Ok(()),
    );
    assert!(matches!(readonly, Err(DENIED)));
    attempted.set(true);
    let uncertain = finalization_record_io(
        &files.0,
        &files.path(),
        b"immutable record",
        PrivateToolOwnerFinalizationMode::FirstPublish,
        true,
        &attempted,
        || {
            calls.set(calls.get() + 1);
            Ok(())
        },
        || Ok(()),
    );
    assert!(matches!(
        uncertain,
        Err("component.user_data_write_outcome_unknown")
    ));
    assert_eq!(calls.get(), 0);
}

#[test]
fn ordinary_private_execution_and_owner_writes_cannot_manufacture_finalization_records() {
    let fixture = NativeFixture::new();
    let declaration = ComponentUserDataLoanResourceDeclaration {
        resource_ref: "caller:store".to_owned(),
        kind: ComponentUserDataLoanResourceKind::Directory,
        relative_path: "original/store".to_owned(),
        operations: vec![
            ComponentUserDataLoanOperation::Read,
            ComponentUserDataLoanOperation::AtomicReplace,
        ],
        delivery_read_paths: vec![],
    };
    let execution = ComponentUserDataLoan::capture(
        &fixture.user_data,
        &fixture.components,
        &fixture.scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
        "private-execution",
        vec![declaration.clone()],
    )
    .unwrap();
    let mut owner_declaration = declaration;
    owner_declaration
        .operations
        .push(ComponentUserDataLoanOperation::Delete);
    let owner = ComponentUserDataOwnerLoan::capture(
        &fixture.user_data,
        &fixture.components,
        &fixture.scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
        "private-owner",
        vec![owner_declaration],
    )
    .unwrap();
    for folder in ["handoff-finalization", "HANDOFF-FINALIZATION"] {
        let path = format!("original/store/{folder}/{}.json", "a".repeat(64));
        for cap in [&execution, &owner.loan] {
            assert!(matches!(
                cap.resource_for(
                    ComponentUserDataLoanOperation::AtomicReplace,
                    "caller:store",
                    &path
                ),
                Err(DENIED)
            ));
            assert!(
                cap.resource_for(ComponentUserDataLoanOperation::Read, "caller:store", &path)
                    .is_ok()
            );
        }
        assert!(matches!(
            owner.loan.resource_for(
                ComponentUserDataLoanOperation::Delete,
                "caller:store",
                &path
            ),
            Err(DENIED)
        ));
    }
    assert!(
        execution
            .resource_for(
                ComponentUserDataLoanOperation::AtomicReplace,
                "caller:store",
                "original/store/ordinary.json"
            )
            .is_ok()
    );
    assert!(
        owner
            .loan
            .resource_for(
                ComponentUserDataLoanOperation::AtomicReplace,
                "caller:store",
                "original/store/ordinary.json"
            )
            .is_ok()
    );
    // The historical Active file API is unchanged; it is not a private receipt issuer.
    fixture
        .user_data
        .atomic_replace(
            &fixture.scope.native.owner_person_id,
            &fixture.instance.component_id,
            &format!(
                "original/store/handoff-finalization/{}.json",
                "b".repeat(64)
            ),
            b"ordinary caller data, not trusted finalization evidence",
        )
        .unwrap();
}

#[cfg(windows)]
#[test]
fn fresh_record_does_not_consume_or_wait_for_unrelated_abandoned_material() {
    for name in [
        "__yichen_write_abandoned.tmp",
        "__yichen_backup_abandoned.tmp",
    ] {
        let files = Files::new();
        let path = files.path();
        let abandoned = files.0.join("store/handoff-finalization").join(name);
        fs::create_dir_all(abandoned.parent().unwrap()).unwrap();
        fs::write(&abandoned, b"abandoned task recovery bytes").unwrap();
        let attempted = Cell::new(false);
        let fresh = finalization_record_io(
            &files.0,
            &path,
            b"only this fresh task",
            PrivateToolOwnerFinalizationMode::FirstPublish,
            true,
            &attempted,
            || Ok(()),
            || Ok(()),
        )
        .unwrap();
        assert!(attempted.get());
        assert_eq!(fresh.relative_path, path);
        assert_eq!(fresh.bytes, b"only this fresh task");
        assert_eq!(
            fs::read(&abandoned).unwrap(),
            b"abandoned task recovery bytes"
        );
        assert_eq!(
            fs::read_dir(abandoned.parent().unwrap()).unwrap().count(),
            2
        );
    }
}

#[cfg(windows)]
#[test]
fn first_finalization_create_is_once_and_same_record_is_idempotent() {
    let files = Files::new();
    let attempted = Cell::new(false);
    let calls = Cell::new(0);
    for _ in 0..2 {
        let readback = finalization_record_io(
            &files.0,
            &files.path(),
            b"immutable record",
            PrivateToolOwnerFinalizationMode::FirstPublish,
            true,
            &attempted,
            || {
                calls.set(calls.get() + 1);
                Ok(())
            },
            || Ok(()),
        )
        .unwrap();
        assert_eq!(readback.bytes, b"immutable record");
    }
    assert!(attempted.get());
    assert_eq!(calls.get(), 1);
    assert_eq!(
        fs::read_dir(files.0.join("store/handoff-finalization"))
            .unwrap()
            .count(),
        1
    );
}

#[cfg(windows)]
#[test]
fn competing_different_or_future_records_are_never_overwritten() {
    for competing in [
        b"different record".as_slice(),
        br#"{"format":"yichen-caller-handoff-finalization","version":2}"#.as_slice(),
    ] {
        let files = Files::new();
        let path = files.path();
        let attempted = Cell::new(false);
        let result = finalization_record_io(
            &files.0,
            &path,
            b"this original intent",
            PrivateToolOwnerFinalizationMode::FirstPublish,
            true,
            &attempted,
            || {
                fs::write(files.0.join(&path), competing).unwrap();
                Ok(())
            },
            || Ok(()),
        );
        assert!(matches!(
            result,
            Err("component.user_data_write_outcome_unknown")
        ));
        assert!(attempted.get());
        assert_eq!(fs::read(files.0.join(&path)).unwrap(), competing);
        let pending: Vec<_> = fs::read_dir(files.0.join("store/handoff-finalization"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("__yichen_write_")
            })
            .collect();
        assert_eq!(pending.len(), 1);
        assert_eq!(fs::read(&pending[0]).unwrap(), b"this original intent");
    }
}

#[cfg(windows)]
#[test]
fn identical_racing_record_is_confirmed_by_readback_without_republication() {
    let files = Files::new();
    let path = files.path();
    let attempted = Cell::new(false);
    let readback = finalization_record_io(
        &files.0,
        &path,
        b"this original intent",
        PrivateToolOwnerFinalizationMode::FirstPublish,
        true,
        &attempted,
        || {
            fs::write(files.0.join(&path), b"this original intent").unwrap();
            Ok(())
        },
        || Ok(()),
    )
    .unwrap();
    assert!(attempted.get());
    assert_eq!(readback.bytes, b"this original intent");
    let count = fs::read_dir(files.0.join("store/handoff-finalization"))
        .unwrap()
        .count();
    let reconciled = finalization_record_io(
        &files.0,
        &path,
        b"this original intent",
        PrivateToolOwnerFinalizationMode::ReadOnlyReconcile,
        true,
        &attempted,
        || Err::<(), _>("must never replay"),
        || Ok(()),
    )
    .unwrap();
    assert_eq!(reconciled.bytes, readback.bytes);
    assert_eq!(
        fs::read_dir(files.0.join("store/handoff-finalization"))
            .unwrap()
            .count(),
        count
    );
}

#[cfg(windows)]
#[test]
fn rejection_before_publication_can_retry_only_the_same_unattempted_intent() {
    let files = Files::new();
    let attempted = Cell::new(false);
    let rejected = finalization_record_io(
        &files.0,
        &files.path(),
        b"original intent",
        PrivateToolOwnerFinalizationMode::FirstPublish,
        true,
        &attempted,
        || Err::<(), _>("synthetic.commit_fenced"),
        || Ok(()),
    );
    assert!(matches!(rejected, Err("synthetic.commit_fenced")));
    assert!(!attempted.get());
    assert_eq!(
        fs::read_dir(files.0.join("store/handoff-finalization"))
            .unwrap()
            .count(),
        0
    );
    let confirmed = finalization_record_io(
        &files.0,
        &files.path(),
        b"original intent",
        PrivateToolOwnerFinalizationMode::FirstPublish,
        true,
        &attempted,
        || Ok(()),
        || Ok(()),
    )
    .unwrap();
    assert_eq!(confirmed.bytes, b"original intent");
}
