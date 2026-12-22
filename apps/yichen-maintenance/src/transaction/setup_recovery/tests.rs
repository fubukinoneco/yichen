use super::*;
use crate::installer_program::{InstallerRecoveryMedia, open_installer_archive, open_recovery_media};
use crate::installer_upgrade::{InstallerUpgradeSelection, verified_archive_fixture};
use crate::manifest::{HELPER_PATH, RELEASE_MANIFEST};
use std::io::{Cursor, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use tempfile::TempDir;

const OWNER: &[u8] = b"retained synthetic workspace bytes";
const RESOURCE: &[u8] = b"retained synthetic external resource";
const LOCK: &str = crate::managed::deps::LOCK_FILE;

fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

pub(in crate::transaction) fn fixture_media(staging: &Path, assets: &Path, candidate: &Path, split: bool) -> String {
    let release = PortableRelease::read(candidate).unwrap();
    fs::create_dir(&assets).unwrap();
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let mut expanded = 0;
    let stock = if release.has_detached_builtin_models() {
        crate::builtin_models::read_catalog(&release, candidate).unwrap()
    } else { Vec::new() };
    for name in release.program_files.iter().chain(&stock).map(|entry| entry.path.as_str()).chain([RELEASE_MANIFEST]) {
        let contents = fs::read(candidate.join(name)).unwrap();
        expanded += contents.len();
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(&contents).unwrap();
    }
    let zip = writer.finish().unwrap().into_inner();
    let volumes = if split { vec![&zip[..zip.len() / 2], &zip[zip.len() / 2..]] } else { vec![zip.as_slice()] };
    let parts = volumes.iter().enumerate().map(|(index, volume)| {
        let name = if split { format!("program.zip.{:03}", index + 1) } else { "program.zip".into() };
        fs::write(assets.join(&name), volume).unwrap();
        serde_json::json!({"name":name,"size_bytes":volume.len(),"sha256":hash(volume)})
    }).collect::<Vec<_>>();
    let descriptor = serde_json::to_vec(&serde_json::json!({"schema_version":1,"kind":"installer_whole_program_archive",
        "build_id":release.build_id,"version":release.version,"manifest_sha256":sha256_file(&candidate.join(RELEASE_MANIFEST)).unwrap(),
        "dependency_lock_sha256":sha256_file(&candidate.join(LOCK)).unwrap(),"program":{
            "format":if split {"7zip_split_zip"} else {"zip"},"name":"program.zip","size_bytes":zip.len(),
            "sha256":hash(&zip),"expanded_size_bytes":expanded,"parts":parts}})).unwrap();
    let digest = hash(&descriptor);
    fs::write(staging.join("installer-program.json"), descriptor).unwrap();
    fs::copy(candidate.join(HELPER_PATH), staging.join("yichen-updater.exe")).unwrap();
    digest
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    request: MaintenanceRequest,
    staging: PathBuf,
    assets: PathBuf,
    digest: String,
    proof: VerifiedCandidateHelper,
    active: Option<ActiveRelease>,
    previous_build: String,
}

impl Fixture {
    fn seal(root: &Path, version: &str, from: Vec<String>) -> PortableRelease {
        for name in ["yichen.exe", HELPER_PATH, "update.bat", "maintenance.ps1", LOCK,
            "runtime/beichen-sidecar/beichen-sidecar.exe", "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
            "runtime/file-worker/yichen-file-worker.exe", "runtime/postgresql/bin/postgres.exe"] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("inert non-executable test bytes for {version}")).unwrap();
        }
        tree::write_json(&root.join(RELEASE_MANIFEST), &serde_json::json!({
            "schema_version":1,"product":"\u{6613}\u{8fb0}","version":version,"platform":"windows-x86_64",
            "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate"
        })).unwrap();
        PortableRelease::seal_with_startup_protocol(root, "2026-12-19T08:00:00Z".into(), None, from, activation::SHORT_STARTUP_PROTOCOL).unwrap()
    }

    fn new(version: &str, external_data: bool, split: bool) -> Self {
        let temp = tempfile::Builder::new().prefix("setup-resume-").tempdir().unwrap();
        let root = tree::canonical_root(temp.path()).unwrap();
        let installation = root.join("i");
        let data = if external_data { root.join("external-data") } else { installation.join("data") };
        let staging = root.join("old-ui");
        let assets = root.join("media");
        let candidate = staging.join("payload");
        let previous = Self::seal(&installation, version, Vec::new());
        let previous_build = previous.build_id.unwrap();
        let release = Self::seal(&candidate, "0.2.16", vec![previous_build.clone()]);
        fs::create_dir_all(data.join("system")).unwrap();
        fs::write(data.join("opaque.bin"), OWNER).unwrap();
        fs::create_dir(installation.join("resource-data")).unwrap();
        fs::write(installation.join("resource-data/canary.bin"), RESOURCE).unwrap();
        let active = external_data.then(|| {
            let active = ActiveRelease { schema_version: activation::SHORT_STARTUP_PROTOCOL, installation_root: installation.clone(),
                data_root: data.clone(), base_build_id: previous_build.clone(), active_build_id: None, previous_build_id: None,
                session_id: "a".repeat(64) };
            activation::write_active_release(&installation, &active).unwrap();
            active
        });
        let build = release.build_id.unwrap();
        let digest = fixture_media(&staging, &assets, &candidate, split);
        let select = InstallerUpgradeSelection { installation_root: installation.clone(), candidate_root: candidate.clone(),
            backup_root: PathBuf::new() };
        let proof = verified_archive_fixture(&select, &staging, &assets, &digest).unwrap();
        let request = MaintenanceRequest { program_root: installation.clone(), installation_root: Some(installation.clone()), data_root: data,
            candidate_root: candidate, backup_root: installation.join(".yu"), session_id: "b".repeat(64), expected_build_id: build }.normalize().unwrap();
        Self { _temp: temp, root, request, staging, assets, digest, proof, active, previous_build }
    }

    fn interrupted(&self, at: Stop) -> MaintenanceJournal {
        let mut archive = open_installer_archive(&self.staging, &self.assets, &self.digest).unwrap();
        let entry = UpdateEntry::Installer(&self.proof);
        let interrupted = catch_unwind(AssertUnwindSafe(|| {
            STOP_AFTER_PENDING.set(at == Stop::Pending);
            STOP_BEFORE_SELECTION.set(at == Stop::Inactive);
            let result = apply_update_with_approval(&self.request, None, Duration::ZERO, entry, |path, journal, timeout, format| {
                apply_cold_with_precommit_approval(path, journal, timeout, Some(format), None,
                    Some((self.active.as_ref(), &self.previous_build)), Some(&mut archive),
                    |candidate, previous| classify_new_transaction(candidate, previous, entry),
                    |_, _, _| Ok(serde_json::json!({"schema_version":1,"read_only":true,"supported":true})),
                    |_| Ok(()), |_| {
                        if at == Stop::Selected { panic!("fixture: interrupted after selecting the candidate before commit"); }
                        Ok(())
                    }, |_| Err("fixture.stop_before_pending_cleanup".into()), |_| panic!("must never launch an executable"))
            });
            let error = result.expect_err("the injected run must stop before successful completion");
            assert_eq!(at, Stop::Committed, "fixture stopped before {at:?}: {error}");
            assert!(error.contains("fixture.stop_before_pending_cleanup"), "fixture stopped before commit: {error}");
        }));
        assert_eq!(interrupted.is_err(), at != Stop::Committed);
        assert!(!STOP_AFTER_PENDING.replace(false), "the intended publication checkpoint was reached");
        assert!(!STOP_BEFORE_SELECTION.replace(false), "the intended selection checkpoint was reached");
        let journal = read_journal(&self.request.journal_path()).unwrap();
        assert_eq!(journal.request, self.request);
        assert_eq!(journal.setup_archive_descriptor_sha256.as_deref(), Some(self.digest.as_str()));
        assert!(self.pending().exists());
        journal
    }

    fn resume_source(&self, name: &str) -> PathBuf {
        let staging = self.root.join(name);
        fs::create_dir(&staging).unwrap();
        for name in ["installer-program.json", "yichen-updater.exe"] {
            fs::copy(self.staging.join(name), staging.join(name)).unwrap();
        }
        staging
    }

    fn open_media(&self, staging: &Path, digest: &str) -> MaintenanceResult<InstallerRecoveryMedia> {
        open_recovery_media(staging, &self.assets, digest, &staging.join("yichen-updater.exe"))
    }

    fn pending(&self) -> PathBuf { self.request.data_root.join(PENDING_FILE) }

    fn start_rollback(&self, stop_before_receipt: bool) -> MaintenanceResult<Option<MaintenanceJournal>> {
        let path = self.request.journal_path();
        let mut journal = read_journal(&path)?;
        let _cold = ColdLease::wait_for_selected_program(self.request.installation_root(), &self.request.data_root, Duration::ZERO)?;
        let inventory = verify_snapshot(path.parent().unwrap(), &journal)?;
        STOP_BEFORE_ROLLBACK_RECEIPT.set(stop_before_receipt);
        retention::rollback(&path, &mut journal, inventory.data_scope, retention::RollbackSelectorStage::ExistingContract,
            |_| Err("fixture.stop_before_pending_cleanup".into()))
    }


    fn assert_preserved(&self) {
        let owner = self.request.data_root.join("opaque.bin");
        let session = self.request.journal_path();
        assert_eq!(fs::read(&owner).unwrap(), OWNER);
        assert_eq!(fs::read(session.parent().unwrap().join("old-data/opaque.bin")).unwrap(), OWNER);
        assert_eq!(fs::read(self.request.installation_root().join("resource-data/canary.bin")).unwrap(), RESOURCE);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop { Pending, Inactive, Selected, Committed }

#[test]
fn installer_setup_recovery_rolls_back_only_the_uncommitted_attempt_before_or_after_slot_install() {
    for (version, stop, external, split, expected) in [
        ("0.2.4", Stop::Pending, false, true, CandidateState::NotInstalled),
        ("0.2.5", Stop::Selected, true, false, CandidateState::SelectedSlot),
    ] {
        let fixture = Fixture::new(version, external, split);
        let previous_selector = activation::read_active_record(fixture.request.installation_root(), None).unwrap();
        let interrupted = fixture.interrupted(stop);
        let pending = fs::read(fixture.pending()).unwrap();
        fs::rename(&fixture.staging, fixture.root.join("abandoned-old-staging")).unwrap();
        let new_staging = fixture.root.join("new-ui");
        fs::create_dir(&new_staging).unwrap();
        for name in ["installer-program.json", "yichen-updater.exe"] {
            fs::copy(fixture.root.join("abandoned-old-staging").join(name), new_staging.join(name)).unwrap();
        }
        let media = fixture.open_media(&new_staging, &fixture.digest).unwrap();
        let scope = Scope::open(fixture.request.installation_root()).unwrap();
        let reviewed = review(&scope, media.archive.release(), &fixture.digest).unwrap();
        assert_eq!(reviewed.action, Action::RestorePrevious);
        assert_eq!(reviewed.candidate_state, expected);
        assert_eq!(reviewed.session_id, interrupted.request.session_id);
        assert_eq!(reviewed.previous_version, version);
        assert_eq!(fs::read(fixture.pending()).unwrap(), pending, "observation cannot approve recovery");
        fixture.assert_preserved();
        let done = execute(&scope, media.archive.release(), &fixture.digest, &reviewed, Duration::ZERO).unwrap();
        assert_eq!(done.phase, MaintenancePhase::RolledBack);
        assert!(!fixture.pending().exists());
        assert_eq!(activation::read_active_record(fixture.request.installation_root(), None).unwrap(), previous_selector);
        fixture.assert_preserved();
        assert!(review(&scope, media.archive.release(), &fixture.digest).unwrap_err().contains("recovery_no_pending"));
    }
}

#[test]
fn installer_setup_recovery_finishes_commit_without_rollback_or_reinstall() {
    let fixture = Fixture::new("0.2.5", true, true);
    let interrupted = fixture.interrupted(Stop::Committed);
    assert_eq!(interrupted.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    let previous_selector = activation::read_active_record(fixture.request.installation_root(), None).unwrap();
    let media = fixture.open_media(&fixture.resume_source("resume-ui"), &fixture.digest).unwrap();
    let scope = Scope::open(fixture.request.installation_root()).unwrap();
    let reviewed = review(&scope, media.archive.release(), &fixture.digest).unwrap();
    assert_eq!(reviewed.action, Action::FinishCommit);
    assert_eq!(rollback_update(&reviewed.journal_path, Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
    let done = execute(&scope, media.archive.release(), &fixture.digest, &reviewed, Duration::ZERO).unwrap();
    assert_eq!(done.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(done.error_code.is_none());
    assert!(!fixture.pending().exists());
    assert_eq!(activation::read_active_record(fixture.request.installation_root(), None).unwrap(), previous_selector);
    fixture.assert_preserved();
}

#[test]
fn installer_setup_recovery_finishes_interrupted_rollback_without_replaying_terminal_moves() {
    for stop_before_receipt in [true, false] {
        let fixture = Fixture::new("0.2.5", true, false);
        fixture.interrupted(Stop::Selected);
        let path = fixture.request.journal_path();
        let stopped = catch_unwind(AssertUnwindSafe(|| fixture.start_rollback(stop_before_receipt)));
        if stop_before_receipt {
            assert!(stopped.is_err() && !STOP_BEFORE_ROLLBACK_RECEIPT.replace(false));
            assert_eq!(read_journal(&path).unwrap().phase, MaintenancePhase::Restoring);
        } else {
            assert_eq!(stopped.unwrap().unwrap_err(), "fixture.stop_before_pending_cleanup");
            assert_eq!(read_journal(&path).unwrap().phase, MaintenancePhase::RolledBack);
        }
        let journal_bytes = fs::read(&path).unwrap();
        let media = fixture.open_media(&fixture.resume_source("resume-ui"), &fixture.digest).unwrap();
        let scope = Scope::open(fixture.request.installation_root()).unwrap();
        let reviewed = review(&scope, media.archive.release(), &fixture.digest).unwrap();
        assert_eq!(reviewed.action, if stop_before_receipt { Action::RestorePrevious } else { Action::FinishRollback });
        assert_eq!(reviewed.candidate_state, CandidateState::Preserved);
        let done = execute(&scope, media.archive.release(), &fixture.digest, &reviewed, Duration::ZERO).unwrap();
        assert_eq!(done.phase, MaintenancePhase::RolledBack);
        if !stop_before_receipt {
            assert_eq!(fs::read(&path).unwrap(), journal_bytes, "terminal rollback must not rewrite its journal");
        }
        assert!(!fixture.pending().exists());
        fixture.assert_preserved();
    }
}

#[test]
fn installer_setup_recovery_preserves_a_proved_interrupted_selector_but_never_an_unknown_one() {
    let fixture = Fixture::new("0.2.5", true, false);
    let interrupted = fixture.interrupted(Stop::Inactive);
    let path = fixture.request.installation_root().join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json");
    let media = fixture.open_media(&fixture.resume_source("resume-ui"), &fixture.digest).unwrap();
    let scope = Scope::open(fixture.request.installation_root()).unwrap();
    let candidate = media.archive.release();
    fs::write(&path, b"unrelated selector contents").unwrap();
    assert_eq!(review(&scope, candidate, &fixture.digest).unwrap_err(), "installer.recovery_selector_staging_unresolved");
    assert_eq!(fs::read(&path).unwrap(), b"unrelated selector contents");
    let selector = serde_json::to_vec_pretty(&interrupted.activation.unwrap().candidate).unwrap();
    fs::write(&path, &selector).unwrap();
    let reviewed = review(&scope, candidate, &fixture.digest).unwrap();
    assert_eq!(reviewed.action, Action::RestorePrevious);
    assert_eq!(reviewed.candidate_state, CandidateState::InactiveSlot);
    let done = execute(&scope, candidate, &fixture.digest, &reviewed, Duration::ZERO).unwrap();
    assert_eq!(done.phase, MaintenancePhase::RolledBack);
    assert!(!path.exists());
    let retained = reviewed.journal_path.parent().unwrap().join("failed-next-activation.json");
    assert_eq!(fs::read(retained).unwrap(), selector);
    fixture.assert_preserved();
}

#[test]
fn installer_setup_recovery_rejects_foreign_or_torn_control_and_refuses_replayed_review() {
    let fixture = Fixture::new("0.2.4", false, true);
    fixture.interrupted(Stop::Pending);
    let path = fixture.request.journal_path();
    let media = fixture.open_media(&fixture.resume_source("resume-ui"), &fixture.digest).unwrap();
    let scope = Scope::open(fixture.request.installation_root()).unwrap();
    let candidate = media.archive.release();
    let reviewed = review(&scope, candidate, &fixture.digest).unwrap();
    let pending = fs::read(fixture.pending()).unwrap();
    let journal = fs::read(&path).unwrap();
    let stay_unchanged = || {
        assert_eq!(fs::read(&path).unwrap(), journal);
        assert!(activation::read_active_record(fixture.request.installation_root(), None).unwrap().is_none());
        fixture.assert_preserved();
    };
    assert_eq!(review(&scope, candidate, &"f".repeat(64)).unwrap_err(), "installer.recovery_same_media_required");
    assert!(review(&scope, &PortableRelease::read(fixture.request.installation_root()).unwrap(), &fixture.digest).is_err());
    let detached = fixture.pending().with_extension("next.json");
    fs::write(&detached, b"{").unwrap();
    assert_eq!(review(&scope, candidate, &fixture.digest).unwrap_err(), "installer.recovery_pending_staging_unresolved");
    assert_eq!(fs::read(&detached).unwrap(), b"{");
    fs::remove_file(detached).unwrap();
    fs::write(fixture.pending(), b"{").unwrap();
    assert!(review(&scope, candidate, &fixture.digest).is_err());
    assert_eq!(fs::read(fixture.pending()).unwrap(), b"{");
    fs::write(fixture.pending(), &pending).unwrap();
    let mut other: serde_json::Value = serde_json::from_slice(&pending).unwrap();
    other["journal"] = serde_json::json!(fixture.root.join("other-journal.json"));
    fs::write(fixture.pending(), serde_json::to_vec(&other).unwrap()).unwrap();
    assert_eq!(review(&scope, candidate, &fixture.digest).unwrap_err(), UNPROVED);
    fs::write(fixture.pending(), &pending).unwrap();
    let old = fixture.root.join("old-pending-copy.json");
    fs::rename(fixture.pending(), &old).unwrap();
    fs::write(fixture.pending(), &pending).unwrap();
    assert_eq!(execute(&scope, candidate, &fixture.digest, &reviewed, Duration::ZERO).unwrap_err(), CHANGED);
    assert_eq!(fs::read(&old).unwrap(), pending);
    stay_unchanged();
    let old_reader = fixture.root.join("old-journal-copy.json");
    let mut without_provenance: serde_json::Value = serde_json::from_slice(&journal).unwrap();
    without_provenance.as_object_mut().unwrap().remove("setup_archive_descriptor_sha256");
    fs::write(&old_reader, &journal).unwrap();
    fs::write(&path, serde_json::to_vec(&without_provenance).unwrap()).unwrap();
    assert_eq!(review(&scope, candidate, &fixture.digest).unwrap_err(), "installer.recovery_same_media_required");
    fs::write(&path, b"{").unwrap();
    assert!(read_journal(&path).is_ok(), "generic reader still has its historical fallback");
    assert!(review(&scope, candidate, &fixture.digest).is_err(), "no fallback is authority for a confirmed effect");
    assert_eq!(fs::read(&path).unwrap(), b"{");
    assert_eq!(fs::read(fixture.pending()).unwrap(), pending);
    fixture.assert_preserved();
}

#[test]
fn installer_setup_recovery_refuses_wrong_helper_missing_or_corrupt_split_media() {
    let fixture = Fixture::new("0.2.4", false, true);
    fixture.interrupted(Stop::Pending);
    let staged = fixture.resume_source("resume-ui");
    let original = fs::read(staged.join("yichen-updater.exe")).unwrap();
    fs::write(staged.join("yichen-updater.exe"), vec![0; original.len()]).unwrap();
    assert_eq!(fixture.open_media(&staged, &fixture.digest).err().unwrap(), "installer.candidate_helper_required");
    assert!(fixture.open_media(&staged, &fixture.digest).is_err(), "no cached assembled ZIP can stand in for exact volumes");
    let staged = fixture.resume_source("second-resume-ui");
    let part = fixture.assets.join("program.zip.002");
    let bytes = fs::read(&part).unwrap();
    fs::remove_file(&part).unwrap();
    assert_eq!(fixture.open_media(&staged, &fixture.digest).err().unwrap(), "installer.program_volume_set_mismatch");
    let mut corrupt = bytes.clone();
    corrupt[0] ^= 1;
    fs::write(&part, corrupt).unwrap();
    assert_eq!(fixture.open_media(&staged, &fixture.digest).err().unwrap(), "maintenance.download.integrity_failed");
    fs::write(&part, bytes).unwrap();
    assert!(fixture.pending().exists());
    fixture.assert_preserved();
}
