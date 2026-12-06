use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;

use serde_json::json;
use yichen_file_native::NativeDirectory;

use crate::{activation, managed::{archive::VerifiedProgramArchive, deps::LOCK_FILE}, tree};
use crate::manifest::{RELEASE_MANIFEST, sha256_file};

use super::*;

const STOCK: &[u8] = b"synthetic stock asset";
const FRAMEWORK: &[u8] = b"synthetic program member, never launched";

struct Fixture { root: PathBuf, _directory: tempfile::TempDir }

pub(crate) fn with_fresh_detached_install(
    check: impl FnOnce(&Path, &mut VerifiedProgramArchive, &[u8]),
) {
    let fixture = Fixture::new();
    let models = paths().iter().map(String::as_str).collect::<Vec<_>>();
    let (root, release) = fixture.package("sealed", "0.2.1", &models, true, Vec::new());
    let full = fixture.archive(&root, "full.zip", release.program_files.iter().map(|row| row.path.clone())
        .chain([RELEASE_MANIFEST.to_owned()]).chain(models.into_iter().map(str::to_owned)));
    let work = fixture.root.join("installer-work");
    fs::create_dir(&work).unwrap();
    let installed = fixture.root.join("fresh-output");
    let open = || VerifiedProgramArchive::open_installer(&full.0, full.1, full.2, &full.3,
        release.manifest_sha256().unwrap(), &sha256_file(&root.join(LOCK_FILE)).unwrap());
    crate::install::install_fresh_archive(&installed, &work, false, open).unwrap();
    check(&installed, &mut open().unwrap(), STOCK);
}

impl Fixture {
    fn new() -> Self {
        let parent = std::env::var_os("YICHEN_ARTIFACT_OUTPUT").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let directory = tempfile::Builder::new().prefix("builtin-models-").tempdir_in(parent).unwrap();
        Self { root: tree::canonical_root(directory.path()).unwrap(), _directory: directory }
    }

    fn package(&self, name: &str, version: &str, models: &[&str], detached: bool,
        sources: Vec<String>) -> (PathBuf, PortableRelease) {
        let root = self.root.join(name);
        fs::create_dir(&root).unwrap();
        for path in fast_program::STARTUP_MEMBERS.into_iter().chain(["update.bat", "maintenance.ps1", LOCK_FILE,
            "runtime/model-assets/unrelated-notice.txt"]) {
            put(&root, path, FRAMEWORK);
        }
        for path in models { put(&root, path, STOCK); }
        if detached {
            let files = models.iter().map(|path| json!({"path": path, "size_bytes": STOCK.len(), "sha256": hash(STOCK)})).collect::<Vec<_>>();
            put(&root, CATALOG, &serde_json::to_vec(&json!({"schema_version": 1, "kind":"yichen_builtin_model_assets", "files": files})).unwrap());
        }
        put(&root, RELEASE_MANIFEST, &serde_json::to_vec(&json!({
            "schema_version": 1, "product":"\u{6613}\u{8fb0}", "version": version, "platform":"windows-x86_64",
            "executable":"yichen.exe", "data_directory":"data", "distribution":"portable-release",
            "package_profile":"official", "model_assets":"embedded", "temporary_auth_bypass_capable":false,
        })).unwrap());
        PortableRelease::seal_with_startup_protocol(&root, "2026-11-20T00:00:00Z".into(), None, sources,
            activation::SHORT_STARTUP_PROTOCOL).unwrap();
        let release = PortableRelease::read(&root).unwrap();
        (root, release)
    }

    fn archive(&self, path: &Path, name: &str, names: impl Iterator<Item = String>) -> (PathBuf, u64, u64, String) {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut expanded = 0;
        for name in names {
            writer.start_file(&name, zip::write::SimpleFileOptions::default()).unwrap();
            let bytes = fs::read(path.join(name)).unwrap();
            expanded += bytes.len() as u64;
            writer.write_all(&bytes).unwrap();
        }
        let content = writer.finish().unwrap().into_inner();
        let file = self.root.join(name);
        fs::write(&file, &content).unwrap();
        (file, content.len() as u64, expanded, hash(&content))
    }
}

fn put(root: &Path, relative: &str, content: &[u8]) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

fn set_fixture_acl(path: &Path, option: &str) {
    use std::os::windows::process::CommandExt;
    let tool = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/icacls.exe");
    let output = std::process::Command::new(tool).arg(tree::robocopy_path(path).unwrap())
        .arg(option).creation_flags(0x0800_0000).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn whole_install_requires_stock_but_framework_archives_cannot_contain_it() {
    let fixture = Fixture::new();
    let models = paths().iter().map(String::as_str).collect::<Vec<_>>();
    let (root, release) = fixture.package("sealed", "0.2.1", &models, true, Vec::new());
    let manifest = release.manifest_sha256().unwrap();
    let lock = sha256_file(&root.join(LOCK_FILE)).unwrap();
    let framework = || release.program_files.iter().map(|row| row.path.clone()).chain([RELEASE_MANIFEST.to_owned()]);
    assert!(release.has_detached_builtin_models());
    assert!(release.program_files.iter().all(|row| !stock_path(&row.path)));
    assert!(release.program_files.iter().any(|row| row.path == "runtime/model-assets/unrelated-notice.txt"));
    release.verify_program(&root).unwrap();

    let short = fixture.archive(&root, "framework.zip", framework());
    assert!(VerifiedProgramArchive::open(&short.0, short.1, short.2, &short.3, manifest, &lock).is_ok());
    assert!(VerifiedProgramArchive::open_installer(&short.0, short.1, short.2, &short.3, manifest, &lock).is_err());

    let full = fixture.archive(&root, "installer.zip", framework().chain(models.iter().map(|path| path.to_string())));
    assert!(VerifiedProgramArchive::open(&full.0, full.1, full.2, &full.3, manifest, &lock).is_err());
    let mut installer = VerifiedProgramArchive::open_installer(&full.0, full.1, full.2, &full.3, manifest, &lock).unwrap();
    assert_eq!(installer.expanded_size_bytes(), short.2 + STOCK.len() as u64 * models.len() as u64);
    assert_eq!(installer.framework_size_bytes(), short.2);

    let install = fixture.root.join("install-output");
    fs::create_dir(&install).unwrap();
    installer.extract_into(&install).unwrap();
    installer.verify_extracted(&install).unwrap();
    assert_eq!(fs::read(install.join(models[0])).unwrap(), STOCK);

    let upgrade = fixture.root.join("update-output");
    fs::create_dir(&upgrade).unwrap();
    installer.extract_framework_into(&upgrade).unwrap();
    installer.verify_extracted(&upgrade).unwrap();
    assert!(!upgrade.join(models[0]).exists());
    assert!(release.verify_program(&upgrade).is_err());

    put(&root, models[0], &vec![0; STOCK.len()]);
    let corrupt = fixture.archive(&root, "corrupt-same-size.zip", framework().chain(models.iter().map(|path| path.to_string())));
    let mut bad = VerifiedProgramArchive::open_installer(&corrupt.0, corrupt.1, corrupt.2, &corrupt.3, manifest, &lock).unwrap();
    let failed = fixture.root.join("must-not-publish");
    fs::create_dir(&failed).unwrap();
    assert!(bad.extract_into(&failed).is_err());
    assert!(bad.verify_extracted(&failed).is_err());
}

#[test]
fn complete_fresh_install_materializes_stock_only_at_the_installation_model_root() {
    let fixture = Fixture::new();
    let models = paths().iter().map(String::as_str).collect::<Vec<_>>();
    let (root, release) = fixture.package("sealed", "0.2.1", &models, true, Vec::new());
    let manifest = release.manifest_sha256().unwrap();
    let lock = sha256_file(&root.join(LOCK_FILE)).unwrap();
    let framework = || release.program_files.iter().map(|row| row.path.clone()).chain([RELEASE_MANIFEST.to_owned()]);
    let full = fixture.archive(&root, "full.zip", framework().chain(models.iter().map(|path| path.to_string())));
    let work = fixture.root.join("installer-work");
    fs::create_dir(&work).unwrap();
    let installed = fixture.root.join("fresh-output");
    let receipt = crate::install::install_fresh_archive(&installed, &work, false, ||
        VerifiedProgramArchive::open_installer(&full.0, full.1, full.2, &full.3, manifest, &lock)).unwrap();
    assert_eq!(receipt.manifest_sha256, manifest);
    assert!(!receipt.data_created && !installed.join("data").exists());
    let physical = tree::inventory(&installed.join(ROOT), false).unwrap();
    assert_eq!(physical.files.len(), models.len());
    for path in &models {
        assert!(!installed.join(path).exists(), "stock must not be installed into its transport location: {path}");
        assert_eq!(fs::read(installed.join(ROOT).join(stable_relative(path).unwrap())).unwrap(), STOCK);
    }
    assert!(release.verify_program(&installed).is_err());
    assert!(release.verify_fresh_install(&root).is_err());
    release.verify_fresh_install(&installed).unwrap();

    fs::create_dir(installed.join(ROOT).join("unexpected")).unwrap();
    assert!(release.verify_fresh_install(&installed).is_err());
    let short = fixture.archive(&root, "framework-only.zip", framework());
    let absent = fixture.root.join("framework-only-must-not-install");
    assert!(crate::install::install_fresh_archive(&absent, &work, false, ||
        VerifiedProgramArchive::open(&short.0, short.1, short.2, &short.3, manifest, &lock)).is_err());
    assert!(!absent.exists());

    let unpacked = fixture.root.join("detached-transport-must-not-install");
    let result = crate::install_fresh(&crate::FreshInstallRequest { source_root: root, target_root: unpacked.clone() });
    assert_eq!(result.unwrap_err(), "installer.verified_program_archive_required");
    assert!(!unpacked.exists());
}

#[test]
fn moving_legacy_models_preserves_user_bytes_missing_leaves_and_ntfs_identity() {
    let fixture = Fixture::new();
    let models = paths().iter().map(String::as_str).collect::<Vec<_>>();
    let (installed, release) = fixture.package("legacy-flat", "0.2.0", &models[..2], false, Vec::new());
    let from = release.build_id.as_deref().unwrap();
    let custom = b"user-modified model, different length and digest";
    fast_program::verify_previous_critical_program(&release, &installed).unwrap();
    put(&installed, models[0], custom);
    fs::remove_file(installed.join(models[1])).unwrap();
    assert!(fast_program::verify_previous_critical_program(&release, &installed).is_err());
    assert!(fast_program::verify_previous_critical_program_for_update(&release, &installed, &installed, true).is_ok());
    let (_, next) = fixture.package("staged-stock", "0.2.1", &models, true, vec![from.to_owned()]);
    let install = tree::canonical_root(&installed).unwrap();
    let data = install.join("data");
    put(&data, "saved.txt", b"user data");
    let other = stable_relative(models[2]).unwrap();
    put(&install.join(ROOT), other, b"existing user model");
    let custom_file = install.join(models[0]);
    set_fixture_acl(&custom_file, "/inheritance:d");
    let original = stamp(&custom_file);
    let plan = prepare_model_move(&install, &install, &release).unwrap();
    plan.validate_pair(&release, &next).unwrap();
    assert_eq!(plan.legacy_objects().map(|(path, _, _, _)| path).collect::<Vec<_>>(), vec![models[0]]);
    let new = install.join(ROOT).join(stable_relative(models[0]).unwrap());
    assert!(custom_file.is_file() && !new.exists(), "preparation cannot move files before the durable journal");
    plan.move_to_stable(&install, &install).unwrap();
    assert_eq!(fs::read(&new).unwrap(), custom);
    assert_eq!(stamp(&new), original);
    assert!(!custom_file.exists());
    assert!(!install.join(ROOT).join(stable_relative(models[1]).unwrap()).exists());
    assert_eq!(fs::read(install.join(ROOT).join(other)).unwrap(), b"existing user model");
    assert_eq!(fs::read(data.join("saved.txt")).unwrap(), b"user data");
    plan.restore_legacy(&install, &install).unwrap();
    assert_eq!(stamp(&custom_file), original);
    assert_eq!(fs::read(&custom_file).unwrap(), custom);
    assert!(!new.exists());
}

fn stamp(path: &Path) -> (yichen_file_native::ObjectIdentity, [u8; 32]) {
    let parent = NativeDirectory::open_trusted(path.parent().unwrap()).unwrap();
    let leaf = path.file_name().unwrap();
    (parent.metadata(leaf).unwrap().identity, parent.capture_child_copy_security(leaf, false).unwrap().dacl_fingerprint())
}

#[test]
fn managed_slot_model_move_can_restore_a_partial_move_and_never_touches_inactive_flat_files() {
    let fixture = Fixture::new();
    let models = paths().iter().map(String::as_str).collect::<Vec<_>>();
    let (base, _) = fixture.package("base", "0.2.0", &models[..2], false, Vec::new());
    let (old_payload, old) = fixture.package("selected-payload", "0.2.0", &models[..2], false, Vec::new());
    let slot = activation::slot_path(&base, activation::SHORT_STARTUP_PROTOCOL, old.build_id.as_deref().unwrap()).unwrap();
    fs::create_dir_all(slot.parent().unwrap()).unwrap();
    fs::rename(&old_payload, &slot).unwrap();
    put(&base, models[0], b"inactive flat copy");
    put(&slot, models[0], b"selected managed model bytes");
    let source = slot.join(models[0]);
    let stable = base.join(ROOT).join(stable_relative(models[0]).unwrap());
    let plan = prepare_model_move(&base, &slot, &old).unwrap();

    // Stop immediately after the first native rename, before a new process
    // can read the migration journal and restore the original directory.
    let old_parent = NativeDirectory::open_trusted(source.parent().unwrap()).unwrap();
    let new_parent = NativeDirectory::open_trusted(stable.parent().unwrap()).unwrap();
    let original = stamp(&source);
    let source_name = source.file_name().unwrap();
    old_parent.move_child_write_through(source_name, old_parent.metadata(source_name).unwrap(), &new_parent,
        stable.file_name().unwrap().to_str().unwrap()).unwrap();
    assert!(!source.exists());
    assert_eq!(stamp(&stable), original);
    assert_eq!(fs::read(slot.join(models[1])).unwrap(), STOCK);
    drop((old_parent, new_parent));

    let bytes = serde_json::to_vec(&plan).unwrap();
    let after_restart: ModelMove = serde_json::from_slice(&bytes).unwrap();
    after_restart.restore_legacy(&base, &slot).unwrap();
    after_restart.restore_legacy(&base, &slot).unwrap();
    assert_eq!(stamp(&source), original);
    assert_eq!(fs::read(&source).unwrap(), b"selected managed model bytes");
    assert!(!stable.exists());
    assert_eq!(fs::read(base.join(models[0])).unwrap(), b"inactive flat copy");

    put(&base.join(ROOT), stable_relative(models[0]).unwrap(), b"bank conflict");
    assert_eq!(prepare_model_move(&base, &slot, &old).unwrap_err(), "maintenance.builtin_models.move_destination_exists");
    assert_eq!(fs::read(&stable).unwrap(), b"bank conflict");
    assert_eq!(stamp(&source), original);

    // A future update may retire this inactive slot, but the reclaim proof
    // must cover neither the moved file nor a user's replacement at its old name.
    fs::remove_file(&stable).unwrap();
    let data = base.join("data");
    fs::create_dir(&data).unwrap();
    let request = crate::MaintenanceRequest { program_root: slot.clone(), installation_root: Some(base.clone()),
        data_root: data, candidate_root: fixture.root.join("unused-preview"),
        backup_root: crate::automatic_backup::prospective_root(&base).unwrap(), session_id: "d".repeat(64),
        expected_build_id: "e".repeat(64) };
    drop(crate::automatic_backup::create_session(&request).unwrap());
    let proof = crate::automatic_backup::record_program_reference(&request, &old, true, Some(&after_restart))
        .unwrap().unwrap();
    after_restart.move_to_stable(&base, &slot).unwrap();
    assert!(crate::automatic_backup::qualify_program_reference(&request, &proof, &slot).is_ok());
    put(&slot, models[0], b"unexpected replacement in retired slot");
    assert!(crate::automatic_backup::qualify_program_reference(&request, &proof, &slot).is_err());
    assert_eq!(stamp(&stable), original);
    assert_eq!(fs::read(base.join(models[0])).unwrap(), b"inactive flat copy");
}

#[test]
fn installed_flat_framework_ignores_only_the_independent_model_root() {
    with_fresh_detached_install(|flat, _, _| {
        let release = PortableRelease::read(flat).unwrap();
        let bank = flat.join(ROOT);
        let missing = bank.join(stable_relative(paths().first().unwrap()).unwrap());
        fs::remove_file(&missing).unwrap();
        put(&bank, "models/user-custom.bin", b"no program contract");
        fast_program::verify_previous_critical_program_for_update(&release, flat, flat, true).unwrap();
        release.verify_installed_program_for_update(flat, flat, false).unwrap();
        assert!(fast_program::verify_previous_critical_program_for_update(&release, flat, flat.parent().unwrap(), true).is_err());
        assert!(fast_program::reject_candidate_data(flat).is_err());
        assert!(!crate::manifest::valid_program_path("model-assets/models/user-custom.bin"));
        assert!(!missing.exists());
        assert_eq!(fs::read(bank.join("models/user-custom.bin")).unwrap(), b"no program contract");
    });
}

#[test]
fn selected_framework_start_does_not_move_or_repopulate_legacy_models() {
    let fixture = Fixture::new();
    let models: Vec<_> = paths().iter().map(String::as_str).collect();
    let (base, previous) = fixture.package("old", "0.2.0", &models[..2], false, vec![]);
    let base = tree::canonical_root(&base).unwrap();
    let from = previous.build_id.as_deref().unwrap();
    let custom = vec![b'x'; STOCK.len()];
    put(&base, models[0], &custom);
    fast_program::verify_previous_critical_program(&previous, &base).unwrap();

    let (prepared, next) = fixture.package("next", "0.2.1", &models, true, vec![from.to_owned()]);
    let to = next.build_id.as_deref().unwrap();
    let slot = activation::slot_path(&base, activation::SHORT_STARTUP_PROTOCOL, to).unwrap();
    for leaf in next.program_files.iter().map(|file| file.path.as_str()).chain([RELEASE_MANIFEST]) {
        put(&slot, leaf, &fs::read(prepared.join(leaf)).unwrap());
    }
    let data = base.join("data");
    put(&data, "owner.txt", b"unchanged");
    // Startup is not a legacy model migration or a model repair entry.
    activation::write_active_release(&base, &activation::ActiveRelease {
        schema_version: activation::SHORT_STARTUP_PROTOCOL, installation_root: base.clone(),
        data_root: data.clone(), base_build_id: from.to_owned(), active_build_id: Some(to.to_owned()),
        previous_build_id: None, session_id: "c".repeat(64),
    }).unwrap();
    let exe = slot.join("yichen.exe");
    let context = activation::resolve_startup(&exe, None).unwrap();
    assert!(!context.forward_to_active);
    activation::recheck_startup(&exe, &context).unwrap();
    assert!(!base.join(ROOT).exists() && !slot.join(models[0]).exists());
    assert_eq!(fs::read(base.join(models[0])).unwrap(), custom);
    assert_eq!(fs::read(data.join("owner.txt")).unwrap(), b"unchanged");
}
