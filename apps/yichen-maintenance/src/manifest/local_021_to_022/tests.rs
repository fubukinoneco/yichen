use super::*;
use crate::manifest::fast_program::STARTUP_MEMBERS;
use serde_json::json;

fn package(version: &str, support: MaintenanceSupport, sources: &[&str], detached: bool) -> PortableRelease {
    let mut paths = STARTUP_MEMBERS.into_iter().chain(crate::activation::REQUIRED_ROOT_SCRIPTS)
        .chain(["release-source-inputs.json"]).collect::<Vec<_>>();
    if detached { paths.push(crate::builtin_models::CATALOG); }
    let raw = serde_json::to_vec(&json!({
        "schema_version": 2, "product": "\u{6613}\u{8fb0}", "version": version, "platform": "windows-x86_64",
        "distribution": "portable-release", "executable": "yichen.exe", "data_directory": "data",
        "package_profile": "internal", "release_channel": "internal", "release_role": "update",
        "temporary_auth_bypass_capable": false, "built_at_utc": "2026-11-25T00:00:00Z",
        "maintenance": support, "activation": {"schema_version": 1, "startup_protocol": 2,
            "maintenance_policy": "program_only_no_migration", "selection": "whole_release", "validated_from_build_ids": sources},
        "program_files": paths.iter().map(|path| json!({"path":path,"size_bytes":1,"sha256":"f".repeat(64)})).collect::<Vec<_>>(),
    })).unwrap();
    let mut release = PortableRelease::decode_manifest(&raw).unwrap();
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&release).unwrap())));
    PortableRelease::decode_manifest(&serde_json::to_vec(&release).unwrap()).unwrap()
}

fn archived() -> MaintenanceSupport {
    use std::io::Read;
    let compressed = include_bytes!("../../../tests/fixtures/reviewed-021-maintenance.json.gz");
    let support = serde_json::from_reader(flate2::read::GzDecoder::new(compressed.as_slice())
        .take(1024 * 1024)).unwrap();
    assert_eq!(support_digest(&support).as_deref(), Some(SOURCE_SUPPORT));
    support
}

fn archived_target() -> MaintenanceSupport {
    use std::io::Read;
    let compressed = include_bytes!("../../../tests/fixtures/reviewed-022-maintenance.json.gz");
    let support = serde_json::from_reader(flate2::read::GzDecoder::new(compressed.as_slice())
        .take(1024 * 1024)).unwrap();
    assert_eq!(support_digest(&support).unwrap(),
        "1420c59789874e98fed8d64d4d8068e1e5892e2a3983290eb622b18f368f84a2");
    support
}

// Test-only evidence exercises admission shape, not production review authority.
fn hypothetical_review(old: &MaintenanceSupport, new: &MaintenanceSupport) -> Review {
    let items = affected_items(old.persistent_owner_catalog.as_ref().unwrap(), new.persistent_owner_catalog.as_ref().unwrap()).unwrap();
    Review::parse(&json!({
        "schema_version": 1, "source_build_id": SOURCE_BUILD, "source_manifest_sha256": SOURCE_MANIFEST,
        "target_version": TARGET_VERSION, "target_support_sha256": support_digest(new).unwrap(),
        "evidence": items.into_iter().map(|item| json!({"item":item,"evidence_sha256":"e".repeat(64)})).collect::<Vec<_>>()
    }).to_string()).unwrap()
}

#[test]
fn exact_source_and_target_are_reserved_to_verified_setup_only() {
    let old = archived();
    let new = archived_target();
    let review = Review::bundled().unwrap();
    let mut current = package(SOURCE_VERSION, old.clone(), &[&"c".repeat(64)], true);
    current.build_id = Some(SOURCE_BUILD.into());
    current.manifest_sha256 = Some(SOURCE_MANIFEST.into());
    let target = package(TARGET_VERSION, new.clone(), &[SOURCE_BUILD], true);
    assert_eq!(target.validate_update_package(), Err("maintenance.package_support_declaration_invalid".into()));
    assert!(validate_archived_source(&current, &old).unwrap());
    assert_eq!(target.classify_program_only_transition(&current), Err(VERIFIED_SETUP_REQUIRED.into()));
    require_reviewed_pair(&target, &current, review).unwrap();
    assert_eq!(super::super::classify_verified_setup_transition(&target, &current), Err(UNAPPROVED.into()));
    assert_eq!(current.validate_previous_package(), Err("maintenance.manifest_build_binding_changed".into()));
    let mut today = new.clone();
    today.persistent_owner_catalog = Some(PersistentOwnerCatalog::bundled().unwrap().clone());
    let control = package(TARGET_VERSION, today, &[SOURCE_BUILD], true);
    control.validate_update_package().unwrap();
    assert_eq!(require_reviewed_pair(&control, &current, review), Err(UNAPPROVED.into()));

    let mut altered = current.clone();
    altered.manifest_sha256 = Some("d".repeat(64));
    assert!(require_reviewed_pair(&target, &altered, review).is_err());
    altered = current.clone();
    altered.release_role = Some("baseline".into());
    assert!(require_reviewed_pair(&target, &altered, review).is_err());
    let mut changed_support = new.clone();
    changed_support.persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "a".repeat(64);
    let mut changed_schema = new.clone();
    changed_schema.owner_schema_matrix["schema_version"] = 2.into();
    for invalid in [package("0.2.2-rc.1", new.clone(), &[SOURCE_BUILD], true),
        package(TARGET_VERSION, new.clone(), &[SOURCE_BUILD, &"e".repeat(64)], true),
        package(TARGET_VERSION, new.clone(), &[SOURCE_BUILD], false),
        package(TARGET_VERSION, changed_support, &[SOURCE_BUILD], true),
        package(TARGET_VERSION, changed_schema, &[SOURCE_BUILD], true)] {
        assert!(require_reviewed_pair(&invalid, &current, review).is_err());
    }
    assert!(ProgramOnlyTransition::ReviewedLocal021To022.uses_browser_module_v2_scope());
    assert!(!ProgramOnlyTransition::ReviewedLocal021To022.is_browser_module_v2_first_switch());
}

#[test]
fn every_changed_authority_and_dependent_requires_review() {
    let old = archived();
    let new = archived_target();
    let review = Review::bundled().unwrap();
    let before = old.persistent_owner_catalog.as_ref().unwrap();
    let after = new.persistent_owner_catalog.as_ref().unwrap();
    let items = affected_items(before, after).unwrap();
    assert!(items.contains("source:s0430"));
    assert!(items.contains("leaf:yichen.visual_preferences/conversation-workbench"));
    assert!(items.contains("root:COMMAND_WORKBENCH"));
    assert!(review.admits(&old, &new));
    let mut missing = hypothetical_review(&old, &new);
    missing.evidence.pop();
    assert!(!missing.admits(&old, &new));
    let mut wrong_target = hypothetical_review(&old, &new);
    wrong_target.target_support_sha256 = Some("d".repeat(64));
    assert!(!wrong_target.admits(&old, &new));
    let mut no_review = hypothetical_review(&old, &new);
    no_review.target_support_sha256 = None;
    no_review.evidence.clear();
    assert!(!no_review.admits(&old, &new));

    let mut relocated = after.clone();
    relocated.roots[0].path_template.push_str("/relocated");
    assert!(affected_items(before, &relocated).is_none());
    let mut removed = after.clone();
    let owner = before.owners.iter().find(|owner| !owner.leaves.is_empty()).unwrap();
    removed.owners.iter_mut().find(|entry| entry.owner == owner.owner).unwrap()
        .leaves.retain(|leaf| leaf.leaf_id != owner.leaves[0].leaf_id);
    assert!(affected_items(before, &removed).is_none());
}

#[test]
#[ignore = "reads only the retained exact 0.2.1 program manifest, never Data"]
fn exact_archived_setup_source_and_candidate_shape_validate() {
    let root = std::path::PathBuf::from(std::env::var_os("YICHEN_LOCAL_021_TEST_PROGRAM").expect("retained 0.2.1 program"));
    let current = PortableRelease::read(&root).unwrap();
    let old = current.maintenance.clone().unwrap();
    let new = archived_target();
    current.validate_previous_package().unwrap();
    let target = package(TARGET_VERSION, new.clone(), &[SOURCE_BUILD], true);
    let review = Review::bundled().unwrap();
    require_reviewed_pair(&target, &current, review).unwrap();
    assert_eq!(classify_review(&target, &current, review), Err(UNAPPROVED.into()));
    assert_eq!(target.classify_program_only_transition(&current), Err(VERIFIED_SETUP_REQUIRED.into()));
    // A review with no evidence cannot activate the exact source even here.
    let mut denied = hypothetical_review(&old, &new);
    denied.evidence.clear();
    assert_eq!(classify_review(&target, &current, &denied), Err(UNAPPROVED.into()));
}
