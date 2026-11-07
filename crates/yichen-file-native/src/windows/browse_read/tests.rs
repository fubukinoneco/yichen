use super::*;
use std::{fs, time::{SystemTime, UNIX_EPOCH}};

struct Fixture(PathBuf);
impl Fixture {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("yichen-browse-read-{label}-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn browse(path: &Path) -> NativeDirectory {
    NativeDirectory::open_browse_connected_with_scheme(&ConnectedRoot {
        path: path.to_owned(), source: path.as_os_str().to_owned(), label: "Owned fixture".into(), network: false,
    }, Some(WindowsIdentityScheme::WindowsFileId128)).unwrap()
}

#[test]
fn browse_location_requires_same_entity_and_exact_raw_birth() {
    let original = ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
        directory: true, length: 0, creation_time: 0, last_write_time: 1, change_time: 1, attributes: FILE_ATTRIBUTE_DIRECTORY,
    };
    assert!(same_browse_entity(original, original));
    let mut changed = original;
    changed.creation_time = -1;
    assert!(!same_browse_entity(original, changed));
    changed.creation_time = 1;
    assert!(!same_browse_entity(original, changed));
    changed = original;
    changed.identity = ObjectIdentity::WindowsFileId128 { volume: 1, file_id: [2; 16] };
    assert!(!same_browse_entity(original, changed));
    changed = original;
    changed.directory = false;
    assert!(!same_browse_entity(original, changed));
}

#[test]
fn idle_browse_cap_allows_external_rename_move_and_old_location_never_lists() {
    let fixture = Fixture::new("external-location");
    let root_path = fixture.0.join("root");
    fs::create_dir(&root_path).unwrap();
    fs::create_dir(root_path.join("entered")).unwrap();
    fs::write(root_path.join("entered/marker.bin"), b"old permitted location").unwrap();
    let root = browse(&root_path);
    let entered = root.open_directory(OsStr::new("entered")).unwrap();
    assert!(entered.is_browse_read_only());

    fs::rename(root_path.join("entered"), root_path.join("renamed")).unwrap();
    assert_eq!(entered.list_page(0, 16), Err(NativeError::VersionConflict));
    assert_eq!(entered.snapshot(), Err(NativeError::VersionConflict));
    let renamed = root.open_directory(OsStr::new("renamed")).unwrap();
    assert_eq!(renamed.list_page(0, 16).unwrap().0,
        vec![OsString::from("marker.bin")]);

    let outside = fixture.0.join("outside");
    fs::rename(root_path.join("renamed"), &outside).unwrap();
    fs::write(outside.join("outside-only.bin"), b"must not be projected by the old cap").unwrap();
    assert_eq!(renamed.list_page(0, 16), Err(NativeError::VersionConflict));
    assert_eq!(renamed.metadata(OsStr::new("outside-only.bin")), Err(NativeError::VersionConflict));
    fs::create_dir(root_path.join("renamed")).unwrap();
    fs::write(root_path.join("renamed/replacement.bin"), b"different entity").unwrap();
    assert_eq!(renamed.list_page(0, 16), Err(NativeError::VersionConflict));
    assert!(outside.join("marker.bin").exists());
}

#[test]
fn command_pin_is_short_and_returned_child_never_keeps_its_strict_parent() {
    let fixture = Fixture::new("short-pin");
    fs::create_dir(fixture.0.join("parent")).unwrap();
    fs::create_dir(fixture.0.join("parent/child")).unwrap();
    let parent = browse(&fixture.0.join("parent"));
    let child = parent.with_browse_read(|read| {
        assert!(fs::rename(fixture.0.join("parent"), fixture.0.join("blocked")).is_err(),
            "the current location is pinned only during this actual command");
        read.open_directory(OsStr::new("child"))
    }).unwrap();
    assert!(child.0._parent.as_ref().unwrap().is_browse_read_only());
    fs::rename(fixture.0.join("parent"), fixture.0.join("moved")).unwrap();
    assert_eq!(child.snapshot(), Err(NativeError::VersionConflict));
    assert_eq!(parent.require_strict(), Err(NativeError::AccessDenied));
}

#[test]
fn command_directory_version_race_is_conflict_not_a_confirmed_route_move() {
    let fixture = Fixture::new("version-race");
    let root = browse(&fixture.0);
    let result = root.with_browse_read(|scope| {
        let before = scope.snapshot()?;
        fs::File::create(fixture.0.join("owned-version-change.bin")).unwrap();
        let after = scope.snapshot()?;
        assert!(same_browse_entity(before, after));
        assert_ne!(before, after);
        Ok(())
    });
    assert_eq!(result, Err(NativeError::Conflict));
    assert!(root.snapshot().is_ok(), "same route may subsequently observe its new version normally");
}

#[test]
fn browse_cap_cannot_be_used_as_a_write_or_private_namespace_cap() {
    let fixture = Fixture::new("write-denial");
    let root = browse(&fixture.0);
    assert_eq!(root.create_file("forbidden.bin").err(), Some(NativeError::AccessDenied));
    assert_eq!(root.create_directory("forbidden").err(), Some(NativeError::AccessDenied));
    assert_eq!(root.create_private_directory("forbidden-private").err(), Some(NativeError::AccessDenied));
    assert_eq!(root.open_file(OsStr::new("missing.bin"), false).err(), Some(NativeError::AccessDenied));
    assert_eq!(root.open_file(OsStr::new("missing.bin"), true).err(), Some(NativeError::AccessDenied));
    assert_eq!(root.open_private_directory(OsStr::new("missing"), root.snapshot().unwrap().identity).err(),
        Some(NativeError::AccessDenied));
    assert!(!fixture.0.join("forbidden.bin").exists());
    assert!(!fixture.0.join("forbidden").exists());
    let strict = NativeDirectory::open_trusted(&fixture.0).unwrap();
    assert!(!strict.is_browse_read_only());
    let file = strict.create_file("strict.bin").unwrap();
    assert_eq!(file.snapshot().unwrap().length, 0);
    assert_eq!(file.rename_to(&root, "redirected.bin"), Err(NativeError::AccessDenied));
    let child = strict.create_directory("strict-child").unwrap();
    let expected = child.snapshot().unwrap();
    drop(child);
    assert_eq!(strict.move_child_directory(OsStr::new("strict-child"), expected, &root, "redirected"),
        Err(NativeError::AccessDenied));
    assert_eq!(root.move_child_directory(OsStr::new("strict-child"), expected, &strict, "redirected"),
        Err(NativeError::AccessDenied));
    assert_eq!(root.rename_child_directory(OsStr::new("strict-child"), expected, "redirected"),
        Err(NativeError::AccessDenied));
    let private = strict.create_private_directory("strict-private").unwrap();
    let stage = private.create_staging("stage.bin").unwrap();
    assert_eq!(stage.publish_new_file(&root, "public.bin", stage.snapshot().unwrap()),
        Err(NativeError::AccessDenied));
    assert!(fixture.0.join("strict.bin").exists());
    assert!(fixture.0.join("strict-child").exists());
    assert!(!fixture.0.join("redirected.bin").exists());
    assert!(!fixture.0.join("redirected").exists());
    assert!(!fixture.0.join("public.bin").exists());
}

#[cfg(feature = "read-diagnostics")]
#[test]
fn metadata_siblings_share_one_depth_walk_and_pre_post_use_the_same_pin() {
    let fixture = Fixture::new("one-walk");
    fs::create_dir_all(fixture.0.join("a/b/c")).unwrap();
    let directory = browse(&fixture.0.join("a/b/c"));
    let names: Vec<_> = (0..64).map(|index| OsString::from(format!("item-{index:03}.bin"))).collect();
    for name in &names { fs::write(fixture.0.join("a/b/c").join(name), b"owned").unwrap(); }
    let mut depth = 0u64;
    let mut next = Some(directory.clone());
    while let Some(cap) = next { depth += 1; next = cap.0._parent.clone(); }
    let (snapshots, observed) = crate::read_diagnostics::observe_native_reads(|| directory.metadata_batch(&names).unwrap());
    assert!(snapshots.iter().all(Result::is_ok));
    assert_eq!(observed.native_open_requests, depth + names.len() as u64,
        "one ancestor walk plus one existing metadata open per sibling, not N depth walks");
    assert_eq!(observed.enumeration_api_requests, 0);
    assert_eq!(observed.data_read_requests, 0);
}

#[cfg(feature = "read-diagnostics")]
#[test]
#[ignore = "fresh nonce under exact approved I: owned-drive; eight one-shot owned rename diagnostics only"]
fn owned_cursor_rename_handle_state_controls_capture_std_and_native_results() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    assert_eq!(workspace, PathBuf::from(r"I:\yichen").canonicalize().unwrap());
    let approved = PathBuf::from(r"I:\yichen\.validation\r5-20261013\owned-drive");
    let anchor = NativeDirectory::open_trusted(&approved).unwrap();
    let approved_snapshot = anchor.snapshot().unwrap();
    assert!(approved_snapshot.directory && approved_snapshot.creation_time > 0
        && approved_snapshot.identity.id128_parts().is_some());
    drop(anchor);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let fixture = approved.join(format!("native-cursor-rename-controls-{}-{stamp}", std::process::id()));
    fs::create_dir(&fixture).expect("fresh nonce only; never reuse or delete an earlier fixture");
    assert_eq!(fixture.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("NATIVE_CURSOR_RENAME_CONTROL owned fixture retained: {}", fixture.display());
    let names: Vec<_> = (0..5).map(|index| OsString::from(format!("file-{index}.bin"))).collect();
    let (completed, counts) = crate::observe_native_reads(|| {
        let mut completed = 0;
        for state in ["no_handles", "metadata_only", "cursor_live", "cursor_dropped_root_live"] {
            for api in ["std", "native"] {
                let case = fixture.join(format!("{state}-{api}"));
                let ancestor = case.join("ancestor");
                let current = ancestor.join("current");
                let moved = case.join("moved");
                fs::create_dir_all(&current).unwrap();
                for name in &names { fs::write(current.join(name), b"").unwrap(); }
                let before = {
                    let target = NativeDirectory::open_trusted(&ancestor).unwrap();
                    let snapshot = target.snapshot().unwrap();
                    drop(target);
                    snapshot
                };
                assert!(before.directory && before.creation_time > 0 && before.identity.id128_parts().is_some());
                assert_eq!(before.identity.volume(), approved_snapshot.identity.volume());
                let root = (state != "no_handles").then(|| browse(&current));
                if let Some(root) = &root {
                    let pins = root.with_browse_read(|scope| {
                        let pins = scope.entered.iter().map(|(_, pinned, _)|
                            std::sync::Arc::downgrade(&pinned.0)).collect::<Vec<_>>();
                        let rows = scope.metadata_batch(&names)?;
                        assert_eq!(rows.len(), names.len());
                        assert!(rows.into_iter().all(|row| row.is_ok()));
                        Ok(pins)
                    }).unwrap();
                    assert!(pins.iter().all(|pin| pin.upgrade().is_none()), "metadata strict pins cannot escape the read scope");
                }
                let mut cursor = if matches!(state, "cursor_live" | "cursor_dropped_root_live") {
                    let mut cursor = root.as_ref().unwrap().open_display_cursor().unwrap();
                    let (page, more) = cursor.next_page(1).unwrap();
                    assert_eq!(page.len(), 1);
                    assert!(more);
                    Some(cursor)
                } else { None };
                if state == "cursor_dropped_root_live" { drop(cursor.take()); }
                let (success, windows_error, native_error) = if api == "std" {
                    let outcome = fs::rename(&ancestor, &moved);
                    (outcome.is_ok(), outcome.err().and_then(|error| error.raw_os_error()), None)
                } else {
                    let parent = NativeDirectory::open_trusted(&case).unwrap();
                    let expected = {
                        let target = parent.open_directory(OsStr::new("ancestor")).unwrap();
                        let snapshot = target.snapshot().unwrap();
                        drop(target);
                        snapshot
                    };
                    let outcome = parent.rename_child_directory(OsStr::new("ancestor"), expected, "moved");
                    drop(parent);
                    (outcome.is_ok(), None, outcome.err())
                };
                let source_exists = ancestor.try_exists().unwrap();
                let destination_exists = moved.try_exists().unwrap();
                println!("NATIVE_CURSOR_RENAME_CONTROL state={state} api={api} success={success} windows_error={windows_error:?} native_error={native_error:?} source_exists={source_exists} destination_exists={destination_exists} root_live={} cursor_live={}",
                    root.is_some(), cursor.is_some());
                assert_ne!(source_exists, destination_exists, "one-shot same-volume effect has exactly one observed alias");
                let actual = {
                    let target = NativeDirectory::open_trusted(if destination_exists { &moved } else { &ancestor }).unwrap();
                    let snapshot = target.snapshot().unwrap();
                    drop(target);
                    snapshot
                };
                assert_eq!((actual.identity, actual.creation_time), (before.identity, before.creation_time));
                let root_error = root.as_ref().and_then(|root| root.snapshot().err());
                let cursor_error = cursor.as_mut().and_then(|cursor| cursor.next_page(1).err());
                println!("NATIVE_CURSOR_RENAME_CONTROL state={state} api={api} root_error={root_error:?} cursor_error={cursor_error:?}");
                drop(cursor);
                drop(root);
                completed += 1;
            }
        }
        completed
    });
    assert_eq!(completed, 8, "diagnostic completion is not a mobility-contract pass");
    assert_eq!(counts.data_read_requests, 0);
    assert_eq!(counts.enumerated_directories.len(), 4, "only the four newly cursor-entered current directories");
}

#[cfg(feature = "read-diagnostics")]
#[test]
#[ignore = "fresh nonce under exact approved I: owned-drive; three ownership-isolated native rename diagnostics only"]
fn owned_browse_leaf_chain_and_enum_handles_are_isolated_for_native_rename() {
    fn take_files(root: NativeDirectory) -> Vec<File> {
        // Production caps are now logical. Recreate only this diagnostic's
        // original read/share flags while the same real route is briefly pinned.
        let mut files = root.with_browse_read(|scope| {
            let mut files: Vec<File> = Vec::new();
            for (original, _, before) in &scope.entered {
                let location = original.0.browse_location.as_ref().ok_or(NativeError::UnsafeObject)?;
                let file = match &location.route {
                    BrowseRoute::Anchor { name, .. } if files.is_empty() => open_browse_directory(None, name)?,
                    BrowseRoute::Child(name) => open_browse_directory(
                        Some(files.last().ok_or(NativeError::UnsafeObject)?.as_raw_handle()), name)?,
                    _ => return Err(NativeError::UnsafeObject),
                };
                if snapshot_with_provider(&file, original.0.scheme, &original.0.provider)? != *before {
                    return Err(NativeError::VersionConflict);
                }
                files.push(file);
            }
            Ok(files)
        }).unwrap();
        drop(root);
        files.reverse();
        files
    }

    fn raw_snapshot(file: &File) -> ObjectSnapshot {
        let snapshot = snapshot_with_provider(file, WindowsIdentityScheme::WindowsFileId128,
            &WindowsSourceProvider::LocalKernelVolume).unwrap();
        assert!(snapshot.directory && snapshot.creation_time > 0
            && snapshot.identity.id128_parts().is_some());
        snapshot
    }

    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    assert_eq!(workspace, PathBuf::from(r"I:\yichen").canonicalize().unwrap());
    let approved = PathBuf::from(r"I:\yichen\.validation\r5-20261013\owned-drive");
    let anchor = NativeDirectory::open_trusted(&approved).unwrap();
    let approved_snapshot = anchor.snapshot().unwrap();
    assert!(approved_snapshot.directory && approved_snapshot.creation_time > 0
        && approved_snapshot.identity.id128_parts().is_some());
    drop(anchor);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let fixture = approved.join(format!("native-browse-handle-isolation-{}-{stamp}", std::process::id()));
    fs::create_dir(&fixture).expect("fresh nonce only; never reuse or delete an earlier fixture");
    assert_eq!(fixture.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("NATIVE_BROWSE_HANDLE_ISOLATION owned fixture retained: {}", fixture.display());
    let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE | READ_CONTROL | FILE_LIST_DIRECTORY | FILE_TRAVERSE;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let options = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | FILE_DIRECTORY_FILE;
    println!("NATIVE_BROWSE_HANDLE_ISOLATION retained_open access={access:#x} share={share:#x} disposition={FILE_OPEN:#x} options={options:#x} object_flags={OBJ_DONT_REPARSE:#x}");
    let rename_access = access | DELETE;
    let rename_share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    println!("NATIVE_BROWSE_HANDLE_ISOLATION rename_open access={rename_access:#x} share={rename_share:#x} disposition={FILE_OPEN:#x} options={options:#x} object_flags={OBJ_DONT_REPARSE:#x} replace=false");

    let (completed, counts) = crate::observe_native_reads(|| {
        let mut completed = 0;
        for state in ["leaf_only", "ancestor_chain_only", "enum_only"] {
            let case = fixture.join(state);
            let ancestor = case.join("ancestor");
            let current = ancestor.join("current");
            let moved = case.join("moved");
            fs::create_dir_all(&current).unwrap();
            for index in 0..5 { fs::write(current.join(format!("file-{index}.bin")), b"").unwrap(); }
            let before = {
                let target = NativeDirectory::open_trusted(&ancestor).unwrap();
                target.snapshot().unwrap()
            };
            assert_eq!(before.identity.volume(), approved_snapshot.identity.volume());
            let root = browse(&current);
            let expected_leaf = root.snapshot().unwrap();
            let mut weak_chain = Vec::new();
            let mut next = Some(root.clone());
            while let Some(directory) = next {
                weak_chain.push(Arc::downgrade(&directory.0));
                next = directory.0._parent.clone();
            }
            let held = if state == "enum_only" {
                let file = root.with_browse_read(|scope| scope.open_display_handle()).unwrap();
                assert_eq!(raw_snapshot(&file), expected_leaf);
                drop(root);
                let mut buffer = vec![0u64; 8192];
                crate::read_diagnostics::enumeration(expected_leaf.identity);
                crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Enumeration { buffer_bytes: 65_536 });
                // SAFETY: the separately reopened route handle and aligned
                // 64KiB output buffer stay live for this synchronous query.
                let success = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(),
                    FileIdExtdDirectoryRestartInfo, buffer.as_mut_ptr().cast(), 65_536) } != 0;
                // SAFETY: obtain the error immediately if the query failed.
                let windows_error = if success { None } else { Some(unsafe { GetLastError() }) };
                println!("NATIVE_BROWSE_HANDLE_ISOLATION state={state} enum_start_success={success} windows_error={windows_error:?}");
                assert!(success, "owned nonempty directory must initialize the enumeration offset");
                vec![file]
            } else {
                let mut files = take_files(root);
                assert!(files.len() > 1);
                if state == "leaf_only" {
                    let leaf = files.remove(0);
                    drop(files);
                    vec![leaf]
                } else {
                    drop(files.remove(0));
                    files
                }
            };
            assert!(weak_chain.iter().all(|weak| weak.upgrade().is_none()),
                "no NativeDirectory or strict command pin survives the ownership split");
            assert_eq!(held.len(), if state == "ancestor_chain_only" { weak_chain.len() - 1 } else { 1 });
            for (index, file) in held.iter().enumerate() {
                let snapshot = raw_snapshot(file);
                if state != "ancestor_chain_only" { assert_eq!(snapshot, expected_leaf); }
                if state == "ancestor_chain_only" && index == 0 {
                    assert_eq!((snapshot.identity, snapshot.creation_time), (before.identity, before.creation_time));
                }
                println!("NATIVE_BROWSE_HANDLE_ISOLATION state={state} held_index={index} held_count={} snapshot={snapshot:?}", held.len());
            }
            let parent = NativeDirectory::open_trusted(&case).unwrap();
            eprintln!("NATIVE_BROWSE_HANDLE_ISOLATION native_begin state={state}");
            let outcome = parent.rename_child_directory(OsStr::new("ancestor"), before, "moved");
            drop(parent);
            let success = match &outcome {
                Ok(after) => {
                    println!("NATIVE_BROWSE_HANDLE_ISOLATION state={state} native_result=typed_ok raw_ntstatus=null raw_io_status=null snapshot={after:?}");
                    true
                }
                Err(error) => {
                    println!("NATIVE_BROWSE_HANDLE_ISOLATION state={state} native_result=typed_error native_error={error:?} raw_status_source=NATIVE_READ_FAILURE");
                    false
                }
            };
            let source_exists = ancestor.try_exists().unwrap();
            let destination_exists = moved.try_exists().unwrap();
            println!("NATIVE_BROWSE_HANDLE_ISOLATION state={state} success={success} source_exists={source_exists} destination_exists={destination_exists}");
            assert_ne!(source_exists, destination_exists);
            assert_eq!(success, destination_exists, "native outcome must match the one-shot alias effect");
            let actual = {
                let target = NativeDirectory::open_trusted(if destination_exists { &moved } else { &ancestor }).unwrap();
                target.snapshot().unwrap()
            };
            assert_eq!((actual.identity, actual.creation_time), (before.identity, before.creation_time));
            println!("NATIVE_BROWSE_HANDLE_ISOLATION state={state} observed_ancestor={actual:?}");
            drop(held);
            completed += 1;
        }
        completed
    });
    assert_eq!(completed, 3, "diagnostic completion is not a mobility-contract pass");
    assert_eq!(counts.data_read_requests, 0);
    assert_eq!(counts.enumeration_api_requests, 1, "only the enum-only case initializes a kernel offset");
    assert_eq!(counts.enumerated_directories.len(), 1);
}
