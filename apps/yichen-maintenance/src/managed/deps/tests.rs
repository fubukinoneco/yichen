use super::*;

const RELEASE_LOCK: &[u8] = include_bytes!("../../../../../assets/maintenance/dependencies.json");
const FIXTURE_BLOCKER: &str = "synthetic_dependency_not_admitted";

fn blocked_lock() -> DependencyLock {
    DependencyLock {
        schema_version: 1,
        platform: "windows-x86_64".into(),
        families: ["cpu", SOVITS_FAMILY].into_iter().map(|family| FamilyLock {
            family: family.into(), admission: "blocked".into(), blockers: vec![FIXTURE_BLOCKER.into()],
            supported_program: ">=0.1.1, <0.2.0".into(), python_abi: "cp310".into(), python: None,
            wheels: vec![], installed_size_bytes: None, consumers: vec!["sovits".into()],
        }).collect(),
    }
}

fn admitted_lock(expanded_size_bytes: u64) -> DependencyLock {
    let mut lock = blocked_lock();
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

fn no_download(_: &[Download]) -> MaintenanceResult<Vec<PathBuf>> { panic!("unexpected dependency download") }
fn complete(_: &EnvironmentSnapshot, _: &Path) -> MaintenanceResult<bool> { Ok(true) }

pub(crate) struct Fixture { root: PathBuf, pub context: ManagedContext }
impl Fixture {
    pub fn new() -> Self { Self::with_lock(&serde_json::to_vec(&blocked_lock()).unwrap()) }

    fn admitted(expanded_size_bytes: u64) -> Self {
        Self::with_lock(&serde_json::to_vec(&admitted_lock(expanded_size_bytes)).unwrap())
    }

    fn with_lock(lock_bytes: &[u8]) -> Self {
        Self::with_lock_and_wheels(lock_bytes, &[])
    }

    fn with_lock_and_wheels(lock_bytes: &[u8], wheels: &[(&str, &[u8])]) -> Self {
        static FIXTURE_SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let sequence = FIXTURE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("yc-managed-fixture-{}-{sequence}", crate::new_session_id()));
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
        if !wheels.is_empty() {
            let wheelhouse = program.join(BUNDLED_WHEELHOUSE);
            fs::create_dir(&wheelhouse).unwrap();
            for (name, bytes) in wheels { fs::write(wheelhouse.join(name), bytes).unwrap(); }
        }
        tree::write_json(&program.join(crate::manifest::RELEASE_MANIFEST), &serde_json::json!({
            "schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.1","platform":"windows-x86_64","executable":"yichen.exe",
            "data_directory":"data","distribution":"portable-test-candidate","package_profile":"test","model_assets":"not-staged",
            "temporary_auth_bypass_capable":false,"runtime_directories":["runtime/file-worker","runtime/beichen-sidecar",
                "runtime/llm-workbench-sidecar","runtime/ocr-runtime","runtime/postgresql"]})).unwrap();
        PortableRelease::seal(&program, "2026-11-05T00:00:00Z".into(), None).unwrap();
        let context = ManagedContext::open(&program.canonicalize().unwrap()).unwrap();
        Self { root, context }
    }
    pub(super) fn environment(&self, id: &str) -> EnvironmentSnapshot {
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
        self.activate_program_version("0.1.2", change_lock)
    }
    fn activate_program_version(&self, version: &str, change_lock: bool) -> ManagedContext {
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
        manifest["version"]=serde_json::json!(version);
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
fn shipped_dependency_lock_validates_and_admitted_inventory_matches_a02() {
    let lock: DependencyLock = serde_json::from_slice(RELEASE_LOCK).unwrap();
    lock.validate().unwrap();
    let cpu = lock.families.iter().find(|family| family.family == "cpu").unwrap();
    assert_eq!(cpu.admission, "blocked");
    assert!(cpu.blockers.iter().any(|code| code == "legacy_cpu_family_not_a_separate_managed_install"));

    let shared = lock.families.iter().find(|family| family.family == SOVITS_FAMILY).unwrap();
    assert_eq!(shared.admission, "admitted", "the shipped release requires the reviewed A02 dependency lock");
    assert!(shared.python.as_ref().unwrap().approved_tar());
    assert_eq!(shared.installed_size_bytes, Some(6 * 1024_u64.pow(3)));
    assert_eq!(shared.wheels.len(), 91);
    let identities: Vec<_> = shared.wheels.iter().map(|wheel| {
        let (size, vendor_url) = match &wheel.artifact {
            DependencyArtifact::Vendor(file) => (file.size_bytes, Some(file.url.as_str())),
            DependencyArtifact::Bundled(file) => (file.size_bytes, None),
        };
        (wheel.distribution.as_str(), wheel.version.as_str(), wheel.artifact.name(),
            size, wheel.artifact.sha256(), vendor_url)
    }).collect();
    assert_eq!(identities.iter().filter(|identity| identity.5.is_none()).count(), 3);
    // All 91 reviewed A02 descriptors: 88 exact vendor URLs and 3 local wheel identities.
    let digest = Sha256::digest(serde_json::to_vec(&identities).unwrap());
    assert_eq!(format!("{digest:x}"), "c1addb4febcbb8a5565d8d476fff2eff62a93f93fe5864d0386b45a4693eb87b");
}

#[test]
fn preparation_preflight_reports_sealed_blockers_without_writes() {
    let fixture = Fixture::new();
    for selected in ["cpu", SOVITS_FAMILY] {
        assert_eq!(preparation_blockers(&fixture.context, selected).unwrap(), [FIXTURE_BLOCKER]);
    }
    assert!(!fixture.context.state_root.exists());
    assert!(preparation_blockers(&fixture.context, "unknown").is_err());
    fs::write(fixture.context.resource_root.join(LOCK_FILE), b"{}").unwrap();
    assert!(preparation_blockers(&fixture.context, SOVITS_FAMILY).is_err());
    assert!(!fixture.context.state_root.exists());
}

#[test]
fn preparation_preflight_accepts_admitted_lock_without_preparing_environment() {
    let fixture = Fixture::admitted(128);
    assert!(preparation_blockers(&fixture.context, SOVITS_FAMILY).unwrap().is_empty());
    assert!(!fixture.context.state_root.exists());
}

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
fn broken_optional_environment_records_are_reported_without_erasing_other_results() {
    let fixture = Fixture::admitted(128);
    let path = fixture.context.directory("deps").unwrap().join("shared-gpu.json");
    fs::write(&path, b"not a valid receipt").unwrap();
    let managed = statuses(&fixture.context).unwrap();
    let shared = managed.iter().find(|row| row.family == SOVITS_FAMILY).unwrap();
    assert_eq!(shared.state, "repair_required");
    assert_eq!(shared.blockers, ["maintenance.managed.record_invalid"]);
    assert!(shared.active_env_id.is_none() && shared.pending_env_id.is_none());
    assert_eq!(managed.iter().find(|row| row.family == "cpu").unwrap().state, "not_configured");
    assert_eq!(fs::read(path).unwrap(), b"not a valid receipt");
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
fn r6a01_dependency_owner_reads_report_cache_without_admitting_an_environment() {
    use serde_json::json;

    let mut fixture = Fixture::admitted(128);
    let program = fixture.context.resource_root.clone();
    fs::write(program.join(DEPENDENCY_CATALOG), b"{}").unwrap();
    let release = PortableRelease::seal(&program, "2026-11-05T02:00:00Z".into(), None).unwrap();
    fixture.context = ManagedContext::open(&program).unwrap();
    let context = &fixture.context;
    let deps = context.directory("deps").unwrap();
    let path = context.state_root.join(CACHE_FILE);
    let legacy_next = path.with_extension("next.json");
    fs::write(&legacy_next, b"interrupted old cache write").unwrap();

    // R6A01 stored a V1 owner envelope with a V2 report and untyped artifact IDs.
    let original = json!({
        "schema_version":1,
        "last_success":{
            "checked_at_ms":12, "build_id":"b".repeat(64), "catalog_sha256":"c".repeat(64),
            "profile":"cpu", "scope":"profile",
            "report":{
                "schema_version":2, "profile":"cpu", "core_ready":true, "selected_profile_ready":false,
                "cpu_sovits_required_files_ready":true, "offline_core_closure":false,
                "offline_core_gaps":["clean_windows_loader_closure_not_tested"], "blockers":[],
                "artifacts":[{
                    "id":"windows-command-sandbox", "kind":"optional_runtime", "required_for_core":false,
                    "selected":true, "state":"missing", "reason_code":"maintenance.dependencies.files_missing",
                    "observed_version":null, "declared_version":"0.133.0", "license":null,
                    "redistribution":"blocked", "compressed_size_bytes":64, "installed_size_bytes":128,
                    "packaging_preference":"must_bundle", "startup_required":false, "source_urls":[], "guidance":[]
                }],
                "files_hashed":17, "bytes_hashed":4096, "automatic_download":false, "automatic_install":false,
                "offline_import_supported":false, "inference_tested":false
            },
            "managed":[{"family":"shared-gpu", "state":"restart_required", "active_env_id":"g-older",
                "pending_env_id":"g-ready", "blockers":[]}]
        },
        "last_error":{"attempted_at_ms":13, "code":"maintenance.dependencies.source_binding_invalid"}
    });
    let bytes = serde_json::to_vec_pretty(&original).unwrap();
    fs::write(&path, &bytes).unwrap();
    let old = read_cache(context).unwrap();
    assert!(old.stale);
    assert_eq!(serde_json::to_value(old.last_success).unwrap(), original["last_success"]);
    assert_eq!(serde_json::to_value(old.last_error).unwrap(), original["last_error"]);
    assert_eq!(fs::read(&path).unwrap(), bytes);

    let mut same_build_observation = original;
    same_build_observation["last_success"]["build_id"] = json!(context.build_id);
    same_build_observation["last_success"]["catalog_sha256"] = json!(release.program_files.iter()
        .find(|file| file.path == DEPENDENCY_CATALOG).unwrap().sha256);
    let bytes = serde_json::to_vec_pretty(&same_build_observation).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(!read_cache(context).unwrap().stale);
    let snapshot = startup_snapshot(context).unwrap();
    assert!(snapshot.gpu.is_none() && snapshot.cpu.is_none());
    assert!(!deps.join("shared-gpu.json").exists());
    assert_eq!(fs::read(&path).unwrap(), bytes);

    let checked = check_all_and_cache(context).unwrap();
    assert_eq!(checked.last_error.unwrap().code, "maintenance.dependencies.catalog_invalid");
    assert_eq!(serde_json::to_value(checked.last_success).unwrap(), same_build_observation["last_success"]);
    assert_eq!(fs::read(legacy_next).unwrap(), b"interrupted old cache write");
    assert!(!path.with_extension("staging.json").exists());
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

const BUNDLED_NAME: &str = "g2p_en-2.1.0+yichen.1-py3-none-any.whl";
const BUNDLED_BYTES: &[u8] = b"abc";

fn bundled_wheel() -> WheelLock {
    WheelLock { distribution: "g2p-en".into(), version: "2.1.0+yichen.1".into(), license: "fixture_only".into(),
        artifact: DependencyArtifact::Bundled(BundledWheel { name: BUNDLED_NAME.into(), bundled: true,
            size_bytes: BUNDLED_BYTES.len() as u64, sha256: format!("{:x}", Sha256::digest(BUNDLED_BYTES)) }) }
}

fn bundled_lock() -> DependencyLock {
    let mut lock = admitted_lock(128);
    lock.families[1].wheels.insert(1, bundled_wheel());
    lock
}

#[test]
fn bundled_wheel_is_bound_to_exact_distribution_version_and_filename() {
    let mut lock = bundled_lock();
    let round_trip: DependencyLock = serde_json::from_slice(&serde_json::to_vec(&lock).unwrap()).unwrap();
    assert!(round_trip.validate().is_ok());
    for mutate in [
        |wheel: &mut WheelLock| wheel.version = "2.1.0".into(),
        |wheel: &mut WheelLock| wheel.distribution = "unreviewed".into(),
        |wheel: &mut WheelLock| {
            let DependencyArtifact::Bundled(file) = &mut wheel.artifact else { unreachable!() };
            file.bundled = false;
        },
    ] {
        let mut wheel = bundled_wheel();
        mutate(&mut wheel);
        lock.families[1].wheels[1] = wheel;
        assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.wheel_lock_invalid");
    }
    for name in ["g2p_en-2.1.0-py3-none-any.whl", "g2p_en-2.1.0+yichen.2-py3-none-any.whl",
        "g2p_en-2.1.0+yichen.1-cp310-cp310-win_amd64.whl", "distance-0.1.3-py3-none-any.whl", "torch-2.10.0+cu128.whl"] {
        let mut wheel = bundled_wheel();
        let DependencyArtifact::Bundled(file) = &mut wheel.artifact else { unreachable!() };
        file.name = name.into();
        lock.families[1].wheels[1] = wheel;
        assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.wheel_lock_invalid");
    }
    let artifact = &mut lock.families[1].wheels[1].artifact;
    *artifact = DependencyArtifact::Vendor(Download { name: BUNDLED_NAME.into(), size_bytes: 3,
        url: format!("https://files.pythonhosted.org/{BUNDLED_NAME}"), sha256: artifact.sha256().into() });
    assert_eq!(lock.validate().unwrap_err(), "maintenance.dependencies.wheel_lock_invalid");
}

#[test]
fn bundled_schema_has_no_override_path_private_asset_or_network_fallback() {
    let bundled = serde_json::to_value(bundled_wheel().artifact).unwrap();
    for (key, value) in [("url", serde_json::json!("https://files.pythonhosted.org/example.whl")),
        ("path", serde_json::json!("../example.whl")), ("github_asset_id", serde_json::json!(42))] {
        let mut mixed = bundled.clone();
        mixed[key] = value;
        assert!(serde_json::from_value::<DependencyArtifact>(mixed.clone()).is_err());
        if key != "url" {
            mixed.as_object_mut().unwrap().remove("bundled");
            assert!(serde_json::from_value::<DependencyArtifact>(mixed).is_err());
        }
    }
}

#[test]
fn bundled_wheel_failures_never_fall_back_to_cache_or_change_existing_environments() {
    let lock_bytes = serde_json::to_vec(&bundled_lock()).unwrap();
    for (case, expected) in [
        ("unsealed", "bundled_wheel_not_sealed"),
        ("different_seal", "bundled_wheel_lock_mismatch"),
        ("same_size_tamper", "bundled_wheel_integrity_failed"),
        ("missing", "bundled_wheel_missing"),
        ("unsealed_extra", "bundled_wheel_inventory_mismatch"),
        ("sealed_extra", "bundled_wheel_inventory_mismatch"),
    ] {
        let mut entries = vec![(BUNDLED_NAME, BUNDLED_BYTES)];
        if case == "unsealed" { entries.clear(); }
        if case == "different_seal" { entries[0].1 = b"def"; }
        if case == "sealed_extra" { entries.push(("extra.whl", b"unexpected")); }
        let fixture = Fixture::with_lock_and_wheels(&lock_bytes, &entries);
        let program_wheels = fixture.context.resource_root.join(BUNDLED_WHEELHOUSE);
        let file = program_wheels.join(BUNDLED_NAME);
        match case {
            "unsealed" => {
                fs::create_dir(&program_wheels).unwrap();
                fs::write(file, BUNDLED_BYTES).unwrap();
            }
            "different_seal" => fs::write(file, BUNDLED_BYTES).unwrap(),
            "same_size_tamper" => fs::write(file, b"def").unwrap(),
            "missing" => fs::remove_file(file).unwrap(),
            "unsealed_extra" => fs::write(program_wheels.join("extra.whl"), b"unexpected").unwrap(),
            _ => {}
        }
        let cache = Download { name: BUNDLED_NAME.into(), url: String::new(), size_bytes: BUNDLED_BYTES.len() as u64,
            sha256: bundled_wheel().artifact.sha256().into() };
        let cached = download::save_response(&fixture.context, &cache, BUNDLED_BYTES).unwrap();
        let active = fixture.environment("g-active");
        let pending = fixture.environment("g-pending");
        let record = fixture.context.state_root.join("deps/shared-gpu.json");
        tree::write_json(&record, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: Some(pending.clone()) }).unwrap();
        let before = fs::read(&record).unwrap();

        let error = prepare_with_download(&fixture.context, SOVITS_FAMILY, no_download, |_, _| {
            panic!("never start an interpreter when the sealed wheelhouse is invalid")
        }).unwrap_err();
        assert_eq!(error, format!("maintenance.dependencies.{expected}"), "{case}");
        assert_eq!(fs::read(record).unwrap(), before);
        assert_eq!(fs::read(cached).unwrap(), BUNDLED_BYTES);
        assert!(active.python_executable.is_file() && pending.python_executable.is_file());
        assert!(!fixture.context.state_root.join("deps/work").exists());
        assert!(!fixture.context.state_root.join("locks/github-auth.lock").exists());
    }
}

#[test]
fn offline_install_staging_uses_verified_bundled_bytes_and_all_locked_hashes() {
    let fixture = Fixture::with_lock_and_wheels(&serde_json::to_vec(&bundled_lock()).unwrap(), &[(BUNDLED_NAME, BUNDLED_BYTES)]);
    let (lock, _) = lock(&fixture.context).unwrap();
    let wheels = &lock.families[1].wheels;
    let bundled = load_bundled_wheels(&fixture.context, wheels).unwrap();
    assert_eq!(bundled.len(), 1);
    fs::write(fixture.context.resource_root.join(BUNDLED_WHEELHOUSE).join(BUNDLED_NAME), b"changed after verification").unwrap();
    let work = fixture.context.directory("deps/work/fixture").unwrap();
    let vendor = [fixture.root.join("first"), fixture.root.join("second")];
    for (index, file) in vendor.iter().enumerate() { fs::write(file, [index as u8]).unwrap(); }
    let requirements = stage_locked_wheels(wheels, &vendor, &bundled, &work).unwrap();
    assert_eq!(fs::read(work.join(BUNDLED_NAME)).unwrap(), BUNDLED_BYTES);
    assert_eq!(fs::read(work.join("torch.whl")).unwrap(), [0]);
    assert_eq!(fs::read(work.join("torchaudio.whl")).unwrap(), [1]);
    assert_eq!(fs::read_to_string(requirements).unwrap().lines().collect::<Vec<_>>(), [
        format!("torch==2.10.0+cu128 --hash=sha256:{}", "b".repeat(64)),
        format!("g2p-en==2.1.0+yichen.1 --hash=sha256:{}", bundled_wheel().artifact.sha256()),
        format!("torchaudio==2.10.0+cu128 --hash=sha256:{}", "c".repeat(64)),
    ]);
    assert!(!fixture.context.state_root.join("cache").exists());
    assert!(!fixture.context.resource_root.join("runtime/maintenance/update.json").exists());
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
fn interrupted_state_staging_is_bounded_disposable_and_does_not_consume_legacy_next() {
    let fixture = Fixture::admitted(128);
    let active = fixture.environment("g-active");
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    let staging = path.with_extension("staging.json");
    let legacy_next = path.with_extension("next.json");
    let legacy_bytes = b"unresolved previous-owner bytes, not a new activation";
    fs::write(&legacy_next, legacy_bytes).unwrap();
    let record = FamilyState { schema_version: 1, active: Some(active), pending: None };
    let _lease = Lease::acquire(&fixture.context, "dependencies.lock").unwrap();
    for _ in 0..4 {
        fs::write(&staging, b"{interrupted disposable write").unwrap();
        write_family_state(&fixture.context, SOVITS_FAMILY, &record).unwrap();
        assert!(!staging.exists());
        assert_eq!(fs::read(&legacy_next).unwrap(), legacy_bytes);
        assert_eq!(state(&fixture.context, SOVITS_FAMILY).unwrap().active.unwrap().env_id, "g-active");
    }
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with("staging.json")).count(), 0);
}

#[cfg(windows)]
#[test]
fn repeated_state_commit_failures_preserve_active_clean_staging_and_allow_retry() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::admitted(128);
    let active = fixture.environment("g-active");
    let pending = fixture.environment("g-pending");
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: None }).unwrap();
    let original = fs::read(&path).unwrap();
    let replacement = FamilyState { schema_version: 1, active: Some(active), pending: Some(pending) };
    let _lease = Lease::acquire(&fixture.context, "dependencies.lock").unwrap();
    let blocked = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
    for _ in 0..3 {
        assert_eq!(write_family_state(&fixture.context, SOVITS_FAMILY, &replacement).unwrap_err(),
            "maintenance.dependencies.state_commit_failed");
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!path.with_extension("staging.json").exists());
    }
    drop(blocked);
    write_family_state(&fixture.context, SOVITS_FAMILY, &replacement).unwrap();
    assert_eq!(state(&fixture.context, SOVITS_FAMILY).unwrap().pending.unwrap().env_id, "g-pending");
    assert!(!path.with_extension("staging.json").exists());
}

#[test]
fn bad_pending_is_retained_without_disabling_a_verified_active_environment() {
    let fixture = Fixture::admitted(128);
    let active = fixture.environment("g-active");
    let pending = fixture.environment("g-pending");
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: Some(pending.clone()) }).unwrap();
    let original = fs::read(&path).unwrap();
    let receipt = pending.python_executable.parent().unwrap().parent().unwrap().join("ready.json");
    let original_receipt = fs::read(&receipt).unwrap();
    fs::write(&receipt, b"{invalid pending receipt").unwrap();
    assert_eq!(startup_snapshot(&fixture.context).unwrap().gpu.unwrap().env_id, active.env_id);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read(&receipt).unwrap(), b"{invalid pending receipt");
    assert!(statuses(&fixture.context).unwrap().iter().any(|row| row.family == SOVITS_FAMILY && row.state == "repair_required"));
    fs::write(&receipt, original_receipt).unwrap();
    fs::write(&pending.python_executable, b"changed pending interpreter").unwrap();
    assert_eq!(startup_snapshot(&fixture.context).unwrap().gpu.unwrap().env_id, active.env_id);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(active.python_executable.is_file() && pending.python_executable.is_file());
}

#[cfg(windows)]
#[test]
fn failed_startup_promotion_uses_old_active_and_next_cold_start_can_promote() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::admitted(128);
    let active = fixture.environment("g-active");
    let pending = fixture.environment("g-pending");
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: Some(pending.clone()) }).unwrap();
    let original = fs::read(&path).unwrap();
    let blocked = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
    let running = startup_snapshot(&fixture.context).unwrap();
    assert_eq!(running.gpu.as_ref().unwrap().env_id, active.env_id);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!path.with_extension("staging.json").exists());
    drop(blocked);
    let restarted = startup_snapshot(&fixture.context).unwrap();
    assert_eq!(restarted.gpu.unwrap().env_id, pending.env_id);
    assert_eq!(running.gpu.unwrap().env_id, active.env_id);
    assert!(active.python_executable.is_file());
}

#[test]
fn repeated_download_failures_keep_old_environment_usable_after_cold_start() {
    let fixture = Fixture::admitted(128);
    let _base = fixture.python_base();
    let active = fixture.environment("g-active");
    let path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&path, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: None }).unwrap();
    let original = fs::read(&path).unwrap();
    for code in ["synthetic_network_unavailable", "synthetic_download_interrupted", "synthetic_integrity_failed"] {
        let result = prepare_with_download(&fixture.context, SOVITS_FAMILY, |_| Err(code.into()), |_, _| Ok(false));
        assert_eq!(result.unwrap_err(), code);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(startup_snapshot(&fixture.context).unwrap().gpu.unwrap().env_id, active.env_id);
    }
    assert!(!path.with_extension("staging.json").exists());
}

#[cfg(windows)]
#[test]
fn r6a01_dependency_owner_preserves_v1_records_on_preparation_and_promotion_failure() {
    use serde_json::json;
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::admitted(128);
    let context = &fixture.context;
    let (_, lock_hash) = lock(context).unwrap();
    let mut immutable = Vec::new();
    let mut legacy_environment = |id: &str| {
        let root = context.directory(&format!("deps/env/{id}")).unwrap();
        let scripts = root.join("Scripts");
        let site = root.join("Lib/site-packages");
        fs::create_dir(&scripts).unwrap();
        fs::create_dir_all(&site).unwrap();
        let python = scripts.join("python.exe");
        let python_bytes = format!("inert R6A01 environment stand-in: {id}").into_bytes();
        fs::write(&python, &python_bytes).unwrap();
        let record = json!({
            "env_id":id, "family":"shared-gpu", "lock_sha256":lock_hash, "python_executable":python,
            "site_packages":site, "python_sha256":format!("{:x}", Sha256::digest(&python_bytes)),
            "supported_program":">=0.1.1, <0.2.0", "packages":[
                {"distribution":"torch", "version":"2.10.0+cu128"},
                {"distribution":"torchaudio", "version":"2.10.0+cu128"}
            ]
        });
        let ready = root.join("ready.json");
        let ready_bytes = serde_json::to_vec_pretty(&record).unwrap();
        fs::write(&ready, &ready_bytes).unwrap();
        immutable.extend([(ready, ready_bytes), (python, python_bytes)]);
        record
    };
    let active = legacy_environment("g-old-active");
    let pending = legacy_environment("g-old-pending");
    let family = context.state_root.join("deps/shared-gpu.json");
    let family_bytes = serde_json::to_vec_pretty(&json!({"schema_version":1,"active":active,"pending":pending})).unwrap();
    fs::write(&family, &family_bytes).unwrap();
    let next = family.with_extension("next.json");
    let next_bytes = b"interrupted old family write".to_vec();
    fs::write(&next, &next_bytes).unwrap();
    immutable.push((next, next_bytes));

    let base = context.directory("deps/py/p-old-base").unwrap().join("python.exe");
    let base_bytes = b"inert R6A01 base stand-in, not a Windows executable".to_vec();
    fs::write(&base, &base_bytes).unwrap();
    let archive_hash = "a".repeat(64);
    let index = context.directory("deps/py/index").unwrap().join(format!("{archive_hash}.json"));
    let index_bytes = serde_json::to_vec_pretty(&json!({"root_name":"p-old-base", "archive_sha256":archive_hash,
        "python_sha256":format!("{:x}", Sha256::digest(&base_bytes))})).unwrap();
    fs::write(&index, &index_bytes).unwrap();
    immutable.extend([(index, index_bytes), (base.clone(), base_bytes)]);
    let assert_owned_bytes = || {
        for (path, expected) in &immutable { assert_eq!(&fs::read(path).unwrap(), expected, "{path:?}"); }
    };

    // The old legacy CPU request still selects the single shared family. Readback probes
    // the old pending snapshot with the old indexed base but does not promote it.
    let reused = prepare_with_download(context, "cpu", no_download, |snapshot, python| {
        assert_eq!(snapshot.env_id, "g-old-pending");
        assert_eq!(python, base.as_path());
        Ok(true)
    }).unwrap();
    assert_eq!(serde_json::to_value(reused).unwrap(), pending);
    assert_eq!(fs::read(&family).unwrap(), family_bytes);

    let wheel_fixture = fixture.root.join("inert-wheel");
    fs::write(&wheel_fixture, [0_u8; 64]).unwrap();
    let failed = prepare_with_download(context, SOVITS_FAMILY, |downloads| {
        assert_eq!(downloads.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), ["torch.whl", "torchaudio.whl"]);
        Ok(vec![wheel_fixture.clone(); downloads.len()])
    }, |snapshot, _| {
        assert_eq!(snapshot.env_id, "g-old-pending");
        Ok(false)
    });
    // A real process boundary refuses the inert base before a replacement can be published.
    assert_eq!(failed.unwrap_err(), "maintenance.dependencies.process_failed");
    assert_eq!(fs::read(&family).unwrap(), family_bytes);
    assert_owned_bytes();

    let blocked = OpenOptions::new().read(true).share_mode(1).open(&family).unwrap();
    let observed_active = startup_snapshot(context).unwrap().gpu.unwrap();
    assert_eq!(serde_json::to_value(observed_active).unwrap(), active);
    assert_eq!(fs::read(&family).unwrap(), family_bytes);
    assert!(!family.with_extension("staging.json").exists());
    drop(blocked);

    let promoted = startup_snapshot(context).unwrap().gpu.unwrap();
    assert_eq!(serde_json::to_value(promoted).unwrap(), pending);
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(&family).unwrap()).unwrap(),
        json!({"schema_version":1,"active":pending,"pending":null}));
    assert_owned_bytes();
}

#[cfg(windows)]
#[test]
fn repeated_check_cache_commit_failures_keep_old_record_and_do_not_poison_retry() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new();
    check_all_and_cache(&fixture.context).unwrap();
    let path = fixture.context.state_root.join(CACHE_FILE);
    let original = fs::read(&path).unwrap();
    let legacy_next = path.with_extension("next.json");
    let legacy_bytes = b"unresolved legacy cache publication";
    fs::write(&legacy_next, legacy_bytes).unwrap();
    let staging = path.with_extension("staging.json");
    fs::write(&staging, b"{interrupted disposable cache write").unwrap();
    let blocked = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
    for _ in 0..3 {
        assert_eq!(check_all_and_cache(&fixture.context).unwrap_err(), "maintenance.dependencies.state_commit_failed");
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(&legacy_next).unwrap(), legacy_bytes);
        assert!(!staging.exists());
    }
    drop(blocked);
    let result = check_all_and_cache(&fixture.context).unwrap();
    assert!(result.last_error.is_some());
    assert_eq!(fs::read(legacy_next).unwrap(), legacy_bytes);
    assert!(!staging.exists());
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
fn sovits_patch_releases_admit_fresh_installs_and_preserve_existing_receipts() {
    for version in ["0.2.1", "0.2.2", "0.2.3"] {
        let fixture = Fixture::with_lock(RELEASE_LOCK);
        let next = fixture.activate_program_version(version, false);
        let (catalog, digest) = lock(&next).unwrap();
        let family = catalog.families.iter().find(|f| f.family == SOVITS_FAMILY).unwrap();
        assert_eq!(digest, SOVITS_021_COMPATIBLE_LOCK);
        assert!(program_supported(&next, family, &digest).unwrap());
        // A fresh install clears program admission but must not skip the sealed-wheel check.
        assert_eq!(prepare_with_download(&next, SOVITS_FAMILY, no_download, complete).unwrap_err(),
            "maintenance.dependencies.bundled_wheel_not_sealed");
        let active = fixture.environment("g-existing");
        assert_eq!(active.supported_program, ">=0.1.1, <0.2.0");
        let ready = active.python_executable.parent().unwrap().parent().unwrap().join("ready.json");
        let ready_before = fs::read(&ready).unwrap();
        let receipt = fixture.context.state_root.join("deps/shared-gpu.json");
        tree::write_json(&receipt, &FamilyState { schema_version: 1, active: Some(active), pending: None }).unwrap();
        let before = fs::read(&receipt).unwrap();
        assert_eq!(startup_snapshot(&next).unwrap().gpu.unwrap().env_id, "g-existing");
        assert!(statuses(&next).unwrap().iter().any(|s| s.family == SOVITS_FAMILY && s.state == "prepared_not_inference_verified"));
        assert_eq!(fs::read(receipt).unwrap(), before);
        assert_eq!(fs::read(ready).unwrap(), ready_before);
    }
}

#[test]
fn sovits_patch_compatibility_does_not_admit_other_locks_or_program_versions() {
    for (version, change_lock) in [("0.2.1", true), ("0.2.2", true), ("0.2.3", true),
        ("0.2.0", false), ("0.2.3-rc.1", false), ("0.3.0", false)] {
        let fixture = Fixture::with_lock(RELEASE_LOCK);
        let next = fixture.activate_program_version(version, change_lock);
        assert_eq!(
            prepare_with_download(&next, SOVITS_FAMILY, no_download, complete).unwrap_err(),
            "maintenance.dependencies.program_incompatible"
        );
    }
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
fn prepare_only_falls_back_to_independently_probed_active_on_bad_pending() {
    let fixture = Fixture::admitted(u64::MAX);
    let root = &fixture.context.state_root;
    let base = fixture.python_base();
    let active = fixture.environment("g-active");
    let pending = fixture.environment("g-pending");
    let family = root.join("deps/shared-gpu.json");
    let ready = root.join("deps/env/g-pending/ready.json");
    tree::write_json(&family, &FamilyState { schema_version: 1, active: Some(active.clone()), pending: Some(pending.clone()) }).unwrap();
    let mut wrong_receipt = pending;
    wrong_receipt.python_sha256 = "c".repeat(64);
    tree::write_json(&ready, &wrong_receipt).unwrap();
    let original = fs::read(&family).unwrap();
    let corrupt = fs::read(&ready).unwrap();
    for healthy in [true, false] {
        let result = prepare_with_download(&fixture.context, "shared-gpu", no_download, |snapshot, python| {
            assert_eq!(snapshot.env_id, "g-active");
            assert_eq!(python, base);
            Ok(healthy)
        });
        if healthy { assert_eq!(result.unwrap().env_id, active.env_id); }
        else { assert_eq!(result.unwrap_err(), "maintenance.dependencies.receipt_mismatch"); }
        assert_eq!(fs::read(&family).unwrap(), original);
        assert_eq!(fs::read(&ready).unwrap(), corrupt);
    }
    assert!(!root.join("deps/work").exists());
    assert!(!root.join("cache").exists());
}

#[test]
fn preparation_download_plan_uses_indexed_base_without_cached_archive() {
    let fixture = Fixture::with_lock_and_wheels(&serde_json::to_vec(&bundled_lock()).unwrap(), &[(BUNDLED_NAME, BUNDLED_BYTES)]);
    let context = &fixture.context;
    let verify_plan = |expected: &[&str]| {
        let result = prepare_with_download(context, "shared-gpu", |items| {
            assert_eq!(items.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), expected);
            assert!(items.iter().all(|item| item.validate().is_ok()));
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
    assert!(!context.state_root.join("locks/github-auth.lock").exists());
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
        assert_eq!(items.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), ["torch.whl", "torchaudio.whl"]);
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

#[cfg(windows)]
#[test]
#[ignore = "requires the exact reviewed standalone archive already present in an isolated local cache"]
fn real_python_tar_reuses_bound_base_and_bootstraps_verbatim_venv() {
    let source = PathBuf::from(std::env::var_os("YICHEN_TEST_PYTHON_TAR").expect("explicit approved archive path"));
    let python = locked_python_tar();
    let mut dependencies = admitted_lock(128);
    dependencies.families[1].python = Some(python.clone());
    let fixture = Fixture::with_lock(&serde_json::to_vec(&dependencies).unwrap());
    let index = fixture.context.directory("deps/py/index").unwrap().join(format!("{}.json", python.archive.sha256));
    assert!(indexed_base(&fixture.context, &python, &index).unwrap().is_none());
    let executable = prepare_base(&fixture.context, &python, &index, &source).unwrap();
    assert_eq!(executable.file_name().unwrap(), "python.exe");
    assert_eq!(fs::metadata(&executable).unwrap().len(), 91_648);
    assert!(executable.parent().unwrap().join("Lib/venv/__init__.py").is_file());
    assert_eq!(indexed_base(&fixture.context, &python, &index).unwrap().as_ref(), Some(&executable));

    let environment = fixture.context.directory("deps/env/g-verbatim").unwrap();
    use std::path::{Component, Prefix};
    assert!(matches!(environment.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::VerbatimDisk(_))));
    let launcher = create_environment(&executable, &environment, Instant::now() + INSTALL_COMMAND_BUDGET).unwrap();
    let identity = r#"
import ensurepip, os, pip, site, struct, sys
from pathlib import Path

assert sys.version_info[:3] == (3, 10, 16) and struct.calcsize("P") == 8
assert os.path.samefile(sys.executable, sys.argv[1])
assert os.path.samefile(sys._base_executable, sys.argv[2])
assert os.path.samefile(sys.prefix, sys.argv[3])
assert os.path.samefile(sys.base_prefix, Path(sys.argv[2]).parent)
assert sys.flags.isolated and site.ENABLE_USER_SITE is False
assert pip.__version__ == ensurepip.version()
assert os.path.samefile(Path(pip.__file__).parent.parent, Path(sys.argv[3]) / "Lib/site-packages")
"#;
    let probe = clean_python(&launcher).args(["-I", "-c", identity]).current_dir(&environment)
        .arg(&launcher).arg(&executable).arg(&environment).output().unwrap();
    assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));

    // Break only the test base's ensurepip entry point to reach the bootstrap failure boundary.
    fs::write(executable.parent().unwrap().join("Lib/ensurepip/__main__.py"),
        b"raise RuntimeError('injected ensurepip bootstrap failure')\n").unwrap();
    let active = fixture.environment("g-active");
    let pending = fixture.environment("g-pending");
    let state_path = fixture.context.state_root.join("deps/shared-gpu.json");
    tree::write_json(&state_path, &FamilyState {
        schema_version: 1, active: Some(active.clone()), pending: Some(pending.clone())
    }).unwrap();
    let before = fs::read(&state_path).unwrap();
    let result = prepare_with_download(&fixture.context, SOVITS_FAMILY, |downloads| {
        assert_eq!(downloads.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), ["torch.whl", "torchaudio.whl"]);
        Ok(downloads.iter().map(|item| {
            let path = fixture.root.join(&item.name);
            fs::write(&path, b"not installed: bootstrap should fail first").unwrap();
            path
        }).collect())
    }, |selected, base| {
        assert_eq!(selected.env_id, pending.env_id, "a failed bootstrap must not reach the candidate probe");
        assert_eq!(base, executable);
        Ok(false)
    });
    assert_eq!(result.unwrap_err(), "maintenance.dependencies.install_failed_old_environment_preserved");
    assert_eq!(fs::read(&state_path).unwrap(), before);
    assert!(active.python_executable.is_file() && pending.python_executable.is_file());
    let new_roots = fs::read_dir(fixture.context.state_root.join("deps/env")).unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| !["g-active", "g-pending", "g-verbatim"].iter().any(|name| path.ends_with(name)))
        .collect::<Vec<_>>();
    assert_eq!(new_roots.len(), 1);
    assert!(new_roots[0].join("Scripts/python.exe").is_file() && !new_roots[0].join("ready.json").exists());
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
