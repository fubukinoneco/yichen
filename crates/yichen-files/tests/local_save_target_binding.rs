//! The real shared transaction must reject substitution of an approved parent.
#![cfg(windows)]
use std::{
    cell::Cell,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use yichen_file_native::{NativeDirectory, NativeError, OverwriteStep};
use yichen_files::local_save::{
    LocalOverwriteGate, LocalSaveOutcome, LocalSaveOwner, LocalSaveReadbackState, LocalSaveTarget,
};

const TEST_PERSON: &str = "person-01";
const CHUNK: usize = 1_048_576;

struct CurrentOwner;
impl LocalOverwriteGate for CurrentOwner {
    fn run(&mut self, _: Option<OverwriteStep>, effect: &mut dyn FnMut() -> Result<(), NativeError>)
        -> Result<(), NativeError>
    {
        effect()
    }
}

fn fixture() -> PathBuf {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let scratch = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed test run"))
        .canonicalize()
        .unwrap();
    assert!(scratch.starts_with(workspace.join(".tmp/managed-runs")));
    let root = scratch.join(format!(
        "local-save-target-binding-{}-{suffix}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(&scratch));
    root
}

fn bind_owner(root: &Path, person: &str) -> LocalSaveOwner {
    let data = root.join("data");
    let profile = data.join("identities").join(person);
    fs::create_dir_all(&profile).unwrap();
    LocalSaveOwner::bind(&data, &profile, person).unwrap()
}

fn select(path: &Path) -> LocalSaveTarget {
    LocalSaveTarget::from_native_file_dialog(path.to_owned()).unwrap()
}

fn approved(path: &Path, owner: &LocalSaveOwner) -> LocalSaveTarget {
    let mut target = select(path);
    assert!(target.requires_overwrite_confirmation());
    assert!(target.confirm_overwrite(owner, |shown| shown == path));
    target
}

fn overwrite(target: &LocalSaveTarget, owner: &LocalSaveOwner, operation: &str, bytes: &[u8],
    gate: &mut impl LocalOverwriteGate) -> LocalSaveOutcome
{
    target.overwrite_with(owner, operation, bytes.len() as u64, |writer| writer.write_all(bytes), gate).unwrap()
}

#[test]
fn selected_existing_target_rejects_a_different_same_named_parent() {
    let root = fixture();
    let selected_parent = root.join("selected-parent");
    let retained_parent = root.join("retained-original-parent");
    fs::create_dir(&selected_parent).unwrap();
    fs::write(
        selected_parent.join("result.bin"),
        b"selected original bytes",
    )
    .unwrap();
    let owner = bind_owner(&root, TEST_PERSON);
    let target = approved(&selected_parent.join("result.bin"), &owner);

    // Both endpoints are known fixture children. No user's directory is moved.
    assert!(selected_parent.canonicalize().unwrap().starts_with(&root));
    assert_eq!(retained_parent.parent(), Some(root.as_path()));
    fs::rename(&selected_parent, &retained_parent).unwrap();
    fs::create_dir(&selected_parent).unwrap();
    fs::write(
        selected_parent.join("result.bin"),
        b"unrelated replacement bytes",
    )
    .unwrap();

    let outcome = overwrite(&target, &owner, "original-parent", b"new save bytes", &mut CurrentOwner);
    assert!(matches!(outcome, LocalSaveOutcome::Failed(_)));
    assert_eq!(
        fs::read(retained_parent.join("result.bin")).unwrap(),
        b"selected original bytes"
    );
    assert_eq!(
        fs::read(selected_parent.join("result.bin")).unwrap(),
        b"unrelated replacement bytes"
    );
    assert!(matches!(overwrite(&approved(&selected_parent.join("result.bin"), &owner), &owner,
        "independent-approved", b"a separate explicit choice", &mut CurrentOwner), LocalSaveOutcome::Saved { .. }));
}

#[test]
fn explicit_overwrite_preserves_the_entity_and_refuses_stale_or_reused_authority() {
    let root = fixture();
    let owner = bind_owner(&root, TEST_PERSON);
    let path = root.join("result.bin");
    fs::write(&path, b"original").unwrap();
    fs::write(root.join("result.bin:fixture"), b"other stream").unwrap();
    assert!(matches!(overwrite(&select(&path), &owner, "not-approved", b"never written", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    let mut denied = select(&path);
    assert!(!denied.confirm_overwrite(&owner, |_| false));
    assert!(matches!(overwrite(&denied, &owner, "denied", b"not written", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert!(!root.join("data/local-save-recovery-v1").exists());

    let stale = approved(&path, &owner);
    fs::write(&path, b"edited after approval").unwrap();
    assert!(matches!(overwrite(&stale, &owner, "stale", b"wrong version", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert_eq!(fs::read(&path).unwrap(), b"edited after approval");

    let wrong_entity = approved(&path, &owner);
    fs::rename(&path, root.join("original.bin")).unwrap();
    fs::write(&path, b"different entity").unwrap();
    assert!(matches!(overwrite(&wrong_entity, &owner, "wrong-entity", b"unwanted", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert_eq!(fs::read(&path).unwrap(), b"different entity");
    assert_eq!(fs::read(root.join("original.bin:fixture")).unwrap(), b"other stream");

    let path = root.join("original.bin");
    let parent = NativeDirectory::open_trusted(&root).unwrap();
    let before = parent.metadata("original.bin".as_ref()).unwrap();
    let dacl = parent.capture_child_copy_security("original.bin".as_ref(), false).unwrap().dacl_fingerprint();
    let confirmed = approved(&path, &owner);
    let large = vec![0x92; 2 * CHUNK + 11];
    assert_eq!(overwrite(&confirmed, &owner, "long-save", &large, &mut CurrentOwner),
        LocalSaveOutcome::Saved { retained_recovery_copy: false });
    assert_eq!(fs::read(&path).unwrap(), large);
    assert_eq!(parent.metadata("original.bin".as_ref()).unwrap().identity, before.identity);
    assert_eq!(parent.capture_child_copy_security("original.bin".as_ref(), false).unwrap().dacl_fingerprint(), dacl);
    assert_eq!(fs::read(root.join("original.bin:fixture")).unwrap(), b"other stream");
    assert!(matches!(overwrite(&confirmed, &owner, "used-token", b"not replayed", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert!(matches!(overwrite(&approved(&path, &owner), &owner, "long-save", b"wrong request", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert_eq!(fs::read(&path).unwrap(), large);

    for index in 0..12 {
        let bytes = if index % 2 == 0 { &b""[..] } else { &b"again"[..] };
        assert_eq!(overwrite(&approved(&path, &owner), &owner, &format!("repeat-{index}"), bytes, &mut CurrentOwner),
            LocalSaveOutcome::Saved { retained_recovery_copy: false }, "known receipts rotate with a fixed capacity");
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    let private = fs::read_dir(root.join("data/local-save-recovery-v1")).unwrap().next().unwrap().unwrap().path();
    let names = fs::read_dir(private).unwrap().map(|item| item.unwrap().file_name()).collect::<Vec<_>>();
    assert!(names.len() <= 1 + 8 * 3);
    assert!(names.iter().all(|name| name.to_str().unwrap().ends_with(".json") || name == "admission"));
}

struct FailingGate<'a> {
    path: &'a Path,
    stop: OverwriteStep,
    stopped: bool,
}

impl LocalOverwriteGate for FailingGate<'_> {
    fn run(&mut self, step: Option<OverwriteStep>, effect: &mut dyn FnMut() -> Result<(), NativeError>)
        -> Result<(), NativeError>
    {
        if step == Some(self.stop) && !self.stopped {
            self.stopped = true;
            // Original writable authority hasn't moved to a different name.
            assert!(fs::rename(self.path, self.path.with_extension("moved")).is_err());
            assert!(fs::write(self.path, b"competing writer").is_err());
            if self.stop == OverwriteStep::Write { effect()?; }
            return Err(NativeError::AccessDenied);
        }
        effect()
    }
}

#[test]
fn a_backup_failure_never_writes_and_revocation_after_start_restores_on_the_same_handle() {
    let root = fixture();
    let owner = bind_owner(&root, TEST_PERSON);
    let path = root.join("result.bin");
    let original = vec![0xc2; CHUNK + 32];
    let next = vec![0xd4; CHUNK + 17];
    fs::write(&path, &original).unwrap();
    for step in [OverwriteStep::BackupSync, OverwriteStep::Write] {
        let mut gate = FailingGate { path: &path, stop: step, stopped: false };
        assert!(matches!(overwrite(&approved(&path, &owner), &owner, &format!("denied-{step:?}"), &next, &mut gate),
            LocalSaveOutcome::Failed(_)));
        assert!(gate.stopped, "test interrupted a real step");
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(select(&path).observe_prior_overwrite(&owner).unwrap().is_none());
    }

    let _reader = fs::File::open(&path).unwrap();
    assert!(matches!(overwrite(&approved(&path, &owner), &owner, "in-use", &next, &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn final_admission_runs_after_staging_before_lock_and_is_released_after_unlock() {
    enum FinalAdmission { Denied, OriginalChanged, Accepted }
    struct Gate<'a> {
        stage_finished: &'a Cell<bool>,
        path: &'a Path,
        admission: FinalAdmission,
        began: bool,
        ended: bool,
    }
    impl LocalOverwriteGate for Gate<'_> {
        fn begin_target_commit(&mut self) -> Result<(), NativeError> {
            assert!(self.stage_finished.get());
            self.began = true;
            fs::OpenOptions::new().write(true).open(self.path).expect("no original lock during admission");
            match self.admission {
                FinalAdmission::Denied => Err(NativeError::AccessDenied),
                FinalAdmission::OriginalChanged => {
                    fs::write(self.path, b"late edit").unwrap();
                    Ok(())
                }
                FinalAdmission::Accepted => Ok(()),
            }
        }
        fn end_target_commit(&mut self) {
            fs::OpenOptions::new().write(true).open(self.path).expect("release must follow original handle close");
            self.ended = true;
        }
        fn run(&mut self, step: Option<OverwriteStep>, effect: &mut dyn FnMut() -> Result<(), NativeError>)
            -> Result<(), NativeError>
        {
            if step.is_some() { assert!(self.began && !self.ended); }
            effect()
        }
    }

    let root = fixture();
    let owner = bind_owner(&root, TEST_PERSON);
    let path = root.join("result.bin");
    for (operation, admission, expected, committed) in [
        ("revoked-before-target", FinalAdmission::Denied, b"original".as_slice(), false),
        ("edited-before-target", FinalAdmission::OriginalChanged, b"late edit".as_slice(), false),
        ("approved-before-target", FinalAdmission::Accepted, b"candidate".as_slice(), true),
    ] {
        fs::write(&path, b"original").unwrap();
        let stage_finished = Cell::new(false);
        let mut gate = Gate { stage_finished: &stage_finished, path: &path, admission, began: false, ended: false };
        let target = approved(&path, &owner);
        let outcome = target.overwrite_with(&owner, operation, 9, |stage| {
            fs::OpenOptions::new().write(true).open(&path).expect("no original lock during streaming");
            stage.write_all(b"candidate")?;
            stage_finished.set(true);
            Ok::<_, io::Error>(())
        }, &mut gate).unwrap();
        assert_eq!(matches!(outcome, LocalSaveOutcome::Saved { .. }), committed);
        assert!(gate.began);
        assert_eq!(gate.ended, !matches!(gate.admission, FinalAdmission::Denied));
        assert_eq!(fs::read(&path).unwrap(), expected);
    }
}

#[test]
fn preconsent_reads_allow_writes_and_the_native_yes_cannot_follow_another_person_or_data_root() {
    let root = fixture();
    let owner = bind_owner(&root, TEST_PERSON);
    let other = bind_owner(&root, "different-person");
    let path = root.join("result.bin");
    fs::write(&path, b"original").unwrap();
    let parent = NativeDirectory::open_trusted(&root).unwrap();
    let reading = parent.open_local_save_observation("result.bin".as_ref()).unwrap();
    fs::OpenOptions::new().write(true).open(&path).expect("pre-confirmation read cannot deny a separate writer");
    assert_eq!(reading.snapshot().unwrap().length, 8);
    drop(reading);
    let target = approved(&path, &owner);
    let consent_before_copy = approved(&path, &owner);
    assert!(matches!(overwrite(&target, &other, "other-person", b"unwanted", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    let moved = root.join("old-data-folder");
    fs::rename(root.join("data"), &moved).unwrap();
    let rebound = bind_owner(&root, TEST_PERSON);
    assert!(matches!(overwrite(&target, &owner, "moved-data", b"unwanted", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert!(matches!(overwrite(&consent_before_copy, &rebound, "new-data", b"unwanted", &mut CurrentOwner),
        LocalSaveOutcome::Failed(_)));
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert!(!root.join("data/local-save-recovery-v1").exists());
}

struct StopInChild {
    marker: PathBuf,
    boundary: String,
    verified: u32,
}

impl LocalOverwriteGate for StopInChild {
    fn run(&mut self, step: Option<OverwriteStep>, effect: &mut dyn FnMut() -> Result<(), NativeError>)
        -> Result<(), NativeError>
    {
        let before_first = self.boundary == "ready" && step == Some(OverwriteStep::Write);
        if !before_first { effect()?; }
        if step == Some(OverwriteStep::Verify) { self.verified += 1; }
        if before_first || (self.boundary == "partial" && step == Some(OverwriteStep::Write))
            || (self.boundary == "verified" && self.verified == 2)
        {
            fs::write(&self.marker, b"stop").unwrap();
            loop { thread::sleep(Duration::from_secs(60)); }
        }
        Ok(())
    }
}

#[test]
fn synthetic_crash_worker() {
    let (Some(path), Ok(boundary)) = (std::env::var_os("YICHEN_SAVE_TEST_CHILD"),
        std::env::var("YICHEN_SAVE_TEST_BOUNDARY")) else { return; };
    let root = PathBuf::from(path).canonicalize().unwrap();
    let scratch = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").unwrap()).canonicalize().unwrap();
    assert_eq!(root.parent(), Some(scratch.as_path()));
    assert!(root.file_name().unwrap().to_string_lossy().starts_with("local-save-target-binding-"));
    let owner = bind_owner(&root, TEST_PERSON);
    let path = root.join("result.bin");
    let mut gate = StopInChild { marker: root.join("child-ready"), boundary, verified: 0 };
    let bytes = vec![0xa5; CHUNK + 13];
    let result = overwrite(&approved(&path, &owner), &owner, "interrupted", &bytes, &mut gate);
    panic!("child must not return before requested process termination: {result:?}");
}

struct ChildLease(Child);
impl Drop for ChildLease {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[test]
fn halt_at_write_ahead_partial_and_full_write_and_reopen_without_any_redispatch() {
    use LocalSaveReadbackState as State;
    for (boundary, expected) in [
        ("ready", State::OriginalBytesPresent),
        ("partial", State::VerifiedOriginalCopy),
        ("verified", State::SavedBytesPresent),
    ] {
        let root = fixture();
        let path = root.join("result.bin");
        let original = vec![0x81; CHUNK + 43];
        fs::write(&path, &original).unwrap();
        let mut worker = ChildLease(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "synthetic_crash_worker", "--nocapture"])
            .env("YICHEN_SAVE_TEST_CHILD", &root)
            .env("YICHEN_SAVE_TEST_BOUNDARY", boundary)
            .stdout(Stdio::null())
            .spawn().unwrap());
        let until = Instant::now() + Duration::from_secs(15);
        while !root.join("child-ready").is_file() {
            assert!(worker.0.try_wait().unwrap().is_none(), "child exited before {boundary}");
            assert!(Instant::now() < until, "child never reached {boundary}");
            thread::sleep(Duration::from_millis(20));
        }
        worker.0.kill().unwrap();
        assert!(!worker.0.wait().unwrap().success());

        let changed = fs::read(&path).unwrap();
        let owner = bind_owner(&root, TEST_PERSON);
        let selection = approved(&path, &owner);
        let readback = selection.observe_prior_overwrite(&owner).unwrap().expect("original pending operation");
        assert_eq!(readback.state(), expected, "{boundary}");
        assert_eq!(fs::read(readback.verified_backup().expect("original proof")).unwrap(), original);
        assert_eq!(changed, fs::read(&path).unwrap());
        let other = bind_owner(&root, "different-person");
        assert!(select(&path).observe_prior_overwrite(&other).unwrap().is_none());
        assert!(LocalSaveOwner::bind(&root.join("data"),
            &root.join("data/identities").join(TEST_PERSON), "different-person").is_err());
        assert_eq!(selection.overwrite_with(&owner, "interrupted", 3,
            |_| -> io::Result<()> { panic!("unknown must not restage or replay") }, &mut CurrentOwner).unwrap(),
            LocalSaveOutcome::EffectUncertain);
        assert_eq!(overwrite(&approved(&path, &owner), &owner, "different-operation", b"held", &mut CurrentOwner),
            LocalSaveOutcome::EffectUncertain);
        assert_eq!(fs::read(&path).unwrap(), changed);
        assert!(!root.join("result.bin.bak").exists());
        if boundary == "partial" {
            let restored_root = root.join("restored-destination");
            let restored = bind_owner(&restored_root, TEST_PERSON);
            copy_synthetic_recovery_store(&root.join("data"), &restored_root.join("data"));
            let readback = select(&path).observe_prior_overwrite(&restored).unwrap().expect("reopen copied private store");
            assert_eq!(readback.state(), State::VerifiedOriginalCopy);
            let located = readback.verified_backup().unwrap();
            assert!(located.starts_with(&restored_root));
            assert_eq!(fs::read(located).unwrap(), original);
            let private = NativeDirectory::open_trusted(located.parent().unwrap()).unwrap();
            let source_backup = fs::read_dir(root.join("data/local-save-recovery-v1")).unwrap()
                .next().unwrap().unwrap().path();
            let source_private = NativeDirectory::open_trusted(&source_backup).unwrap();
            let name = located.file_name().unwrap();
            assert_ne!(private.metadata(name).unwrap().identity, source_private.metadata(name).unwrap().identity);
            let pre_copy_consent = approved(&path, &owner);
            assert!(matches!(overwrite(&pre_copy_consent, &restored, "wrong-live-scope", b"no", &mut CurrentOwner),
                LocalSaveOutcome::Failed(_)));
            let restored_other = bind_owner(&restored_root, "different-person");
            assert!(select(&path).observe_prior_overwrite(&restored_other).unwrap().is_none());
            assert_eq!(overwrite(&approved(&path, &restored), &restored, "still-unknown", b"no", &mut CurrentOwner),
                LocalSaveOutcome::EffectUncertain);
            assert_eq!(fs::read(&path).unwrap(), changed);
            let stale_target = approved(&path, &restored);
            let moved_target = root.join("old-external-entity.bin");
            fs::rename(&path, &moved_target).unwrap();
            fs::write(&path, b"different external entity").unwrap();
            assert_eq!(overwrite(&stale_target, &restored, "not-a-replay", b"no", &mut CurrentOwner),
                LocalSaveOutcome::EffectUncertain);
            assert_eq!(fs::read(&path).unwrap(), b"different external entity");
            assert_eq!(fs::read(&moved_target).unwrap(), changed);
        }
    }
}

fn copy_synthetic_recovery_store(source: &Path, destination: &Path) {
    let root = "local-save-recovery-v1";
    let directory = NativeDirectory::open_trusted(destination).unwrap().create_private_directory(root).unwrap();
    for scope in fs::read_dir(source.join(root)).unwrap() {
        let scope = scope.unwrap();
        let owner = directory.create_private_directory(scope.file_name().to_str().unwrap()).unwrap();
        for file in fs::read_dir(scope.path()).unwrap() {
            let file = file.unwrap();
            let bytes = fs::read(file.path()).unwrap();
            let mut output = owner.create_private_staging(file.file_name().to_str().unwrap(), bytes.len().max(1) as u64).unwrap();
            output.write_all(&bytes).unwrap();
            output.sync().unwrap();
        }
    }
}
