use super::*;
use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::time::{SystemTime, UNIX_EPOCH};

mod matrix;

fn fixture() -> (PathBuf, PathBuf) {
    fixture_in(Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn fixture_in(boundary: &Path) -> (PathBuf, PathBuf) {
    let boundary = boundary.canonicalize().expect("fixture boundary");
    let root = boundary.join(format!(".yichen-copied-dacl-test-{}-{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
    fs::create_dir(&root).expect("exclusive owned fixture");
    assert!(root.canonicalize().expect("fixture boundary").starts_with(&boundary));
    for name in ["source", "target"] { fs::create_dir(root.join(name)).expect("owned member root"); }
    (boundary, root)
}

fn cleanup(boundary: &Path, root: &Path) {
    assert!(root.canonicalize().expect("cleanup boundary").starts_with(boundary));
    fs::remove_dir_all(root).expect("only owned fixture cleanup");
}

fn user_sid() -> String {
    let user = current_user().expect("normal current token");
    let mut text = null_mut();
    // SAFETY: live token SID and Windows-owned string output.
    assert_ne!(unsafe { ConvertSidToStringSidW(user.sid(), &mut text) }, 0);
    let allocation = LocalAllocation(text.cast());
    allocated_string(allocation.0.cast()).expect("current SID text")
}

fn set_fixture_dacl(path: &Path, sddl: &str) {
    let file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path).expect("own fixture security handle");
    let text = sddl.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
    let mut descriptor = null_mut();
    // SAFETY: bounded owned fixture SDDL and writable Windows allocation slot.
    assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1,
        &mut descriptor, null_mut()) }, 0);
    let allocation = LocalAllocation(descriptor);
    let (dacl, evidence, _) = supported_dacl(allocation.0, "fixture_dacl").expect("non-NULL fixture DACL");
    let protection = if matches!(evidence, DaclEvidence::Acl { protected: true, .. }) {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
    // SAFETY: only a self-created fixture member is changed, DACL only. Parent
    // fixtures are initialized before children; no user tree is referenced.
    assert_eq!(unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT,
        DACL_SECURITY_INFORMATION | protection, null_mut(), null_mut(), dacl, null()) }, NO_ERROR);
}

fn prepare_fixture_dat(source: &NativeCopySecurity, target: &Path) {
    let file = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(target).expect("fixture DAT handle");
    assert_eq!(dat_metadata(&file, "fixture_metadata").expect("target attributes").attributes,
        source.dat.attributes);
    let basic = FILE_BASIC_INFO { CreationTime: source.dat.creation_time, LastAccessTime: source.dat.last_access_time,
        LastWriteTime: source.dat.last_write_time, ChangeTime: 0, FileAttributes: 0 };
    // SAFETY: this S-stage unit fixture explicitly establishes the already
    // copied DAT precondition; the utility's full rollback tests the real tool.
    assert_ne!(unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo,
        (&basic as *const FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) }, 0);
}

#[test]
fn webview_profile_inherits_token_user_full_control_without_touching_its_parent() {
    let (boundary, root) = std::env::var_os("YICHEN_ARTIFACT_OUTPUT").map_or_else(fixture,
        |path| fixture_in(Path::new(&path)));
    {
        let anchor = NativeDirectory::open_trusted(&root.join("source")).unwrap();
        let name = OsStr::new("managed-v1");
        let private = anchor.create_private_directory("managed-v1").unwrap();
        let parent = anchor.open_directory(name).unwrap();
        let before = anchor.capture_child_copy_security(name, true).unwrap().dacl_fingerprint();
        let leaf = "local-component-profile";
        let path = parent.create_webview_profile(leaf).unwrap();
        let profile = parent.open_directory(OsStr::new(leaf)).unwrap();
        let child = profile.create_directory("network-cache").unwrap();
        let user = current_user().unwrap();
        for (directory, inherited) in [(profile, false), (child, true)] {
            let descriptor = read_descriptor(directory.strict_file().unwrap(), DACL_SECURITY_INFORMATION, "fixture_dacl").unwrap();
            let (dacl, _, _) = supported_dacl(descriptor.as_ptr(), "fixture_dacl").unwrap();
            let mut effective = false;
            let mut propagating = false;
            // SAFETY: the descriptor owns the initialized ACL. Allow ACE SIDs
            // are compared while that descriptor and the TOKEN_USER are live.
            unsafe {
                for index in 0..u32::from((*dacl).AceCount) {
                    let mut ace = null_mut();
                    assert_ne!(GetAce(dacl, index, &mut ace), 0);
                    let header = &*ace.cast::<ACE_HEADER>();
                    if header.AceType != 0 || header.AceSize < size_of::<ACCESS_ALLOWED_ACE>() as u16 { continue; }
                    let allow = &*ace.cast::<ACCESS_ALLOWED_ACE>();
                    let flags = u32::from(header.AceFlags);
                    let sid = std::ptr::addr_of!(allow.SidStart).cast_mut().cast();
                    let full = allow.Mask & GENERIC_ALL != 0 || allow.Mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS;
                    if (flags & INHERITED_ACE != 0) != inherited || !full || EqualSid(sid, user.sid()) == 0 { continue; }
                    // NTFS may split effective file rights and generic OI/CI propagation.
                    effective |= flags & INHERIT_ONLY_ACE == 0;
                    let inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
                    propagating |= flags & inherit == inherit;
                }
            }
            assert!(effective && propagating, "missing effective or OI/CI full access, inherited={inherited}");
        }
        assert_eq!(anchor.capture_child_copy_security(name, true).unwrap().dacl_fingerprint(), before);
        assert_eq!(parent.create_webview_profile(leaf), Err(NativeError::Conflict));
        assert!(path.join("network-cache").is_dir());
        assert_eq!(private.control_security(), Ok(NativePrivateControlSecurity::LocalOwnerOnly));
    }
    cleanup(&boundary, &root);
}

#[test]
fn model_move_keeps_legacy_explicit_dacl_across_different_slot_defaults() {
    let (boundary, root) = std::env::var_os("YICHEN_ARTIFACT_OUTPUT").map_or_else(fixture,
        |path| fixture_in(Path::new(&path)));
    {
        let source_path = root.join("source");
        let target_path = root.join("target");
        let source_name = OsStr::new("model.bin");
        let source_model = source_path.join(source_name);
        let bytes = b"locally modified model";
        fs::write(&source_model, bytes).unwrap();
        let sid = user_sid();
        let explicit = format!("D:(A;;FA;;;SY)(A;;0x1200a9;;;BU)(A;;FA;;;{sid})");
        let mut descriptor = null_mut();
        let text = explicit.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
        // SAFETY: bounded synthetic DACL and Windows-owned allocation.
        assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1,
            &mut descriptor, null_mut()) }, 0);
        let security = LocalAllocation(descriptor);
        let fixture_file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC).open(&source_model).unwrap();
        // SAFETY: only the synthetic source; Win32 SetSecurityInfo would add
        // auto-inheritance bookkeeping absent from the legacy installed file.
        assert_eq!(unsafe { NtSetSecurityObject(fixture_file.as_raw_handle(), DACL_SECURITY_INFORMATION, security.0) }, 0);
        drop(fixture_file);
        set_fixture_dacl(&target_path, &format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FR;;;WD)"));

        let source = NativeDirectory::open_trusted(&source_path).unwrap();
        let target = NativeDirectory::open_trusted(&target_path).unwrap();
        let expected = source.capture_child_copy_security(source_name, false).unwrap();
        assert_eq!(expected.inheritance_control, 0);
        assert!(matches!(&expected.dacl, DaclEvidence::Acl { protected: false, aces, .. }
            if aces.len() == 3 && aces.iter().all(|ace| ace[1] == 0)));
        fs::write(target_path.join("ordinary.bin"), b"unrelated default-acl file").unwrap();
        let ordinary = target.capture_child_copy_security(OsStr::new("ordinary.bin"), false).unwrap();
        assert_ne!(expected.dacl_fingerprint(), ordinary.dacl_fingerprint());

        let moved = source.move_child_write_through(source_name, expected.snapshot, &target, "model.bin").unwrap();
        assert_eq!(moved.identity, expected.snapshot.identity);
        assert!(!source_model.exists());
        let published = target.capture_child_copy_security(source_name, false).unwrap();
        assert_eq!(expected.snapshot.identity, published.snapshot.identity);
        assert_eq!(expected.dacl_fingerprint(), published.dacl_fingerprint());
        assert_eq!(fs::read(target_path.join(source_name)).unwrap(), bytes);
        ordinary.verify_source().unwrap();

        let restored = target.move_child_write_through(source_name, published.snapshot, &source, "model.bin").unwrap();
        assert_eq!(restored.identity, expected.snapshot.identity);
        assert!(!target_path.join(source_name).exists());
        let restored = source.capture_child_copy_security(source_name, false).unwrap();
        assert_eq!(restored.dacl_fingerprint(), expected.dacl_fingerprint());
        assert_eq!(fs::read(source_model).unwrap(), bytes);
    }
    cleanup(&boundary, &root);
}

#[test]
fn copies_private_creation_control_bits_exactly_without_touching_excluded_children() {
    let (boundary, root) = fixture();
    {
        let source_path = root.join("source"); let target_path = root.join("target");
        let source = NativeDirectory::open_trusted(&source_path).expect("source anchor");
        {
            let directory = source.create_private_directory("directory").expect("real fresh-install private directory");
            let mut file = directory.create_private_staging("private.bin", 32).expect("real private file");
            file.write_all(b"private bytes").expect("fixture bytes");
            file.sync().expect("fixture durability");
        }
        fs::create_dir(target_path.join("directory")).expect("ordinary inherited target directory");
        fs::write(target_path.join("directory/private.bin"), b"private bytes").expect("DAT fixture body");
        fs::write(target_path.join("directory/excluded.bin"), b"excluded bytes").expect("excluded child");
        let target = NativeDirectory::open_trusted(&target_path).expect("target anchor");
        let source_directory = source.open_directory(OsStr::new("directory")).expect("private source parent");
        let directory = source.capture_child_copy_security(OsStr::new("directory"), true).expect("private directory security");
        let file = source_directory.capture_child_copy_security(OsStr::new("private.bin"), false).expect("private file security");
        for security in [&directory, &file] {
            assert_eq!(security.inheritance_control, SE_DACL_PROTECTED,
                "native private creation is protected without auto-inheritance bookkeeping");
        }
        let target_directory = target.open_directory(OsStr::new("directory")).expect("target parent");
        let excluded = target_directory.capture_child_copy_security(OsStr::new("excluded.bin"), false)
            .expect("excluded before").dacl_fingerprint();
        let directory_target = target.metadata(OsStr::new("directory")).expect("qualified directory").identity;
        let file_target = target_directory.metadata(OsStr::new("private.bin")).expect("qualified file").identity;
        drop(target_directory);
        prepare_fixture_dat(&directory, &target_path.join("directory"));
        prepare_fixture_dat(&file, &target_path.join("directory/private.bin"));
        let directory_receipt = directory.apply_to(&target, directory_target).expect("exact private directory copied");
        let target_directory = target.open_directory(OsStr::new("directory")).expect("copied target parent");
        let file_receipt = file.apply_to(&target_directory, file_target).expect("exact private file copied");
        for (parent, name, expected) in [(&target, "directory", &directory), (&target_directory, "private.bin", &file)] {
            let actual = parent.capture_child_copy_security(OsStr::new(name), expected.snapshot.directory)
                .expect("exact copied control readback");
            assert_eq!(actual.inheritance_control, SE_DACL_PROTECTED);
            assert_eq!(actual.dacl_fingerprint(), expected.dacl_fingerprint());
        }
        for receipt in [&directory_receipt, &file_receipt] { receipt.verify().expect("strict complete security readback"); }
        assert_eq!(target_directory.capture_child_copy_security(OsStr::new("excluded.bin"), false)
            .expect("excluded after parent and file copy").dacl_fingerprint(), excluded);
        assert_eq!(fs::read(target_path.join("directory/excluded.bin")).expect("excluded bytes"), b"excluded bytes");
    }
    cleanup(&boundary, &root);
}

#[test]
fn copies_distinct_protected_and_inherited_member_dacls_without_child_propagation() {
    let (boundary, root) = fixture();
    {
        let source_path = root.join("source"); let target_path = root.join("target");
        fs::create_dir(source_path.join("directory")).expect("source directory");
        fs::create_dir(target_path.join("directory")).expect("target directory");
        let sid = user_sid();
        let custom = format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FR;;;WD)");
        set_fixture_dacl(&source_path.join("directory"), &custom);
        fs::write(source_path.join("directory/inherited.bin"), b"member bytes").expect("source body");
        fs::write(target_path.join("directory/inherited.bin"), b"member bytes").expect("copied body");
        fs::write(target_path.join("directory/excluded.bin"), b"excluded bytes").expect("excluded member");
        fs::write(source_path.join("protected.bin"), b"protected bytes").expect("source body");
        fs::write(target_path.join("protected.bin"), b"protected bytes").expect("copied body");
        set_fixture_dacl(&source_path.join("protected.bin"), &format!("D:P(A;;FA;;;{sid})(A;;FR;;;WD)"));
        let source = NativeDirectory::open_trusted(&source_path).expect("source anchor");
        let target = NativeDirectory::open_trusted(&target_path).expect("target anchor");
        let source_directory = source.open_directory(OsStr::new("directory")).expect("source parent");
        let directory = source.capture_child_copy_security(OsStr::new("directory"), true).expect("source directory DACL");
        let inherited = source_directory.capture_child_copy_security(OsStr::new("inherited.bin"), false).expect("inherited source");
        let protected = source.capture_child_copy_security(OsStr::new("protected.bin"), false).expect("protected source");
        assert_eq!(directory.inheritance_control, SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED);
        assert_eq!(protected.inheritance_control, SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED);
        assert_eq!(inherited.inheritance_control, SE_DACL_AUTO_INHERITED);
        assert!(matches!(directory.dacl, DaclEvidence::Acl { protected: true, .. }));
        assert!(matches!(&inherited.dacl, DaclEvidence::Acl { protected: false, aces, .. }
            if !aces.is_empty() && aces.iter().any(|ace| u32::from(ace[1]) & INHERITED_ACE != 0)));
        let excluded_before = {
            let parent = target.open_directory(OsStr::new("directory")).expect("target parent");
            assert_ne!(parent.capture_child_copy_security(OsStr::new("inherited.bin"), false)
                .expect("different initial file DACL").dacl_fingerprint(), inherited.dacl_fingerprint());
            parent.capture_child_copy_security(OsStr::new("excluded.bin"), false)
                .expect("excluded before").dacl_fingerprint()
        };
        assert_ne!(target.capture_child_copy_security(OsStr::new("directory"), true)
            .expect("different initial directory DACL").dacl_fingerprint(), directory.dacl_fingerprint());
        assert_ne!(target.capture_child_copy_security(OsStr::new("protected.bin"), false)
            .expect("different initial protected file DACL").dacl_fingerprint(), protected.dacl_fingerprint());
        prepare_fixture_dat(&directory, &target_path.join("directory"));
        prepare_fixture_dat(&inherited, &target_path.join("directory/inherited.bin"));
        prepare_fixture_dat(&protected, &target_path.join("protected.bin"));
        let directory_target = target.metadata(OsStr::new("directory")).expect("qualified directory").identity;
        let inherited_target = target.open_directory(OsStr::new("directory")).expect("qualification parent")
            .metadata(OsStr::new("inherited.bin")).expect("qualified inherited file").identity;
        let protected_target = target.metadata(OsStr::new("protected.bin")).expect("qualified protected file").identity;
        let directory_receipt = directory.apply_to(&target, directory_target).expect("protected directory copied without propagation");
        let target_directory = target.open_directory(OsStr::new("directory")).expect("copied target parent");
        assert_eq!(target_directory.capture_child_copy_security(OsStr::new("excluded.bin"), false)
            .expect("excluded after parent apply").dacl_fingerprint(), excluded_before);
        let file_receipt = inherited.apply_to(&target_directory, inherited_target).expect("inherited file DACL copied");
        let protected_receipt = protected.apply_to(&target, protected_target).expect("protected file DACL copied");
        for receipt in [&directory_receipt, &file_receipt, &protected_receipt] {
            receipt.verify().expect("full DACL and DAT readback, same owner/group and identities");
        }
        assert_eq!(target_directory.capture_child_copy_security(OsStr::new("excluded.bin"), false)
            .expect("excluded final").dacl_fingerprint(), excluded_before);
        assert_eq!(fs::read(target_path.join("directory/excluded.bin")).expect("excluded body"), b"excluded bytes");
        assert_eq!(fs::read(source_path.join("protected.bin")).expect("unchanged source body"), b"protected bytes");
    }
    cleanup(&boundary, &root);
}

#[test]
#[ignore = "Explicit retained-a05 metadata-only diagnostic; original source is never modified"]
fn retained_runtime_readonly_metadata_control_distinguishes_source_fields() {
    let retained = std::path::PathBuf::from(std::env::var_os("YICHEN_RETAINED_METADATA_FIXTURE")
        .expect("approved retained program fixture"));
    assert_eq!(retained.file_name(), Some(OsStr::new("new-program")));
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent)
        .expect("workspace").join(".validation");
    let boundary = fs::canonicalize(workspace).expect("owned I control boundary");
    let control = boundary.join(format!("yichen-source-read-control-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_nanos()));
    fs::create_dir(&control).expect("create-only independent I control");
    assert!(fs::canonicalize(&control).expect("I control scope").starts_with(&boundary));
    fs::create_dir(control.join("runtime")).expect("I runtime control");
    fs::write(control.join("runtime/inert.bin"), b"inert metadata control").expect("only new I fixture bytes");
    let mut failures = Vec::new();
    for (label, root) in [("retained_c", retained.as_path()), ("owned_i", control.as_path())] {
        let parent = NativeDirectory::open_trusted(root).expect("read-only source parent");
        let evidence = parent.capture_child_copy_security(OsStr::new("runtime"), true)
            .expect("read-only source metadata and DACL capture");
        let before_enumeration = evidence.verify_source();
        let mut count = 0usize;
        {
            for entry in fs::read_dir(root.join("runtime")).expect("direct runtime children only") {
                fs::symlink_metadata(entry.expect("direct child").path()).expect("no-follow child metadata only");
                count += 1;
            }
        }
        let after_enumeration = evidence.verify_source();
        let after = parent.capture_child_copy_security(OsStr::new("runtime"), true)
            .expect("fresh read-only source metadata and DACL capture");
        eprintln!("copy_readonly_control:{label}:children={count}:snapshot_before={:?}:snapshot_after={:?}:dat_before={:?}:dat_after={:?}:dacl_changed={}:inheritance_changed={}:before_enumeration={before_enumeration:?}:after_enumeration={after_enumeration:?}",
            evidence.snapshot, after.snapshot, evidence.dat, after.dat, evidence.dacl != after.dacl,
            evidence.inheritance_control != after.inheritance_control);
        // Check only the diagnostic projection with in-memory data; no source time is set.
        let difference = NativeCopySourceDifference::snapshots("pre_apply", evidence.snapshot,
            ObjectSnapshot { change_time: evidence.snapshot.change_time + 1, ..evidence.snapshot });
        assert!(difference.change_time && !difference.identity && !difference.object_type && !difference.length && !difference.stable_dat);
        let mut diagnostic = NativeCopySecurityError::native("source_changed", NativeError::VersionConflict);
        diagnostic.source_difference = Some(difference);
        assert!(diagnostic.to_string().contains("source_check=pre_apply"));
        assert!(diagnostic.to_string().contains("change_time=true"));
        if before_enumeration.is_err() || after_enumeration.is_err() {
            failures.push(format!("{label}:before={before_enumeration:?}:after={after_enumeration:?}"));
        }
    }
    assert!(fs::canonicalize(&control).expect("I cleanup scope").starts_with(&boundary));
    fs::remove_dir_all(&control).expect("only new I control cleanup");
    assert!(failures.is_empty(), "read-only source guard refusal: {failures:?}");
}

#[test]
fn source_mutation_and_denied_target_fail_without_reporting_security_copied() {
    let (boundary, root) = fixture();
    {
        let source_path = root.join("source"); let target_path = root.join("target");
        fs::write(source_path.join("denied.bin"), b"same bytes").expect("source body");
        fs::write(target_path.join("denied.bin"), b"same bytes").expect("copied body");
        fs::write(source_path.join("changed.bin"), b"original").expect("source body");
        fs::write(target_path.join("changed.bin"), b"original").expect("copied body");
        let source = NativeDirectory::open_trusted(&source_path).expect("source anchor");
        let target = NativeDirectory::open_trusted(&target_path).expect("target anchor");
        let denied = source.capture_child_copy_security(OsStr::new("denied.bin"), false).expect("source DACL");
        let accessed = DatMetadata { last_access_time: denied.dat.last_access_time + 1, ..denied.dat };
        assert!(accessed.stable_eq(denied.dat), "access-time observation is not a stable version");
        for changed in [
            DatMetadata { creation_time: accessed.creation_time + 1, ..accessed },
            DatMetadata { last_write_time: accessed.last_write_time + 1, ..accessed },
            DatMetadata { attributes: accessed.attributes ^ FILE_ATTRIBUTE_READONLY, ..accessed },
        ] { assert!(!changed.stable_eq(denied.dat), "stable DAT changes must not be ignored"); }
        prepare_fixture_dat(&denied, &target_path.join("denied.bin"));
        // OWNER RIGHTS removes the owner's implicit WRITE_DAC for this one
        // self-created test file, while ordinary body/metadata reads stay valid.
        set_fixture_dacl(&target_path.join("denied.bin"),
            &format!("D:P(D;;WD;;;OW)(A;;FA;;;{})", user_sid()));
        let denied_before = target.capture_child_copy_security(OsStr::new("denied.bin"), false)
            .expect("denied target can still be read").dacl_fingerprint();
        let denied_target = target.metadata(OsStr::new("denied.bin")).expect("qualified denied target").identity;
        let error = match denied.apply_to(&target, denied_target) { Ok(_) => panic!("denied target reported copied"), Err(error) => error };
        assert_eq!(error.stage, "dacl_open_target");
        assert_eq!(error.cause, NativeError::AccessDenied);
        assert_eq!(target.capture_child_copy_security(OsStr::new("denied.bin"), false)
            .expect("denied target after").dacl_fingerprint(), denied_before);
        let changed = source.capture_child_copy_security(OsStr::new("changed.bin"), false).expect("source DACL");
        prepare_fixture_dat(&changed, &target_path.join("changed.bin"));
        let target_before = target.capture_child_copy_security(OsStr::new("changed.bin"), false)
            .expect("unchanged target before").dacl_fingerprint();
        let changed_target = target.metadata(OsStr::new("changed.bin")).expect("qualified target").identity;
        fs::write(source_path.join("changed.bin"), b"mutated source body").expect("test source mutation");
        let error = match changed.apply_to(&target, changed_target) { Ok(_) => panic!("changed source reported copied"), Err(error) => error };
        assert_eq!(error.stage, "source_changed");
        assert_eq!(target.capture_child_copy_security(OsStr::new("changed.bin"), false)
            .expect("unchanged target after").dacl_fingerprint(), target_before);
        assert_eq!(fs::read(target_path.join("changed.bin")).expect("unchanged target bytes"), b"original");

        fs::write(source_path.join("replaced.bin"), b"same-sized body").expect("source body");
        fs::write(target_path.join("replaced.bin"), b"same-sized body").expect("first target body");
        set_fixture_dacl(&source_path.join("replaced.bin"),
            &format!("D:P(A;;FA;;;{})(A;;FR;;;WD)", user_sid()));
        let replaced = source.capture_child_copy_security(OsStr::new("replaced.bin"), false).expect("source DACL");
        prepare_fixture_dat(&replaced, &target_path.join("replaced.bin"));
        let qualified = target.metadata(OsStr::new("replaced.bin")).expect("qualified single-link target");
        // Retain the first object, avoiding deletion/file-ID reuse. A fresh,
        // single-link substitute has identical stable DAT/size but a different ID.
        fs::rename(target_path.join("replaced.bin"), target_path.join("retained-original.bin"))
            .expect("retain qualified target");
        fs::write(target_path.join("replaced.bin"), b"same-sized body").expect("single-link substitute");
        prepare_fixture_dat(&replaced, &target_path.join("replaced.bin"));
        let substitute = target.capture_child_copy_security(OsStr::new("replaced.bin"), false)
            .expect("safe single-link substitute");
        assert_ne!(substitute.snapshot.identity, qualified.identity);
        assert_eq!(substitute.snapshot.length, qualified.length);
        assert!(substitute.dat.stable_eq(replaced.dat));
        assert_ne!(substitute.dacl_fingerprint(), replaced.dacl_fingerprint());
        let substitute_before = substitute.dacl_fingerprint();
        let error = match replaced.apply_to(&target, qualified.identity) {
            Ok(_) => panic!("substituted target reported copied"), Err(error) => error,
        };
        assert_eq!(error.stage, "target_binding_changed");
        assert_eq!(error.cause, NativeError::VersionConflict);
        assert_eq!(target.capture_child_copy_security(OsStr::new("replaced.bin"), false)
            .expect("substitute DACL unchanged").dacl_fingerprint(), substitute_before);
        assert_eq!(fs::read(target_path.join("replaced.bin")).expect("substitute body unchanged"), b"same-sized body");
        assert_eq!(fs::read(target_path.join("retained-original.bin")).expect("qualified body retained"), b"same-sized body");
    }
    cleanup(&boundary, &root);
}
