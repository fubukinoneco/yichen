use super::*;
use crate::managed::download::{Download, GithubWheelAsset};

const RELEASE_LOCK: &[u8] = include_bytes!("../../../../../assets/maintenance/dependencies.json");

fn admitted_lock(expanded_size_bytes: u64) -> DependencyLock {
    let mut lock: DependencyLock = serde_json::from_slice(RELEASE_LOCK).unwrap();
    let gpu = lock.families.iter_mut().find(|family| family.family == "shared-gpu").unwrap();
    gpu.admission = "admitted".into();
    gpu.blockers.clear();
    gpu.python = Some(PythonLock { archive: Download { name: "python.zip".into(), url: "https://www.python.org/fixture.zip".into(),
        size_bytes: 64, sha256: "a".repeat(64) }, executable: "python.exe".into(), expanded_size_bytes, license: "synthetic".into() });
    gpu.wheels = [("torch", "b"), ("torchaudio", "c")].into_iter().map(|(name, digest)| WheelLock {
        distribution: name.into(), version: "2.10.0+cu128".into(), license: "synthetic".into(),
        artifact: DependencyArtifact::Vendor(Download { name: format!("{name}.whl"), url: format!("https://download.pytorch.org/{name}.whl"),
            size_bytes: 64, sha256: digest.repeat(64) }) }).collect();
    gpu.installed_size_bytes = Some(128);
    lock
}

fn no_download(_: &[DependencyArtifact]) -> MaintenanceResult<Vec<PathBuf>> { panic!("unexpected dependency download") }
fn complete(_: &EnvironmentSnapshot, _: &Path) -> MaintenanceResult<bool> { Ok(true) }

pub(crate) struct Fixture { root: PathBuf, pub context: ManagedContext }
impl Fixture {
    pub fn new() -> Self { Self::with_lock(RELEASE_LOCK) }

    fn admitted(expanded_size_bytes: u64) -> Self {
        Self::with_lock(&serde_json::to_vec(&admitted_lock(expanded_size_bytes)).unwrap())
    }

    fn with_lock(lock_bytes: &[u8]) -> Self {
        let root = std::env::temp_dir().join(format!("yc-managed-fixture-{}", crate::new_session_id()));
        fs::create_dir(&root).unwrap();
        let program = root.join("program with spaces");
        fs::create_dir(&program).unwrap();
        for name in ["yichen.exe", crate::manifest::HELPER_PATH, "runtime/beichen-sidecar/beichen-sidecar.exe",
            "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/file-worker/yichen-file-worker.exe",
            "runtime/postgresql/bin/postgres.exe"] {
            let path = program.join(name); fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"synthetic only, not executable").unwrap();
        }
        fs::write(program.join(LOCK_FILE), lock_bytes).unwrap();
        tree::write_json(&program.join(crate::manifest::RELEASE_MANIFEST), &serde_json::json!({
            "schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.1","platform":"windows-x86_64","executable":"yichen.exe",
            "data_directory":"data","distribution":"portable-test-candidate","package_profile":"test","model_assets":"not-staged",
            "temporary_auth_bypass_capable":false,"runtime_directories":["runtime/file-worker","runtime/beichen-sidecar",
                "runtime/llm-workbench-sidecar","runtime/ocr-runtime","runtime/postgresql"]})).unwrap();
        PortableRelease::seal(&program, "2026-11-05T00:00:00Z".into(), None).unwrap();
        let context = ManagedContext::open(&program.canonicalize().unwrap()).unwrap();
        Self { root, context }
    }
    fn environment(&self, id: &str) -> EnvironmentSnapshot {
        self.family_environment(id, SOVITS_FAMILY)
    }

    fn family_environment(&self, id: &str, name: &str) -> EnvironmentSnapshot {
        let root = self.context.directory(&format!("deps/env/{id}")).unwrap();
        fs::create_dir(root.join("Scripts")).unwrap();
        fs::create_dir_all(root.join("Lib/site-packages")).unwrap();
        fs::write(root.join("Scripts/python.exe"), b"fake python; must not run").unwrap();
        let (lock, lock_sha256) = lock(&self.context).unwrap();
        let family = lock.families.into_iter().find(|family| family.family == name).unwrap();
        let snapshot = EnvironmentSnapshot { env_id: id.into(), family: name.into(), lock_sha256,
            python_executable: root.join("Scripts/python.exe"), site_packages: root.join("Lib/site-packages"),
            python_sha256: sha256_file(&root.join("Scripts/python.exe")).unwrap(), supported_program: family.supported_program,
            packages: family.wheels.into_iter().map(|w| PackageVersion { distribution: w.distribution, version: w.version }).collect() };
        tree::write_json(&root.join("ready.json"), &snapshot).unwrap();
        snapshot
    }

    fn python_base(&self) -> PathBuf {
        let base = self.context.directory("deps/py/p-existing").unwrap().join("python.exe");
        fs::write(&base, b"fake Python base; must not run").unwrap();
        let archive_sha256 = "a".repeat(64);
        let index = self.context.directory("deps/py/index").unwrap().join(format!("{archive_sha256}.json"));
        tree::write_json(&index, &PythonReceipt { root_name: "p-existing".into(), archive_sha256,
            python_sha256: sha256_file(&base).unwrap() }).unwrap();
        base
    }
    fn activate_program_release(&self, change_lock: bool) -> ManagedContext {
        let candidate=self.root.join("next-program");
        fs::create_dir(&candidate).unwrap();
        let original=PortableRelease::read(&self.context.resource_root).unwrap();
        for entry in &original.program_files {
            let target=candidate.join(&entry.path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::copy(self.context.resource_root.join(&entry.path),target).unwrap();
        }
        let mut manifest:serde_json::Value=serde_json::from_slice(&fs::read(self.context.resource_root.join(crate::manifest::RELEASE_MANIFEST)).unwrap()).unwrap();
        manifest["schema_version"]=serde_json::json!(1);
        manifest["version"]=serde_json::json!("0.1.2");
        for field in ["build_id","built_at_utc","source_revision","maintenance","activation","program_files"] {
            manifest.as_object_mut().unwrap().remove(field);
        }
        tree::write_json(&candidate.join(crate::manifest::RELEASE_MANIFEST),&manifest).unwrap();
        if change_lock {
            let mut next:DependencyLock=read_json(&candidate.join(LOCK_FILE),2*1024*1024).unwrap();
            next.families[0].blockers.push("synthetic_next_release_lock_identity".into());
            tree::write_json(&candidate.join(LOCK_FILE),&next).unwrap();
        }
        let next=PortableRelease::seal(&candidate,"2026-11-05T01:00:00Z".into(),None).unwrap();
        let releases=self.context.installation_root.join("releases");
        fs::create_dir(&releases).unwrap();
        let next_id=next.build_id.unwrap();
        fs::rename(&candidate,releases.join(&next_id)).unwrap();
        fs::create_dir(&self.context.data_root).unwrap();
        crate::activation::write_active_release(&self.context.installation_root,&crate::activation::ActiveRelease {
            schema_version:1,installation_root:self.context.installation_root.clone(),data_root:self.context.data_root.clone(),
            base_build_id:self.context.build_id.clone(),active_build_id:Some(next_id),previous_build_id:None,session_id:crate::new_session_id() }).unwrap();
        ManagedContext::open(&self.context.installation_root).unwrap()
    }
}
impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }

#[test]
fn cache_read_is_side_effect_free_and_first_check_is_explicit() {
    let fixture = Fixture::new();
    for _ in 0..2 {
        let view = read_cache(&fixture.context).unwrap();
        assert!(view.last_success.is_none()); assert!(view.last_error.is_none()); assert!(view.stale);
        assert!(!fixture.context.state_root.exists());
    }
    let checked = check_all_and_cache(&fixture.context).unwrap();
    assert_eq!(checked.last_error.unwrap().code, "maintenance.dependencies.catalog_not_sealed");
    assert!(fixture.context.state_root.join(CACHE_FILE).is_file());
}

#[test]
fn check_failure_preserves_previous_success_and_does_not_auto_retry() {
    let fixture = Fixture::new();
    fixture.context.initialize().unwrap();
    let report: DependencyReport = serde_json::from_value(serde_json::json!({"schema_version":1,"profile":"cpu",
        "core_ready":true,"selected_profile_ready":true,"offline_core_closure":false,"offline_core_gaps":[],"blockers":[],
        "artifacts":[],"files_hashed":0,"bytes_hashed":0,"automatic_download":false,"automatic_install":false,"offline_import_supported":false,"inference_tested":false})).unwrap();
    tree::write_json(&fixture.context.state_root.join(CACHE_FILE), &CacheRecord { schema_version:1,
        last_success: Some(CacheSuccess { checked_at_ms:12, build_id:"b".repeat(64),catalog_sha256:"c".repeat(64),profile:DependencyProfile::Cpu,
            scope:"all".into(),report,managed:vec![] }), last_error:None }).unwrap();
    let failure = check_all_and_cache(&fixture.context).unwrap();
    assert_eq!(failure.last_success.unwrap().checked_at_ms, 12);
    assert!(failure.last_error.is_some());
    let before = fs::read(fixture.context.state_root.join(CACHE_FILE)).unwrap();
    read_cache(&fixture.context).unwrap();
    assert_eq!(before, fs::read(fixture.context.state_root.join(CACHE_FILE)).unwrap());
}

#[test]
fn managed_owner_is_bound_to_one_installation_and_base_build() {
    let fixture = Fixture::new();
    fixture.context.initialize().unwrap();
    let other = Fixture::new();
    assert_ne!(fixture.context.state_root, other.context.state_root);
    let owner_path = fixture.context.state_root.join("owner.json");
    let mut owner: serde_json::Value = read_json(&owner_path, 16384).unwrap();
    owner["installation_root"] = serde_json::to_value(&other.context.installation_root).unwrap();
    fs::write(&owner_path, serde_json::to_vec(&owner).unwrap()).unwrap();
    assert!(ManagedContext::open(&fixture.context.installation_root).is_err());
}

#[test]
fn incomplete_release_lock_cannot_download_or_create_an_environment() {
    let fixture = Fixture::new();
    assert_eq!(prepare(&fixture.context, "shared-gpu").unwrap_err(), "maintenance.dependencies.release_lock_not_admitted");
    assert!(!fixture.context.state_root.exists());
    let active = fixture.environment("g-existing");
    tree::write_json(&fixture.context.state_root.join("deps/shared-gpu.json"),
        &FamilyState { schema_version: 1, active: Some(active), pending: None }).unwrap();
    assert_eq!(prepare_with_download(&fixture.context, "shared-gpu", no_download, complete).unwrap_err(),
        "maintenance.dependencies.release_lock_not_admitted");
    assert!(startup_snapshot(&fixture.context).unwrap().gpu.is_none());
    let (mut lock, _) = lock(&fixture.context).unwrap();
    assert!(lock.validate().is_ok());
    lock.families[1].admission = "admitted".into();
    assert!(lock.validate().is_err());
}

#[test]
fn wheel_lock_rejects_case_insensitive_filename_collisions() {
    let mut lock = admitted_lock(128);
    assert!(lock.validate().is_ok());
    let gpu = lock.families.iter_mut().find(|family| family.family == "shared-gpu").unwrap();
    let mut duplicate = gpu.wheels[0].clone();
    duplicate.distribution = "fixture-package".into();
    let DependencyArtifact::Vendor(artifact) = &mut duplicate.artifact else { panic!("vendor fixture") };
    artifact.name = "TORCH.whl".into();
    gpu.wheels.push(duplicate);
    assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.wheel_lock_invalid");
}

fn publisher_wheel() -> WheelLock {
    WheelLock { distribution: "jieba-fast".into(), version: "0.53".into(), license: "fixture_only".into(),
        artifact: DependencyArtifact::Github(GithubWheelAsset { name: "jieba_fast-0.53-cp310-cp310-win_amd64.whl".into(),
            github_asset_id: 123, size_bytes: 64, sha256: "d".repeat(64) }) }
}

#[test]
fn private_release_wheel_is_bound_to_exact_distribution_version_and_unique_id() {
    let mut lock = admitted_lock(128);
    lock.families[1].wheels.push(publisher_wheel());
    let round_trip: DependencyLock = serde_json::from_slice(&serde_json::to_vec(&lock).unwrap()).unwrap();
    assert!(round_trip.validate().is_ok());
    let mut mismatched = publisher_wheel();
    mismatched.version = "0.54".into();
    lock.families[1].wheels[2] = mismatched;
    assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.wheel_lock_invalid");

    lock.families[1].wheels[2] = publisher_wheel();
    let mut duplicate_id = publisher_wheel();
    duplicate_id.distribution = "jieba".into();
    duplicate_id.version = "0.42.1".into();
    let DependencyArtifact::Github(artifact) = &mut duplicate_id.artifact else { panic!("publisher fixture") };
    artifact.name = "jieba-0.42.1-py3-none-any.whl".into();
    lock.families[1].wheels.push(duplicate_id);
    assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.wheel_lock_invalid");
}

#[test]
fn missing_sealed_release_config_cannot_download_or_promote_publisher_wheels() {
    let mut lock = admitted_lock(128);
    lock.families[1].wheels.push(publisher_wheel());
    let fixture = Fixture::with_lock(&serde_json::to_vec(&lock).unwrap());
    assert_eq!(prepare(&fixture.context, SOVITS_FAMILY).unwrap_err(), "maintenance.managed.control_not_sealed");
    for relative in ["deps/env", "deps/work", "deps/shared-gpu.json"] {
        assert!(!fixture.context.state_root.join(relative).exists());
    }
}

#[test]
fn locked_torch_and_audio_must_match_the_same_build() {
    let mut lock = admitted_lock(128);
    for version in ["2.10.0+cpu", "2.10.0+cu130", "2.10.0"] {
        lock.families[1].wheels[1].version = version.into();
        assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.consumer_lock_not_admitted");
    }
    lock.families[1].wheels.pop();
    assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.consumer_lock_not_admitted");
    assert_eq!(update_family("cpu").unwrap(), SOVITS_FAMILY);
    assert_eq!(update_family(SOVITS_FAMILY).unwrap(), SOVITS_FAMILY);
    assert!(update_family("unreviewed").is_err());
}

#[test]
fn python_installation_disables_all_pip_config_and_ambient_python_paths() {
    let command=clean_python(Path::new("C:/synthetic/python.exe"));
    let environment=command.get_envs().collect::<std::collections::BTreeMap<_,_>>();
    assert_eq!(environment.get(std::ffi::OsStr::new("PIP_CONFIG_FILE")).unwrap().unwrap(), "nul");
    for key in ["PYTHONPATH","PYTHONHOME","VIRTUAL_ENV","CONDA_PREFIX","PIP_INDEX_URL","PIP_EXTRA_INDEX_URL"] {
        assert_eq!(environment[std::ffi::OsStr::new(key)],None);
    }
}

#[test]
fn dependency_lease_rejects_concurrent_preparation() {
    let fixture = Fixture::new();
    let first = Lease::acquire(&fixture.context, "dependencies.lock").unwrap();
    assert!(Lease::acquire(&fixture.context, "dependencies.lock").is_err());
    drop(first);
    assert!(Lease::acquire(&fixture.context, "dependencies.lock").is_ok());
}

#[test]
fn prepared_environment_activates_only_at_next_start_and_snapshot_is_immutable() {
    let fixture = Fixture::admitted(128);
    let before = startup_snapshot(&fixture.context).unwrap();
    assert!(before.gpu.is_none());
    let first = fixture.environment("g-first");
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version:1,active:None,pending:Some(first.clone()) }).unwrap();
    read_cache(&fixture.context).unwrap();
    assert!(state(&fixture.context, "shared-gpu").unwrap().active.is_none());
    let running = startup_snapshot(&fixture.context).unwrap();
    assert_eq!(running.gpu.as_ref().unwrap().env_id, "g-first");
    let second = fixture.environment("g-next");
    tree::atomic_write_json(&path, &FamilyState { schema_version:1,active:Some(first),pending:Some(second) }).unwrap();
    assert_eq!(running.gpu.as_ref().unwrap().env_id, "g-first");
    assert_eq!(startup_snapshot(&fixture.context).unwrap().gpu.unwrap().env_id, "g-next");
    assert!(fixture.context.state_root.join("deps/env/g-first/Scripts/python.exe").exists());
}

#[test]
fn incompatible_pending_retains_old_environment_without_activation() {
    let fixture = Fixture::admitted(128);
    let first = fixture.environment("g-first");
    let mut second = fixture.environment("g-next");
    second.supported_program = ">=1.0.0".into();
    tree::atomic_write_json(&fixture.context.state_root.join("deps/env/g-next/ready.json"), &second).unwrap();
    tree::write_json(&fixture.context.state_root.join("deps/shared-gpu.json"), &FamilyState { schema_version:1,active:Some(first),pending:Some(second) }).unwrap();
    assert_eq!(startup_snapshot(&fixture.context).unwrap().gpu.unwrap().env_id, "g-first");
    assert!(state(&fixture.context, "shared-gpu").unwrap().pending.is_some());
    assert!(statuses(&fixture.context).unwrap().iter().any(|s| s.state == "incompatible"));
}

#[test]
fn startup_during_preparation_uses_old_active_snapshot_without_waiting() {
    let fixture=Fixture::admitted(128);
    let active=fixture.environment("g-active");
    let pending=fixture.environment("g-pending");
    tree::write_json(&fixture.context.state_root.join("deps/shared-gpu.json"),&FamilyState {
        schema_version:1,active:Some(active),pending:Some(pending) }).unwrap();
    let _preparing=Lease::acquire(&fixture.context,"dependencies.lock").unwrap();
    assert_eq!(startup_snapshot(&fixture.context).unwrap().gpu.unwrap().env_id,"g-active");
    assert!(state(&fixture.context,"shared-gpu").unwrap().pending.is_some());
}

#[test]
fn cross_program_same_lock_reuses_the_existing_active_environment() {
    let fixture=Fixture::admitted(128);
    let active=fixture.environment("g-original");
    let record=fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&record,&FamilyState {schema_version:1,active:Some(active),pending:None}).unwrap();
    let before=fs::read(&record).unwrap();
    let old_snapshot=startup_snapshot(&fixture.context).unwrap();
    let next=fixture.activate_program_release(false);
    assert_ne!(next.build_id,fixture.context.build_id);
    assert_eq!(lock(&next).unwrap().1,lock(&fixture.context).unwrap().1);
    let snapshot=startup_snapshot(&next).unwrap();
    assert_eq!(snapshot.gpu.unwrap().env_id,"g-original");
    assert_eq!(old_snapshot.gpu.unwrap().env_id,"g-original");
    assert_eq!(fs::read(record).unwrap(),before);
    assert!(statuses(&next).unwrap().iter().any(|s| s.family=="shared-gpu" && s.state=="prepared_not_inference_verified"));
}

#[test]
fn cross_program_changed_lock_rejects_both_snapshots_but_preserves_all_old_files() {
    let fixture=Fixture::admitted(128);
    let active=fixture.environment("g-original");
    let pending=fixture.environment("g-pending");
    let record=fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&record,&FamilyState {schema_version:1,active:Some(active.clone()),pending:Some(pending.clone())}).unwrap();
    let before=fs::read(&record).unwrap();
    let next=fixture.activate_program_release(true);
    assert_ne!(lock(&next).unwrap().1,lock(&fixture.context).unwrap().1);
    let snapshot=startup_snapshot(&next).unwrap();
    assert!(snapshot.gpu.is_none() && snapshot.cpu.is_none());
    assert_eq!(fs::read(record).unwrap(),before);
    assert!(active.python_executable.is_file() && pending.python_executable.is_file());
    let status=statuses(&next).unwrap().into_iter().find(|s| s.family=="shared-gpu").unwrap();
    assert_eq!(status.state,"incompatible");
    assert_eq!(status.active_env_id.as_deref(),Some("g-original"));
    assert_eq!(status.pending_env_id.as_deref(),Some("g-pending"));
}

#[test]
fn shared_environment_is_the_only_selected_binding_and_keeps_old_cpu_receipt() {
    let mut lock = admitted_lock(128);
    lock.families[0] = lock.families[1].clone();
    lock.families[0].family = "cpu".into();
    for wheel in &mut lock.families[0].wheels { wheel.version = "2.10.0+cpu".into(); }
    let fixture = Fixture::with_lock(&serde_json::to_vec(&lock).unwrap());
    let cpu = fixture.family_environment("c-old", "cpu");
    let cpu_path = fixture.context.state_root.join("deps/cpu.json");
    tree::write_json(&cpu_path, &FamilyState { schema_version: 1, active: Some(cpu.clone()), pending: None }).unwrap();
    let previous = fs::read(&cpu_path).unwrap();
    let old = startup_snapshot(&fixture.context).unwrap();
    assert_eq!(old.cpu.unwrap().env_id, "c-old");
    assert!(old.gpu.is_none());

    let shared = fixture.environment("g-new");
    tree::write_json(&fixture.context.state_root.join("deps/shared-gpu.json"),
        &FamilyState { schema_version: 1, active: None, pending: Some(shared) }).unwrap();
    let next = startup_snapshot(&fixture.context).unwrap();
    assert!(next.cpu.is_none());
    assert_eq!(next.gpu.unwrap().env_id, "g-new");
    assert_eq!(fs::read(&cpu_path).unwrap(), previous);
    assert!(cpu.python_executable.is_file());
}

#[test]
fn prepare_reuses_compatible_snapshots_before_installation_budget() {
    // Even the size calculation for a new install overflows; reuse needs no install budget.
    let fixture = Fixture::admitted(u64::MAX);
    let root = &fixture.context.state_root;
    let base = fixture.python_base();
    let active = fixture.environment("g-active");
    let mut pending = fixture.environment("g-pending");
    let path = root.join("deps/shared-gpu.json");
    let attempt = || prepare_with_download(&fixture.context, "cpu", no_download, |_, executable| {
        assert_eq!(executable, base);
        Ok(true)
    });
    for (candidate, expected) in [(None, "g-active"), (Some(pending.clone()), "g-pending")] {
        tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: candidate }).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(attempt().unwrap().env_id, expected);
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    let lease = Lease::acquire(&fixture.context, "dependencies.lock").unwrap();
    assert_eq!(attempt().unwrap_err(), "maintenance.managed.operation_busy");
    drop(lease);

    pending.supported_program = ">=1.0.0".into();
    tree::write_json(&root.join("deps/env/g-pending/ready.json"), &pending).unwrap();
    tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active), pending: Some(pending) }).unwrap();
    assert_eq!(attempt().unwrap().env_id, "g-active");
    for new_path in ["cache", "deps/work"] { assert!(!root.join(new_path).exists()); }
    assert_eq!(fs::read_dir(root.join("deps/env")).unwrap().count(), 2);
}

#[test]
fn prepare_rejects_a_corrupt_ready_environment_without_downloading() {
    let fixture = Fixture::admitted(u64::MAX);
    let root = &fixture.context.state_root;
    let snapshot = fixture.environment("g-pending");
    let path = root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version: 1, active: None, pending: Some(snapshot.clone()) }).unwrap();
    let before = fs::read(&path).unwrap();
    let receipt = root.join("deps/env/g-pending/ready.json");
    let attempt = || prepare_with_download(&fixture.context, "shared-gpu", no_download, complete);
    let mut wrong_receipt = snapshot.clone();
    wrong_receipt.python_sha256 = "c".repeat(64);
    tree::write_json(&receipt, &wrong_receipt).unwrap();
    assert_eq!(attempt().unwrap_err(), "maintenance.dependencies.receipt_mismatch");

    tree::write_json(&receipt, &snapshot).unwrap();
    fs::write(&snapshot.python_executable, b"modified interpreter").unwrap();
    assert_eq!(attempt().unwrap_err(), "maintenance.dependencies.python_integrity_failed");
    assert_eq!(fs::read(&path).unwrap(), before);
    for new_path in ["cache", "deps/py", "deps/work"] { assert!(!root.join(new_path).exists()); }
}

#[test]
fn preparation_download_plan_uses_indexed_base_without_cached_archive() {
    let fixture = Fixture::admitted(128);
    let context = &fixture.context;
    let verify_plan = |expected: &[&str]| {
        let result = prepare_with_download(context, "shared-gpu", |items| {
            assert_eq!(items.iter().map(DependencyArtifact::name).collect::<Vec<_>>(), expected);
            Err("synthetic_stop_before_installation".into())
        }, complete);
        assert_eq!(result.unwrap_err(), "synthetic_stop_before_installation");
    };
    verify_plan(&["python.zip", "torch.whl", "torchaudio.whl"]);

    let base = context.directory("deps/py/p-existing").unwrap().join("python.exe");
    fs::write(&base, b"fake python; must not run").unwrap();
    let archive_sha256 = "a".repeat(64);
    let index = context.directory("deps/py/index").unwrap().join(format!("{archive_sha256}.json"));
    let mut receipt = PythonReceipt { root_name: "p-existing".into(), archive_sha256, python_sha256: sha256_file(&base).unwrap() };
    tree::write_json(&index, &receipt).unwrap();
    verify_plan(&["torch.whl", "torchaudio.whl"]);

    fs::write(&base, b"modified interpreter").unwrap();
    let attempt = || prepare_with_download(context, "shared-gpu", no_download, complete);
    assert_eq!(attempt().unwrap_err(), "maintenance.dependencies.python_integrity_failed");
    receipt.archive_sha256 = "c".repeat(64);
    tree::write_json(&index, &receipt).unwrap();
    assert_eq!(attempt().unwrap_err(), "maintenance.dependencies.python_binding_mismatch");
    for new_path in ["cache", "deps/env", "deps/work", "deps/shared-gpu.json"] { assert!(!context.state_root.join(new_path).exists()); }
}

#[test]
fn missing_packages_request_repair_without_mutating_active_or_pending_records() {
    let fixture = Fixture::admitted(128);
    let base = fixture.python_base();
    let active = fixture.environment("g-active");
    let pending = fixture.environment("g-pending");
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: Some(pending.clone()) }).unwrap();
    let before = fs::read(&path).unwrap();
    let result = prepare_with_download(&fixture.context, SOVITS_FAMILY, |items| {
        assert_eq!(items.iter().map(DependencyArtifact::name).collect::<Vec<_>>(), ["torch.whl", "torchaudio.whl"]);
        Err("synthetic_repair_download_failed".into())
    }, |selected, executable| {
        assert_eq!(selected.env_id, pending.env_id);
        assert_eq!(executable, base);
        Ok(false)
    });
    assert_eq!(result.unwrap_err(), "synthetic_repair_download_failed");
    let unknown = prepare_with_download(&fixture.context, SOVITS_FAMILY, no_download,
        |_, _| Err("maintenance.dependencies.probe_timeout".into()));
    assert_eq!(unknown.unwrap_err(), "maintenance.dependencies.probe_timeout");
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(active.python_executable.is_file() && pending.python_executable.is_file());
}

#[test]
fn missing_package_directory_is_repairable_without_executing_its_interpreter() {
    let fixture = Fixture::admitted(128);
    let _base = fixture.python_base();
    let active = fixture.environment("g-active");
    fs::remove_dir(&active.site_packages).unwrap();
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: None }).unwrap();
    let before = fs::read(&path).unwrap();
    let result = prepare_with_download(&fixture.context, SOVITS_FAMILY, |items| {
        assert_eq!(items.len(), 2);
        Err("synthetic_repair_download_failed".into())
    }, |_, _| panic!("do not start a removed package directory"));
    assert_eq!(result.unwrap_err(), "synthetic_repair_download_failed");
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(active.python_executable.is_file() && !active.site_packages.exists());
}

#[test]
fn failed_download_never_promotes_partial_and_verified_bytes_are_reused() {
    let fixture = Fixture::new();
    let bytes = b"verified tiny wheel";
    let item = Download { name:"fixture.whl".into(),url:"https://files.pythonhosted.org/fixture.whl".into(),
        size_bytes:bytes.len() as u64,sha256:format!("{:x}",Sha256::digest(bytes)) };
    assert_eq!(download::save_response(&fixture.context, &item, &b"bad"[..]).unwrap_err(), "maintenance.download.interrupted");
    assert_eq!(download::save_response(&fixture.context, &item, vec![0u8; bytes.len()].as_slice()).unwrap_err(),
        "maintenance.download.integrity_failed");
    assert_eq!(download::save_response(&fixture.context, &item, vec![0u8; bytes.len() + 1].as_slice()).unwrap_err(),
        "maintenance.download.size_mismatch");
    assert!(download::verified_cache(&fixture.context, &item).unwrap().is_none());
    let saved = download::save_response(&fixture.context, &item, &bytes[..]).unwrap();
    assert_eq!(download::verified_cache(&fixture.context, &item).unwrap().unwrap(), saved);
    assert_eq!(fs::read(saved).unwrap(), bytes);
}

fn locked_python_tar() -> PythonLock {
    PythonLock { archive: Download { name: PYTHON_TAR_NAME.into(), size_bytes: PYTHON_TAR_SIZE, sha256: PYTHON_TAR_SHA256.into(),
        url: "https://github.com/astral-sh/python-build-standalone/releases/download/20241219/cpython-3.10.16%2B20241219-x86_64-pc-windows-msvc-shared-install_only.tar.gz".into() },
        executable: PYTHON_TAR_EXECUTABLE.into(), expanded_size_bytes: PYTHON_TAR_EXPANDED, license: "fixture_only".into() }
}

#[test]
fn python_base_admits_only_the_reviewed_tar_identity_without_changing_zip() {
    let mut lock = admitted_lock(128);
    assert!(lock.validate().is_ok());
    lock.families[1].python = Some(locked_python_tar());
    assert!(lock.validate().is_ok());
    for mutate in [
        |value: &mut PythonLock| value.archive.url = "https://www.python.org/unsupported.tar.gz".into(),
        |value: &mut PythonLock| value.archive.sha256 = "c".repeat(64),
        |value: &mut PythonLock| value.archive.size_bytes += 1,
        |value: &mut PythonLock| value.expanded_size_bytes += 1,
        |value: &mut PythonLock| value.executable = "python.exe".into(),
    ] {
        let mut rejected = locked_python_tar();
        mutate(&mut rejected);
        lock.families[1].python = Some(rejected);
        assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.lock_invalid");
    }
}

#[test]
#[ignore = "requires the exact reviewed standalone archive already present in an isolated local cache"]
fn real_python_tar_extracts_to_one_final_base_and_reuses_the_bound_index() {
    let source = PathBuf::from(std::env::var_os("YICHEN_TEST_PYTHON_TAR").expect("explicit approved archive path"));
    let fixture = Fixture::new();
    let python = locked_python_tar();
    let index = fixture.context.directory("deps/py/index").unwrap().join(format!("{}.json", python.archive.sha256));
    assert!(indexed_base(&fixture.context, &python, &index).unwrap().is_none());
    let executable = prepare_base(&fixture.context, &python, &index, &source).unwrap();
    assert_eq!(executable.file_name().unwrap(), "python.exe");
    assert_eq!(fs::metadata(&executable).unwrap().len(), 91_648);
    assert!(executable.parent().unwrap().join("Lib/venv/__init__.py").is_file());
    assert_eq!(indexed_base(&fixture.context, &python, &index).unwrap().as_ref(), Some(&executable));
}

#[test]
fn interrupted_base_is_preserved_while_retry_gets_a_new_final_path() {
    use std::io::Write;
    let fixture=Fixture::new();
    let partial=fixture.context.directory("deps/py/p-prior-interrupted").unwrap();
    fs::write(partial.join("partial.bin"),b"retained").unwrap();
    let source=fixture.root.join("python.zip");
    let mut zip=zip::ZipWriter::new(fs::File::create(&source).unwrap());
    zip.start_file("python.exe",zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(b"synthetic interpreter, never executed").unwrap();zip.finish().unwrap();
    let python=PythonLock { archive: Download { name:"python.zip".into(),url:"https://www.python.org/fixture.zip".into(),
        size_bytes:fs::metadata(&source).unwrap().len(),sha256:sha256_file(&source).unwrap() }, executable:"python.exe".into(),
        expanded_size_bytes:128, license:"synthetic".into() };
    let index=fixture.context.directory("deps/py/index").unwrap().join(format!("{}.json",python.archive.sha256));
    assert!(indexed_base(&fixture.context,&python,&index).unwrap().is_none());
    let executable=prepare_base(&fixture.context,&python,&index,&source).unwrap();
    assert!(!executable.starts_with(&partial));
    assert_eq!(fs::read(partial.join("partial.bin")).unwrap(),b"retained");
    assert_eq!(indexed_base(&fixture.context,&python,&index).unwrap(),Some(executable));
}
