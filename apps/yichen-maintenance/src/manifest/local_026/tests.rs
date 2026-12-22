use super::*;
use crate::manifest::{
    ReleaseFile, classify_verified_setup_transition,
    local_023_to_024::tests::{current_support, package, seal},
};

fn fixture_target(policy: &Policy) -> PortableRelease {
    let ids = policy.predecessors.each_ref().map(|s| s.build_id.as_str());
    let mut target = package(TARGET, &current_support(), &ids);
    let revision = "source-export:isolated-fixture";
    target.source_revision = Some(revision.into());
    for source in &policy.predecessors {
        let evidence = "e".repeat(64);
        let proof = policy.proof(source, revision, &evidence).unwrap();
        let prefix = format!("docs/maintenance/forward/{}", source.build_id);
        target.program_files.push(ReleaseFile { path: format!("{prefix}/review.json"),
            size_bytes: proof.len() as u64, sha256: format!("{:x}", Sha256::digest(proof)) });
        target.program_files.push(ReleaseFile { path: format!("{prefix}/evidence.json"),
            size_bytes: 1, sha256: evidence });
    }
    seal(target)
}

#[test]
fn local_setup_026_requires_both_separate_reviews_and_the_exact_pair() {
    let mut policy: Policy = serde_json::from_str(include_str!("../../../../../architecture/windows_local_setup_0_2_6.json")).unwrap();
    let mut old = current_support();
    old.sidecar_schema_matrix.as_mut().unwrap().families.iter_mut()
        .find(|row| row.owner == "yichen.notebook").unwrap().target_version = 2;
    old.persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "d".repeat(64);
    policy.source_support_sha256 = support_digest(&old).unwrap();
    policy.target_support_sha256 = support_digest(&current_support());
    let predecessors = policy.predecessors.each_mut().map(|pin| {
        let previous = package(&pin.version, &old, &[&"9".repeat(64)]);
        pin.build_id = previous.build_id.clone().unwrap();
        pin.manifest_sha256 = previous.manifest_sha256().unwrap().into();
        previous
    });
    let target = fixture_target(&policy);
    for previous in &predecessors {
        assert!(policy.admits(&target, previous));
        assert!(!Policy::bundled().unwrap().admits(&target, previous));
        for version in [TARGET, "0.2.6-rc.1", "0.2.6+local"] {
            let mut non_setup = target.clone();
            non_setup.version = version.into();
            assert_eq!(non_setup.classify_program_only_transition(previous).unwrap_err(), REQUIRED);
            assert_eq!(classify_verified_setup_transition(&non_setup, previous).unwrap_err(), DENIED);
        }
        let mut changed = target.clone();
        changed.program_files.last_mut().unwrap().sha256 = "a".repeat(64);
        assert!(!policy.admits(&changed, previous));
        let mut changed = target.clone();
        changed.activation.as_mut().unwrap().validated_from_build_ids.pop();
        assert!(!policy.admits(&changed, previous));
        let mut changed = target.clone();
        changed.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
            .source_bindings[0].sha256 = "c".repeat(64);
        assert!(!policy.admits(&changed, previous));
        let mut repacked = previous.clone();
        repacked.source_revision = Some("repack".into());
        assert!(!policy.admits(&target, &seal(repacked)));
    }
    // No inbound exception is inherited by a later ordinary release.
    let next = package("0.2.7", &current_support(), &[target.build_id.as_deref().unwrap()]);
    assert_eq!(next.classify_program_only_transition(&target).unwrap(), ProgramOnlyTransition::SameBrowserModuleV2Contract);
}

// Only run against the two retained manifests. The target is generated in
// memory; this tests the production reader, not approval or deliverable bytes.
#[test]
#[ignore = "requires original Q1 and A25 program manifests and the reviewed 026 owner pin"]
fn local_setup_026_archived_readers_with_in_memory_target() {
    let policy = Policy::bundled().unwrap();
    assert_eq!(policy.target_support_sha256, support_digest(&current_support()));
    let target = fixture_target(policy);
    for path in ["q1", "a25"] {
        let previous = PortableRelease::read(&std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../build").join(path).join("build/p")).unwrap();
        previous.validate_previous_package().unwrap();
        assert_eq!(target.classify_program_only_transition(&previous).unwrap_err(), REQUIRED);
        assert_eq!(classify_verified_setup_transition(&target, &previous).unwrap(), ProgramOnlyTransition::ReviewedLocal026);
    }
}

// The old launcher needs to decode the active manifest even though its own
// transition checker must NOT authorize this migration as a program-only update.
#[cfg(windows)]
#[test]
#[ignore = "requires retained W22T06, W23T03, Q1 and A25 metadata readers; no installation"]
fn local_setup_026_original_readers_decode_but_cannot_apply_the_new_contract() {
    use crate::manifest::{HELPER_PATH, RELEASE_MANIFEST};
    use std::{fs, path::Path, process::Command};

    let policy = Policy::bundled().unwrap();
    let target = fixture_target(policy);
    target.validate_update_package().unwrap();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let sources = [
        ("yichen-0.2.2-w22t06/program", "ebd87292c6b797e3afb9844a0db5cff9653b7deab99c5a9e91040ba2885ff140"),
        ("yichen-0.2.3-w23t03/program", "83c835a9446df19d0d8f798562bb4b5f3fef2697d056317dc0f97dcc9d8c7e60"),
        ("q1/build/p", policy.predecessors[0].manifest_sha256.as_str()),
        ("a25/build/p", policy.predecessors[1].manifest_sha256.as_str()),
    ];
    for (folder, pin) in sources {
        let program = workspace.join("build").join(folder);
        let raw = fs::read(program.join(RELEASE_MANIFEST)).unwrap();
        let previous = PortableRelease::decode_manifest(&raw).unwrap();
        assert_eq!(previous.manifest_sha256(), Some(pin));
        let bound = previous.program_files.iter().find(|file| file.path == HELPER_PATH).unwrap();
        let bytes = fs::read(program.join(HELPER_PATH)).unwrap();
        assert_eq!(bytes.len() as u64, bound.size_bytes);
        assert_eq!(format!("{:x}", Sha256::digest(&bytes)), bound.sha256);

        let fixture = tempfile::Builder::new().prefix("old-manifest-026-").tempdir().unwrap();
        let root = fixture.path();
        let candidate = root.join("synthetic");
        fs::create_dir(&candidate).unwrap();
        fs::write(root.join(RELEASE_MANIFEST), raw).unwrap();
        let helper = root.join("yichen-updater.exe");
        fs::write(&helper, bytes).unwrap();
        let verdict = |manifest: &PortableRelease| {
            fs::write(candidate.join(RELEASE_MANIFEST), serde_json::to_vec(manifest).unwrap()).unwrap();
            let output = Command::new(&helper).current_dir(root).env_clear()
                .env("SystemRoot", std::env::var_os("SystemRoot").unwrap()).env("TEMP", root).env("TMP", root)
                .arg("check-forward-edge").arg(root).arg(&candidate).output().unwrap();
            assert_eq!(output.status.code(), Some(2), "{folder}");
            assert!(output.stdout.is_empty());
            String::from_utf8(output.stderr).unwrap().trim().to_owned()
        };
        let mut invalid = target.clone();
        invalid.product = "fixture: invalid header".into();
        assert_eq!(verdict(&invalid), "maintenance.manifest_invalid", "{folder}");
        let blocked = verdict(&target);
        assert!(matches!(blocked.as_str(), "maintenance.package_support_declaration_invalid"
            | "maintenance.compatible_combination_not_approved" | "maintenance.owner_migration_requires_supported_validator"),
            "{folder}: {blocked}");
        eprintln!("{}: decoded, rejected as {blocked}", previous.version);
        assert!(!root.join("data").exists());
    }
}
