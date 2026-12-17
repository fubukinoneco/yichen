#![cfg(all(windows, feature = "read-diagnostics"))]

use std::{ffi::OsStr, fs::{self, File, OpenOptions}, mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle}, path::{Path, PathBuf}};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_STANDARD_INFO, FILE_WRITE_DATA, FileBasicInfo, FileIdInfo, FileStandardInfo,
    GetFileInformationByHandleEx};
use yichen_file_native::{NativeDirectory, NativeError, ObjectIdentity, ObjectSnapshot,
    observe_native_reads};

const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

#[derive(Debug, PartialEq, Eq)]
struct AttributeObservation {
    identity: ObjectIdentity,
    birth: i64,
    write: i64,
    change: i64,
    attributes: u32,
    length: i64,
}

fn open_owned(path: &Path, access: u32, share: u32) -> std::io::Result<File> {
    OpenOptions::new().access_mode(access).share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)
}

// A control observation only, never passed to production as a capability/ref.
fn observe_attributes(file: &File) -> AttributeObservation {
    let mut identity = FILE_ID_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    // SAFETY: the live File owns the handle; each initialized output has its exact size.
    unsafe {
        for (class, pointer, size) in [
            (FileIdInfo, (&mut identity as *mut FILE_ID_INFO).cast(), size_of::<FILE_ID_INFO>()),
            (FileBasicInfo, (&mut basic as *mut FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>()),
            (FileStandardInfo, (&mut standard as *mut FILE_STANDARD_INFO).cast(), size_of::<FILE_STANDARD_INFO>()),
        ] {
            assert_ne!(GetFileInformationByHandleEx(file.as_raw_handle(), class, pointer, size as u32),
                0, "attribute-only control query failed: {:?}", std::io::Error::last_os_error());
        }
    }
    assert_ne!(identity.FileId.Identifier, [0; 16]);
    assert!(basic.CreationTime > 0);
    assert_eq!(basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT, 0);
    assert!(!standard.Directory && !standard.DeletePending);
    assert_eq!(standard.NumberOfLinks, 1);
    assert_eq!(standard.EndOfFile, 0);
    AttributeObservation {
        identity: ObjectIdentity::WindowsFileId128 { volume: identity.VolumeSerialNumber,
            file_id: identity.FileId.Identifier }, birth: basic.CreationTime,
        write: basic.LastWriteTime, change: basic.ChangeTime,
        attributes: basic.FileAttributes, length: standard.EndOfFile,
    }
}

fn assert_same(observed: &AttributeObservation, native: ObjectSnapshot) {
    assert_eq!(observed.identity, native.identity);
    assert_eq!((observed.birth, observed.write, observed.change),
        (native.creation_time, native.last_write_time, native.change_time));
    assert_eq!(observed.attributes, native.attributes);
    assert_eq!(observed.length, i64::try_from(native.length).unwrap());
    assert!(!native.directory);
}

fn fixture() -> PathBuf {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    assert_eq!(workspace, PathBuf::from("I:\\yichen").canonicalize().unwrap());
    let _validation = NativeDirectory::open_trusted(&workspace.join(".validation")).unwrap();
    let base = workspace.join(".validation/metadata-contention-20261015");
    if !base.exists() { fs::create_dir(&base).unwrap(); }
    let _base = NativeDirectory::open_trusted(&base).unwrap();
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).unwrap();
    let nonce: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let root = base.join(format!("native-{nonce}"));
    fs::create_dir(&root).expect("fresh owned directory only, never reuse or delete");
    assert_eq!(root.canonicalize().unwrap().parent(), Some(base.canonicalize().unwrap().as_path()));
    println!("METADATA_CONTENTION_ROOT {}", root.display());
    root
}

#[test]
#[ignore = "fresh owned I: empty files only; actual sharing/attributes matrix, no ACL/token changes, file bodies, PG, worker or App"]
fn metadata_shared_writer_refusal_is_distinct_from_attribute_observation() {
    let root = fixture();
    let name = OsStr::new("empty-owned.bin");
    let path = root.join(name);
    drop(OpenOptions::new().write(true).create_new(true).open(&path).unwrap());
    let directory = NativeDirectory::open_trusted(&root).unwrap();
    let ((), counts) = observe_native_reads(|| {
        let baseline = directory.metadata(name).expect("production baseline without incumbent");
        assert_eq!(baseline.length, 0);
        let control = open_owned(&path, FILE_READ_ATTRIBUTES | SYNCHRONIZE_ACCESS, SHARE_ALL).unwrap();
        assert_same(&observe_attributes(&control), baseline);
        drop(control);
        println!("METADATA_CONTENTION case=baseline production=ok attributes=ok");

        let writer = open_owned(&path, FILE_WRITE_DATA | SYNCHRONIZE_ACCESS, SHARE_ALL).unwrap();
        assert_eq!(directory.metadata(name), Err(NativeError::Conflict));
        let control = open_owned(&path, FILE_READ_ATTRIBUTES | SYNCHRONIZE_ACCESS, SHARE_ALL).unwrap();
        assert_same(&observe_attributes(&control), baseline);
        drop(control);
        println!("METADATA_CONTENTION case=write-access-share7 production=Conflict attributes=ok body_written=false");
        drop(writer);
        assert_eq!(directory.metadata(name).unwrap(), baseline);

        let reader = open_owned(&path, FILE_READ_DATA | SYNCHRONIZE_ACCESS, FILE_SHARE_READ).unwrap();
        assert_eq!(directory.metadata(name).unwrap(), baseline);
        let control = open_owned(&path, FILE_READ_ATTRIBUTES | SYNCHRONIZE_ACCESS, SHARE_ALL).unwrap();
        assert_same(&observe_attributes(&control), baseline);
        drop(control);
        drop(reader);
        println!("METADATA_CONTENTION case=read-access-share1 production=ok attributes=ok body_read=false");

        let exclusive = open_owned(&path, FILE_READ_DATA | SYNCHRONIZE_ACCESS, 0).unwrap();
        assert_eq!(directory.metadata(name), Err(NativeError::Conflict));
        let control = open_owned(&path, FILE_READ_ATTRIBUTES | SYNCHRONIZE_ACCESS, SHARE_ALL)
            .expect("attribute observation requests no data-read capability");
        assert_same(&observe_attributes(&control), baseline);
        drop(control);
        drop(exclusive);
        assert_eq!(directory.metadata(name).unwrap(), baseline);
        println!("METADATA_CONTENTION case=data-read-access-share0 production=Conflict attributes=ok body_read=false");
    });
    assert_eq!(counts.data_read_requests, 0);
    assert_eq!(counts.enumeration_api_requests, 0);
    assert!(counts.native_open_requests > 0 && counts.metadata_api_requests > 0);
    println!("METADATA_CONTENTION_RESULT cases=4 body_reads=0 enumeration=0 acl_changed=false token_changed=false production_changed=false scope=owned_native_sharing_only");
}
