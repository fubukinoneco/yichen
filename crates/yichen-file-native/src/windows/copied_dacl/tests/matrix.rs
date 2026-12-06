use super::*;
use windows_sys::Wdk::Storage::FileSystem::NtQuerySecurityObject;
use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;

const CONTROLS: [u16; 4] = [0, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
    SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED];

fn controlled_member(parent: &NativeDirectory, name: &str, directory: bool, control: u16, source: bool) {
    assert!(CONTROLS.contains(&control));
    let protection = if control & SE_DACL_PROTECTED != 0 { "P" } else { "" };
    let flags = if directory { "OICI" } else { "" };
    let public_access = if source { "FR" } else { "FW" };
    let sddl = format!("D:{protection}(A;{flags};FA;;;{})(A;{flags};{public_access};;;WD)", user_sid());
    let text = sddl.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
    let mut descriptor = null_mut();
    // SAFETY: only an exclusively created fixture member receives this bounded
    // DACL. No owner/group/SACL or token privilege is changed.
    assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1,
        &mut descriptor, null_mut()) }, 0);
    let descriptor = LocalAllocation(descriptor);
    let mut file = nt_open_with_access(Some(parent.handle().expect("fixture parent")),
        &name.encode_utf16().collect::<Vec<_>>(), FILE_CREATE, directory,
        READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE
            | if directory { 0 } else { FILE_READ_DATA | FILE_WRITE_DATA },
        FILE_SHARE_READ | FILE_SHARE_WRITE, descriptor.0).expect("exclusive controlled fixture member");
    if !directory { file.write_all(b"member bytes").expect("fixture body"); file.sync_all().expect("fixture durable"); }
    if control & SE_DACL_AUTO_INHERITED != 0 {
        let (dacl, _, _) = supported_dacl(descriptor.0, "fixture_input").expect("fixture ACL");
        let information = if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
        // SAFETY: setup before any child creation, independent of the copier's
        // NT write path. Win32 intentionally creates the two AI fixture states.
        assert_eq!(unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | information, null_mut(), null_mut(), dacl, null()) }, NO_ERROR);
    }
    let actual = read_descriptor(&file, DACL_SECURITY_INFORMATION, "fixture_control_readback").expect("fixture descriptor");
    assert_eq!(supported_dacl(actual.as_ptr(), "fixture_control").expect("fixture DACL").2, control,
        "matrix setup must not silently substitute another source/target state");
}

fn acl_payload_equal(left: &DaclEvidence, right: &DaclEvidence) -> bool {
    matches!((left, right),
        (DaclEvidence::Acl { revision: a, aces: x, .. }, DaclEvidence::Acl { revision: b, aces: y, .. })
        if a == b && x == y)
}

fn raw_security(parent: &NativeDirectory, name: &str, directory: bool) -> (DaclEvidence, u16) {
    let file = open_member(parent, OsStr::new(name), directory, false).expect("raw oracle pinned member");
    let mut buffer = vec![0u64; 65_536 / size_of::<u64>()];
    let mut needed = 0;
    // SAFETY: read-only same-handle oracle with aligned initialized 64K storage,
    // the documented upper bound for an NTFS on-disk security descriptor.
    let status = unsafe { NtQuerySecurityObject(file.as_raw_handle(), DACL_SECURITY_INFORMATION,
        buffer.as_mut_ptr().cast(), 65_536, &mut needed) };
    assert!(status >= 0 && needed > 0 && needed <= 65_536, "raw fixture query: {status:#x}, {needed}");
    let descriptor = buffer.as_mut_ptr().cast();
    // SAFETY: the successful native query supplied this bounded descriptor.
    assert!(unsafe { RtlValidRelativeSecurityDescriptor(descriptor, needed, DACL_SECURITY_INFORMATION) });
    let dacl = dacl_evidence(descriptor).expect("raw oracle DACL").1;
    let mut control = 0; let mut revision = 0;
    // SAFETY: validated live descriptor and initialized scalar outputs.
    assert_ne!(unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) }, 0);
    (dacl, control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ))
}

#[test]
fn raw_query_uses_bounded_aligned_owned_storage_and_refuses_growth_or_invalid_offsets() {
    for invalid in [0, MIN_RELATIVE_DESCRIPTOR_BYTES - 1, MAX_COPY_DESCRIPTOR_BYTES + 1] {
        let mut calls = 0;
        let result = query_descriptor(DACL_SECURITY_INFORMATION, "fixture_query", |buffer, size, needed| {
            calls += 1; assert!(buffer.is_null()); assert_eq!(size, 0); *needed = invalid; STATUS_BUFFER_TOO_SMALL
        });
        assert!(matches!(result, Err(NativeCopySecurityError { cause: NativeError::Unavailable, .. })));
        assert_eq!(calls, 1, "invalid probe length cannot allocate or retry");
    }
    let denied = query_descriptor(DACL_SECURITY_INFORMATION, "fixture_query", |_, _, _| STATUS_ACCESS_DENIED);
    assert!(matches!(denied, Err(NativeCopySecurityError { cause: NativeError::AccessDenied,
        windows_error: Some(ERROR_ACCESS_DENIED), .. })));
    let mut calls = 0;
    let growing = query_descriptor(DACL_SECURITY_INFORMATION, "fixture_query", |_, _, needed| {
        calls += 1; *needed = if calls == 1 { 28 } else { 56 }; STATUS_BUFFER_TOO_SMALL
    });
    assert!(matches!(growing, Err(NativeCopySecurityError { cause: NativeError::VersionConflict, .. })));
    assert_eq!(calls, 2, "growing descriptors are not an unbounded query loop");
    for offset in [20u32, 27, u32::MAX - 3] {
        let mut bytes = [0u8; 28];
        bytes[0] = SECURITY_DESCRIPTOR_REVISION as u8;
        bytes[2..4].copy_from_slice(&(SE_SELF_RELATIVE | SE_DACL_PRESENT).to_le_bytes());
        bytes[16..20].copy_from_slice(&offset.to_le_bytes());
        bytes[20] = ACL_REVISION as u8;
        bytes[22..24].copy_from_slice(&8u16.to_le_bytes());
        let descriptor = query_descriptor(DACL_SECURITY_INFORMATION, "fixture_query", |buffer, size, needed| {
            *needed = bytes.len() as u32;
            if size == 0 { return STATUS_BUFFER_TOO_SMALL; }
            assert_eq!((buffer as usize) % std::mem::align_of::<u64>(), 0);
            assert!(size as usize >= bytes.len());
            // SAFETY: exact initialized fixture bytes fit the supplied owned buffer.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast(), bytes.len()); }
            0
        });
        if offset == 20 {
            let descriptor = descriptor.expect("bounded valid self-relative empty ACL");
            bytes.fill(0);
            let (_, dacl, control) = supported_dacl(descriptor.as_ptr(), "fixture_query").expect("owned lifetime survives input mutation");
            assert!(matches!(dacl, DaclEvidence::Acl { aces, .. } if aces.is_empty()));
            assert_eq!(control, 0);
        } else {
            assert!(matches!(descriptor, Err(NativeCopySecurityError { cause: NativeError::Unavailable, .. })),
                "short nested header or out-of-buffer offset must fail before pointer traversal");
        }
    }
}

#[test]
fn null_absent_and_request_only_dacls_are_rejected_before_copy_effects() {
    for sddl in ["D:NO_ACCESS_CONTROL".to_owned(), "O:SY".to_owned(),
        format!("D:AR(A;;FA;;;{})", user_sid())] {
        let text = sddl.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
        let mut descriptor = null_mut();
        // SAFETY: local descriptor parsing only; no filesystem object is changed.
        assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1,
            &mut descriptor, null_mut()) }, 0);
        let descriptor = LocalAllocation(descriptor);
        let error = supported_dacl(descriptor.0, "fixture_source_admission").expect_err("unsupported source cannot reach an effect");
        assert_eq!(error.cause, NativeError::Unavailable);
        if sddl.starts_with("D:AR") { assert_eq!(error.stage, "dacl_request_control_not_persistent"); }
    }
}

#[test]
fn atomic_manifest_in_private_parent_keeps_raw_sd_even_when_win32_view_differs() {
    let (boundary, root) = fixture();
    {
        let source = NativeDirectory::open_trusted(&root.join("source")).expect("source anchor");
        drop(source.create_private_directory("private").expect("fresh materialized candidate parent"));
        let source_path = root.join("source/private");
        let source = NativeDirectory::open_trusted(&source_path).expect("private candidate");
        fs::write(source_path.join("manifest.next.json"), b"{\"version\":\"0.1.1\"}").expect("new unprotected editor file");
        fs::rename(source_path.join("manifest.next.json"), source_path.join("manifest.json")).expect("atomic manifest replacement");
        set_fixture_dacl(&root.join("target"), &format!("D:P(A;OICI;FA;;;{})(A;OICI;FR;;;WD)", user_sid()));
        let target = NativeDirectory::open_trusted(&root.join("target")).expect("different inheritable target parent");
        fs::copy(source_path.join("manifest.json"), root.join("target/manifest.json")).expect("DAT body copy");
        let security = source.capture_child_copy_security(OsStr::new("manifest.json"), false).expect("actual manifest raw security");
        assert_eq!(security.inheritance_control, 0, "default token DACL in no-inherit private parent");
        prepare_fixture_dat(&security, &root.join("target/manifest.json"));
        let identity = target.metadata(OsStr::new("manifest.json")).expect("qualified manifest").identity;
        let receipt = security.apply_to(&target, identity).expect("copy raw manifest descriptor without query-view normalization");
        receipt.verify().expect("strict raw copy evidence");
        let raw_before = raw_security(&target, "manifest.json", false);
        assert_eq!(raw_before.1, 0);
        assert_eq!(raw_before.0, security.dacl);
        let file = open_member(&target, OsStr::new("manifest.json"), false, false).expect("same exact copied handle");
        let mut view = null_mut();
        // SAFETY: read-only Win32 view oracle; its LocalFree allocation is not
        // used as authoritative copy evidence or mixed with the Vec allocation.
        assert_eq!(unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
            null_mut(), null_mut(), null_mut(), null_mut(), &mut view) }, NO_ERROR);
        let view = LocalAllocation(view);
        let view_control = supported_dacl(view.0, "fixture_win32_view").expect("Win32 view").2;
        let raw_after = raw_security(&target, "manifest.json", false);
        assert_eq!(raw_before, raw_after, "Win32 query did not change persistent security");
        eprintln!("copied_dacl.manifest_oracle:raw_before={:#x}:win32_view={view_control:#x}:raw_after={:#x}", raw_before.1, raw_after.1);
        assert_ne!(view_control, raw_before.1, "fixture must exercise the legacy parent-relative query shape");
        security.verify_source().expect("source original DACL and bytes stay unchanged");
    }
    cleanup(&boundary, &root);
}

#[test]
fn exact_copy_covers_all_source_target_protection_and_auto_inheritance_states() {
    let (boundary, root) = fixture();
    {
        // No inheritable ACE in these anchors: legacy/unprotected explicit
        // member creation genuinely remains control=0, as a resealed manifest.
        for name in ["source", "target"] {
            set_fixture_dacl(&root.join(name), &format!("D:P(A;;FA;;;{})", user_sid()));
        }
        let source_path = root.join("source"); let target_path = root.join("target");
        let source = NativeDirectory::open_trusted(&source_path).expect("source anchor");
        let target = NativeDirectory::open_trusted(&target_path).expect("target anchor");
        let mut failures = Vec::new();
        let mut checked = 0;
        let mut directory_children = [0usize; 2];
        for same_acl in [false, true] {
        for directory in [false, true] {
            for source_control in CONTROLS {
                for target_control in CONTROLS {
                    let name = format!("{}-{}-s{source_control:04x}-t{target_control:04x}",
                        if same_acl { "same" } else { "different" }, if directory { "dir" } else { "file" });
                    controlled_member(&source, &name, directory, source_control, true);
                    controlled_member(&target, &name, directory, target_control, same_acl);
                    let excluded_path = target_path.join(&name).join("excluded.bin");
                    if directory {
                        fs::write(&excluded_path, b"excluded target child").expect("existing excluded child");
                    }
                    let security = source.capture_child_copy_security(OsStr::new(&name), directory).expect("source matrix security");
                    let initial = target.capture_child_copy_security(OsStr::new(&name), directory).expect("target matrix security");
                    assert_eq!(security.inheritance_control, source_control);
                    assert_eq!(initial.inheritance_control, target_control);
                    assert_eq!(acl_payload_equal(&security.dacl, &initial.dacl), same_acl,
                        "same/different matrix setup must use actual raw ACE bytes, not protection flags");
                    prepare_fixture_dat(&security, &target_path.join(&name));
                    let excluded_before = if directory {
                        let control_name = format!("{name}-no-apply");
                        controlled_member(&target, &control_name, true, target_control, same_acl);
                        fs::write(target_path.join(&control_name).join("excluded.bin"), b"excluded target child")
                            .expect("no-apply control child");
                        prepare_fixture_dat(&security, &target_path.join(&control_name));
                        for member in [&control_name, &name] {
                            let parent = target.open_directory(OsStr::new(member)).expect("excluded parent before");
                            let before = parent.capture_child_copy_security(OsStr::new("excluded.bin"), false).expect("excluded before");
                            let inherited = matches!(&before.dacl, DaclEvidence::Acl { aces, .. }
                                if aces.iter().any(|ace| u32::from(ace[1]) & INHERITED_ACE != 0));
                            // Legacy AI=0 parents persist explicit child ACE copies;
                            // GetSecurityInfo can synthesize inherited flags for them.
                            assert_eq!(inherited, target_control & SE_DACL_AUTO_INHERITED != 0,
                                "fixture must cover raw legacy and auto-inherited child states");
                            let reread = parent.capture_child_copy_security(OsStr::new("excluded.bin"), false).expect("excluded reread");
                            assert_eq!(reread.dacl_fingerprint(), before.dacl_fingerprint(), "setup and no-apply read stability");
                        }
                        let parent = target.open_directory(OsStr::new(&name)).expect("excluded parent immediately before apply");
                        let before = parent.capture_child_copy_security(OsStr::new("excluded.bin"), false).expect("excluded final baseline");
                        let (raw_dacl, raw_control) = raw_security(&parent, "excluded.bin", false);
                        directory_children[usize::from(target_control & SE_DACL_AUTO_INHERITED != 0)] += 1;
                        Some((before.snapshot.identity, before.dacl_fingerprint(), before.dacl, before.inheritance_control,
                            control_name, raw_dacl, raw_control))
                    } else { None };
                    let outcome = security.apply_to(&target, initial.snapshot.identity);
                    let actual = target.capture_child_copy_security(OsStr::new(&name), directory).expect("post-copy matrix security");
                    let acl_equal = acl_payload_equal(&security.dacl, &actual.dacl);
                    if let Err(error) = &outcome { failures.push(format!("{name}:error={error}:actual_control={:#x}:raw_aces_equal={acl_equal}", actual.inheritance_control)); }
                    if let Ok(receipt) = &outcome { receipt.verify().expect("matrix strict complete readback"); }
                    if actual.dacl_fingerprint() != security.dacl_fingerprint() {
                        failures.push(format!("{name}:fingerprint_mismatch:actual_control={:#x}:raw_aces_equal={acl_equal}", actual.inheritance_control));
                    }
                    if let Some((identity, fingerprint, before_dacl, before_control, control_name, raw_dacl, raw_control)) = excluded_before {
                        let parent = target.open_directory(OsStr::new(&name)).expect("excluded parent after");
                        let child = parent.capture_child_copy_security(OsStr::new("excluded.bin"), false).expect("excluded after");
                        assert_eq!(child.snapshot.identity, identity, "excluded child identity");
                        if child.dacl_fingerprint() != fingerprint {
                            failures.push(format!("{name}:excluded_child_changed:before_control={before_control:#x}:after_control={:#x}:raw_aces_equal={}",
                                child.inheritance_control, acl_payload_equal(&before_dacl, &child.dacl)));
                        }
                        let (raw_after, raw_after_control) = raw_security(&parent, "excluded.bin", false);
                        assert_eq!(raw_control, raw_after_control, "raw excluded child control is unchanged");
                        assert_eq!(raw_dacl, raw_after, "raw excluded child complete ACE evidence is unchanged");
                        eprintln!("copied_dacl.child_oracle:{name}:native_before={raw_control:#x}:native_after={raw_after_control:#x}:raw_aces_equal={}",
                            acl_payload_equal(&raw_dacl, &raw_after));
                        assert_eq!(fs::read(excluded_path).expect("excluded body after"), b"excluded target child");
                        let control = target.open_directory(OsStr::new(&control_name)).expect("no-apply parent after");
                        let child = control.capture_child_copy_security(OsStr::new("excluded.bin"), false).expect("no-apply child after");
                        assert_eq!(child.dacl_fingerprint(), fingerprint, "no-apply control remains unchanged");
                    } else {
                        assert_eq!(fs::read(target_path.join(&name)).expect("copied body unchanged"), b"member bytes");
                    }
                    security.verify_source().expect("source matrix state unchanged");
                    checked += 1;
                    eprintln!("copied_dacl.matrix:{name}:raw_aces_equal={acl_equal}:actual_control={:#x}", actual.inheritance_control);
                }
            }
        }
        }
        assert_eq!(checked, 64, "all same/different file and directory cells must execute");
        assert_eq!(directory_children, [16, 16], "legacy and auto-inherited excluded children are both covered");
        eprintln!("copied_dacl.matrix:checked={checked}:failures={}", failures.len());
        assert!(failures.is_empty(), "strict matrix failures:\n{}", failures.join("\n"));
    }
    cleanup(&boundary, &root);
}
