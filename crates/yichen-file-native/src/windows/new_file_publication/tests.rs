use super::*;
use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;

fn descriptor(sddl: &str) -> LocalAllocation {
    let text: Vec<_> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut descriptor = null_mut();
    // SAFETY: terminated synthetic-only SDDL and owned descriptor output.
    assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(),
        SDDL_REVISION_1, &mut descriptor, null_mut()) }, 0);
    LocalAllocation(descriptor)
}

fn fixture() -> (PathBuf, NativeDirectory, NativePrivateDirectory) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().canonicalize().unwrap();
    let approved = workspace.join(".validation/file-publication-20261009");
    std::fs::create_dir_all(&approved).unwrap();
    let mut random = [0; 16];
    getrandom::fill(&mut random).unwrap();
    let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let path = approved.join(format!("native-{name}"));
    std::fs::create_dir(&path).unwrap();
    let path = path.canonicalize().unwrap();
    assert!(path.starts_with(&approved));
    let root = NativeDirectory::open_trusted(&path).unwrap();
    let private = root.create_private_directory("private").unwrap();
    println!("F20 native fixture retained: {}", path.display());
    (path, root, private)
}

fn public_parent(root: &NativeDirectory, inherit: bool) -> NativeDirectory {
    let user = current_user().unwrap();
    let mut text = null_mut();
    // SAFETY: valid retained current-user SID and owned LocalFree output.
    assert_ne!(unsafe { ConvertSidToStringSidW(user.sid(), &mut text) }, 0);
    let allocation = LocalAllocation(text.cast());
    let sid = allocated_string(allocation.0.cast()).unwrap();
    let sddl = if inherit {
        // Keep the native-create reference nonredundant. Creator SID mapping
        // is covered separately rather than adding a subset grant to this SID.
        format!("D:P(D;OI;FW;;;BG)(A;OICI;FA;;;SY)(A;OICI;FA;;;{sid})(A;OI;FR;;;BU)")
    } else { format!("D:P(A;;FA;;;SY)(A;;FA;;;{sid})") };
    let descriptor = descriptor(&sddl);
    let file = nt_open_with_access(Some(root.handle().unwrap()), &"output".encode_utf16().collect::<Vec<_>>(),
        FILE_CREATE, true, READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | FILE_TRAVERSE
            | SYNCHRONIZE, FILE_SHARE_READ | FILE_SHARE_WRITE, descriptor.0).unwrap();
    NativeDirectory::from_file(file, Some(root.clone())).unwrap()
}

#[test]
fn ordinary_child_derivation_tracks_auto_inheritance_without_relaxing_the_readback() {
    let token = current_user().unwrap();
    for (mode, expected) in [("P", 0), ("PAI", SE_DACL_AUTO_INHERITED)] {
        let parent = descriptor(&format!("D:{mode}(A;OICI;FA;;;SY)"));
        for directory in [false, true] {
            let child = ordinary_child_security(parent.0, &token, directory).unwrap();
            assert_eq!(inheritance_control(child.0).unwrap(), expected);
            if directory {
                let nested = ordinary_child_security(child.0, &token, true).unwrap();
                assert_eq!(inheritance_control(nested.0).unwrap(), expected);
            }
        }
    }

    let plain = descriptor("O:SYG:SYD:(A;;FA;;;SY)");
    let auto = descriptor("O:SYG:SYD:AI(A;;FA;;;SY)");
    assert_eq!(dacl_evidence(plain.0).unwrap().1, dacl_evidence(auto.0).unwrap().1);
    assert!(!same_child_security(plain.0, auto.0).unwrap());
    let request = descriptor("D:PAR(A;OICI;FA;;;SY)");
    assert!(matches!(ordinary_child_security(request.0, &token, false), Err(NativeError::Unavailable)));
}

#[test]
fn ordinary_child_derivation_matches_ntfs_create_under_protected_roots() {
    let (_, root, _) = fixture();
    let user = current_user().unwrap();
    let mut text = null_mut();
    // SAFETY: valid retained token and LocalFree-owned SID text.
    assert_ne!(unsafe { ConvertSidToStringSidW(user.sid(), &mut text) }, 0);
    let allocation = LocalAllocation(text.cast());
    let sid = allocated_string(allocation.0.cast()).unwrap();
    for (name, extra, automatic) in [("private", "", false), ("setup", "(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", false),
        ("automatic", "", true)] {
        let sd = descriptor(&format!("O:{sid}D:P{extra}(A;OICI;FA;;;{sid})"));
        let file = nt_open_with_access(Some(root.handle().unwrap()), &format!("parent-{name}").encode_utf16().collect::<Vec<_>>(),
            FILE_CREATE, true, READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | FILE_TRAVERSE
                | SYNCHRONIZE, FILE_SHARE_READ | FILE_SHARE_WRITE, sd.0).unwrap();
        if automatic {
            let dacl = dacl_evidence(sd.0).unwrap().0;
            // SAFETY: only this freshly created empty fixture, before any child exists.
            assert_eq!(unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, null_mut(), null_mut(), dacl, null()) }, NO_ERROR);
        }
        let mut parent = NativeDirectory::from_file(file, Some(root.clone())).unwrap();
        let input = read_security(parent.strict_file().unwrap(), DACL_SECURITY_INFORMATION).unwrap();
        assert_eq!(inheritance_control(input.0).unwrap(), SE_DACL_PROTECTED
            | if automatic { SE_DACL_AUTO_INHERITED } else { 0 });
        for _ in 0..2 {
            let file = parent.create_file("control.json").unwrap();
            let folder = parent.create_directory("program").unwrap();
            assert!(parent.matches_new_file_security(&file).unwrap(), "{name}: file");
            assert!(parent.matches_new_directory_security(&folder).unwrap(), "{name}: directory");
            assert!(folder.same_new_directory_security(&parent, true).unwrap(), "{name}: nested");
            parent = folder;
        }
    }
}

#[test]
fn server_creator_owner_and_group_come_from_server_stage_not_local_token() {
    let owner = "S-1-5-21-111-222-333-500";
    let group = "S-1-5-21-111-222-333-513";
    let parent = descriptor("D:P(A;OI;GR;;;CO)(A;OI;GR;;;CG)");
    let creator = descriptor(&format!("O:{owner}G:{group}"));
    let inherited = DefaultFileSecurity::new_server_inherited(&parent, &creator).unwrap();
    let expected = descriptor(&format!("O:{owner}G:{group}D:(A;ID;FR;;;{owner})(A;ID;FR;;;{group})"));
    assert_eq!(dacl_evidence(inherited.0).unwrap().1, dacl_evidence(expected.0).unwrap().1);
    require_same_owner_group(inherited.0, creator.0).unwrap();
    let no_inheritance = descriptor("D:P(A;;FA;;;SY)");
    assert!(matches!(DefaultFileSecurity::new_server_inherited(&no_inheritance, &creator), Err(NativeError::Unavailable)));
}

fn stage(private: &NativePrivateDirectory, name: &str) -> NativeFile {
    let mut stage = private.create_staging(name).unwrap();
    stage.write_range(0, b"original staged bytes").unwrap();
    stage
}

fn effective_file_dacl(evidence: &DaclEvidence) -> Option<(u8, Vec<Vec<u8>>, Vec<Vec<u8>>)> {
    let DaclEvidence::Acl { revision, aces, .. } = evidence else { return None; };
    if aces.is_empty() { return None; }
    let mut denies = Vec::new();
    let mut allows = Vec::new();
    for ace in aces {
        // Only simple effective file ACEs are comparable here. Keep the whole
        // type/mask/SID body; object/callback ACEs and other flags fail closed.
        if ace.len() < 8 || !matches!(ace[0], 0 | 1)
            || ace[1] & !(INHERITED_ACE as u8) != 0
            || usize::from(u16::from_le_bytes([ace[2], ace[3]])) != ace.len() {
            return None;
        }
        let mut normalized = ace.clone();
        normalized[1] &= !(INHERITED_ACE as u8);
        if ace[0] == 1 {
            if !allows.is_empty() { return None; }
            denies.push(normalized);
        } else {
            allows.push(normalized);
        }
    }
    // Order within one contiguous allow block does not change these rights.
    // Denies and their block boundary retain their exact original order.
    allows.sort();
    Some((*revision, denies, allows))
}

#[test]
fn publication_reference_comparison_preserves_every_right_and_rejects_other_ace_semantics() {
    let reference = descriptor("D:P(D;;FW;;;BG)(A;;FR;;;BU)(A;;FA;;;SY)");
    let evidence = dacl_evidence(reference.0).unwrap().1;
    let DaclEvidence::Acl { revision, aces, .. } = &evidence else { unreachable!() };
    let expected = effective_file_dacl(&evidence).unwrap();
    let mut equivalent = aces.clone();
    equivalent[1..].reverse();
    for ace in &mut equivalent { ace[1] |= INHERITED_ACE as u8; }
    assert_eq!(effective_file_dacl(&DaclEvidence::Acl { protected: false, revision: *revision, aces: equivalent }), Some(expected.clone()));
    for offset in [4, aces[1].len() - 1] {
        let mut changed = aces.clone(); changed[1][offset] ^= 1;
        assert_ne!(effective_file_dacl(&DaclEvidence::Acl { protected: false, revision: *revision, aces: changed }), Some(expected.clone()));
    }
    let mut interleaved = aces.clone(); interleaved.swap(0, 1);
    assert!(effective_file_dacl(&DaclEvidence::Acl { protected: false, revision: *revision, aces: interleaved }).is_none());
    for flag in [OBJECT_INHERIT_ACE, CONTAINER_INHERIT_ACE, NO_PROPAGATE_INHERIT_ACE, INHERIT_ONLY_ACE] {
        let mut changed = aces.clone(); changed[1][1] |= flag as u8;
        assert!(effective_file_dacl(&DaclEvidence::Acl { protected: false, revision: *revision, aces: changed }).is_none());
    }
    for kind in [5, 9] {
        let mut changed = aces.clone(); changed[1][0] = kind;
        assert!(effective_file_dacl(&DaclEvidence::Acl { protected: false, revision: *revision, aces: changed }).is_none());
    }
}

#[test]
fn absent_null_and_empty_dacl_have_distinct_evidence() {
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let pointer = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
    // SAFETY: live initialized in-memory fixture descriptor, no filesystem IO.
    assert_ne!(unsafe { InitializeSecurityDescriptor(pointer, SECURITY_DESCRIPTOR_REVISION) }, 0);
    assert_eq!(dacl_evidence(pointer).unwrap().1, DaclEvidence::Absent);
    assert_ne!(unsafe { SetSecurityDescriptorDacl(pointer, 1, null(), 0) }, 0);
    assert_eq!(dacl_evidence(pointer).unwrap().1, DaclEvidence::Null { protected: false });
    let mut acl = ACL::default();
    assert_ne!(unsafe { InitializeAcl(&mut acl, size_of::<ACL>() as u32, ACL_REVISION) }, 0);
    assert_ne!(unsafe { SetSecurityDescriptorDacl(pointer, 1, &acl, 0) }, 0);
    assert_eq!(dacl_evidence(pointer).unwrap().1, DaclEvidence::Acl { protected: false, revision: ACL_REVISION as u8, aces: vec![] });
}

#[test]
#[ignore = "owned synthetic NTFS ACL fixture; run only in the consolidated native slot"]
fn new_publication_matches_native_create_and_keeps_private_and_existing_paths() {
    for inherit in [true, false] {
        println!("F20 publication reference phase: inherit={inherit}");
        let (path, root, private) = fixture();
        let parent = public_parent(&root, inherit);
        let before_parent = read_security(parent.strict_file().unwrap(), DACL_SECURITY_INFORMATION).unwrap();
        let before_parent = dacl_evidence(before_parent.0).unwrap().1;
        let ordinary = parent.create_file("ordinary.bin").unwrap();
        let ordinary_security = read_security(&ordinary.file, DACL_SECURITY_INFORMATION
            | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION).unwrap();
        let expected = dacl_evidence(ordinary_security.0).unwrap().1;
        let file = stage(&private, "stage");
        let before = file.snapshot().unwrap();
        let actual = file.publish_new_file(&parent, "published.bin", before).unwrap();
        assert!(same_entity(actual.snapshot, before));
        assert_eq!(actual.parent_dacl_sha256, before_parent.sha256());
        let published_security = read_security(&file.file, DACL_SECURITY_INFORMATION
            | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION).unwrap();
        let published = dacl_evidence(published_security.0).unwrap().1;
        assert_eq!(actual.dacl_sha256, published.sha256());
        assert_eq!(effective_file_dacl(&published).unwrap(), effective_file_dacl(&expected).unwrap());
        require_same_owner_group(published_security.0, ordinary_security.0).unwrap();
        let DaclEvidence::Acl { protected, aces, .. } = &published else { unreachable!() };
        assert!(!protected, "publication must not retain the protected private-stage DACL");
        assert!(aces.iter().all(|ace| ace[1] == if inherit { INHERITED_ACE as u8 } else { 0 }),
            "inherited parent rights and token fallback must retain distinct ACE provenance");
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: live readback descriptor and initialized scalar outputs.
        assert_ne!(unsafe { GetSecurityDescriptorControl(published_security.0, &mut control, &mut revision) }, 0);
        assert_ne!(control & SE_DACL_AUTO_INHERITED, 0, "explicit Windows auto-inheritance remains required");
        assert_eq!(std::fs::read(path.join("output/published.bin")).unwrap(), b"original staged bytes");
        let after_parent = read_security(parent.strict_file().unwrap(), DACL_SECURITY_INFORMATION).unwrap();
        assert_eq!(dacl_evidence(after_parent.0).unwrap().1, before_parent);
        let private_result = stage(&private, "private-stage");
        private_result.rename_to(&private.0, "private-result").unwrap();
        verify_private(&private_result.file).unwrap();
        assert!(ordinary.publish_new_file(&parent, "not-a-stage", ordinary.snapshot().unwrap()).is_err());
        let before_rename_security = read_security(&ordinary.file, DACL_SECURITY_INFORMATION).unwrap();
        assert_eq!(dacl_evidence(before_rename_security.0).unwrap().1, expected,
            "refusing an existing file as a stage must not change its original ACL");
        let renamed = ordinary.rename_to(&parent, "moved-existing.bin").unwrap();
        assert_eq!(renamed.identity, ordinary.snapshot().unwrap().identity);
        let moved_security = read_security(&ordinary.file, DACL_SECURITY_INFORMATION).unwrap();
        assert_eq!(dacl_evidence(moved_security.0).unwrap().1, expected);
    }
}

#[test]
#[ignore = "owned synthetic NTFS ACL fixture; run only in the consolidated native slot"]
fn collision_stale_stage_and_mismatched_provider_refuse_without_publication() {
    let (path, root, private) = fixture();
    let parent = public_parent(&root, true);
    let existing = parent.create_file("occupied.bin").unwrap();
    let original = existing.snapshot().unwrap();
    let original_security = read_security(&existing.file, DACL_SECURITY_INFORMATION).unwrap();
    let original_dacl = dacl_evidence(original_security.0).unwrap().1;
    let file = stage(&private, "stage");
    let before = file.snapshot().unwrap();
    assert_eq!(file.publish_new_file(&parent, "occupied.bin", before), Err(NativeError::Conflict));
    verify_private(&file.file).unwrap();
    let mut stale = before;
    stale.length += 1;
    assert_eq!(file.publish_new_file(&parent, "stale.bin", stale), Err(NativeError::VersionConflict));
    assert!(!path.join("output/stale.bin").exists());
    let network_parent = NativeDirectory(Arc::new(DirectoryInner { file: Some(parent.strict_file().unwrap().try_clone().unwrap()),
        _parent: parent.0._parent.clone(), enumerate: Mutex::new(()), scheme: parent.0.scheme,
        browse_location: None,
        provider: WindowsSourceProvider::WindowsLanmanRedirector { remote_source: r"\\synthetic\share".into() } }));
    assert_eq!(file.publish_new_file(&network_parent, "not-network-proof.bin", before), Err(NativeError::Unavailable));
    assert!(!path.join("output/not-network-proof.bin").exists());
    assert_eq!(existing.snapshot().unwrap(), original);
    let after = read_security(&existing.file, DACL_SECURITY_INFORMATION).unwrap();
    assert_eq!(dacl_evidence(after.0).unwrap().1, original_dacl);
    verify_private(&file.file).unwrap();
}

#[test]
#[ignore = "owned local fixture tests server-SID inheritance calculation only, not SMB transport"]
fn server_inheritance_uses_stage_owner_group_and_never_local_token_fallback() {
    for inherit in [true, false] {
        let (_, root, private) = fixture();
        let parent = public_parent(&root, inherit);
        let file = stage(&private, "server-calculation-stage");
        let parent_security = read_security(parent.strict_file().unwrap(), DACL_SECURITY_INFORMATION).unwrap();
        let stage_security = read_security(&file.file, OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION).unwrap();
        let result = DefaultFileSecurity::new_server_inherited(&parent_security, &stage_security);
        if inherit {
            let expected = parent.create_file("ordinary-default.bin").unwrap();
            let expected = read_security(&expected.file, DACL_SECURITY_INFORMATION).unwrap();
            let defaults = result.unwrap();
            let defaults_dacl = dacl_evidence(defaults.0).unwrap().1;
            assert_eq!(effective_file_dacl(&defaults_dacl).unwrap(),
                effective_file_dacl(&dacl_evidence(expected.0).unwrap().1).unwrap());
            assert!(matches!(&defaults_dacl, DaclEvidence::Acl { protected: false, aces, .. }
                if !aces.is_empty() && aces.iter().all(|ace| ace[1] == INHERITED_ACE as u8)));
            require_same_owner_group(defaults.0, stage_security.0).unwrap();
        } else {
            assert!(matches!(result, Err(NativeError::Unavailable)));
            verify_private(&file.file).unwrap();
        }
    }
}

#[test]
#[ignore = "owned synthetic NTFS ACL fixture; run only in the consolidated native slot"]
fn postrename_security_failure_or_wrong_readback_is_uncertain_not_success() {
    let (path, root, private) = fixture();
    let parent = public_parent(&root, true);
    for (name, apply) in [("apply-refusal", 0), ("wrong-readback", 1)] {
        let file = stage(&private, name);
        let before = file.snapshot().unwrap();
        let result = file.publish_new_file_checked(&parent, name, before, |_, _| {
            if apply == 0 { Err(NativeError::AccessDenied) } else { Ok(()) }
        });
        assert_eq!(result, Err(NativeError::EffectUncertain));
        assert!(path.join("output").join(name).exists());
        assert!(same_entity(file.snapshot().unwrap(), before));
        verify_private(&file.file).unwrap();
    }
}

#[test]
#[ignore = "owned local fixture tests strict LocalDefault publication mtime, not SMB transport"]
fn local_publication_rejects_another_handle_mtime_change() {
    let (path, root, private) = fixture();
    let parent = public_parent(&root, true);
    let file = stage(&private, "local-time-cas-stage");
    let before = file.snapshot().unwrap();
    let name = "external-time-change.bin";
    let changed_time = before.last_write_time.checked_add(10_000_000).unwrap();
    let result = file.publish_new_file_checked(&parent, name, before, |defaults, published| {
        defaults.apply(published)?;
        let other = nt_open_with_access(Some(parent.handle().unwrap()), &name.encode_utf16().collect::<Vec<_>>(),
            FILE_OPEN, false, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut())?;
        let basic = FILE_BASIC_INFO { LastWriteTime: changed_time, ..Default::default() };
        // SAFETY: a distinct metadata-only handle changes only this fresh
        // fixture's mtime. It has no data-write/DELETE access and is not the
        // original publication handle. LocalDefault's original mtime guard
        // remains strict despite the network new-version publication policy.
        assert_ne!(unsafe { SetFileInformationByHandle(other.as_raw_handle(), FileBasicInfo,
            (&basic as *const FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) }, 0);
        Ok(())
    });
    assert_eq!(result, Err(NativeError::EffectUncertain));
    let after = file.snapshot().unwrap();
    assert!(same_entity(after, before));
    assert_eq!(after.length, before.length);
    assert_eq!(after.attributes, before.attributes);
    assert_eq!(after.last_write_time, changed_time);
    assert_ne!(after.last_write_time, before.last_write_time);
    assert_eq!(std::fs::read(path.join("output").join(name)).unwrap(), b"original staged bytes");
}
