use super::*;

fn previous() -> PortableRelease {
    static SOURCE: std::sync::OnceLock<PortableRelease> = std::sync::OnceLock::new();
    SOURCE.get_or_init(|| {
        let compressed = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/t13-20261105/yichen-release-manifest.json.gz"));
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice()).take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes).unwrap();
        assert!(bytes.len() as u64 <= MAX_MANIFEST_BYTES);
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(sha256, T13_MANIFEST, "the fixture retains original complete sealed metadata, not a reconstructed manifest");
        let mut release: PortableRelease = serde_json::from_slice(&bytes).unwrap();
        release.manifest_sha256 = Some(sha256);
        release.validate_header().unwrap();
        release
    }).clone()
}

fn rebind(release: &mut PortableRelease) {
    release.manifest_sha256 = None;
    release.build_id = None;
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(release).unwrap())));
}

fn candidate(source: &PortableRelease) -> PortableRelease {
    let mut target = source.clone();
    target.maintenance.as_mut().unwrap().persistent_owner_catalog = Some(PersistentOwnerCatalog::bundled().unwrap().clone());
    target.activation.as_mut().unwrap().validated_from_build_ids = vec![T13_BUILD.into()];
    target.release_role = Some("update".into());
    target.program_files.retain(|entry| ["yichen.exe", HELPER_PATH, "runtime/beichen-sidecar/beichen-sidecar.exe",
        "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/file-worker/yichen-file-worker.exe",
        "runtime/postgresql/bin/postgres.exe", "release-source-inputs.json"].contains(&entry.path.as_str()));
    rebind(&mut target);
    target
}

#[test]
fn reviewed_managed_exact_t13_delta_is_preserved_but_does_not_admit_a_new_target() {
    let source = previous();
    let target = candidate(&source);
    assert!(exact_t13_source(&source));
    source.validate_previous_package().unwrap();
    assert!(source.validate_update_package().is_err(), "previous metadata cannot become a fresh candidate");
    let original = source.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap();
    assert!(exact_legacy_catalog(original));
    assert_eq!(legacy_projection(&historical_target()).unwrap().as_ref(), Some(original));
    assert!(legacy_projection(PersistentOwnerCatalog::bundled().unwrap()).unwrap().is_none());
    assert!(target.classify_program_only_transition(&source).is_err(), "the old target approval is not a blanket future upgrade grant");
}

#[test]
fn reviewed_managed_unknown_source_identity_or_extra_allowlist_is_never_admitted() {
    let source = previous();
    let target = candidate(&source);
    for field in ["build", "manifest", "catalog", "postgres", "sidecar", "old_path"] {
        let mut unknown = source.clone();
        match field {
            "build" => unknown.build_id = Some("a".repeat(64)),
            "manifest" => unknown.manifest_sha256 = Some("b".repeat(64)),
            "catalog" => unknown.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "c".repeat(64),
            "postgres" => unknown.maintenance.as_mut().unwrap().postgres_major_version += 1,
            "sidecar" => unknown.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[0].target_version += 1,
            "old_path" => unknown.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap().owners[0].leaves[0].root_binding.paths.push("unapproved/{file}".into()),
            _ => unreachable!(),
        }
        assert!(target.classify_program_only_transition(&unknown).is_err(), "{field}");
    }
    for identifiers in [Vec::new(), vec![T13_BUILD.into(), "e".repeat(64)], vec![a08_reviewed_20261104::SOURCE_BUILD.into()]] {
        let mut unknown = target.clone();
        unknown.activation.as_mut().unwrap().validated_from_build_ids = identifiers;
        if unknown.activation.as_ref().unwrap().validated_from_build_ids.is_empty() { unknown.release_role = Some("baseline".into()); }
        rebind(&mut unknown);
        assert!(unknown.classify_program_only_transition(&source).is_err());
    }
}

#[test]
fn reviewed_managed_target_cannot_alias_external_roots_drop_pending_or_relax_an_old_owner() {
    let source = previous();
    let old = source.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap();
    for field in ["managed_root", "backup", "token_root", "pending", "extra_owner", "extra_leaf", "missing_leaf", "old_owner", "old_codec", "memory_source", "new_source", "schema"] {
        let mut target = historical_target();
        match field {
            "managed_root" => target.roots.iter_mut().find(|root| root.root_id == "MANAGED_INSTALLATION").unwrap().path_template = "arbitrary/user-path".into(),
            "backup" => target.roots.iter_mut().find(|root| root.root_id == "MANAGED_INSTALLATION").unwrap().backup_scope = "whole_data".into(),
            "token_root" => target.owners.iter_mut().find(|owner| owner.owner == "yichen.maintenance").unwrap().leaves.iter_mut().find(|leaf| leaf.leaf_id == "github-token").unwrap().root_binding.root_id = "DATA".into(),
            "pending" => target.owners.iter_mut().find(|owner| owner.owner == "yichen.maintenance").unwrap().leaves.iter_mut().find(|leaf| leaf.leaf_id == "auth-refresh").unwrap().preservation = "derived_with_authority".into(),
            "extra_owner" => { let mut owner = target.owners[0].clone(); owner.owner = "unapproved.owner".into(); target.owners.push(owner); },
            "extra_leaf" => { let owner = target.owners.iter_mut().find(|owner| owner.owner == "yichen.maintenance").unwrap(); owner.leaves.push(owner.leaves[0].clone()); },
            "missing_leaf" => { target.owners.iter_mut().find(|owner| owner.owner == "yichen.maintenance").unwrap().leaves.pop(); },
            "old_owner" => target.owners[0].leaves[0].probe_binding.gap = "changed retained owner".into(),
            "old_codec" => target.owners[0].leaves[0].format_descriptor = PersistentFormatDescriptor::OpaqueBytes,
            "memory_source" => target.source_bindings.iter_mut().find(|source| source.source_id == "s0189").unwrap().sha256 = "d".repeat(64),
            "new_source" => target.source_bindings.iter_mut().find(|source| source.source_id == "s0315").unwrap().sha256 = "d".repeat(64),
            "schema" => target.schema_version += 1,
            _ => unreachable!(),
        }
        assert!(legacy_projection(&target).unwrap().is_none(), "{field}");
        assert!(!admits(old, &target).unwrap_or(false), "{field}");
    }
}

#[test]
fn reviewed_managed_known_a08_still_uses_its_exact_original_delta_without_new_old_data_contracts() {
    let compressed = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz"));
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(compressed.as_slice()).take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes).unwrap();
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    assert_eq!(sha256, a08_reviewed_20261104::SOURCE_MANIFEST);
    let mut source: PortableRelease = serde_json::from_slice(&bytes).unwrap();
    source.manifest_sha256 = Some(sha256);
    source.validate_previous_package().unwrap();
    let mut target = candidate(&source);
    target.activation.as_mut().unwrap().validated_from_build_ids = vec![a08_reviewed_20261104::SOURCE_BUILD.into()];
    rebind(&mut target);
    assert!(target.classify_program_only_transition(&source).is_err(), "current handoff accepts exact a09, not this old direct a08 transition");
    let old = source.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap();
    let projected = legacy_projection(&historical_target()).unwrap().unwrap();
    assert!(a08_reviewed_20261104::declaration_delta_matches(old, &projected).unwrap());
}

#[test]
fn reviewed_managed_exception_is_not_reapplied_to_later_equal_catalog_versions() {
    let mut fresh = candidate(&previous());
    fresh.release_role = Some("baseline".into());
    fresh.activation.as_mut().unwrap().validated_from_build_ids.clear();
    rebind(&mut fresh);
    let mut later = fresh.clone();
    later.version = "0.1.2".into();
    later.release_role = Some("update".into());
    later.activation.as_mut().unwrap().validated_from_build_ids = vec![fresh.build_id.clone().unwrap()];
    rebind(&mut later);
    assert!(!exact_source(&fresh));
    assert_eq!(later.classify_program_only_transition(&fresh).unwrap(), ProgramOnlyTransition::SameContract);
}
