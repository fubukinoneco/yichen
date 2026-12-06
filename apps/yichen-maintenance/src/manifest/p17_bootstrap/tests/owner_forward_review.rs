use super::*;
use serde_json::{Value, to_value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Audit {
    architecture: [String; 4],
    catalog_sha256: [String; 4],
    postgres_matrix_sha256: [String; 4],
    sidecar_matrix_sha256: [String; 4],
    // Each divergent binding, owner name or leaf compares its full typed row.
    delta: BTreeMap<String, [Option<String>; 4]>,
}

fn index(catalog: &PersistentOwnerCatalog) -> BTreeMap<String, Value> {
    fn insert(result: &mut BTreeMap<String, Value>, key: String, value: impl Serialize) {
        assert!(result.insert(key.clone(), to_value(value).unwrap()).is_none(), "duplicate row: {key}");
    }
    let mut result = BTreeMap::new();
    assert!(catalog.source_bindings.windows(2).all(|pair| pair[0].source_id < pair[1].source_id));
    for source in &catalog.source_bindings {
        insert(&mut result, format!("binding/{}", source.source_id), source);
    }
    assert!(catalog.owners.windows(2).all(|pair| pair[0].owner < pair[1].owner));
    for owner in &catalog.owners {
        assert!(owner.leaves.windows(2).all(|pair| pair[0].leaf_id < pair[1].leaf_id));
        insert(&mut result, format!("owner/{}", owner.owner), &owner.owner);
        for leaf in &owner.leaves {
            insert(&mut result, format!("leaf/{}/{}", owner.owner, leaf.leaf_id), leaf);
        }
    }
    result
}

#[test]
fn browser_owner_forward_catalog_prefix_is_only_for_owned_schedule_occurrences() {
    let admitted = "conversation_framework/schedule_occurrences/v1/{owner_sha256}/{prefix}/{id}.json";
    assert!(super::super::super::catalog_path(admitted));
    for invalid in [
        "conversation_framework/schedule_occurrences/v1/{prefix}/{owner_sha256}/{id}.json",
        "conversation_framework/schedule_occurrences/v1/{owner_sha256}/{prefix}/../{id}.json",
        "conversation_framework/schedule_occurrences/v2/{owner_sha256}/{prefix}/{id}.json",
        "conversation_framework/{prefix}/{id}.json",
    ] {
        assert!(!super::super::super::catalog_path(invalid), "{invalid}");
    }
}

#[test]
fn browser_owner_forward_audit_covers_complete_typed_catalog_and_three_origins() {
    with_reviewed_019_support(audit_reviewed_019);
}

fn audit_reviewed_019(target: &MaintenanceSupport) {
    let predecessors = predecessor_projections();
    let supports = [historical_browser_support(), &predecessors.regular.support, &predecessors.special.support, target];
    let catalogs = supports.map(|support| support.persistent_owner_catalog.as_ref().unwrap());
    catalogs[3].validate().unwrap();
    let audit: Audit = serde_json::from_str(include_str!(
        "../../../../../../docs/handoffs/round2-019-upgrade-target-delta-20261115.json"
    )).unwrap();
    assert_eq!(audit.architecture, ["historical_019", "regular_018", "special_018", "reviewed_019"]);
    assert_eq!(catalogs.map(|catalog| digest(catalog).unwrap()), audit.catalog_sha256);
    assert_eq!(supports.map(|support| digest(&support.owner_schema_matrix).unwrap()), audit.postgres_matrix_sha256);
    assert_eq!(supports.map(|support| support.sidecar_schema_matrix.as_ref().and_then(digest).unwrap()), audit.sidecar_matrix_sha256);
    for before in &catalogs[..3] {
        assert_eq!(before.schema_version, catalogs[3].schema_version);
        assert_eq!(before.product, catalogs[3].product);
        assert_eq!(before.coverage_profile, catalogs[3].coverage_profile);
        assert_eq!(before.roots, catalogs[3].roots);
    }
    for (i, source) in BrowserModulePredecessors::bundled().unwrap().sources.iter().enumerate() {
        verify_reviewed_source_support(source, supports[i + 1]).unwrap();
        assert!(exact_browser_catalog_delta(catalogs[i + 1], catalogs[0], i == 1));
        assert!(only_browser_owner_forward_schema_steps(supports[i + 1], supports[3]));
    }
    let indexed = catalogs.map(index);
    let keys = indexed.iter().flat_map(BTreeMap::keys).collect::<BTreeSet<_>>();
    let changed = keys.iter().filter(|key| indexed[..3].iter().any(|before| before.get(**key) != indexed[3].get(**key)))
        .copied().collect::<BTreeSet<_>>();
    assert_eq!(changed, audit.delta.keys().collect::<BTreeSet<_>>());
    for i in 0..3 {
        let mut projected = indexed[3].clone();
        for (key, hashes) in &audit.delta {
            assert_eq!(projected.get(key).and_then(digest), hashes[3], "current row: {key}");
            let original = indexed[i].get(key);
            assert_eq!(original.and_then(digest), hashes[i], "origin {i}: {key}");
            if let Some(value) = original { projected.insert(key.clone(), value.clone()); }
            else { projected.remove(key); }
        }
        assert_eq!(projected, indexed[i]);
    }
}
