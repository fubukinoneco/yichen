use super::*;
use crate::manifest::{classify_verified_setup_transition, fast_program::STARTUP_MEMBERS};
use serde_json::{Value, json};
use std::path::Path;

const POSTGRES_EVIDENCE: [&str; 2] = [
    "postgres:workspace/yichen.server",
    "postgres:workspace/yichen.xingshi.formal",
];

pub(in crate::manifest) fn current_support() -> MaintenanceSupport {
    MaintenanceSupport {
        schema_version: 3,
        postgres_major_version: 17,
        design_layout_version: 5,
        helper: HELPER_PATH.into(),
        owner_schema_matrix: serde_json::from_str(include_str!(
            "../../../../../architecture/release_schema_matrix.json"
        ))
        .unwrap(),
        sidecar_schema_matrix: Some(
            serde_json::from_str(include_str!(
                "../../../../../architecture/sidecar_schema_matrix.json"
            ))
            .unwrap(),
        ),
        persistent_owner_catalog: Some(PersistentOwnerCatalog::bundled().unwrap().clone()),
    }
}

fn workspace_modules(support: &mut MaintenanceSupport) -> &mut Vec<Value> {
    support
        .owner_schema_matrix
        .pointer_mut("/database_scopes/workspace/modules")
        .unwrap()
        .as_array_mut()
        .unwrap()
}

fn module_row<'a>(support: &'a mut MaintenanceSupport, name: &str) -> &'a mut Value {
    workspace_modules(support)
        .iter_mut()
        .find(|row| row["module"] == name)
        .unwrap()
}

pub(in crate::manifest) fn seal(mut release: PortableRelease) -> PortableRelease {
    release.build_id = None;
    release.build_id = Some(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&release).unwrap())
    ));
    PortableRelease::decode_manifest(&serde_json::to_vec(&release).unwrap()).unwrap()
}

pub(in crate::manifest) fn package(version: &str, support: &MaintenanceSupport, sources: &[&str]) -> PortableRelease {
    let paths = STARTUP_MEMBERS
        .into_iter()
        .chain(crate::activation::REQUIRED_ROOT_SCRIPTS)
        .chain(["release-source-inputs.json", crate::builtin_models::CATALOG]);
    let input = json!({
        "schema_version": 2, "product": "\u{6613}\u{8fb0}", "version": version, "platform": "windows-x86_64",
        "distribution": "portable-release", "executable": "yichen.exe", "data_directory": "data",
        "package_profile": "internal", "release_channel": "internal", "release_role": "update",
        "temporary_auth_bypass_capable": false, "built_at_utc": "2026-12-14T00:00:00Z",
        "maintenance": support, "activation": {"schema_version": 1, "startup_protocol": SHORT_STARTUP_PROTOCOL,
            "maintenance_policy": "program_only_no_migration", "selection": "whole_release", "validated_from_build_ids": sources},
        "program_files": paths.map(|path| json!({"path":path,"size_bytes":1,"sha256":"f".repeat(64)})).collect::<Vec<_>>(),
    });
    seal(PortableRelease::decode_manifest(&serde_json::to_vec(&input).unwrap()).unwrap())
}

// Test-only evidence proves the classifier shape, never owner approval.
fn fixture_review(old: &MaintenanceSupport, new: &MaintenanceSupport) -> Value {
    let mut items = affected_items(
        old.persistent_owner_catalog.as_ref().unwrap(),
        new.persistent_owner_catalog.as_ref().unwrap(),
    )
    .unwrap();
    items.extend(POSTGRES_EVIDENCE.map(str::to_owned));
    json!({"schema_version": 1, "source_build_id": SOURCE_BUILD, "source_manifest_sha256": SOURCE_MANIFEST,
        "target_version": TARGET_VERSION, "target_support_sha256": support_digest(new).unwrap(),
        "evidence": items.into_iter().map(|item| json!({"item":item,"evidence_sha256":"e".repeat(64)})).collect::<Vec<_>>()})
}

#[test]
fn reserved_pair_cannot_enter_by_same_contract_or_an_alternate_setup() {
    let support = current_support();
    let prior = package(SOURCE_VERSION, &support, &[&"1".repeat(64)]);
    let declared = package(TARGET_VERSION, &support, &[SOURCE_BUILD]);
    declared.validate_update_package().unwrap();
    assert_eq!(
        declared.classify_program_only_transition(&prior),
        Err(VERIFIED_SETUP_REQUIRED.into())
    );
    assert_eq!(
        classify_verified_setup_transition(&declared, &prior),
        Err(UNAPPROVED.into())
    );

    let alternate = package(
        TARGET_VERSION,
        &support,
        &[prior.build_id.as_deref().unwrap()],
    );
    assert!(
        !reserves(&prior, &alternate),
        "leave unrelated ordinary edges to their established rules"
    );
    assert_eq!(
        classify_verified_setup_transition(&alternate, &prior),
        Err(UNAPPROVED.into())
    );

    let mut id_only = prior.clone();
    id_only.build_id = Some(SOURCE_BUILD.into());
    assert!(!validate_archived_source(&id_only, &support).unwrap());
    for version in [TARGET_VERSION, "0.2.4-rc.1", "0.2.4+other"] {
        let alias = package(version, &support, &[prior.build_id.as_deref().unwrap()]);
        assert_eq!(
            alias.classify_program_only_transition(&id_only),
            Err(VERIFIED_SETUP_REQUIRED.into())
        );
        assert_eq!(
            classify_verified_setup_transition(&alias, &id_only),
            Err(UNAPPROVED.into())
        );
    }

    let mut fresh = package(TARGET_VERSION, &support, &[]);
    fresh.release_role = Some("baseline".into());
    seal(fresh).validate_update_package().unwrap();
    assert!(ProgramOnlyTransition::ReviewedLocal023To024.uses_browser_module_v2_scope());
    assert!(!ProgramOnlyTransition::ReviewedLocal023To024.is_browser_module_v2_first_switch());
}

#[test]
fn review_requires_both_exact_database_advances_and_complete_evidence() {
    let after = current_support();
    let mut before = after.clone();
    module_row(&mut before, "yichen.server")["target_version"] = 36.into();
    module_row(&mut before, "yichen.xingshi.formal")["target_version"] = 6.into();
    assert!(only_reviewed_database_advances(&before, &after));
    assert!(!only_reviewed_database_advances(&after, &before));
    for (module, version) in [
        ("yichen.server", 36),
        ("yichen.server", 38),
        ("yichen.xingshi.formal", 6),
        ("yichen.xingshi.formal", 7),
    ] {
        let mut wrong_target = after.clone();
        module_row(&mut wrong_target, module)["target_version"] = version.into();
        assert!(!only_reviewed_database_advances(&before, &wrong_target));
    }
    let mut wrong_source = before.clone();
    module_row(&mut wrong_source, "yichen.server")["target_version"] = 35.into();
    assert!(!only_reviewed_database_advances(&wrong_source, &after));
    let mut ambiguous_source = before.clone();
    let duplicate_server = module_row(&mut ambiguous_source, "yichen.server").clone();
    workspace_modules(&mut ambiguous_source).push(duplicate_server);
    assert!(!only_reviewed_database_advances(&ambiguous_source, &after));

    let mut other_database = after.clone();
    module_row(&mut other_database, "yichen.jobs")["target_version"] = 99.into();
    assert!(!only_reviewed_database_advances(&before, &other_database));
    let mut other_sidecar = after.clone();
    other_sidecar
        .sidecar_schema_matrix
        .as_mut()
        .unwrap()
        .families[0]
        .target_version += 1;
    assert!(!only_reviewed_database_advances(&before, &other_sidecar));

    let catalog = before.persistent_owner_catalog.as_mut().unwrap();
    let first_binding = &mut catalog.source_bindings[0];
    first_binding.sha256 = if first_binding.sha256 == "b".repeat(64) {
        "c"
    } else {
        "b"
    }
    .repeat(64);
    let template = fixture_review(&before, &after);
    assert!(
        Review::parse(&template.to_string())
            .unwrap()
            .admits(&before, &after)
    );

    for item in POSTGRES_EVIDENCE {
        let mut missing = template.clone();
        missing["evidence"]
            .as_array_mut()
            .unwrap()
            .retain(|row| row["item"] != item);
        assert!(
            !Review::parse(&missing.to_string())
                .unwrap()
                .admits(&before, &after)
        );
    }
    let mut wrong_digest = template.clone();
    wrong_digest["target_support_sha256"] = "9".repeat(64).into();
    assert!(
        !Review::parse(&wrong_digest.to_string())
            .unwrap()
            .admits(&before, &after)
    );

    let mut bad = template.clone();
    bad["evidence"][0]["evidence_sha256"] = "not-a-digest".into();
    assert!(Review::parse(&bad.to_string()).is_err());
    let evidence = bad["evidence"].as_array_mut().unwrap();
    evidence[0] = template["evidence"][0].clone();
    evidence.insert(0, template["evidence"][0].clone());
    assert!(Review::parse(&bad.to_string()).is_err());
    let mut hold = template;
    hold["target_support_sha256"] = Value::Null;
    assert!(Review::parse(&hold.to_string()).is_err());
    hold["evidence"] = json!([]);
    assert!(
        !Review::parse(&hold.to_string())
            .unwrap()
            .admits(&before, &after)
    );
}

#[test]
#[ignore = "reads only the retained exact W23T03 and Q1 program manifests, never Data"]
fn retained_w23t03_bytes_bind_readback_and_the_reviewed_setup_edge() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/yichen-0.2.3-w23t03/program");
    let previous = PortableRelease::read(&root).unwrap();
    let old = previous.maintenance.as_ref().unwrap();
    let candidate = PortableRelease::read(&Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../build/q1/build/p")).unwrap();
    let new = candidate.maintenance.as_ref().unwrap().clone();
    assert_eq!(candidate.manifest_sha256(), Some("97dfb1ef3929691d07a667fdd805b0dbdd4d805f43a3d8e1c7d7b3d0dcf0032c"));
    assert!(validate_archived_source(&previous, old).unwrap());
    previous.validate_previous_package().unwrap();
    assert!(
        previous.validate_update_package().is_err(),
        "readability is not new-install admission of the old tree"
    );

    let review = Review::bundled().unwrap();
    candidate.validate_previous_package().unwrap();
    assert!(only_reviewed_database_advances(old, &new));
    assert!(review.admits(old, &new));
    assert!(!review.admits(old, &current_support()));
    // The archived Setup was approved for its own reader, not this new catalog.
    assert_eq!(
        classify_review(&candidate, &previous, review),
        Err(UNAPPROVED.into())
    );
    assert_eq!(
        candidate.classify_program_only_transition(&previous),
        Err(VERIFIED_SETUP_REQUIRED.into())
    );
    assert_eq!(
        classify_verified_setup_transition(&candidate, &previous),
        Err(UNAPPROVED.into())
    );

    let mut changed_bytes = serde_json::to_vec(&previous).unwrap();
    changed_bytes.push(b' ');
    let changed = PortableRelease::decode_manifest(&changed_bytes).unwrap();
    assert_eq!(changed.build_id, previous.build_id);
    assert_ne!(changed.manifest_sha256(), previous.manifest_sha256());
    assert!(changed.validate_previous_package().is_err());
    assert_eq!(
        classify_review(&candidate, &changed, review),
        Err(UNAPPROVED.into())
    );

    for invalid in [
        package("0.2.4-rc.1", &new, &[SOURCE_BUILD]),
        package("0.2.4+other", &new, &[SOURCE_BUILD]),
        package(TARGET_VERSION, &new, &[SOURCE_BUILD, &"d".repeat(64)]),
    ] {
        assert_eq!(
            classify_review(&invalid, &previous, review),
            Err(UNAPPROVED.into())
        );
    }
    let mut no_detached_catalog = candidate.clone();
    no_detached_catalog
        .program_files
        .retain(|row| row.path != crate::builtin_models::CATALOG);
    assert_eq!(
        classify_review(&seal(no_detached_catalog), &previous, review),
        Err(UNAPPROVED.into())
    );
    let mut baseline = package(TARGET_VERSION, &current_support(), &[SOURCE_BUILD]);
    baseline.release_role = Some("baseline".into());
    baseline
        .activation
        .as_mut()
        .unwrap()
        .validated_from_build_ids
        .clear();
    let baseline = seal(baseline);
    baseline.validate_update_package().unwrap();
    assert_eq!(
        classify_review(&baseline, &previous, review),
        Err(UNAPPROVED.into())
    );
}
