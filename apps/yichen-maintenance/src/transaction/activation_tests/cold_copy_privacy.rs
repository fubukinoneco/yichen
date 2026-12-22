use super::*;
use yichen_file_native::NativeDirectory;

fn assert_interrupted_private_tree(root: &Path, relative: &str, content: &[u8]) {
    let directory = NativeDirectory::open_trusted(root).unwrap();
    directory.verify_private_copy_root().expect("interruption retains a protected copy root");
    let relative = Path::new(relative);
    let mut current = directory;
    for part in relative.parent().unwrap().components() {
        current.verify_private_copy_child(part.as_os_str(), true).expect("subdirectory inherited owner-only ACE");
        current = current.open_directory(part.as_os_str()).unwrap();
    }
    current.verify_private_copy_child(relative.file_name().unwrap(), false).expect("file inherited owner-only ACE");
    assert_eq!(fs::read(root.join(relative)).unwrap(), content);
}

#[test]
fn cold_privacy_regular_backup_stops_private_before_activation() {
    let fixture = Fixture::new();
    let request = short_request(&fixture);
    fs::create_dir_all(request.data_root.join("nested/deep")).unwrap();
    let member = "nested/deep/owner.bin";
    fs::write(request.data_root.join(member), b"synthetic private bytes").unwrap();
    let before = activation::read_active_record(request.installation_root(), None).unwrap();
    let stopped = crate::copy_security::with_security_failure(|| activate_inert(&request)).unwrap_err();
    assert!(stopped.contains("dacl_apply:injected_test_failure"), "{stopped}");
    let target = request.journal_path().with_file_name("old-data");
    assert_interrupted_private_tree(&target, member, b"synthetic private bytes");
    assert_eq!(fs::read(request.data_root.join(member)).unwrap(), b"synthetic private bytes");
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), before);
    assert!(!request.data_root.join(PENDING_FILE).exists());
}

#[test]
fn cold_privacy_special_recovery_leaves_interrupted_stage_private() {
    let fixture = Fixture::new();
    let (journal, _) = p17_recovery_fixture(&fixture, false, false);
    let request = &journal.request;
    let path = request.journal_path();
    let digest = sha256_file(&path).unwrap();
    let member = "postgres/cluster/fixture-ledger";
    fs::write(request.data_root.join(member), b"failed scene before repair").unwrap();
    let selected = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
    let recover = || p17_recovery::recover_with(&path, &digest, Duration::ZERO, admit_synthetic_p17_recovery, |_| Ok(()));
    let stopped = crate::copy_security::with_security_failure_after(1, recover).unwrap_err();
    assert!(stopped.contains("dacl_apply:injected_test_failure"), "{stopped}");
    let stage = request.data_root.join("system").join(format!("p17-recovery-stage-{}", request.session_id));
    assert_interrupted_private_tree(&stage, member, b"schema 35 synthetic");
    let recovery = path.with_file_name("p17-recovery");
    NativeDirectory::open_trusted(&recovery.join("failed-data")).unwrap().verify_private_copy_root().unwrap();
    assert_eq!(fs::read(recovery.join("failed-data").join(member)).unwrap(), b"failed scene before repair");
    assert!(!recovery.join("restore-stage.json").exists());
    assert_eq!(recover().unwrap_err(), "maintenance.p17_recovery_stage_changed");
    assert_eq!(fs::read(request.data_root.join(member)).unwrap(), b"failed scene before repair");
    assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap().unwrap(), selected);
    assert!(request.data_root.join(PENDING_FILE).exists());
}
