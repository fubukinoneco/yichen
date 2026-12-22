//! Build the rolling scene with inert programs and actual Windows backup/activation operations.
use super::*;
use crate::installer_program::open_installer_archive;
use crate::installer_upgrade::{InstallerUpgradeSelection, verified_archive_fixture};
use crate::manifest::with_rolling_setup_review;
use crate::transaction::setup_recovery::tests::fixture_media;
use crate::updates::{CONFIG_FILE, UpdateConfig};

mod direct;

fn put(root: &Path, name: &str, bytes: &[u8]) {
    let file = root.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

pub(crate) fn seal_rolling_program(root: &Path, version: &str, from: Vec<String>, config: Option<&UpdateConfig>) -> PortableRelease {
    use crate::builtin_models::CATALOG;
    use crate::manifest::fast_program::STARTUP_MEMBERS;
    for name in STARTUP_MEMBERS.into_iter().chain(activation::REQUIRED_ROOT_SCRIPTS)
        .chain([crate::managed::deps::LOCK_FILE, "000-kept.bin", "900-kept.bin"]) {
        put(root, name, b"inert reusable fixture member");
    }
    if let Some(config) = config { put(root, CONFIG_FILE, &serde_json::to_vec(config).unwrap()); }
    put(root, "release-source-inputs.json", br#"{"schema_version":1,"fixture_only":true}"#);
    let layout: serde_json::Value = serde_json::from_str(include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../architecture/windows_builtin_model_assets.json"))).unwrap();
    let stock = b"inert synthetic stock, not a model";
    let stock_sha = format!("{:x}", Sha256::digest(stock));
    let catalog = layout["files"].as_array().unwrap().iter().map(|row| {
        let name = row["path"].as_str().unwrap();
        put(root, name, stock);
        serde_json::json!({"path":name,"size_bytes":stock.len(),"sha256":stock_sha})
    }).collect::<Vec<_>>();
    put(root, CATALOG, &serde_json::to_vec(&serde_json::json!({"schema_version":1,
        "kind":"yichen_builtin_model_assets","files":catalog})).unwrap());
    tree::write_json(&root.join(RELEASE_MANIFEST), &serde_json::json!({
        "schema_version":1,"product":"\u{6613}\u{8fb0}","version":version,"platform":"windows-x86_64",
        "executable":"yichen.exe","data_directory":"data","distribution":"portable-release",
        "package_profile":"internal","release_channel":"internal",
        "release_role": if from.is_empty() { "baseline" } else { "update" }
    })).unwrap();
    PortableRelease::seal_with_startup_protocol(root, "synthetic rolling setup fixture".into(), None,
        from, activation::SHORT_STARTUP_PROTOCOL).unwrap();
    PortableRelease::read(root).unwrap()
}

fn historical_package(root: &Path, version: &str, from: Vec<String>, config: Option<&UpdateConfig>) -> PortableRelease {
    let mut release = seal_rolling_program(root, version, from, config);
    let notebook = release.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap()
        .families.iter_mut().find(|f| f.owner == "yichen.notebook").unwrap();
    assert_eq!(notebook.target_version, 3);
    notebook.target_version = 2;
    release.build_id = None;
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&release).unwrap())));
    tree::write_json(&root.join(RELEASE_MANIFEST), &release).unwrap();
    let release = PortableRelease::read(root).unwrap();
    release.validate_update_package().unwrap();
    release
}

fn request(installation: &Path, candidate: &Path, release: &PortableRelease) -> MaintenanceRequest {
    let context = crate::managed::ManagedContext::open(installation).unwrap();
    MaintenanceRequest { program_root: context.resource_root, installation_root: Some(context.installation_root),
        data_root: context.data_root, candidate_root: candidate.into(),
        backup_root: installation.join(crate::automatic_backup::DIRECTORY), session_id: crate::new_session_id(),
        expected_build_id: release.build_id.clone().unwrap() }.normalize().unwrap()
}

struct Media { staging: PathBuf, assets: PathBuf, digest: String, proof: VerifiedCandidateHelper }

fn verify_setup(request: &MaintenanceRequest) -> Media {
    let staging = request.candidate_root.parent().unwrap().to_owned();
    let assets = staging.with_extension("assets");
    let digest = fixture_media(&staging, &assets, &request.candidate_root, true);
    let selection = InstallerUpgradeSelection { installation_root: request.installation_root().to_owned(),
        candidate_root: request.candidate_root.clone(), backup_root: PathBuf::new() };
    let proof = verified_archive_fixture(&selection, &staging, &assets, &digest).unwrap();
    Media { staging, assets, digest, proof }
}

pub(super) fn inspect_delayed_owner(_: &Path, _: &Path, _: ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value> {
    Ok(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"fixture_only":true,
        "block_reasons":[],"supported_design_layout":5,"database_validation":"authenticated_owner_startup",
        "custom_sql_schema_matching_required":false}))
}

fn run_setup(request: &MaintenanceRequest, media: &Media, approval: Option<BackupRetentionApproval<'_>>)
    -> MaintenanceJournal {
    let original = activation::read_active_release(request.installation_root()).unwrap();
    let source = PortableRelease::read(&request.program_root).unwrap().build_id.unwrap();
    let mut archive = open_installer_archive(&media.staging, &media.assets, &media.digest).unwrap();
    let journal = apply_installer_update_with_approval(request, original.as_ref(), &source, Some(&media.proof),
        approval, Duration::ZERO, Some(&mut archive), inspect_delayed_owner, |_| Ok(()), |_| Ok(())).unwrap();
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration, "{:?}", journal.error_code);
    assert_eq!(journal.setup_archive_descriptor_sha256.as_deref(), Some(media.digest.as_str()));
    assert!(journal.owner_validation.is_none());
    journal
}

fn historical_q1(fixture: &Fixture, installation: &Path, root: &Path, release: &PortableRelease,
    interrupted_cleanup: bool) -> MaintenanceJournal {
    let request = request(installation, root, release);
    let prior = activation::read_active_release(installation).unwrap();
    let previous = PortableRelease::read(&request.program_root).unwrap();
    let format = retention::format(&request, &previous, release).unwrap();
    assert_eq!(format, BackupFormat::DataOnlyV2);
    let plan = validate_activation_plan(&request, prior.as_ref(), &previous, release, TRANSITION, format).unwrap();
    let approval = plan.retention_offer().map(|offer| {
        assert_eq!(offer.backup_version, "0.2.2");
        assert!(offer.preserved_program_path().is_none());
        fixture_approval(offer, false)
    });
    let path = request.journal_path();
    let _owner = crate::automatic_backup::create_session(&request).unwrap().unwrap();
    // Substitute the unavailable historical 023 publisher review, not any cold
    // backup, rollback or ownership data written after this initial state.
    let mut journal = MaintenanceJournal { schema_version: SHORT_JOURNAL, request: request.clone(),
        phase: MaintenancePhase::Prepared, updated_at_ms: 0, previous_version: previous.version,
        candidate_version: release.version.clone(), inventory_sha256: None, read_only_inspection: None,
        owner_validation: None, error_code: None, activation: None, program_only_validation: None, root_handoff: None,
        p17_bootstrap: None, recovery_point: None, setup_archive_descriptor_sha256: None };
    save_journal(&path, &mut journal, MaintenancePhase::WaitingForColdStop).unwrap();
    let mut archive = fixture_archive(fixture, root);
    let applied = apply_cold_with_precommit_approval(&path, &mut journal, Duration::ZERO,
        Some(UpdateBackupPlan::for_transition(format, TRANSITION)), approval, Some((prior.as_ref(), previous.build_id.as_deref().unwrap())),
        Some(&mut archive), synthetic_review, inspect_delayed_owner, |_| Ok(()), |_| Ok(()), |request| {
            remove_pending_update(request)?;
            if interrupted_cleanup { return Err("fixture.stop_before_prior_cleanup".into()); }
            Ok(())
        }, |_| Ok(()));
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.retains_deferred_owner_backup() && journal.p17_bootstrap.is_none());
    if interrupted_cleanup {
        assert_eq!(applied.unwrap_err(), "maintenance.committed_pending_cleanup_failed:fixture.stop_before_prior_cleanup");
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert!(path.with_file_name("retiring-slot").join("yichen.exe").is_file());
        // Original Q1 wrote the same warning without the later diagnostic field.
        let result = path.with_file_name("retention-result.json");
        let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("diagnostic").unwrap();
        fs::write(result, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        assert_eq!(prior_backup_retirement(&journal), (PriorBackupRetirement::RetainedWarning,
            Some("maintenance.retention_prior_cleanup_incomplete".into())));
    } else {
        applied.unwrap();
        assert_eq!(prior_backup_retirement(&journal), (if approval.is_some() { PriorBackupRetirement::Retired }
            else { PriorBackupRetirement::NotRequested }, None));
    }
    if prior.as_ref().is_some_and(|active| active.active_build_id.is_some()) {
        assert_two_live_slots(&request);
    } else {
        assert!(journal.activation.as_ref().unwrap().candidate.previous_build_id.is_none());
    }
    journal
}

pub(crate) struct ProtectedSetup026 {
    fixture: Fixture,
    pub(crate) q1: MaintenanceJournal,
    pub(crate) request: MaintenanceRequest,
    media: Media,
}

impl ProtectedSetup026 {
    pub(crate) fn root(&self) -> &Path { &self.fixture.0 }
    pub(crate) fn commit(&self) -> (MaintenanceJournal, PathBuf) {
        let offer = inspect_installer_request(&self.request, &self.media.proof).unwrap().retention_offer.unwrap();
        assert!(offer.preserves_local_023_to_024_recovery && !offer.removes_p17_recovery);
        assert_eq!(offer.backup_session, self.q1.request.journal_path().parent().unwrap());
        let parked = offer.preserved_program_path().unwrap();
        let journal = run_setup(&self.request, &self.media, Some(fixture_approval(&offer, false)));
        assert_eq!(prior_backup_retirement(&journal), (PriorBackupRetirement::RetainedProtected, None));
        assert_two_live_slots(&self.request);
        (journal, parked)
    }

    pub(super) fn media(&self) -> (&Path, &Path, &str, &VerifiedCandidateHelper) {
        (&self.media.staging, &self.media.assets, &self.media.digest, &self.media.proof)
    }
}

fn seed_installation(installation: &Path, data: &Path, base: &Path, base_release: &PortableRelease) {
    seed_program(installation, base, base_release);
    seed_data(installation, data);
}

fn seed_program(program: &Path, base: &Path, release: &PortableRelease) {
    for name in release.program_files.iter().map(|file| file.path.as_str()).chain([RELEASE_MANIFEST]) {
        put(program, name, &fs::read(base.join(name)).unwrap());
    }
}

fn seed_data(installation: &Path, data: &Path) {
    put(data, STATE, OLD);
    put(data, "postgres/cluster/PG_VERSION", b"17\n");
    fs::create_dir(data.join("system")).unwrap();
    put(installation, "resource-data/sample", b"external owner data");
}

fn with_only_setup_026<T>(issuer: Fixture, installation: &Path, target: &Path, q1: &PortableRelease,
    a25: &PortableRelease, config: Option<&UpdateConfig>, run: impl FnOnce(MaintenanceRequest, Media) -> T) -> T {
    seal_rolling_program(target, "0.2.6", [q1, a25].map(|p| p.build_id.clone().unwrap()).to_vec(), config);
    with_rolling_setup_review(target, [q1, a25], |release| {
        // Review both predecessors at the publisher. No intermediate payload or
        // historical installer is available when the user opens the 026 media.
        let removed = issuer.0.clone();
        drop(issuer);
        assert!(!removed.try_exists().unwrap());
        let request = request(installation, target, release);
        let media = verify_setup(&request);
        run(request, media)
    })
}

pub(crate) fn with_protected_026_setup<T>(config: Option<&UpdateConfig>, interrupted_cleanup: bool,
    run: impl FnOnce(&ProtectedSetup026) -> T) -> T {
    let root = if interrupted_cleanup { Q1Root::HandedOffA07 } else { Q1Root::Flat022 };
    with_q1_history(config, root, interrupted_cleanup, run)
}

enum Q1Root { Flat022, HandedOffA07 }

fn with_q1_history<T>(config: Option<&UpdateConfig>, root: Q1Root, interrupted_cleanup: bool,
    run: impl FnOnce(&ProtectedSetup026) -> T) -> T {
    let fixture = Fixture::new();
    let issuer = Fixture::new();
    let base = issuer.0.join("base-build");
    let base_release = historical_package(&base, "0.2.2", Vec::new(), config);
    let installation = fixture.0.join("program");
    let from = base_release.build_id.clone().unwrap();
    let (data, base_build_id, active_build_id) = match root {
        Q1Root::Flat022 => {
            let data = fixture.0.join("owner-data");
            seed_installation(&installation, &data, &base, &base_release);
            (data, from.clone(), None)
        }
        Q1Root::HandedOffA07 => {
            // Only the original manifest remains. Model a completed short-slot
            // handoff; never start, reconstruct or re-sign the retired root.
            let data = installation.join("data");
            put(&installation, RELEASE_MANIFEST, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/a07/yichen-release-manifest.json")));
            put(&installation, "yichen.exe", b"inert handoff marker");
            let slot = activation::slot_path(&installation, activation::SHORT_STARTUP_PROTOCOL, &from).unwrap();
            seed_program(&slot, &base, &base_release);
            seed_data(&installation, &data);
            (data, crate::manifest::A07_BUILD_ID.into(), Some(from.clone()))
        }
    };
    activation::write_active_release(&installation, &ActiveRelease {
        schema_version: activation::SHORT_STARTUP_PROTOCOL, installation_root: installation.clone(), data_root: data,
        base_build_id, active_build_id, previous_build_id: None,
        session_id: crate::new_session_id(),
    }).unwrap();

    let first_root = issuer.0.join("setup-023/payload");
    let first = historical_package(&first_root, "0.2.3", vec![from], config);
    let first_request = request(&installation, &first_root, &first);
    run_setup(&first_request, &verify_setup(&first_request), None);

    let q1_root = issuer.0.join("build-q1");
    let first_build = first.build_id.unwrap();
    let q1_release = historical_package(&q1_root, "0.2.4", vec![first_build], config);
    let q1 = historical_q1(&issuer, &installation, &q1_root, &q1_release, interrupted_cleanup);
    crate::automatic_backup::verify_retained_session(&q1.request).unwrap();
    assert_eq!(fs::read(q1.request.journal_path().with_file_name("old-data").join(STATE)).unwrap(), OLD);
    fs::write(q1.request.data_root.join(STATE), NEW).unwrap();
    let a25 = historical_package(&issuer.0.join("build-a25"), "0.2.5", vec![q1_release.build_id.clone().unwrap()], config);
    let target = fixture.0.join("setup-026/payload");
    with_only_setup_026(issuer, &installation, &target, &q1_release, &a25, config, |request, media| {
        run(&ProtectedSetup026 { fixture, q1, request, media })
    })
}
