use super::*;
use std::mem::zeroed;
use windows_sys::Wdk::Storage::FileSystem::{NtQueryEaFile, NtSetEaFile};
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION,
    GetKernelObjectSecurity, OWNER_SECURITY_INFORMATION};

fn fixture() -> (std::path::PathBuf, NativeDirectory, NativePrivateDirectory) {
    let workspace = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_owned();
    let approved = workspace.join(".validation/file-overwrite-20261008");
    std::fs::create_dir_all(&approved).unwrap();
    let mut random = [0; 16];
    getrandom::fill(&mut random).unwrap();
    let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let path = approved.join(format!("native-{name}"));
    std::fs::create_dir(&path).unwrap();
    assert_eq!(path.parent(), Some(approved.as_path()));
    let directory = NativeDirectory::open_trusted(&path).expect("strict synthetic fixture");
    let private = directory.create_private_directory("private").unwrap();
    println!("F12 native fixture retained: {}", path.display());
    (path, directory, private)
}
fn digest(bytes: &[u8]) -> [u8; 32] { Sha256::digest(bytes).into() }
fn stage(private: &NativePrivateDirectory, name: &str, bytes: &[u8]) -> NativeFile {
    let mut file = private.create_staging(name).unwrap();
    for (index, chunk) in bytes.chunks(CHUNK as usize).enumerate() {
        file.write_range(index as u64 * u64::from(CHUNK), chunk).unwrap();
    }
    file.sync().unwrap();
    file
}
fn step(phase: OverwritePhase) -> OverwriteStep {
    use OverwritePhase as P;
    use OverwriteStep as S;
    match phase {
        P::BackupCopy => S::BackupCopy, P::BackupSync => S::BackupSync, P::BackupVerify => S::BackupVerify,
        P::Ready | P::Write => S::Write, P::Eof => S::Eof, P::Sync => S::Sync, P::Verify => S::Verify,
        P::RestoreCopy => S::RestoreCopy, P::RestoreEof => S::RestoreEof,
        P::RestoreSync => S::RestoreSync, P::RestoreVerify => S::RestoreVerify,
        P::Applied | P::Restored => panic!("already terminal"),
    }
}
fn advance(cap: &mut NativeOverwrite, stage: &mut NativeFile, until: OverwritePhase) {
    for _ in 0..64 {
        let info = cap.info().unwrap();
        if info.phase == until { return; }
        cap.step(step(info.phase), Some(stage)).unwrap();
    }
    panic!("bounded fixture phase count");
}
fn security(file: &NativeFile) -> Vec<u8> {
    let information = DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION;
    let mut required = 0;
    // SAFETY: owned fixture handle; this first call requests the required size.
    unsafe { GetKernelObjectSecurity(file.file.as_raw_handle(), information, null_mut(), 0, &mut required); }
    assert!((20..=65_536).contains(&required));
    let mut buffer = vec![0u32; (required as usize).div_ceil(4)];
    // SAFETY: aligned allocation holds required bytes; output is self-relative.
    assert_ne!(unsafe { GetKernelObjectSecurity(file.file.as_raw_handle(), information,
        buffer.as_mut_ptr().cast(), required, &mut required) }, 0);
    assert!(required as usize <= buffer.len() * 4);
    // SAFETY: expose only the initialized, validated byte range of this allocation.
    unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), required as usize) }.to_owned()
}
fn ea(parent: &NativeDirectory, write: bool) -> Vec<u8> {
    let file = nt_open_with_access(Some(parent.handle().unwrap()), &existing_name(OsStr::new("target.bin")).unwrap(),
        FILE_OPEN, false, READ_CONTROL | SYNCHRONIZE | FILE_READ_ATTRIBUTES | FILE_READ_EA
            | if write { FILE_WRITE_EA } else { 0 }, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut()).unwrap();
    let mut io: IO_STATUS_BLOCK = unsafe { zeroed() };
    if write {
        let name = b"YICHEN_FIXTURE";
        let value = b"ea-preserved";
        let length = 8 + name.len() + 1 + value.len();
        let mut bytes = vec![0; length];
        bytes[5] = name.len() as u8;
        bytes[6..8].copy_from_slice(&(value.len() as u16).to_le_bytes());
        bytes[8..8 + name.len()].copy_from_slice(name);
        bytes[9 + name.len()..].copy_from_slice(value);
        let mut aligned = vec![0u64; length.div_ceil(8)];
        // SAFETY: aligned owned single FILE_FULL_EA_INFORMATION, checked lengths.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), aligned.as_mut_ptr().cast(), length); }
        assert_eq!(unsafe { NtSetEaFile(file.as_raw_handle(), &mut io, aligned.as_ptr().cast(), length as u32) }, 0);
    }
    let mut buffer = vec![0u64; 512];
    // SAFETY: output capacity is 4096 bytes; no EA selector/index pointers exist.
    assert_eq!(unsafe { NtQueryEaFile(file.as_raw_handle(), &mut io, buffer.as_mut_ptr().cast(),
        4096, true, null(), 0, null(), true) }, 0);
    assert!((8..=4096).contains(&io.Information));
    // SAFETY: only returned initialized output within the allocated buffer.
    unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), io.Information) }.to_owned()
}

#[test]
fn overwrite_preserves_entity_security_ads_ea_and_backup_failure_is_zero_write() {
    let (path, parent, private) = fixture();
    let original = b"original default stream";
    std::fs::write(path.join("target.bin"), original).unwrap();
    std::fs::write(path.join("target.bin:fixture"), b"ads-preserved").unwrap();
    let before_ea = ea(&parent, true);
    let original_file = parent.open_file(OsStr::new("target.bin"), false).unwrap();
    let before = original_file.snapshot().unwrap();
    let before_security = security(&original_file);
    drop(original_file);
    let mut stage = stage(&private, "stage", b"new");
    assert!(!stage.read_only, "private stage remains a writable legacy file");
    let mut cap = private.begin_overwrite(&parent, OsStr::new("target.bin"), before,
        [0; 32], stage.snapshot().unwrap(), digest(b"new"), "bad-backup", before.length).unwrap();
    assert_eq!(cap.step(OverwriteStep::BackupCopy, Some(&mut stage)).unwrap_err(), NativeError::VersionConflict);
    assert!(!cap.info().unwrap().write_started);
    cap.retire_backup().unwrap();
    drop(cap);
    assert_eq!(std::fs::read(path.join("target.bin")).unwrap(), original);
    let mut cap = private.begin_overwrite(&parent, OsStr::new("target.bin"), before,
        digest(original), stage.snapshot().unwrap(), digest(b"new"), "good-backup", before.length).unwrap();
    assert_eq!(private.control_security().unwrap(), NativePrivateControlSecurity::LocalOwnerOnly);
    assert!(!cap.target.movable && cap.target.private_stage.is_none() && !cap.target.read_only,
        "the non-movable overwrite target is not a readonly source");
    advance(&mut cap, &mut stage, OverwritePhase::Ready);
    assert!(!cap.info().unwrap().write_started);
    advance(&mut cap, &mut stage, OverwritePhase::Applied);
    assert_eq!(cap.info().unwrap().target.identity, before.identity);
    assert_eq!(cap.info().unwrap().target.creation_time, before.creation_time);
    assert_eq!(security(&cap.target), before_security);
    cap.retire_backup().unwrap();
    drop(cap);
    assert_eq!(std::fs::read(path.join("target.bin")).unwrap(), b"new");
    assert_eq!(std::fs::read(path.join("target.bin:fixture")).unwrap(), b"ads-preserved");
    assert_eq!(ea(&parent, false), before_ea);
}

#[test]
fn returned_write_error_restores_through_held_cap_and_failed_restore_retains_backup() {
    let (path, parent, private) = fixture();
    let original = vec![0x51; CHUNK as usize + 17];
    let replacement = vec![0x23; CHUNK as usize + 31];
    std::fs::write(path.join("target.bin"), &original).unwrap();
    let file = parent.open_file(OsStr::new("target.bin"), false).unwrap();
    let expected = file.snapshot().unwrap();
    drop(file);
    let mut stage = stage(&private, "stage", &replacement);
    let mut cap = private.begin_overwrite(&parent, OsStr::new("target.bin"), expected,
        digest(&original), stage.snapshot().unwrap(), digest(&replacement), "restore-backup", expected.length).unwrap();
    advance(&mut cap, &mut stage, OverwritePhase::Ready);
    cap.step(OverwriteStep::Write, Some(&mut stage)).unwrap();
    cap.fail_next_write = true;
    assert_eq!(cap.step(OverwriteStep::Write, Some(&mut stage)).unwrap_err(), NativeError::Unavailable);
    advance(&mut cap, &mut stage, OverwritePhase::Restored);
    assert_eq!(cap.info().unwrap().target.identity, expected.identity);
    cap.retire_backup().unwrap();
    drop(cap);
    assert_eq!(std::fs::read(path.join("target.bin")).unwrap(), original);
    let file = parent.open_file(OsStr::new("target.bin"), false).unwrap();
    let expected = file.snapshot().unwrap();
    drop(file);
    let mut cap = private.begin_overwrite(&parent, OsStr::new("target.bin"), expected,
        digest(&original), stage.snapshot().unwrap(), digest(&replacement), "unknown-backup", expected.length).unwrap();
    advance(&mut cap, &mut stage, OverwritePhase::Ready);
    cap.step(OverwriteStep::Write, Some(&mut stage)).unwrap();
    cap.step(OverwriteStep::StartRestore, None).unwrap();
    cap.fail_next_write = true;
    assert_eq!(cap.step(OverwriteStep::RestoreCopy, None).unwrap_err(), NativeError::Unavailable);
    assert_eq!(cap.retire_backup(), Err(NativeError::Conflict));
    drop(cap);
    assert_ne!(std::fs::read(path.join("target.bin")).unwrap(), original);
    assert_eq!(std::fs::read(path.join("private/unknown-backup")).unwrap(), original);
}
