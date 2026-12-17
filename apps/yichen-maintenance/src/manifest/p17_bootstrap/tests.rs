use super::*;
use std::cell::Cell;
use std::io::Read;
use std::path::PathBuf;

mod owner_forward_review;
#[cfg(windows)]
mod forward_codec_review_tests;
#[cfg(windows)]
pub(crate) use forward_codec_review_tests::append_public_forward_fixture;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseSupportProjection {
    version: String,
    build_id: String,
    manifest_sha256: String,
    validated_from_build_ids: Vec<String>,
    support: MaintenanceSupport,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PredecessorProjections { regular: ReleaseSupportProjection, special: ReleaseSupportProjection }

fn predecessor_projections() -> &'static PredecessorProjections {
    static PROJECTIONS: OnceLock<PredecessorProjections> = OnceLock::new();
    PROJECTIONS.get_or_init(|| {
        // Exact catalog and support projections from the handoff manifests;
        // these do not reconstruct or stand in for their sealed program inventories.
        let compressed = include_bytes!("../../../tests/fixtures/browser-module-predecessor-catalogs.json.gz");
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice()).take(2 * 1024 * 1024).read_to_end(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    })
}

fn historical_browser_support() -> &'static MaintenanceSupport {
    static SUPPORT: OnceLock<ReleaseSupportProjection> = OnceLock::new();
    &SUPPORT.get_or_init(|| {
        // Support projection from the sealed 2026-11-12 internal 0.1.9, not a new upgrade approval.
        let compressed = include_bytes!("browser-module-v2-0.1.9-support.json.gz");
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice()).take(1024 * 1024 + 1).read_to_end(&mut bytes).unwrap();
        assert!(bytes.len() <= 1024 * 1024);
        let fixture: ReleaseSupportProjection = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fixture.version, target_review::BROWSER_MODULE_V2_FIRST_SWITCH_VERSION);
        assert_eq!(fixture.build_id, "fc6c41457de5ac6c93339c57ee4f587de166a5061974382a4bbdef55a06e0c38");
        assert_eq!(fixture.manifest_sha256, "7d0030adcc8af22826e2db21e375b4fb37a085320f7d7cd535ae92af20c92249");
        assert!(BrowserModulePredecessors::bundled().unwrap().sources.iter().map(|source| &source.build_id)
            .eq(&fixture.validated_from_build_ids));
        let support = &fixture.support;
        assert_eq!((support.schema_version, support.postgres_major_version, support.design_layout_version), (3, 17, 5));
        assert_eq!(support.helper, super::super::HELPER_PATH);
        assert_eq!(digest(&support.owner_schema_matrix).as_deref(),
            Some("263ed7969a13b9e8967e330c6b23e3da43432ceac87e0ee075e8d7fcda79c88d"));
        assert_eq!(support.sidecar_schema_matrix.as_ref().and_then(digest).as_deref(), Some(SOURCE_SIDECAR_MATRIX));
        assert_eq!(support.persistent_owner_catalog.as_ref().and_then(digest).as_deref(),
            Some(target_review::BROWSER_MODULE_V2_CATALOG_SHA256));
        fixture
    }).support
}

fn reviewed_019_support() -> &'static MaintenanceSupport {
    static SUPPORT: OnceLock<MaintenanceSupport> = OnceLock::new();
    SUPPORT.get_or_init(|| {
        let compressed = include_bytes!("../../../tests/fixtures/reviewed-019-maintenance.json.gz");
        let support: MaintenanceSupport = serde_json::from_reader(flate2::read::GzDecoder::new(compressed.as_slice())
            .take(2 * 1024 * 1024)).unwrap();
        let pin = target_review::BROWSER_MODULE_V2_OWNER_FORWARD.as_ref().unwrap();
        assert_eq!(support.persistent_owner_catalog.as_ref().and_then(digest).as_deref(), Some(pin.catalog_sha256));
        assert_eq!(digest(&support.owner_schema_matrix).as_deref(), Some(pin.postgres_matrix_sha256));
        assert_eq!(support.sidecar_schema_matrix.as_ref().and_then(digest).as_deref(), Some(pin.sidecar_matrix_sha256));
        support
    })
}

thread_local! {
    static HISTORICAL_BROWSER_SUPPORT: Cell<Option<&'static MaintenanceSupport>> = const { Cell::new(None) };
}

pub(crate) fn historical_browser_catalog_override() -> Option<&'static PersistentOwnerCatalog> {
    HISTORICAL_BROWSER_SUPPORT.with(Cell::get).and_then(|support| support.persistent_owner_catalog.as_ref())
}

pub(crate) fn with_historical_browser_support<T>(run: impl FnOnce(&MaintenanceSupport) -> T) -> T {
    with_test_support(historical_browser_support(), run)
}

pub(crate) fn with_reviewed_019_support<T>(run: impl FnOnce(&MaintenanceSupport) -> T) -> T {
    with_test_support(reviewed_019_support(), run)
}

fn with_test_support<T>(support: &'static MaintenanceSupport, run: impl FnOnce(&MaintenanceSupport) -> T) -> T {
    HISTORICAL_BROWSER_SUPPORT.with(|active| {
        // The borrowed Cell makes the guard thread-bound, and it never escapes this scope.
        struct Scope<'a>(&'a Cell<Option<&'static MaintenanceSupport>>);
        impl Drop for Scope<'_> {
            fn drop(&mut self) { self.0.set(None); }
        }
        assert!(active.get().is_none(), "historical catalog scope cannot nest");
        active.set(Some(support));
        let _scope = Scope(active);
        run(support)
    })
}

pub(crate) fn reviewed_regular_p17_catalog(previous: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
    let family = ReviewedSources::bundled()?;
    let source = family.source(previous).ok_or("maintenance.compatible_combination_not_approved")?;
    let target = &predecessor_projections().regular;
    assert!(family.matches_builds(&target.validated_from_build_ids));
    previous.validate_previous_package()?;
    classify_reviewed_catalog_transition(source, previous.maintenance.as_ref().unwrap(), &target.support,
        &target_review::REVIEWED_0_1_8_REGULAR)
}

#[test]
fn browser_module_v2_predecessor_catalogs_and_identities_are_independently_bound() {
    let rows = BrowserModulePredecessors::bundled().unwrap();
    let projections = predecessor_projections();
    let after = historical_browser_support().persistent_owner_catalog.as_ref().unwrap();
    for (index, projection) in [&projections.regular, &projections.special].into_iter().enumerate() {
        let source = &rows.sources[index];
        assert!(source.matches_identity(&projection.version, Some(&projection.build_id), Some(&projection.manifest_sha256)));
        assert!(!source.matches_identity(&projection.version, Some(&projection.build_id), Some(&"f".repeat(64))));
        assert!(!source.matches_identity(&projection.version, Some(&rows.sources[1 - index].build_id), Some(&projection.manifest_sha256)));
        verify_reviewed_source_support(source, &projection.support).unwrap();
        let mut wrong = projection.support.clone();
        wrong.persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "f".repeat(64);
        assert!(verify_reviewed_source_support(source, &wrong).is_err());
        let before = projection.support.persistent_owner_catalog.as_ref().unwrap();
        assert!(exact_browser_catalog_delta(before, after, index == 1));
        let mut unrelated = after.clone();
        unrelated.owners[0].leaves[0].root_binding.paths.push("not-browser".into());
        assert!(!exact_browser_catalog_delta(before, &unrelated, index == 1));
    }
}

#[test]
fn browser_module_v2_rejects_wider_visual_persona_and_preview_deltas() {
    let projections = predecessor_projections();
    let after = historical_browser_support().persistent_owner_catalog.as_ref().unwrap();
    for (index, projection) in [&projections.regular, &projections.special].into_iter().enumerate() {
        let before = projection.support.persistent_owner_catalog.as_ref().unwrap();
        for (leaf_id, wrong_key) in [
            ("named-palettes", "localStorage/other-palettes"),
            ("visual-instance", "localStorage/another-instance"),
        ] {
            let mut wrong = after.clone();
            leaf(&mut wrong, "yichen.visual_preferences", leaf_id).root_binding.paths.push(wrong_key.into());
            assert!(!exact_browser_catalog_delta(before, &wrong, index == 1));
        }
        let mut wrong = after.clone();
        let PersistentFormatDescriptor::Integer { write_versions, .. } =
            &mut leaf(&mut wrong, "yichen.visual_preferences", "visual-global").format_descriptor else { unreachable!() };
        *write_versions = vec![5, 6];
        assert!(!exact_browser_catalog_delta(before, &wrong, index == 1));

        for source_id in ["s0352", "s0164"] {
            let mut wrong = after.clone();
            wrong.source_bindings.iter_mut().find(|source| source.source_id == source_id).unwrap().selector = "rust:module".into();
            assert!(!exact_browser_catalog_delta(before, &wrong, index == 1));
        }
        for leaf_id in ["persona", "persona-governed-apply"] {
            let mut wrong = after.clone();
            leaf(&mut wrong, "beichen.settings", leaf_id).root_binding.paths.push("another-persona-owner".into());
            assert!(!exact_browser_catalog_delta(before, &wrong, index == 1));
        }
    }
}

fn leaf<'a>(catalog: &'a mut PersistentOwnerCatalog, owner_id: &str, leaf_id: &str) -> &'a mut super::super::PersistentLeaf {
    catalog.owners.iter_mut().find(|owner| owner.owner == owner_id).unwrap()
        .leaves.iter_mut().find(|leaf| leaf.leaf_id == leaf_id).unwrap()
}

fn current_browser_support() -> MaintenanceSupport {
    let mut support = historical_browser_support().clone();
    support.owner_schema_matrix = serde_json::from_str(include_str!("../../../../../architecture/release_schema_matrix.json")).unwrap();
    support.sidecar_schema_matrix = Some(serde_json::from_str(include_str!("../../../../../architecture/sidecar_schema_matrix.json")).unwrap());
    support.persistent_owner_catalog = Some(PersistentOwnerCatalog::bundled().unwrap().clone());
    support
}

#[test]
fn browser_module_v2_requires_only_localfiles_and_resource_forward_schema_steps() {
    let projections = predecessor_projections();
    for old in [&projections.regular.support, &projections.special.support] {
        let new = historical_browser_support();
        assert!(only_browser_switch_schema_steps(old, new));
        assert!(!only_browser_switch_schema_steps(old, old));
        assert!(!only_browser_switch_schema_steps(new, old));
        for (module, version) in [("yichen.localfiles", 19), ("yichen.resource", 52), ("yichen.server", 37), ("yichen.modstore", 6)] {
            let mut wrong = new.clone();
            let row = wrong.owner_schema_matrix["database_scopes"]["workspace"]["modules"].as_array_mut().unwrap()
                .iter_mut().find(|row| row["module"] == module).unwrap();
            row["target_version"] = version.into();
            assert!(!only_browser_switch_schema_steps(old, &wrong), "{module} {version}");
        }
        let mut wrong = new.clone();
        wrong.owner_schema_matrix["database_scopes"]["workspace"]["minimum_readable"] = 1.into();
        assert!(!only_browser_switch_schema_steps(old, &wrong));
    }
}

#[test]
fn browser_owner_forward_projects_only_the_four_reviewed_owner_versions() {
    let projections = predecessor_projections();
    let reviewed = reviewed_019_support();
    for projection in [&projections.regular, &projections.special] {
        let old = &projection.support;
        assert!(only_browser_owner_forward_schema_steps(old, reviewed));
        assert!(!only_browser_owner_forward_schema_steps(old, historical_browser_support()));
        assert!(!only_browser_owner_forward_schema_steps(reviewed, old));
        for (module, version) in [("yichen.localfiles", 19), ("yichen.resource", 52),
            ("yichen.modstore", 5), ("yichen.server", 37)] {
            let mut wrong = reviewed.clone();
            let row = wrong.owner_schema_matrix["database_scopes"]["workspace"]["modules"].as_array_mut().unwrap()
                .iter_mut().find(|row| row["module"] == module).unwrap();
            row["target_version"] = version.into();
            assert!(!only_browser_owner_forward_schema_steps(old, &wrong), "{module} {version}");
        }
        let mut duplicated = old.clone();
        let rows = duplicated.owner_schema_matrix["database_scopes"]["workspace"]["modules"].as_array_mut().unwrap();
        rows.push(rows.iter().find(|row| row["module"] == "yichen.modstore").unwrap().clone());
        assert!(!only_browser_owner_forward_schema_steps(&duplicated, reviewed));
        let mut reordered = reviewed.clone();
        reordered.owner_schema_matrix["database_scopes"]["workspace"]["modules"].as_array_mut().unwrap().swap(0, 1);
        assert!(!only_browser_owner_forward_schema_steps(old, &reordered));
        let mut wrong = reviewed.clone();
        wrong.owner_schema_matrix["database_scopes"]["workspace"]["minimum_readable"] = 1.into();
        assert!(!only_browser_owner_forward_schema_steps(old, &wrong));

        let mut wrong = reviewed.clone();
        wrong.sidecar_schema_matrix.as_mut().unwrap().families[0].target_version = 30;
        assert!(!only_browser_owner_forward_schema_steps(old, &wrong));
        let mut wrong = reviewed.clone();
        wrong.sidecar_schema_matrix.as_mut().unwrap().families[1].target_version += 1;
        assert!(!only_browser_owner_forward_schema_steps(old, &wrong));
        let mut wrong = reviewed.clone();
        let formal = wrong.owner_schema_matrix["database_scopes"].as_object_mut().unwrap().values_mut()
            .filter_map(|scope| scope["modules"].as_array_mut()).flatten()
            .find(|row| row["module"] == "yichen.xingshi.formal").unwrap();
        formal["target_version"] = serde_json::json!(8);
        assert!(!only_browser_owner_forward_schema_steps(old, &wrong));
        let mut wrong = old.clone();
        let rows = &mut wrong.sidecar_schema_matrix.as_mut().unwrap().families;
        rows.push(rows[0].clone());
        assert!(!only_browser_owner_forward_schema_steps(&wrong, reviewed));
    }
}

#[cfg(windows)]
mod round_desktop_release;

#[test]
#[ignore = "requires both exact retained 0.1.8 program manifests; no applications are started"]
fn browser_module_v2_first_switch_requires_both_exact_sealed_sources_and_order() {
    let regular = retained("YICHEN_BROWSER_REGULAR_RETAINED_PROGRAM");
    let special = retained("YICHEN_BROWSER_SPECIAL_RETAINED_PROGRAM");
    let sources = BrowserModulePredecessors::bundled().unwrap();
    assert!(sources.source(&regular) == Some(&sources.sources[0]));
    assert!(sources.source(&special) == Some(&sources.sources[1]));
    // The old sources are real sealed manifests; the new one exercises only
    // the transition declaration, not actual 0.1.9 compiled program bytes.
    let mut target = regular.clone();
    target.version = target_review::BROWSER_MODULE_V2_FIRST_SWITCH_VERSION.into();
    target.maintenance = Some(historical_browser_support().clone());
    target.activation.as_mut().unwrap().validated_from_build_ids = sources.sources.iter().map(|source| source.build_id.clone()).collect();
    bind(&mut target);
    with_historical_browser_support(|_| {
        for previous in [&regular, &special] {
            assert_eq!(target.classify_program_only_transition(previous), Ok(ProgramOnlyTransition::ReviewedBrowserModuleV2));
            let exact = &target.activation.as_ref().unwrap().validated_from_build_ids;
            let mut extra = exact.clone();
            extra.push("f".repeat(64));
            for builds in [exact.iter().rev().cloned().collect(), vec![previous.build_id.clone().unwrap()], extra] {
                let mut wrong = target.clone();
                wrong.activation.as_mut().unwrap().validated_from_build_ids = builds;
                bind(&mut wrong);
                assert_eq!(wrong.classify_program_only_transition(previous), Err("maintenance.compatible_combination_not_approved".into()));
            }
        }
        let mut wrong = target.clone();
        wrong.version = "0.1.10".into();
        bind(&mut wrong);
        assert!(wrong.classify_program_only_transition(&special).is_err());
        let mut unproved = special.clone();
        unproved.manifest_sha256 = Some("e".repeat(64));
        assert!(target.classify_program_only_transition(&unproved).is_err());
    });
    assert!(target.validate_update_package().is_err(), "historical fixture is not a current candidate");
    with_reviewed_019_support(|support| assert_reviewed_first_switch(target, regular, special, support));
}

fn assert_reviewed_first_switch(mut target: PortableRelease, regular: PortableRelease, special: PortableRelease,
    support: &MaintenanceSupport) {
    target.maintenance = Some(support.clone());
    bind(&mut target);
    target.validate_update_package().unwrap();
    for previous in [&regular, &special] {
        let declared = if cfg!(windows) && target_review::BROWSER_MODULE_V2_OWNER_FORWARD.is_some() {
            Ok(ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward)
        } else { Err(OWNER_MIGRATION_UNSUPPORTED.into()) };
        assert_eq!(target.classify_program_only_transition(previous), declared);
    }
    let mut wrong = target.clone();
    wrong.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "f".repeat(64);
    bind(&mut wrong);
    assert!(wrong.classify_program_only_transition(&regular).is_err());
    for edit in [
        |release: &mut PortableRelease| release.version = "0.1.10".into(),
        |release: &mut PortableRelease| release.release_role = Some("upgrade_probe".into()),
        |release: &mut PortableRelease| release.activation.as_mut().unwrap().startup_protocol = 1,
        |release: &mut PortableRelease| release.activation.as_mut().unwrap().validated_from_build_ids.reverse(),
        |release: &mut PortableRelease| release.activation.as_mut().unwrap().validated_from_build_ids.truncate(1),
        |release: &mut PortableRelease| release.activation.as_mut().unwrap().validated_from_build_ids.push("f".repeat(64)),
        |release: &mut PortableRelease| release.temporary_auth_bypass_capable = true,
    ] {
        let mut wrong = target.clone();
        edit(&mut wrong);
        bind(&mut wrong);
        assert!(wrong.classify_program_only_transition(&regular).is_err());
    }
    let mut impersonator = regular;
    impersonator.manifest_sha256 = Some("f".repeat(64));
    assert!(target.classify_program_only_transition(&impersonator).is_err());
    let mut same_version = target.clone();
    same_version.activation.as_mut().unwrap().validated_from_build_ids = vec![target.build_id.clone().unwrap()];
    bind(&mut same_version);
    assert!(same_version.classify_program_only_transition(&target).is_err(),
        "equal version and contracts do not approve an independent directed replacement");
}

#[test]
fn special_and_regular_p17_recovery_catalogs_preserve_the_historical_transition() {
    let compressed = include_bytes!("../../../tests/fixtures/p17-0.1.2/yichen-release-manifest.json.gz");
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(compressed.as_slice()).read_to_end(&mut bytes).unwrap();
    let previous = PortableRelease::decode_manifest(&bytes).unwrap();
    let source = ReviewedSources::bundled().unwrap().source(&previous).unwrap();
    let projections = predecessor_projections();
    let migrated = ProgramOnlyTransition::ReviewedP17DeferredServerMigration;
    assert_eq!(reviewed_regular_p17_catalog(&previous), Ok(migrated));
    assert_eq!(projections.special.validated_from_build_ids, [source.build_id.as_str()]);
    assert_eq!(classify_reviewed_catalog_transition(source, previous.maintenance.as_ref().unwrap(),
        &projections.special.support, &target_review::REVIEWED_0_1_8_SPECIAL), Ok(migrated));
}

#[test]
fn only_the_server_schema_step_is_allowed() {
    let mut old = support();
    let mut new = old.clone();
    new.owner_schema_matrix["database_scopes"]["workspace"]["modules"][0]["target_version"] = 36.into();
    assert!(only_server_schema_step(&old, &new));
    new.owner_schema_matrix["database_scopes"]["workspace"]["modules"][1]["target_version"] = 2.into();
    assert!(!only_server_schema_step(&old, &new));
    old.owner_schema_matrix["database_scopes"]["workspace"]["modules"][1]["module"] = "yichen.server".into();
    new.owner_schema_matrix["database_scopes"]["workspace"]["modules"][1]["module"] = "yichen.server".into();
    assert!(!only_server_schema_step(&old, &new));
}

fn support() -> MaintenanceSupport {
    MaintenanceSupport { schema_version: 3, postgres_major_version: 17, design_layout_version: 5,
        helper: super::super::HELPER_PATH.into(), sidecar_schema_matrix: None, persistent_owner_catalog: None,
        owner_schema_matrix: serde_json::json!({"database_scopes":{"workspace":{"modules":[
            {"module":"yichen.server","target_version":35}, {"module":"yichen.jobs","target_version":1}]}}}) }
}

#[test]
fn post_bootstrap_rebind_cannot_change_an_owner_contract() {
    let before = PersistentOwnerCatalog::bundled().unwrap();
    let id = before.source_bindings[0].source_id.as_str();
    let mut after = before.clone();
    after.source_bindings[0].sha256 = "f".repeat(64);
    assert!(exact_catalog_rebind(before, &after, &[id]));
    assert!(!exact_catalog_rebind(before, &after, &[]));
    let mut wrong = after.clone();
    wrong.source_bindings[0].selector.push_str(".other");
    assert!(!exact_catalog_rebind(before, &wrong, &[id]));
    let mut wrong = after.clone();
    wrong.roots[0].path_template.push_str("/other");
    assert!(!exact_catalog_rebind(before, &wrong, &[id]));
    let mut wrong = after;
    wrong.owners[0].leaves[0].root_binding.paths.push("other".into());
    assert!(!exact_catalog_rebind(before, &wrong, &[id]));
}

fn retained(env: &str) -> PortableRelease {
    let root = PathBuf::from(std::env::var_os(env).expect(env));
    PortableRelease::read(&root).unwrap()
}

fn bind(release: &mut PortableRelease) {
    release.manifest_sha256 = None;
    release.build_id = None;
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&release).unwrap())));
}

#[cfg(windows)]
fn formal_test_release(version: &str, support: MaintenanceSupport, sources: Vec<String>) -> PortableRelease {
    use super::super::{ReleaseFile, fast_program::STARTUP_MEMBERS};
    let files = STARTUP_MEMBERS.into_iter().chain(crate::activation::REQUIRED_ROOT_SCRIPTS)
        .chain(["release-source-inputs.json"]).map(|path| ReleaseFile {
            path: path.into(), size_bytes: 1, sha256: "f".repeat(64),
        }).collect::<Vec<_>>();
    let mut release: PortableRelease = serde_json::from_value(serde_json::json!({
        "schema_version": 2, "product": "\u{6613}\u{8fb0}", "version": version, "platform": "windows-x86_64",
        "executable": "yichen.exe", "data_directory": "data", "distribution": "portable-release",
        "package_profile": "internal", "release_channel": "internal", "release_role": "update",
        "built_at_utc": "test-only", "activation": {"schema_version": 1, "startup_protocol": 2,
            "maintenance_policy": "program_only_no_migration", "selection": "whole_release", "validated_from_build_ids": sources},
        "maintenance": support, "program_files": files,
    })).unwrap();
    bind(&mut release);
    PortableRelease::decode_manifest(&serde_json::to_vec(&release).unwrap()).unwrap()
}

#[cfg(windows)]
fn formal_test_legacy_review(desktop: &PortableRelease) -> formal_upgrade::Policy {
    formal_upgrade::Policy::parse(&serde_json::json!({
        "schema_version": 1, "target_version": "0.2.0",
        "target_support_sha256": digest(desktop.maintenance.as_ref().unwrap()).unwrap(),
        "desktop_source": {"version": desktop.version, "build_id": desktop.build_id, "manifest_sha256": desktop.manifest_sha256()},
    }).to_string(), BrowserModulePredecessors::bundled().unwrap()).unwrap()
}

#[cfg(windows)]
fn formal_test_review(support: Option<&MaintenanceSupport>) -> formal_upgrade::Policy {
    formal_upgrade::Policy::parse(&serde_json::json!({
        "schema_version": 2, "target_version": "0.2.0",
        "target_support_sha256": support.and_then(digest),
    }).to_string(), BrowserModulePredecessors::bundled().unwrap()).unwrap()
}

#[cfg(windows)]
#[test]
fn formal_legacy_exercise_requires_a_separate_exact_review() {
    let sources = BrowserModulePredecessors::bundled().unwrap();
    let setup = sources.sources.iter().map(|source| source.build_id.clone()).collect::<Vec<_>>();
    let support = current_browser_support();
    let previous = formal_test_release("0.1.9", support.clone(), setup.clone());
    let review = formal_test_legacy_review(&previous);
    let all = setup.iter().cloned().chain([previous.build_id.clone().unwrap()]).collect::<Vec<_>>();
    let target = formal_test_release("0.2.0", support.clone(), all.clone());
    let classify = |from: &PortableRelease, to: &PortableRelease| formal_upgrade::classify_review(from, to,
        from.maintenance.as_ref().unwrap(), to.maintenance.as_ref().unwrap(), sources, &review);
    assert_eq!(classify(&previous, &target), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    let baseline = formal_test_release("0.2.0", support.clone(), setup.clone());
    assert!(baseline.classify_program_only_transition(&previous).is_err(),
        "the formal baseline does not declare the internal exercise as a predecessor");
    assert!(formal_upgrade::verify_desktop_source(&previous).is_err());
    let mut raw = serde_json::to_vec(&previous).unwrap();
    raw.extend(b"\n");
    let changed_bytes = PortableRelease::decode_manifest(&raw).unwrap();
    assert_eq!(changed_bytes.build_id, previous.build_id);
    assert!(classify(&changed_bytes, &target).is_err());
    for version in ["0.2.0+local", "0.2.0-rc.1"] {
        let alias = formal_test_release(version, support.clone(), all.clone());
        assert!(alias.classify_program_only_transition(&previous).is_err());
    }
    for declared in [vec![previous.build_id.clone().unwrap()], all.iter().rev().cloned().collect()] {
        assert!(classify(&previous, &formal_test_release("0.2.0", support.clone(), declared)).is_err());
    }
    let mut altered = support;
    altered.persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "e".repeat(64);
    assert!(classify(&previous, &formal_test_release("0.2.0", altered, all)).is_err());
}

#[cfg(windows)]
#[test]
#[ignore = "requires both exact retained 0.1.8 program manifests; no applications are started"]
fn formal_upgrade_setup_uses_only_both_retained_sources_with_a_separate_target_review() {
    with_test_support(crate::manifest::local_020_to_021::archived_support_fixture(), |_| formal_upgrade_setup_exact_archived_profile());
}

fn formal_upgrade_setup_exact_archived_profile() {
    let regular = retained("YICHEN_BROWSER_REGULAR_RETAINED_PROGRAM");
    let special = retained("YICHEN_BROWSER_SPECIAL_RETAINED_PROGRAM");
    let sources = BrowserModulePredecessors::bundled().unwrap();
    let setup = sources.sources.iter().map(|source| source.build_id.clone()).collect::<Vec<_>>();
    let support = current_browser_support();
    let review = formal_test_review(Some(&support));
    let unreviewed = formal_test_review(None);
    let target = formal_test_release("0.2.0", support.clone(), setup.clone());
    let published: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../architecture/reviewed_formal_upgrade_0_2_0.json")).unwrap();
    let bundled_outcome = if published["target_support_sha256"].is_null() {
        Err("maintenance.formal_upgrade_review_required".into())
    } else {
        assert_eq!(published["target_support_sha256"].as_str(), digest(&support).as_deref());
        Ok(ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward)
    };
    let desktop = formal_test_release("0.1.9", support.clone(), setup.clone());
    let triple = setup.iter().cloned().chain([desktop.build_id.clone().unwrap()]).collect::<Vec<_>>();
    let classify = |from: &PortableRelease, to: &PortableRelease| formal_upgrade::classify_review(from, to,
        from.maintenance.as_ref().unwrap(), to.maintenance.as_ref().unwrap(), sources, &review);
    for original in [&regular, &special] {
        assert_eq!(target.classify_program_only_transition(original), bundled_outcome);
        assert_eq!(formal_upgrade::classify_review(original, &target, original.maintenance.as_ref().unwrap(),
            &support, sources, &unreviewed), Err("maintenance.formal_upgrade_review_required".into()));
        assert_eq!(classify(original, &target), Ok(ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward));
        let mut changed_bytes = original.clone();
        changed_bytes.manifest_sha256 = Some("f".repeat(64));
        assert!(classify(&changed_bytes, &target).is_err());
        for invalid in [setup[..1].to_vec(), setup.iter().rev().cloned().collect(), triple.clone()] {
            let changed = formal_test_release("0.2.0", support.clone(), invalid);
            assert!(classify(original, &changed).is_err());
        }
    }
    assert!(classify(&desktop, &target).is_err(), "the internal exercise is never a production Setup source");
}

#[cfg(windows)]
#[test]
fn server_declared_short_slot_edges_do_not_depend_on_a_compiled_version_or_review() {
    let support = current_browser_support();
    let baseline = formal_test_release("0.2.0", support.clone(), vec!["a".repeat(64)]);
    let successor = |from: &PortableRelease, version: &str, support: MaintenanceSupport| {
        formal_test_release(version, support, vec![from.build_id.clone().unwrap()])
    };
    let bridge = successor(&baseline, "0.3.0", support.clone());
    let latest = successor(&bridge, "0.3.1", support.clone());
    let distant = successor(&baseline, "12.42.0", support.clone());
    for (from, to) in [(&baseline, &bridge), (&bridge, &latest), (&baseline, &distant)] {
        assert_eq!(to.classify_program_only_transition(from), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    }
    assert!(latest.classify_program_only_transition(&baseline).is_err(), "latest declares the bridge only");
    for version in ["0.1.9", "0.2.0", "0.3.1-rc.1", "0.3.1+alternate"] {
        assert!(successor(&baseline, version, support.clone()).classify_program_only_transition(&baseline).is_err());
    }
    let mut changed = support;
    changed.owner_schema_matrix["database_scopes"]["workspace"]["modules"][0]["target_version"] = 65535.into();
    assert_eq!(successor(&baseline, "0.3.0", changed).classify_program_only_transition(&baseline),
        Err("maintenance.owner_migration_requires_supported_validator".into()));
}

#[cfg(windows)]
#[test]
fn internal_022_to_023_program_only_edge_requires_stable_exact_installed_source() {
    let support = current_browser_support();
    let source = formal_test_release("0.2.2", support.clone(), vec!["a".repeat(64)]);
    let target = |source: &PortableRelease| formal_test_release("0.2.3", support.clone(),
        vec![source.build_id.clone().unwrap()]);
    let next = target(&source);
    assert_eq!(next.classify_program_only_transition(&source), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));

    let other = formal_test_release("0.2.2", support.clone(), vec!["b".repeat(64)]);
    assert_eq!(next.classify_program_only_transition(&other), Err("maintenance.compatible_combination_not_approved".into()));
    for version in ["0.2.2-rc.1", "0.2.2+unreviewed"] {
        let unstable = formal_test_release(version, support.clone(), vec!["a".repeat(64)]);
        assert_eq!(target(&unstable).classify_program_only_transition(&unstable),
            Err("maintenance.owner_migration_requires_supported_validator".into()));
    }
}

#[test]
fn internal_reviewed_release_lineage_preserves_prior_rows_and_pins_current_catalog() {
    let bootstrap = ReviewedSources::historical().unwrap();
    let predecessor = ReviewedSources::predecessor().unwrap();
    let previous_delivery = ReviewedSources::previous_delivery().unwrap();
    let latest_archive = ReviewedSources::latest_archive().unwrap();
    let current = ReviewedSources::bundled().unwrap();
    assert_eq!(bootstrap.target_version, "0.1.4");
    assert_eq!(predecessor.target_version, "0.1.5");
    assert_eq!(previous_delivery.target_version, "0.1.6");
    assert_eq!(latest_archive.target_version, "0.1.7");
    assert_eq!(current.target_version, "0.1.8");
    assert_eq!(current.sources.iter().map(|source| source.version.as_str()).collect::<Vec<_>>(),
        ["0.1.2", "0.1.3", "0.1.4", "0.1.5", "0.1.6", "0.1.7"]);
    assert!(predecessor.extends(bootstrap));
    assert!(previous_delivery.extends(predecessor));
    assert!(latest_archive.extends(previous_delivery));
    assert!(current.extends(latest_archive));
    assert_eq!(current.sources.last().unwrap().catalog_sha256, target_review::REVIEWED_0_1_7.catalog_sha256);
    let current_support = current_browser_support();
    let bundled = current_support.persistent_owner_catalog.as_ref().unwrap();
    bundled.validate().unwrap();
    assert!(!reviewed_browser_catalog(bundled).unwrap(), "a fresh catalog cannot inherit the historical upgrade pin");
    let historical = historical_browser_support();
    let historical_catalog = historical.persistent_owner_catalog.as_ref().unwrap();
    assert_eq!(digest(historical_catalog).as_deref(), Some(target_review::BROWSER_MODULE_V2_CATALOG_SHA256));
    let predecessors = BrowserModulePredecessors::bundled().unwrap();
    let projections = predecessor_projections();
    for (index, projection) in [&projections.regular, &projections.special].into_iter().enumerate() {
        let source = &predecessors.sources[index];
        assert!(source.matches_identity(&projection.version, Some(&projection.build_id), Some(&projection.manifest_sha256)));
        verify_reviewed_source_support(source, &projection.support).unwrap();
        assert!(only_browser_switch_schema_steps(&projection.support, historical));
        assert!(!only_browser_switch_schema_steps(&projection.support, &current_support));
        let before = projection.support.persistent_owner_catalog.as_ref().unwrap();
        assert!(exact_browser_catalog_delta(before, historical_catalog, index == 1));
        assert!(!exact_browser_catalog_delta(before, bundled, index == 1));
    }
}

#[test]
fn internal_historical_browser_catalog_scope_is_thread_local_and_unwind_safe() {
    let current = PersistentOwnerCatalog::bundled().unwrap();
    let historical = historical_browser_support().persistent_owner_catalog.as_ref().unwrap();
    assert_ne!(current, historical);
    with_historical_browser_support(|_| {
        assert!(std::ptr::eq(PersistentOwnerCatalog::bundled().unwrap(), historical));
        std::thread::spawn(move || {
            assert!(std::ptr::eq(PersistentOwnerCatalog::bundled().unwrap(), current));
        }).join().unwrap();
    });
    assert!(std::ptr::eq(PersistentOwnerCatalog::bundled().unwrap(), current));
    assert!(std::panic::catch_unwind(|| with_historical_browser_support::<()>(|_| panic!("synthetic fixture unwind"))).is_err());
    assert!(std::ptr::eq(PersistentOwnerCatalog::bundled().unwrap(), current));
}

#[test]
fn internal_support_log_projection_preserves_all_other_owner_contracts() {
    let retained = predecessor_projections();
    for (fixture, review) in [(&retained.regular, &target_review::REVIEWED_0_1_8_REGULAR),
        (&retained.special, &target_review::REVIEWED_0_1_8_SPECIAL)] {
        let catalog = fixture.support.persistent_owner_catalog.as_ref().unwrap();
        assert!(review.declares_support_logs);
        assert_eq!(digest(catalog).as_deref(), Some(review.catalog_sha256));
        let previous_shape = project_catalog_without_added_support_logs(catalog).unwrap();
        let mut expected = catalog.clone();
        expected.source_bindings.retain(|binding| !["s0358", "s0359", "s0360", "s0361", "s0362"]
            .contains(&binding.source_id.as_str()));
        expected.owners.retain(|owner| owner.owner != "yichen.diagnostics");
        expected.owners.iter_mut().find(|owner| owner.owner == "beichen.evidence").unwrap()
            .leaves.retain(|leaf| leaf.leaf_id != "system-events");
        assert_eq!(previous_shape, expected);
        assert!(project_catalog_without_added_support_logs(&previous_shape).is_none());

        let mut changed = catalog.clone();
        let evidence = changed.owners.iter_mut().find(|owner| owner.owner == "beichen.evidence").unwrap();
        evidence.leaves.iter_mut().find(|leaf| leaf.leaf_id == "full-trace").unwrap()
            .root_binding.paths[0].push_str(".unexpected");
        assert!(!exact_catalog_rebind(&previous_shape, &project_catalog_without_added_support_logs(&changed).unwrap(), &[]));

        let diagnostics = changed.owners.iter_mut().find(|owner| owner.owner == "yichen.diagnostics").unwrap();
        let mut workbench = diagnostics.leaves[0].clone();
        workbench.leaf_id = "workbench-support-log".into();
        workbench.root_binding.paths = vec!["logs/llm_workbench/support/workbench-support-{id}.jsonl".into()];
        diagnostics.leaves.push(workbench);
        assert!(project_catalog_without_added_support_logs(&changed).is_none());
    }
}

#[test]
#[ignore = "requires the exact p17, p18, p19 a04, p20, p21 and p22 program manifests outside the source export"]
fn p17_retained_manifest_and_reviewed_target_contract() {
    let p17 = retained("YICHEN_P17_RETAINED_PROGRAM");
    let p18 = retained("YICHEN_P18_RETAINED_PROGRAM");
    let a04 = retained("YICHEN_P19_RETAINED_PROGRAM");
    let p20 = retained("YICHEN_P20_RETAINED_PROGRAM");
    let p21 = retained("YICHEN_P21_RETAINED_PROGRAM");
    let p22 = retained("YICHEN_P22_RETAINED_PROGRAM");
    let historical = ReviewedSources::historical().unwrap();
    let family = ReviewedSources::bundled().unwrap();
    for previous in [&p17, &p18, &a04, &p20, &p21, &p22] {
        family.source(previous).expect("exact retained source");
        previous.validate_previous_package().unwrap();
    }
    let migrated = ProgramOnlyTransition::ReviewedP17DeferredServerMigration;
    assert_eq!(a04.classify_program_only_transition(&p17), Ok(migrated));
    assert!(a04.classify_program_only_transition(&p18).is_err());

    let mut dual = a04.clone();
    dual.activation.as_mut().unwrap().validated_from_build_ids =
        historical.sources.iter().map(|source| source.build_id.clone()).collect();
    bind(&mut dual);
    let new = dual.maintenance.as_ref().unwrap();
    for old in [&p17, &p18] {
        assert!(admits_historical(old, &dual, old.maintenance.as_ref().unwrap(), new).unwrap(),
            "the historical catalog and declared two-source plan are still understood");
        assert!(dual.classify_program_only_transition(old).is_err(), "only the retained archived build is eligible now");
    }
    let mut unsealed_singleton = a04.clone();
    bind(&mut unsealed_singleton);
    assert!(unsealed_singleton.classify_program_only_transition(&p17).is_err());
    let mut changed = dual;
    changed.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "f".repeat(64);
    bind(&mut changed);
    assert!(changed.classify_program_only_transition(&p17).is_err());

    assert_eq!(p20.classify_program_only_transition(&p17), Ok(migrated));
    assert_eq!(p20.classify_program_only_transition(&p18), Ok(migrated));
    assert_eq!(p20.classify_program_only_transition(&a04), Ok(ProgramOnlyTransition::SameContract));
    let mut unsealed_p20 = p20.clone();
    unsealed_p20.manifest_sha256 = Some("f".repeat(64));
    assert!(unsealed_p20.classify_program_only_transition(&p17).is_err());
    assert_eq!(p21.classify_program_only_transition(&p17), Ok(migrated));
    assert_eq!(p21.classify_program_only_transition(&p18), Ok(migrated));
    assert_eq!(p21.classify_program_only_transition(&a04), Ok(ProgramOnlyTransition::SameContract));
    assert_eq!(p21.classify_program_only_transition(&p20), Ok(ProgramOnlyTransition::SameContract));
    let mut unsealed_p21 = p21.clone();
    unsealed_p21.manifest_sha256 = Some("f".repeat(64));
    assert!(unsealed_p21.classify_program_only_transition(&p17).is_err());
    assert_eq!(p22.classify_program_only_transition(&p17), Ok(migrated));
    assert_eq!(p22.classify_program_only_transition(&p18), Ok(migrated));
    for old in [&a04, &p20, &p21] {
        assert_eq!(p22.classify_program_only_transition(old), Ok(ProgramOnlyTransition::SameContract));
    }
    let mut unsealed_p22 = p22.clone();
    unsealed_p22.manifest_sha256 = Some("f".repeat(64));
    assert!(unsealed_p22.classify_program_only_transition(&p21).is_err());

    let mut target = a04.clone();
    target.version = family.target_version.clone();
    target.activation.as_mut().unwrap().validated_from_build_ids =
        family.sources.iter().map(|source| source.build_id.clone()).collect();
    target.maintenance.as_mut().unwrap().persistent_owner_catalog = Some(PersistentOwnerCatalog::bundled().unwrap().clone());
    bind(&mut target);
    assert_eq!(target.classify_program_only_transition(&p17), Ok(migrated));
    assert_eq!(target.classify_program_only_transition(&p18), Ok(migrated));
    assert_eq!(target.classify_program_only_transition(&a04), Ok(ProgramOnlyTransition::SameContract));
    assert_eq!(target.classify_program_only_transition(&p20), Ok(ProgramOnlyTransition::SameContract));
    assert_eq!(target.classify_program_only_transition(&p21), Ok(ProgramOnlyTransition::SameContract));
    assert_eq!(target.classify_program_only_transition(&p22), Ok(ProgramOnlyTransition::SameContract));

    let mut wrong = p20.clone();
    wrong.manifest_sha256 = Some("f".repeat(64));
    assert!(target.classify_program_only_transition(&wrong).is_err(), "same version and ID are not enough");
    wrong = a04.clone();
    wrong.version = "0.1.1".into();
    assert!(target.classify_program_only_transition(&wrong).is_err());
    let mut wrong = target.clone();
    wrong.activation.as_mut().unwrap().validated_from_build_ids.reverse();
    bind(&mut wrong);
    assert!(wrong.classify_program_only_transition(&a04).is_err(), "the ordered signed source set is exact");
    wrong = target.clone();
    wrong.activation.as_mut().unwrap().validated_from_build_ids.pop();
    bind(&mut wrong);
    assert!(wrong.classify_program_only_transition(&a04).is_err(), "every reviewed source is required even for an older build");
    wrong = target.clone();
    wrong.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[0].target_version += 1;
    bind(&mut wrong);
    assert!(wrong.classify_program_only_transition(&a04).is_err());
    wrong = target.clone();
    wrong.maintenance.as_mut().unwrap().owner_schema_matrix["database_scopes"]["workspace"]["modules"][0]["target_version"] = 42.into();
    bind(&mut wrong);
    assert!(wrong.classify_program_only_transition(&p18).is_err());
    assert!(wrong.classify_program_only_transition(&a04).is_err());
    wrong = target.clone();
    wrong.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "f".repeat(64);
    bind(&mut wrong);
    assert!(wrong.classify_program_only_transition(&p20).is_err(), "an unreviewed catalog rebind is not same contract");
    wrong = target.clone();
    let catalog = wrong.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap();
    catalog.owners.iter_mut().find(|owner| owner.owner == "yichen.diagnostics").unwrap()
        .leaves[0].root_binding.paths[0].push_str(".unexpected");
    bind(&mut wrong);
    assert!(wrong.classify_program_only_transition(&p21).is_err(), "a changed log path is not a reviewed addition");
    assert!(wrong.classify_program_only_transition(&p22).is_err(), "an existing log path must compare unchanged");
    let mut future = semver::Version::parse(&target.version).unwrap();
    future.patch += 1;
    target.version = future.to_string();
    bind(&mut target);
    assert!(target.classify_program_only_transition(&p17).is_err(), "the review does not admit a future release");
    assert!(target.classify_program_only_transition(&p20).is_err());
}
