use std::io::Cursor;

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::managed::deps::LOCK_FILE;
use crate::manifest::{HELPER_PATH, RELEASE_MANIFEST, sha256_file};

use super::*;

const MEMBER: &str = "runtime/fixture/directory/program.bin";
const STOCK_ONE: &str = "runtime/model-assets/models/qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf";
const STOCK_TWO: &str = "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sensevoice-zh-int8/model.int8.onnx";
const BINARY: &[u8] = b"trusted fixture executable; never launched";
const CONTENT: &[u8] = b"same build fixture member";

struct Fixture {
    root: PathBuf,
    installation: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let workspace = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let root = workspace.join(format!(".repair-fixture-{}", &crate::new_session_id()[..16]));
        fs::create_dir(&root).unwrap();
        let installation = root.join("program");
        fs::create_dir(&installation).unwrap();
        Self { root, installation }
    }

    fn archive(&self, sequence: &str, version: &str) -> VerifiedProgramArchive {
        self.archive_with_extra(sequence, version, &[])
    }

    fn archive_with_extra(&self, sequence: &str, version: &str, extra: &[&str]) -> VerifiedProgramArchive {
        let root = self.root.join(format!("source-{sequence}"));
        fs::create_dir(&root).unwrap();
        for name in ["yichen.exe", HELPER_PATH, "runtime/beichen-sidecar/beichen-sidecar.exe",
            "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/file-worker/yichen-file-worker.exe",
            "runtime/postgresql/bin/postgres.exe", "maintenance.ps1", "check-deps.bat", "update-deps.bat",
            "update.bat", "repair.bat", "release-source-inputs.json", LOCK_FILE, MEMBER].into_iter().chain(extra.iter().copied()) {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, if name == MEMBER { CONTENT } else { BINARY }).unwrap();
        }
        tree::write_json(&root.join(RELEASE_MANIFEST), &json!({
            "schema_version": 1, "product": "\u{6613}\u{8fb0}", "version": version, "platform": "windows-x86_64",
            "executable": "yichen.exe", "data_directory": "data", "distribution": "portable-release",
            "package_profile": "internal", "release_channel": "internal", "release_role": "baseline",
            "temporary_auth_bypass_capable": false,
        })).unwrap();
        let release = PortableRelease::seal_with_startup_protocol(&root, "2026-11-08T00:00:00Z".into(),
            None, Vec::new(), activation::SHORT_STARTUP_PROTOCOL).unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut expanded = 0u64;
        for name in release.program_files.iter().map(|member| member.path.as_str()).chain([RELEASE_MANIFEST]) {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            let bytes = fs::read(root.join(name)).unwrap();
            zip.write_all(&bytes).unwrap();
            expanded += bytes.len() as u64;
        }
        let bytes = zip.finish().unwrap().into_inner();
        let path = self.root.join(format!("program-{sequence}.zip"));
        fs::write(&path, &bytes).unwrap();
        VerifiedProgramArchive::open(&path, bytes.len() as u64, expanded, &format!("{:x}", Sha256::digest(&bytes)),
            &sha256_file(&root.join(RELEASE_MANIFEST)).unwrap(), &sha256_file(&root.join(LOCK_FILE)).unwrap()).unwrap()
    }

    fn installed(&self) -> VerifiedProgramArchive {
        let mut archive = self.archive("installed", "0.1.4");
        archive.extract_into(&self.installation).unwrap();
        archive
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let workspace = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let root = tree::canonical_root(&self.root).unwrap();
        assert_eq!(root.parent(), Some(workspace.as_path()));
        assert!(root.file_name().unwrap().to_string_lossy().starts_with(".repair-fixture-"));
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn only_exact_uppercase_yes_approves() {
    for input in ["YES", " YES \r\n"] { assert!(confirmation_accepted(input)); }
    for input in ["", "\n", "yes", "Yes", "YES please"] { assert!(!confirmation_accepted(input)); }
}

#[test]
fn repairs_corrupt_main_binary_and_missing_nested_member_without_touching_other_files() {
    let fixture = Fixture::new();
    let mut archive = fixture.archive("installed", "0.2.1");
    let installation = &fixture.installation;
    archive.extract_into(installation).unwrap();
    let context = crate::managed::ManagedContext::open(installation).unwrap();
    let environment = context.directory("deps/env/g-existing").unwrap().join("pyvenv.cfg");
    fs::write(&environment, b"kept in the dependency manager store").unwrap();
    let held_environment = OpenOptions::new().read(true).share_mode(0).open(&environment).unwrap();
    let data = installation.join("data");
    let extra = installation.join("resource-data");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&extra).unwrap();
    fs::write(data.join("conversation.sqlite"), b"owner data").unwrap();
    fs::write(extra.join("owned.txt"), b"owner resource").unwrap();
    fs::write(installation.join("unknown.txt"), b"not in the package").unwrap();
    let untouched = installation.join("runtime/beichen-sidecar/beichen-sidecar.exe");
    let held = OpenOptions::new().read(true).share_mode(1).open(&untouched).unwrap();
    let before = winapi_util::file::information(&held).unwrap().file_index();
    drop(held);
    // Same-size corruption exercises deep SHA rather than size-only detection.
    fs::write(installation.join("yichen.exe"), vec![b'!'; BINARY.len()]).unwrap();
    fs::remove_file(installation.join(MEMBER)).unwrap();
    fs::remove_dir(installation.join("runtime/fixture/directory")).unwrap();
    let scope = Scope::open(installation).unwrap();
    assert!(run_with_archive(&scope, &mut archive, |_| Ok(true)).unwrap());
    drop(held_environment);
    assert_eq!(fs::read(&environment).unwrap(), b"kept in the dependency manager store");
    assert_eq!(fs::read(installation.join("yichen.exe")).unwrap(), BINARY);
    assert_eq!(fs::read(installation.join(MEMBER)).unwrap(), CONTENT);
    assert_eq!(fs::read(data.join("conversation.sqlite")).unwrap(), b"owner data");
    assert_eq!(fs::read(extra.join("owned.txt")).unwrap(), b"owner resource");
    assert_eq!(fs::read(installation.join("unknown.txt")).unwrap(), b"not in the package");
    assert!(!data.join("system").exists());
    assert_eq!(winapi_util::file::information(&File::open(untouched).unwrap()).unwrap().file_index(), before);
    require_resolved(installation).unwrap();
    assert!(run_with_archive(&scope, &mut archive, |_| panic!("a clean build must not prompt")).unwrap());
}

#[test]
fn delta_repair_reads_only_damaged_members_after_confirmation() {
    let fixture = Fixture::new();
    let archive = fixture.installed();
    let scope = Scope::open(&fixture.installation).unwrap();
    let damaged = fixture.installation.join(MEMBER);
    let other = fixture.installation.join("unknown.txt");
    fs::write(&damaged, vec![b'!'; CONTENT.len()]).unwrap();
    fs::write(&other, b"not in the release").unwrap();
    let release = archive.release();
    let size = archive.manifest_bytes().len() as u64;
    assert!(!run_with_source(&scope, release, size, Duration::ZERO, |_| Ok(false), ModelMaterial::SignedDelta, |_, _| {
        panic!("must not fetch before approval")
    }).unwrap());
    assert_ne!(fs::read(&damaged).unwrap(), CONTENT);
    let error = run_with_source(&scope, release, size, Duration::ZERO, |_| Ok(true), ModelMaterial::SignedDelta, |path, write| {
        assert_eq!(path, MEMBER);
        write(&vec![b'?'; CONTENT.len()])
    }).unwrap_err();
    assert!(error.starts_with("maintenance.repair.staged_member_integrity_failed"));
    assert_ne!(fs::read(&damaged).unwrap(), CONTENT);
    require_resolved(&fixture.installation).unwrap();

    let mut requested = Vec::new();
    assert!(run_with_source(&scope, release, size, Duration::ZERO, |_| Ok(true), ModelMaterial::SignedDelta, |path, write| {
        requested.push(path.to_owned());
        write(CONTENT)
    }).unwrap());
    assert_eq!(requested, [MEMBER]);
    assert_eq!(fs::read(damaged).unwrap(), CONTENT);
    assert_eq!(fs::read(other).unwrap(), b"not in the release");
    assert!(run_with_source(&scope, release, size, Duration::ZERO, |_| panic!("healthy"), ModelMaterial::SignedDelta, |_, _| {
        panic!("healthy build must not download")
    }).unwrap());
}

#[test]
fn model_repair_is_separate_and_only_selected_leaves_are_read_after_final_approval() {
    let fixture = Fixture::new();
    let mut archive = fixture.archive_with_extra("stock", "0.1.4", &[STOCK_ONE, STOCK_TWO]);
    archive.extract_into(&fixture.installation).unwrap();
    let scope = Scope::open(&fixture.installation).unwrap();
    let original = b"user-selected model contents";
    fs::write(scope.resource.join(STOCK_ONE), original).unwrap();
    fs::remove_file(scope.resource.join(STOCK_TWO)).unwrap();
    fs::write(scope.resource.join(MEMBER), b"different framework").unwrap();
    fs::write(scope.resource.join("local-component.json"), b"untracked content").unwrap();
    let release = archive.release();
    let size = archive.manifest_bytes().len() as u64;
    let material = ModelMaterial::Installer(archive.repairable_model_files());
    let requests = std::cell::RefCell::new(Vec::new());
    let mut prompts = Vec::new();
    assert!(run_with_source(&scope, release, size, Duration::ZERO, |prompt| {
        prompts.push(prompt.kind);
        match prompt.kind {
            RepairPromptKind::Framework => {
                assert!(requests.borrow().is_empty());
                assert!(prompt.detail.contains("manual edits"));
                Ok(true)
            }
            RepairPromptKind::CheckBuiltinModels => {
                assert_eq!(requests.borrow().as_slice(), [MEMBER]);
                assert_eq!(fs::read(scope.resource.join(MEMBER)).unwrap(), CONTENT);
                Ok(false)
            }
            _ => panic!("default skipped all further model processing"),
        }
    }, material, |path, write| {
        assert_eq!(path, MEMBER);
        requests.borrow_mut().push(path.to_owned());
        write(CONTENT)
    }).unwrap());
    assert_eq!(prompts, [RepairPromptKind::Framework, RepairPromptKind::CheckBuiltinModels]);
    assert_eq!(fs::read(scope.resource.join(STOCK_ONE)).unwrap(), original);
    assert!(!scope.resource.join(STOCK_TWO).exists());

    for final_approval in [false, true] {
        let mut approved = false;
        let mut seen = Vec::new();
        requests.borrow_mut().clear();
        assert!(run_with_source(&scope, release, size, Duration::ZERO, |prompt| {
            assert!(requests.borrow().is_empty());
            seen.push(prompt.kind);
            match prompt.kind {
                RepairPromptKind::CheckBuiltinModels => Ok(true),
                RepairPromptKind::RestoreBuiltinModel => Ok(prompt.detail.starts_with(STOCK_TWO)),
                RepairPromptKind::ApplyBuiltinModels => { approved = final_approval; Ok(final_approval) }
                _ => panic!("no changes to the already verified framework"),
            }
        }, material, |path, write| {
            assert!(final_approval);
            assert_eq!(path, STOCK_TWO);
            requests.borrow_mut().push(path.to_owned());
            write(BINARY)
        }).unwrap());
        assert_eq!(approved, final_approval);
        assert_eq!(seen, [RepairPromptKind::CheckBuiltinModels, RepairPromptKind::RestoreBuiltinModel,
            RepairPromptKind::RestoreBuiltinModel, RepairPromptKind::ApplyBuiltinModels]);
        assert_eq!(scope.resource.join(STOCK_TWO).exists(), final_approval);
        assert_eq!(fs::read(scope.resource.join(STOCK_ONE)).unwrap(), original);
    }
    assert_eq!(fs::read(scope.resource.join(STOCK_TWO)).unwrap(), BINARY);
    assert_eq!(fs::read(scope.resource.join("local-component.json")).unwrap(), b"untracked content");
    require_resolved(&scope.installation).unwrap();
    require_models_resolved(&scope.installation).unwrap();
}

#[test]
fn optional_model_repair_uses_the_signed_source_name_but_restores_only_the_bank() {
    builtin_models::tests::with_fresh_detached_install(|installed, archive, content| {
        let scope = Scope::open(installed).unwrap();
        let destination = |name| installed.join(builtin_models::ROOT).join(builtin_models::stable_relative(name).unwrap());
        let missing = destination(STOCK_ONE);
        let customized = destination(STOCK_TWO);
        fs::remove_file(&missing).unwrap();
        fs::write(&customized, b"keep user model").unwrap();
        let release = archive.release().clone();
        let models = archive.repairable_model_files().to_vec();
        let material = ModelMaterial::Installer(&models);
        let mut requests = Vec::new();
        run_model_check(&scope, &release, material, |prompt| Ok(match prompt.kind {
            RepairPromptKind::CheckBuiltinModels | RepairPromptKind::ApplyBuiltinModels => true,
            RepairPromptKind::RestoreBuiltinModel => prompt.detail.starts_with("model-assets/models/qwen"),
            _ => panic!("no framework repair requested"),
        }), |logical, output| {
            requests.push(logical.to_owned());
            archive.write_selected_member(logical, output)
        }).unwrap();
        assert_eq!(requests, [STOCK_ONE]);
        assert_eq!(fs::read(missing).unwrap(), content);
        assert_eq!(fs::read(customized).unwrap(), b"keep user model");
        assert!(!installed.join(STOCK_ONE).exists() && !installed.join(STOCK_TWO).exists());
    });
}

#[test]
fn refusal_and_cancellation_leave_program_and_data_unmodified() {
    let fixture = Fixture::new();
    let mut installed = fixture.installed();
    let mut wrong = fixture.archive("different", "0.1.5");
    let scope = Scope::open(&fixture.installation).unwrap();
    let executable = scope.resource.join("yichen.exe");
    fs::write(&executable, b"damaged").unwrap();
    assert_eq!(run_with_archive(&scope, &mut wrong, |_| panic!("wrong build")).unwrap_err(), EXACT_RELEASE_REQUIRED);
    let lease = NamedInstallationInstance::acquire(
        &format!("Global\\YiChen.Program.v1.{}", installation_digest(&scope.installation)),
        &format!("Global\\YiChen.Activate.v1.{}", installation_digest(&scope.installation)),
        false,
    ).unwrap();
    assert!(matches!(lease, NamedInstallationInstanceAcquire::Primary(_)));
    assert_eq!(run_with_archive(&scope, &mut installed, |_| panic!("live app")).unwrap_err(),
        "maintenance.repair.close_yichen_first");
    drop(lease);
    assert!(!run_with_archive(&scope, &mut installed, |_| Ok(false)).unwrap());
    assert_eq!(fs::read(&executable).unwrap(), b"damaged");
    assert!(!scope.data.exists());
    require_resolved(&scope.installation).unwrap();
    fs::remove_file(scope.installation.join(RELEASE_MANIFEST)).unwrap();
    assert!(run_with_archive(&scope, &mut installed, |_| panic!("unbound build"))
        .unwrap_err().starts_with(EXACT_RELEASE_REQUIRED));
}

#[test]
fn selected_slot_missing_manifest_is_repairable_from_bound_same_build() {
    let fixture = Fixture::new();
    let mut base = fixture.archive("base", "0.1.3");
    base.extract_into(&fixture.installation).unwrap();
    let mut active = fixture.archive("active", "0.1.4");
    let build = active.release().build_id.clone().unwrap();
    let slot = activation::slot_path(&fixture.installation, activation::SHORT_STARTUP_PROTOCOL, &build).unwrap();
    fs::create_dir_all(&slot).unwrap();
    active.extract_into(&slot).unwrap();
    let data = fixture.root.join("external-data");
    fs::create_dir(&data).unwrap();
    let value = ActiveRelease { schema_version: activation::SHORT_STARTUP_PROTOCOL,
        installation_root: fixture.installation.clone(), data_root: data.clone(),
        base_build_id: base.release().build_id.clone().unwrap(), active_build_id: Some(build), previous_build_id: None,
        session_id: "a".repeat(64) };
    activation::write_active_release(&fixture.installation, &value).unwrap();
    fs::remove_file(slot.join(RELEASE_MANIFEST)).unwrap();
    let scope = Scope::open(&fixture.installation).unwrap();
    assert_eq!(scope.resource, slot);
    assert!(run_with_archive(&scope, &mut active, |_| Ok(true)).unwrap());
    assert_eq!(fs::read(slot.join(RELEASE_MANIFEST)).unwrap(), active.manifest_bytes());
    assert_eq!(fs::read(fixture.installation.join(RELEASE_MANIFEST)).unwrap(), base.manifest_bytes());
    assert_eq!(activation::read_active_release(&fixture.installation).unwrap(), Some(value));
    assert!(fs::read_dir(data).unwrap().next().is_none());
}

#[test]
fn interrupted_repair_blocks_startup_until_original_member_is_rolled_back() {
    let fixture = Fixture::new();
    let mut archive = fixture.installed();
    let scope = Scope::open(&fixture.installation).unwrap();
    let file = scope.resource.join(MEMBER);
    fs::write(&file, b"original bytes, still damaged").unwrap();
    {
        let _cold = ColdRepair::acquire(&scope).unwrap();
        let release = archive.release().clone();
        let inventory = files::expected_files(&release, archive.manifest_bytes().len() as u64).unwrap();
        let mut target = files::Target::open(&scope).unwrap();
        let changes = target.scan(&inventory).unwrap();
        let (work, plan) = files::Work::stage(&scope, RepairScope::Framework, &target, &release, &inventory, changes,
            |path, write| archive.write_selected_member(path, write)).unwrap();
        assert_eq!(work.apply(&plan, &mut target, &inventory, |_| Err("synthetic.interruption".into())).unwrap_err(),
            "synthetic.interruption");
        assert!(!file.exists());
    }
    assert!(activation::resolve_startup(&scope.resource.join("yichen.exe"), None).unwrap_err()
        .starts_with("maintenance.repair.pending_"));
    let mut prompts = 0;
    assert!(run_with_archive(&scope, &mut archive, |_| {
        prompts += 1;
        if prompts == 2 {
            assert_eq!(fs::read(&file).unwrap(), b"original bytes, still damaged");
            require_resolved(&scope.installation).unwrap();
        }
        Ok(true)
    }).unwrap());
    assert_eq!(prompts, 2);
    assert_eq!(fs::read(file).unwrap(), CONTENT);
}

#[test]
fn hard_link_into_data_is_not_an_admitted_program_file() {
    let fixture = Fixture::new();
    let mut archive = fixture.installed();
    let scope = Scope::open(&fixture.installation).unwrap();
    let file = scope.resource.join(MEMBER);
    let owner = scope.data.join("owner.bin");
    fs::create_dir(&scope.data).unwrap();
    fs::write(&owner, b"owner bytes").unwrap();
    fs::remove_file(&file).unwrap();
    fs::hard_link(&owner, &file).unwrap();
    assert!(run_with_archive(&scope, &mut archive, |_| panic!("unsafe file must not be staged")).is_err());
    assert_eq!(fs::read(owner).unwrap(), b"owner bytes");
    assert_eq!(fs::read(file).unwrap(), b"owner bytes");
    require_resolved(&scope.installation).unwrap();
}

#[test]
fn damaged_program_member_with_an_unknown_stream_is_preserved() {
    let fixture = Fixture::new();
    let mut archive = fixture.installed();
    let scope = Scope::open(&fixture.installation).unwrap();
    let file = scope.resource.join(MEMBER);
    let stream = scope.resource.join(format!("{MEMBER}:user-stream"));
    fs::write(&file, b"damaged default stream").unwrap();
    fs::write(&stream, b"not a release member").unwrap();
    let error = run_with_archive(&scope, &mut archive, |_| panic!("unsafe metadata must not be staged")).unwrap_err();
    assert!(error.starts_with("maintenance.repair.program_file_metadata_unproved"));
    assert_eq!(fs::read(file).unwrap(), b"damaged default stream");
    assert_eq!(fs::read(stream).unwrap(), b"not a release member");
    require_resolved(&scope.installation).unwrap();
}
