use super::*;
use crate::data_scope::tests::fixture_junction;

#[test]
fn cold_privacy_first_copy_and_final_member_dacls_are_distinct() {
    let fixture = tempfile::Builder::new().prefix("cold-privacy-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("synthetic fixture");
    let root = fixture.path();
    let source = root.join("source");
    fs::create_dir_all(source.join("nested/deep/empty")).unwrap();
    let members = ["nested", "nested/deep", "nested/deep/empty", "nested/deep/owner.bin",
        "private-origin", "private-origin/owner.bin"];
    let body = b"synthetic cold owner bytes";
    fs::write(source.join(members[3]), body).unwrap();
    {
        let directory = NativeDirectory::open_trusted(&source).unwrap().create_private_directory("private-origin").unwrap();
        let mut file = directory.create_private_staging("owner.bin", 128).unwrap();
        file.write_all(body).unwrap();
        file.sync().unwrap();
    }
    let parent_acl = fingerprint(root);
    let source_acl = members.map(|name| fingerprint(&source.join(name)));
    let interrupted = root.join("interrupted");
    let completed = root.join("completed");

    let private = tree::create_private_copy_target(&interrupted).expect("atomic protected root");
    assert!(fs::read_dir(&interrupted).unwrap().next().is_none());
    private.verify_for_inheritance().expect("protected ACE and token owner before any copy");
    assert_eq!(with_security_failure(|| tree::copy_cold_data(&source, &interrupted, &private)).unwrap_err(),
        "maintenance.copy_failed:dacl_apply:injected_test_failure");
    assert_eq!(fs::read(interrupted.join(members[3])).unwrap(), body);
    private.verify().unwrap();
    for name in members {
        let path = interrupted.join(name);
        let parent = NativeDirectory::open_trusted(path.parent().unwrap()).unwrap();
        parent.verify_private_copy_child(path.file_name().unwrap(), path.is_dir()).expect("DAT inherited current-user ACL");
    }
    assert_ne!(fingerprint(&interrupted.join(members[3])), source_acl[3]);
    assert_eq!(tree::copy_cold_data(&source, &interrupted, &private).unwrap_err(),
        "maintenance.copy_failed:dacl_private_target_not_empty");

    let completed_private = tree::create_private_copy_target(&completed).unwrap();
    assert_eq!(tree::copy_cold_data(&source, &completed, &private).unwrap_err(), "maintenance.copy_root_identity_changed");
    assert!(fs::read_dir(&completed).unwrap().next().is_none());
    tree::copy_cold_data_for_p17(&source, &completed, &completed_private).expect("DAT followed by durable exact member DACLs");
    completed_private.verify().unwrap();
    assert_eq!(fs::read(completed.join(members[3])).unwrap(), body);
    assert_eq!(members.map(|name| fingerprint(&completed.join(name))), source_acl);
    assert_eq!(members.map(|name| fingerprint(&source.join(name))), source_acl);
    assert_eq!(fingerprint(root), parent_acl);
}

#[test]
fn cold_privacy_rejects_changed_ancestors_and_existing_targets() {
    let fixture = tempfile::Builder::new().prefix("cold-privacy-links-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("synthetic fixture");
    let root = fixture.path();
    let alternate = root.join("alternate");
    fs::create_dir_all(alternate.join("inner")).unwrap();
    fs::write(alternate.join("witness"), b"untouched").unwrap();
    fs::create_dir(root.join("outer")).unwrap();
    for (link, destination) in [(root.join("top-link"), alternate.clone()),
        (root.join("outer/inner-link"), alternate.join("inner"))] {
        fixture_junction(&link, &destination);
        assert!(tree::create_private_copy_target(&link.join("old-data")).is_err());
        assert!(!destination.join("old-data").exists());
        fs::remove_dir(&link).expect("remove only fixture junction, not its target");
    }
    let existing = root.join("existing");
    fs::create_dir(&existing).unwrap();
    let dacl = fingerprint(&existing);
    assert!(tree::create_private_copy_target(&existing).is_err());
    assert_eq!(fingerprint(&existing), dacl);

    let target = root.join("outer/old-data");
    let private = tree::create_private_copy_target(&target).unwrap();
    assert!(fs::rename(&target, root.join("parked-data")).is_err());
    assert!(fs::rename(root.join("outer"), root.join("parked-outer")).is_err());
    private.verify().unwrap();
    assert_eq!(fs::read(alternate.join("witness")).unwrap(), b"untouched");
}
