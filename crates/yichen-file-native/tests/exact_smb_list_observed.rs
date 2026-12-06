#![cfg(windows)]

use std::ffi::OsStr;

const APPROVED_ROOT: &str = "Z:/database/codex\u{6d4b}\u{8bd5}\u{7528}";
const APPROVED_ACK: &str = "EXACT_Z_OBSERVED_LIST_V1";

fn explicitly_authorized(root: Option<&OsStr>, acknowledgement: Option<&OsStr>) -> bool {
    root == Some(OsStr::new(APPROVED_ROOT)) && acknowledgement == Some(OsStr::new(APPROVED_ACK))
}

#[test]
fn fixed_list_probe_guard_rejects_other_paths_and_missing_acknowledgement() {
    assert!(explicitly_authorized(Some(OsStr::new(APPROVED_ROOT)), Some(OsStr::new(APPROVED_ACK))));
    assert!(!explicitly_authorized(Some(OsStr::new("Z:/database")), Some(OsStr::new(APPROVED_ACK))));
    assert!(!explicitly_authorized(Some(OsStr::new(APPROVED_ROOT)), None));
    assert!(!explicitly_authorized(None, Some(OsStr::new(APPROVED_ACK))));
}

#[cfg(feature = "read-diagnostics")]
fn capture_owned_fixture() {
    use std::{fs::OpenOptions, io::Write, path::PathBuf};
    use yichen_file_native::{
        ConnectedRoot, LogicalDrive, NativeDirectory, OBSERVED_LIST_PAGE_LIMIT,
        WindowsIdentityScheme, observe_native_reads, resolve_logical_drive,
    };

    // No discovery/listing of Z or its ancestors. Resolve only the fixed Windows
    // mapping; the production open retains metadata-only ancestor handles.
    let mapped = resolve_logical_drive(LogicalDrive::new(b'Z').unwrap()).expect("fixed Z mapping");
    assert!(mapped.network, "fixed Z must be an existing network mapping");
    let approved = ConnectedRoot {
        path: PathBuf::from(APPROVED_ROOT), source: mapped.source.clone(), label: String::new(), network: true,
    };
    // Refuse reparse/unsafe ancestors before any fixture write, and retain the
    // qualified parent chain while standard exclusive test-data creation runs.
    let _approved_parent = NativeDirectory::open_connected_with_scheme(
        &approved, Some(WindowsIdentityScheme::WindowsFileIndex64)).expect("approved held parent preflight");
    let mut random = [0; 16];
    getrandom::fill(&mut random).expect("fresh fixture entropy");
    let name = format!("r4-list-{}", random.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
    let fixture = PathBuf::from(APPROVED_ROOT).join(&name);
    // create_dir and every file create are exclusive, not create_dir_all or an
    // overwrite of existing content. The fresh child is intentionally retained.
    std::fs::create_dir(&fixture).expect("exclusive owned child creation");
    for index in 0..8 {
        let path = fixture.join(format!("sample{index:02}.bin"));
        let mut file = OpenOptions::new().write(true).create_new(true).open(path).expect("exclusive owned file");
        file.write_all(b"owned-list-probe\n").expect("owned synthetic bytes");
        file.sync_all().expect("owned fixture sync");
    }
    std::fs::create_dir(fixture.join("unopened")).expect("exclusive unentered child");
    let source = ConnectedRoot { path: fixture, source: mapped.source, label: String::new(), network: true };
    let entered_ancestors = 1 + source.path.components()
        .filter(|component| matches!(component, std::path::Component::Normal(_))).count();
    let browse = NativeDirectory::open_browse_connected_with_scheme(
        &source, Some(WindowsIdentityScheme::WindowsFileIndex64)).expect("production fixed ID64 browse open");
    let parent = browse.snapshot().expect("held fixture identity");
    let (page, counts) = observe_native_reads(|| browse.list_observed_page(0, OBSERVED_LIST_PAGE_LIMIT));
    let (entries, more) = page.expect("qualified observed native List");
    assert_eq!(entries.len(), 9, "complete owned page");
    assert!(!more);
    assert_eq!(counts.native_open_requests, entered_ancestors as u64,
        "only the resolved mapped root/entered ancestor pins, no sibling opens");
    assert_eq!(counts.data_read_requests, 0, "List has no body reads");
    assert_eq!(counts.enumerated_directories, vec![parent.identity], "only the requested fresh child is listed");
    assert!(counts.enumeration_api_requests > 0 && counts.enumeration_api_requests <= 2);
    assert_eq!(counts.observed_directory_records, 9);

    // A selected file is independently requalified on its real held handle;
    // honest enumeration fields must match, not bypass the existing safety CAS.
    let listed_file = entries.iter().find(|entry| entry.name == "sample00.bin").expect("owned listed file");
    let strict = NativeDirectory::open_connected_with_scheme(
        &source, Some(WindowsIdentityScheme::WindowsFileIndex64)).expect("selected strict parent");
    let actual_file = strict.metadata(OsStr::new("sample00.bin")).expect("selected actual handle metadata");
    assert_eq!(listed_file.snapshot, actual_file, "listed version is checked against a full actual safe handle");
    let listed_directory = entries.iter().find(|entry| entry.name == "unopened").expect("owned listed directory");
    let entered = browse.open_directory(OsStr::new("unopened")).expect("selected actual directory open");
    let actual_directory = entered.snapshot().expect("selected held directory");
    assert_eq!(listed_directory.snapshot.identity, actual_directory.identity);
    assert_eq!(listed_directory.snapshot.creation_time, actual_directory.creation_time);
    assert!(actual_directory.directory);
    // No call enumerates the selected directory or deletes any retained fixture.
    println!("YICHEN_EXACT_SMB_OBSERVED_LIST_V1 fixture={name} entries={} native_opens={} metadata_apis={} enumeration_apis={} observed_records={} body_reads={} selected_file_requalified=true selected_directory_requalified=true subtree_enumerations=0",
        entries.len(), counts.native_open_requests, counts.metadata_api_requests,
        counts.enumeration_api_requests, counts.observed_directory_records, counts.data_read_requests);
}

#[test]
#[ignore = "requires explicit fixed-Z root and acknowledgement; writes only a fresh retained child"]
fn exact_authorized_z_owned_child_observed_list() {
    let root = std::env::var_os("YICHEN_SMB_OBSERVED_LIST_ROOT");
    let acknowledgement = std::env::var_os("YICHEN_SMB_OBSERVED_LIST_ACK");
    assert!(explicitly_authorized(root.as_deref(), acknowledgement.as_deref()),
        "observed List requires exact approved path and acknowledgement; no native call attempted");
    #[cfg(feature = "read-diagnostics")]
    capture_owned_fixture();
    #[cfg(not(feature = "read-diagnostics"))]
    panic!("read-diagnostics is required; no native call attempted");
}
