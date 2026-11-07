use super::*;

fn previous() -> PortableRelease {
    static SOURCE: std::sync::OnceLock<PortableRelease> = std::sync::OnceLock::new();
    SOURCE.get_or_init(|| {
        let compressed = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz"));
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice()).take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes).unwrap();
        assert!(bytes.len() as u64 <= MAX_MANIFEST_BYTES);
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(sha256, SOURCE_MANIFEST, "public fixture preserves the actual original sealed bytes");
        let mut release: PortableRelease = serde_json::from_slice(&bytes).unwrap();
        release.manifest_sha256 = Some(sha256); release.validate_header().unwrap(); release
    }).clone()
}

fn rebind(release: &mut PortableRelease) {
    release.manifest_sha256 = None; release.build_id = None;
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(release).unwrap())));
}

fn candidate(source: &PortableRelease) -> PortableRelease {
    let mut target = source.clone();
    target.maintenance.as_mut().unwrap().persistent_owner_catalog = Some(PersistentOwnerCatalog::bundled().unwrap().clone());
    target.activation.as_mut().unwrap().validated_from_build_ids = vec![SOURCE_BUILD.into()];
    target.release_role = Some("update".into());
    // Inert metadata classification only; no fixture inventory is promoted into installed-byte evidence.
    target.program_files.retain(|entry| ["yichen.exe", HELPER_PATH, "runtime/beichen-sidecar/beichen-sidecar.exe",
        "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/file-worker/yichen-file-worker.exe",
        "runtime/postgresql/bin/postgres.exe", "release-source-inputs.json"].contains(&entry.path.as_str()));
    rebind(&mut target); target
}

#[test]
fn reviewed_a08_exact_source_is_preserved_without_extending_its_approval_to_new_targets() {
    let source = previous(); let target = candidate(&source);
    assert!(exact_source(&source));
    assert!(exact_source_catalog(source.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap()));
    source.validate_previous_package().unwrap();
    assert!(source.validate_update_package().is_err(), "legacy source admission is not fresh-candidate admission");
    let historical = managed_reviewed::legacy_projection(&managed_reviewed::historical_target()).unwrap().unwrap();
    assert!(declaration_delta_matches(source.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap(), &historical).unwrap());
    assert!(target.classify_program_only_transition(&source).is_err(), "current handoff accepts exact a09; preserve the original a08 approval boundary");
    let mut missing = target.clone(); missing.activation.as_mut().unwrap().validated_from_build_ids.clear();
    missing.release_role = Some("baseline".into()); rebind(&mut missing);
    assert!(missing.classify_program_only_transition(&source).is_err());
    let mut extra = target.clone(); extra.activation.as_mut().unwrap().validated_from_build_ids.push("f".repeat(64)); rebind(&mut extra);
    assert!(extra.classify_program_only_transition(&source).is_err(), "this reviewed pair declares no extra source build");
    for field in ["build", "manifest", "catalog"] {
        let mut unknown = source.clone();
        match field {
            "build" => unknown.build_id = Some("a".repeat(64)),
            "manifest" => unknown.manifest_sha256 = Some("b".repeat(64)),
            "catalog" => unknown.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "c".repeat(64),
            _ => unreachable!(),
        }
        assert!(target.classify_program_only_transition(&unknown).is_err(), "{field}");
    }
}

#[test]
fn reviewed_a08_delta_rejects_extra_owner_leaf_path_schema_or_changed_old_owner_even_if_a_future_bundle_declared_it() {
    let source = previous(); let old = source.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap();
    let projected = managed_reviewed::legacy_projection(&managed_reviewed::historical_target()).unwrap().unwrap();
    let current = &projected;
    assert!(declaration_delta_matches(old, current).unwrap());
    for change in ["extra_owner", "extra_leaf", "extra_path", "schema", "scope", "codec", "old_owner", "binding_path", "binding_value", "missing_path"] {
        let mut target = current.clone();
        match change {
            "extra_owner" => { let mut owner = target.owners[0].clone(); owner.owner = "unapproved.owner".into(); target.owners.push(owner); }
            "extra_leaf" => { let owner = target.owners.iter_mut().find(|owner| owner.owner == "beichen.multimedia").unwrap(); owner.leaves.push(owner.leaves[0].clone()); }
            "extra_path" => target.owners.iter_mut().find(|owner| owner.owner == "beichen.multimedia").unwrap().leaves[0].root_binding.paths.push("unapproved/{id}.bin".into()),
            "schema" => target.schema_version += 1,
            "scope" => target.owners.iter_mut().find(|owner| owner.owner == "beichen.multimedia").unwrap().leaves[0].scope_binding = "workspace".into(),
            "codec" => target.owners.iter_mut().find(|owner| owner.owner == "beichen.multimedia").unwrap().leaves[0].format_descriptor = PersistentFormatDescriptor::UnversionedCodec,
            "old_owner" => target.owners[0].leaves[0].probe_binding.gap = "changed unrelated retained owner".into(),
            "binding_path" => target.source_bindings.iter_mut().find(|binding| binding.source_id == "s0304").unwrap().path = "core/unapproved.py".into(),
            "binding_value" => target.source_bindings[0].value = Some(serde_json::json!(999)),
            "missing_path" => target.owners.iter_mut().find(|owner| owner.owner == "beichen.data_chart").unwrap().leaves.iter_mut()
                .find(|leaf| leaf.leaf_id == "source-files").unwrap().root_binding.paths.retain(|path| path != CHART_SOURCE_PATH),
            _ => unreachable!(),
        }
        assert!(!declaration_delta_matches(old, &target).unwrap(), "{change}");
    }
    let mut untrusted = current.clone(); untrusted.source_bindings[0].sha256 = "d".repeat(64);
    assert!(declaration_delta_matches(old, &untrusted).unwrap(), "code hashes are not codec/path declarations");
    let mut untrusted_target = PersistentOwnerCatalog::bundled().unwrap().clone();
    untrusted_target.source_bindings[0].sha256 = "d".repeat(64);
    assert!(!admits(old, &untrusted_target).unwrap(), "but untrusted target hashes never receive admission");
}

#[test]
fn reviewed_a08_rule_is_not_used_for_fresh_or_ordinary_later_same_contract_packages() {
    let source = previous(); let mut fresh = candidate(&source);
    fresh.release_role = Some("baseline".into()); fresh.activation.as_mut().unwrap().validated_from_build_ids.clear(); rebind(&mut fresh);
    fresh.validate_update_package().unwrap(); assert!(!exact_source(&fresh));
    let mut later = fresh.clone(); later.release_role = Some("update".into()); later.version = "0.1.2".into();
    later.activation.as_mut().unwrap().validated_from_build_ids = vec![fresh.build_id.clone().unwrap()]; rebind(&mut later);
    assert_eq!(later.classify_program_only_transition(&fresh).unwrap(), ProgramOnlyTransition::SameContract);
}
