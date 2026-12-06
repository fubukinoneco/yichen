use std::{ffi::OsString, fs, os::windows::ffi::OsStrExt, path::{Path, PathBuf}};
use yichen_contracts::{LocalFileEntryView, LocalFileListRequest};
use yichen_local_files::{LocalFileManager, RootBinding, RootSourceKind, TrustedFileActor};

pub fn drive_root(workspace: &Path) -> PathBuf {
    let supplied = std::env::var_os("YICHEN_TEST_LOCAL_FILE_DRIVE")
        .expect("this gate requires the explicitly admitted owned Y: source");
    let root = PathBuf::from(supplied);
    assert_eq!(root, PathBuf::from("Y:\\"), "only this round's admitted drive alias, never another disk");
    let expected = workspace.join(".validation/r5-20261013/owned-drive");
    assert!(expected.is_dir(), "the controller, not this fixture, prepares the admitted root");
    let observed = yichen_file_native::NativeDirectory::open_trusted(&root).unwrap().snapshot().unwrap();
    let owned = yichen_file_native::NativeDirectory::open_trusted(&expected).unwrap().snapshot().unwrap();
    assert_eq!(observed.identity, owned.identity, "the real Windows drive route must still target the exact owned entity");
    assert_eq!(observed.creation_time, owned.creation_time);
    root
}

pub fn create_files(workspace: &Path, name: &str) -> PathBuf {
    assert!(!name.is_empty() && name.len() < 100 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    let files = drive_root(workspace).join(name);
    fs::create_dir(&files).expect("fresh owned source child, never reuse old test files");
    files
}

pub fn enter_files(manager: &LocalFileManager, actor: &TrustedFileActor,
    workspace: &Path, files: &Path, private_operation: Option<&str>, now: u64) -> (Option<RootBinding>, LocalFileEntryView) {
    let drive = drive_root(workspace);
    assert_eq!(files.parent(), Some(drive.as_path()), "only this gate's direct owned child");
    let label = yichen_file_native::LogicalDrive::new(b'Y').unwrap().label();
    let choices = manager.discover_root_views(actor, now).expect("formal owner logical-drive discovery");
    let choice = choices.into_iter().find(|choice| choice.label == label).expect("the admitted Y: is discoverable in this Windows context");
    manager.enter_discovered_root(actor, &choice.root_id, now + 1).expect("formal owner native root entry");
    let root_id = manager.known_root_views(actor).unwrap().into_iter().find(|root| root.label == label
        && root.kind == yichen_contracts::LocalFileRootKind::LocalVolume).expect("discovery retained the admitted bound source").root_id;
    let root = if let Some(operation) = private_operation {
        let root = manager.configure_private_control(actor, operation, &root_id).expect("explicit owner control under the admitted drive root");
        assert_eq!(root.source_kind, RootSourceKind::MappedDrive);
        assert_eq!(root.host_path_utf16, drive.as_os_str().encode_wide().collect::<Vec<_>>());
        Some(root)
    } else { None };
    let parent = manager.enter_root(actor, &root_id, now + 2).unwrap();
    let name = files.file_name().unwrap().to_string_lossy();
    let mut cursor = None;
    for _ in 0..16 {
        let page = manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(),
            cursor, page_size: 64 }, now + 3).unwrap();
        if let Some(entry) = page.entries.into_iter().find(|entry| entry.display_name == name) {
            assert_eq!(entry.kind, yichen_contracts::LocalFileEntryKind::Directory);
            return (root, entry);
        }
        cursor = page.next_cursor;
        if cursor.is_none() { break; }
    }
    panic!("the exact owned child was not in the bounded drive-root listing");
}

pub fn private_path(root: &RootBinding) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    PathBuf::from(OsString::from_wide(&root.host_path_utf16))
        .join(OsString::from_wide(&root.private_control.as_ref().unwrap().name_utf16))
}
