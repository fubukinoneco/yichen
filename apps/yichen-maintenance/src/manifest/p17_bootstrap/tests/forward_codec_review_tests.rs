use super::*;
use crate::manifest::ReleaseFile;
use std::fs;
use std::path::Path;

fn reseal(mut release: PortableRelease) -> PortableRelease {
    bind(&mut release);
    PortableRelease::decode_manifest(&serde_json::to_vec(&release).unwrap()).unwrap()
}

#[test]
fn internal_forward_codec_review_binds_exact_source_target_and_evidence_without_admitting_migrations() {
    assert_reviewed_edge("0.2.1", "0.2.2", "0.2.3");
    assert_reviewed_edge("0.2.2", "0.2.3", "0.2.4");
}

fn assert_reviewed_edge(from: &str, to: &str, wrong_target: &str) {
    let support = current_browser_support();
    let source = formal_test_release(from, support.clone(), vec!["a".repeat(64)]);
    let mut next = support.clone();
    let rows = &mut next.persistent_owner_catalog.as_mut().unwrap().source_bindings;
    let row = rows.iter_mut().find(|r| r.source_id == "s0313").unwrap();
    row.sha256 = if row.sha256 == "a".repeat(64) { "b" } else { "a" }.repeat(64);
    let build = source.build_id.as_ref().unwrap();
    let mut target = formal_test_release(to, next.clone(), vec![build.clone()]);
    target.source_revision = Some(format!("source-export:{}", "e".repeat(64)));
    target = reseal(target);
    assert!(target.classify_program_only_transition(&source).is_err());
    let e = "e".repeat(64);
    let proof = serde_json::to_vec(&forward_codec_review::review(&source, &target, &support, &next, &e).unwrap()).unwrap();
    let base = format!("docs/maintenance/forward/{build}");
    target.program_files.extend([
        ReleaseFile { path: format!("{base}/review.json"), size_bytes: proof.len() as u64,
            sha256: format!("{:x}", Sha256::digest(proof)) },
        ReleaseFile { path: format!("{base}/evidence.json"), size_bytes: 256, sha256: e },
    ]);
    let accepted = reseal(target);
    assert_eq!(accepted.classify_program_only_transition(&source), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    let alternate_wire_bytes = serde_json::to_vec_pretty(&source).unwrap();
    let alternate = PortableRelease::decode_manifest(&alternate_wire_bytes).unwrap();
    assert_eq!(alternate.build_id, source.build_id);
    assert_ne!(alternate.manifest_sha256(), source.manifest_sha256());
    assert!(accepted.classify_program_only_transition(&alternate).is_err());
    let reject = |target| assert!(reseal(target).classify_program_only_transition(&source).is_err());
    let mut different = accepted.clone(); different.version = wrong_target.into(); reject(different);
    let mut different = accepted.clone(); different.program_files.last_mut().unwrap().sha256 = "f".repeat(64); reject(different);
    let mut different = accepted.clone(); different.source_revision = Some("another-source".into()); reject(different);
    let mut different = accepted.clone(); different.activation.as_mut().unwrap().validated_from_build_ids = vec!["0".repeat(64)]; reject(different);
    let mut different = accepted.clone(); different.maintenance.as_mut().unwrap().owner_schema_matrix["database_scopes"]["workspace"]["modules"][0]["target_version"] = 12345.into(); reject(different);
    let mut different = accepted; different.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
        .source_bindings.iter_mut().find(|r| r.source_id == "s0313").unwrap().sha256 = "d".repeat(64); reject(different);
}

fn additive_target(mut target: PortableRelease) -> PortableRelease {
    target.package_profile = Some("official".into());
    target.release_channel = None;
    target.release_role = None;
    target.source_revision = Some(format!("source-export:{}", "e".repeat(64)));
    let catalog = target.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap();
    let binding = catalog.source_bindings.iter_mut().find(|s| s.source_id == "s0313").unwrap();
    binding.sha256 = "b".repeat(64);
    let mut extra = binding.clone();
    extra.source_id = "z-fixture".into();
    extra.path = "core/fixture_readback.py".into();
    extra.selector = "python:module".into();
    extra.sha256 = "c".repeat(64);
    catalog.source_bindings.push(extra);
    let owner = catalog.owners.iter_mut().find(|o| o.owner == "yichen.runtime").unwrap();
    let mut leaf = owner.leaves.iter().find(|l| l.leaf_id == "postgres-backup").unwrap().clone();
    leaf.leaf_id = "zz-forward-fixture".into();
    leaf.root_binding.paths = vec!["upgrade-forward-fixture/probe.json".into()];
    leaf.root_binding.construction_sources = vec!["z-fixture".into()];
    leaf.reader_bindings = vec!["z-fixture".into()];
    leaf.writer_bindings = vec!["z-fixture".into()];
    leaf.codec_bindings = vec!["z-fixture".into()];
    leaf.probe_binding.reader_bindings = vec!["z-fixture".into()];
    leaf.format_descriptor = PersistentFormatDescriptor::UnversionedCodec;
    owner.leaves.push(leaf);
    reseal(target)
}

fn review_files(source: &PortableRelease, target: &PortableRelease) -> Vec<(ReleaseFile, Vec<u8>)> {
    let evidence = serde_json::to_vec(&serde_json::json!({
        "reviewer": "synthetic-fixture", "disposition": "reviewed_program_only_no_migration",
        "checks": {
            "framework_only_update": "1".repeat(64), "interrupted_recovery": "2".repeat(64),
            "new_data_reopened": "3".repeat(64), "old_data_readback": "4".repeat(64),
        },
    })).unwrap();
    let hash = |b: &[u8]| format!("{:x}", Sha256::digest(b));
    let evidence_hash = hash(&evidence);
    let document = forward_codec_review::review(source, target, source.maintenance.as_ref().unwrap(),
        target.maintenance.as_ref().unwrap(), &evidence_hash).unwrap();
    let proof = serde_json::to_vec(&document).unwrap();
    let source = source.build_id.as_deref().unwrap();
    [("evidence.json", evidence), ("review.json", proof)].into_iter()
        .map(|(name, bytes)| (ReleaseFile {
            path: format!("docs/maintenance/forward/{source}/{name}"),
            size_bytes: bytes.len() as u64, sha256: hash(&bytes),
        }, bytes)).collect()
}

pub(crate) fn append_public_forward_fixture(source: &PortableRelease, target: PortableRelease, root: &Path) -> PortableRelease {
    let mut target = additive_target(target);
    for (file, bytes) in review_files(source, &target) {
        let path = root.join(&file.path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        target.program_files.push(file);
    }
    // A release inventory produced by the bundler is ordered by path.
    target.program_files.sort_by(|a, b| a.path.cmp(&b.path));
    let target = reseal(target);
    fs::write(root.join(crate::manifest::RELEASE_MANIFEST), serde_json::to_vec(&target).unwrap()).unwrap();
    target
}

#[test]
fn forward_codec_review_accepts_a_proven_official_extension_and_rejects_scope_regressions() {
    let support = current_browser_support();
    let source = formal_test_release("0.2.2", support.clone(), vec!["a".repeat(64)]);
    let candidate = formal_test_release("0.2.3", support.clone(), vec![source.build_id.clone().unwrap()]);
    let mut target = additive_target(candidate.clone());
    assert!(target.validate_update_package().is_err(), "shape alone does not authorize a new catalog");
    let files = review_files(&source, &target);
    let mut forged = target.clone();
    for (mut file, bytes) in files.clone() {
        if file.path.ends_with("/review.json") {
            let mut legacy: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            legacy["kind"] = "yichen.program-only-codec-review.v1".into();
            for key in ["target_package_profile", "target_catalog_sha256", "added_sources", "added_leaves"] {
                legacy.as_object_mut().unwrap().remove(key);
            }
            let legacy = serde_json::to_vec(&legacy).unwrap();
            file.sha256 = format!("{:x}", Sha256::digest(&legacy));
            file.size_bytes = legacy.len() as u64;
        }
        forged.program_files.push(file);
    }
    assert!(reseal(forged).classify_program_only_transition(&source).is_err(), "v1 does not attest an extension");
    target.program_files.extend(files.into_iter().map(|(row, _)| row));
    let target = reseal(target);
    assert_eq!(target.classify_program_only_transition(&source), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    static TARGET_SUPPORT: OnceLock<MaintenanceSupport> = OnceLock::new();
    with_test_support(TARGET_SUPPORT.get_or_init(|| target.maintenance.clone().unwrap()), |_| {
        // The updated helper can re-evaluate its accepted predecessor at
        // completion/recovery without making the subset an ordinary baseline.
        assert!(source.validate_previous_package().is_err());
        assert_eq!(target.classify_program_only_transition(&source), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    });

    for invalid in ["evidence", "revision", "schema", "old-leaf", "replacement-path", "new-leaf-mutated",
        "browser-retained", "unknown-root", "dangling-binding", "temporary-auth", "downgrade", "profile"] {
        let mut different = target.clone();
        let maintenance = different.maintenance.as_mut().unwrap();
        let owner = maintenance.persistent_owner_catalog.as_mut().unwrap().owners.iter_mut()
            .find(|o| o.owner == "yichen.runtime").unwrap();
        let new_leaf = owner.leaves.last_mut().unwrap();
        match invalid {
            "evidence" => different.program_files.iter_mut().find(|file| file.path.ends_with("/evidence.json"))
                .unwrap().sha256 = "1".repeat(64),
            "revision" => different.source_revision = Some("different-source".into()),
            "schema" => maintenance.owner_schema_matrix["database_scopes"]["workspace"]["modules"][0]["target_version"] = 5678.into(),
            "old-leaf" => { owner.leaves.pop(); owner.leaves.pop(); }
            "replacement-path" => new_leaf.root_binding.paths = vec!["backups/fixed/replacement.json".into()],
            "new-leaf-mutated" => new_leaf.root_binding.paths = vec!["upgrade-forward-fixture/otherwise-valid.json".into()],
            "browser-retained" => new_leaf.root_binding.paths = vec!["identities/{person}/browser-profile/fresh.json".into()],
            "unknown-root" => new_leaf.root_binding.root_id = "OWNER_INJECTED".into(),
            "dangling-binding" => new_leaf.reader_bindings = vec!["z-missing".into()],
            "temporary-auth" => different.temporary_auth_bypass_capable = true,
            "downgrade" => different.version = "0.2.2".into(),
            "profile" => different.package_profile = Some("test".into()),
            _ => unreachable!(),
        }
        let different = reseal(different);
        assert!(different.classify_program_only_transition(&source).is_err(), "{invalid}");
        if matches!(invalid, "schema" | "old-leaf" | "replacement-path" | "browser-retained" | "unknown-root") {
            assert!(forward_codec_review::review(&source, &different, &support,
                different.maintenance.as_ref().unwrap(), &"e".repeat(64)).is_none(), "{invalid} cannot be signed into a proof");
        }
    }

    // Official lane rejects missing review even when the two data contracts are identical.
    let mut official = candidate;
    official.release_channel = None;
    official.release_role = None;
    official.package_profile = Some("official".into());
    official = reseal(official);
    assert!(official.classify_program_only_transition(&source).is_err());
    official.source_revision = Some("source-export:fixture".into());
    let files = review_files(&source, &official);
    official.program_files.extend(files.into_iter().map(|(row, _)| row));
    assert_eq!(reseal(official).classify_program_only_transition(&source), Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract));
}

#[test]
fn forward_codec_review_bytes_match_the_python_stager() {
    let after: PersistentOwnerCatalog = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/forward-codec-v2-catalog.json"
    )).unwrap();
    let mut before = after.clone();
    before.source_bindings.pop();
    before.source_bindings[0].sha256 = "a".repeat(64);
    before.owners[0].leaves.pop();
    let mut old = current_browser_support();
    old.persistent_owner_catalog = Some(before);
    let mut new = old.clone();
    new.persistent_owner_catalog = Some(after);
    let mut previous = formal_test_release("0.2.2", old.clone(), vec!["1".repeat(64)]);
    previous.build_id = Some("a".repeat(64));
    previous.manifest_sha256 = Some("e".repeat(64));
    let mut target = formal_test_release("0.2.3", new.clone(), vec!["a".repeat(64)]);
    target.package_profile = Some("official".into());
    target.release_channel = None;
    target.release_role = None;
    target.source_revision = Some("source-export:fixture".into());
    let evidence = "f".repeat(64);
    let bytes = serde_json::to_vec(&forward_codec_review::review(&previous, &target, &old, &new, &evidence).unwrap()).unwrap();
    assert_eq!(format!("{:x}", Sha256::digest(bytes)), "6ab3d09c94fb7bf958767dd02164087642f9dadaa197a4743a1fb8dc094909ef");
}
