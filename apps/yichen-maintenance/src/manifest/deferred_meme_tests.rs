use super::*;

fn manifests() -> (PortableRelease, PortableRelease) {
    let previous = PortableRelease::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/a07"))
        .expect("exact public sealed a07 metadata fixture");
    let mut candidate = previous.clone();
    candidate.maintenance.as_mut().unwrap().persistent_owner_catalog = Some(PersistentOwnerCatalog::bundled().unwrap().clone());
    candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![A07_BUILD_ID.into()];
    candidate.release_role = Some("update".into());
    candidate.version = "0.1.1".into();
    candidate.manifest_sha256 = None;
    rebind(&mut candidate);
    (previous, candidate)
}

fn rebind(release: &mut PortableRelease) {
    release.build_id = None;
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(release).unwrap())));
}

fn historical_target() -> PortableRelease {
    static TARGET: std::sync::OnceLock<PortableRelease> = std::sync::OnceLock::new();
    TARGET.get_or_init(|| {
        let compressed = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz"));
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice()).take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes).unwrap();
        assert!(bytes.len() as u64 <= MAX_MANIFEST_BYTES);
        let digest = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(digest, a08_reviewed_20261104::SOURCE_MANIFEST);
        let mut release: PortableRelease = serde_json::from_slice(&bytes).unwrap();
        release.manifest_sha256 = Some(digest);
        assert!(a08_reviewed_20261104::exact_source(&release));
        release
    }).clone()
}

#[test]
fn exact_a07_is_readable_as_historical_source_only() {
    let (previous, _) = manifests();
    assert!(previous.exact_a07_source());
    previous.validate_previous_package().expect("actual sealed source build binding remains checked");
    assert!(previous.validate_update_package().is_err(), "legacy source is not a new candidate baseline");
    // Source metadata is not installed-byte evidence.
    let empty = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(".a07-inventory-negative-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&empty).unwrap();
    assert!(previous.verify_installed_program(&empty).is_err(), "no invented executable-inventory proof");
    fs::remove_dir(empty).unwrap();
}

#[test]
fn a07_source_requires_original_build_manifest_and_catalog() {
    let (previous, _) = manifests();
    for change in ["raw_digest", "build", "old_webview_hash", "old_webview_selector", "old_webview_path",
        "old_meme_hash", "old_meme_selector", "old_sidecar", "old_owner_matrix", "current_catalog"] {
        let mut old = previous.clone();
        match change {
            "raw_digest" => old.manifest_sha256 = Some("a".repeat(64)),
            "build" => old.build_id = Some("b".repeat(64)),
            "old_webview_hash" => old.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
                .source_bindings.iter_mut().find(|source| source.source_id == "s0005").unwrap().sha256 = "c".repeat(64),
            "old_webview_selector" => old.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
                .source_bindings.iter_mut().find(|source| source.source_id == "s0005").unwrap().selector = TAURI_PERSISTENCE_SELECTOR.into(),
            "old_webview_path" => old.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
                .source_bindings.iter_mut().find(|source| source.source_id == "s0005").unwrap().path = "apps/yichen-remote-client/src-tauri/tauri.conf.json".into(),
            "old_meme_hash" => old.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
                .source_bindings.iter_mut().find(|source| source.source_id == "s0071").unwrap().sha256 = "c".repeat(64),
            "old_meme_selector" => old.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
                .source_bindings.iter_mut().find(|source| source.source_id == "s0071").unwrap().selector = "python:module".into(),
            "old_sidecar" => old.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[0].target_version += 1,
            "old_owner_matrix" => old.maintenance.as_mut().unwrap().owner_schema_matrix["schema_version"] = serde_json::json!(2),
            "current_catalog" => old.maintenance.as_mut().unwrap().persistent_owner_catalog = Some(PersistentOwnerCatalog::bundled().unwrap().clone()),
            _ => unreachable!(),
        }
        assert!(old.validate_previous_package().is_err(), "{change}");
    }
}

#[test]
fn exact_a07_source_does_not_admit_current_target_even_with_an_allowlist_entry() {
    let (previous, candidate) = manifests();
    candidate.validate_update_package().expect("ordinary current target seal");
    assert_eq!(candidate.classify_program_only_transition(&previous).unwrap_err(),
        "maintenance.owner_migration_requires_supported_validator");
    let mut missing = candidate;
    missing.activation.as_mut().unwrap().validated_from_build_ids.clear();
    missing.release_role = Some("baseline".into());
    rebind(&mut missing);
    assert_eq!(missing.classify_program_only_transition(&previous).unwrap_err(),
        "maintenance.compatible_combination_not_approved");
}

#[test]
fn historical_a07_to_a08_uses_the_two_original_endpoints() {
    let (previous, _) = manifests();
    let archived = historical_target();
    previous.validate_previous_package().unwrap();
    archived.validate_previous_package().unwrap();
    assert_eq!(archived.activation.as_ref().unwrap().validated_from_build_ids, [A07_BUILD_ID]);
    let old = previous.maintenance.as_ref().unwrap();
    let new = archived.maintenance.as_ref().unwrap();
    assert_eq!(old.owner_schema_matrix, new.owner_schema_matrix);
    assert_eq!(old.sidecar_schema_matrix, new.sidecar_schema_matrix);
    let old = old.persistent_owner_catalog.as_ref().unwrap();
    let new = new.persistent_owner_catalog.as_ref().unwrap();
    assert_eq!(old.roots, new.roots);
    let old_sources: BTreeMap<_, _> = old.source_bindings.iter().map(|item| (item.source_id.as_str(), item)).collect();
    let changed = new.source_bindings.iter().filter(|item| old_sources.get(item.source_id.as_str()).copied() != Some(*item))
        .map(|item| item.source_id.as_str()).collect::<Vec<_>>();
    assert_eq!(changed, ["s0005", "s0071", "s0247", "s0252", "s0253", "s0303"]);
    assert_eq!(new.source_bindings.len(), old.source_bindings.len() + 1);
    let mut old_owners = old.owners.clone();
    let before = old_owners.iter_mut().find(|owner| owner.owner == "beichen.memes").unwrap()
        .leaves.iter_mut().find(|leaf| leaf.leaf_id == "catalog-and-json").unwrap();
    let after = new.owners.iter().find(|owner| owner.owner == "beichen.memes").unwrap()
        .leaves.iter().find(|leaf| leaf.leaf_id == "catalog-and-json").unwrap();
    assert_eq!(before.format_descriptor, PersistentFormatDescriptor::UnversionedCodec);
    assert!(matches!(after.format_descriptor, PersistentFormatDescriptor::Tuple { .. }));
    before.format_descriptor = after.format_descriptor.clone();
    assert_eq!(old_owners, new.owners, "only the reviewed historical format differs");
}

#[test]
fn historical_a08_endpoint_rejects_catalog_and_schema_mutations() {
    let candidate = historical_target();
    candidate.validate_previous_package().unwrap();
    for change in ["other_source", "other_owner", "target_webview_hash", "target_webview_selector", "target_webview_path",
        "target_meme_hash", "target_schema", "target_sidecar", "target_postgres"] {
        let mut target = candidate.clone();
        let support = target.maintenance.as_mut().unwrap();
        match change {
            "other_source" => support.persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "a".repeat(64),
            "other_owner" => support.persistent_owner_catalog.as_mut().unwrap().owners[0].leaves[0].probe_binding.gap = "changed independent owner".into(),
            "target_webview_hash" => support.persistent_owner_catalog.as_mut().unwrap().source_bindings.iter_mut()
                .find(|source| source.source_id == "s0005").unwrap().sha256 = "b".repeat(64),
            "target_webview_selector" => support.persistent_owner_catalog.as_mut().unwrap().source_bindings.iter_mut()
                .find(|source| source.source_id == "s0005").unwrap().selector = "json:document".into(),
            "target_webview_path" => support.persistent_owner_catalog.as_mut().unwrap().source_bindings.iter_mut()
                .find(|source| source.source_id == "s0005").unwrap().path = "apps/yichen-remote-client/src-tauri/tauri.conf.json".into(),
            "target_meme_hash" => support.persistent_owner_catalog.as_mut().unwrap().source_bindings.iter_mut()
                .find(|source| source.source_id == "s0071").unwrap().sha256 = "b".repeat(64),
            "target_schema" => support.persistent_owner_catalog.as_mut().unwrap().source_bindings.iter_mut()
                .find(|source| source.source_id == "s0303").unwrap().value = Some(serde_json::json!(2)),
            "target_sidecar" => support.sidecar_schema_matrix.as_mut().unwrap().families[0].target_version += 1,
            "target_postgres" => {
                support.postgres_major_version += 1;
                support.owner_schema_matrix["postgres_major_version"] = support.postgres_major_version.into();
            }
            _ => unreachable!(),
        }
        assert!(target.validate_previous_package().is_err(), "{change}");
    }
}

#[test]
fn a07_reviewed_approval_sources_require_both_exact_endpoints_not_a_future_source_change() {
    let (previous, _) = manifests();
    let candidate = historical_target();
    for identifier in ["s0247", "s0252", "s0253"] {
        for endpoint in ["previous", "target"] {
            for field in ["sha256", "path", "selector", "value"] {
                let mut old = previous.maintenance.as_ref().unwrap().persistent_owner_catalog.clone().unwrap();
                let mut target = candidate.maintenance.as_ref().unwrap().persistent_owner_catalog.clone().unwrap();
                let catalog = if endpoint == "previous" { &mut old } else { &mut target };
                let source = catalog.source_bindings.iter_mut().find(|source| source.source_id == identifier).unwrap();
                match field {
                    "sha256" => source.sha256 = "a".repeat(64),
                    "path" => source.path = "core/beichen_hub/other_owner.py".into(),
                    "selector" => source.selector = "python:module".into(),
                    "value" => source.value = Some(serde_json::json!(1)),
                    _ => unreachable!(),
                }
                if endpoint == "previous" {
                    assert!(old.validate_profile(true, false, false).is_err(), "{identifier} {endpoint} {field}");
                } else {
                    assert!(!a08_reviewed_20261104::exact_source_catalog(&target), "{identifier} {endpoint} {field}");
                }
            }
        }
    }
}

#[test]
fn a07_projection_normalization_does_not_repeat_for_the_next_patch() {
    let (_, previous) = manifests();
    let mut candidate = previous.clone();
    candidate.version = "0.1.2".into();
    candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![previous.build_id.clone().unwrap()];
    candidate.manifest_sha256 = None;
    rebind(&mut candidate);
    assert_eq!(candidate.maintenance.as_ref().unwrap().persistent_owner_catalog,
        previous.maintenance.as_ref().unwrap().persistent_owner_catalog);
    assert_eq!(candidate.classify_program_only_transition(&previous).unwrap(), ProgramOnlyTransition::SameContract);
}
