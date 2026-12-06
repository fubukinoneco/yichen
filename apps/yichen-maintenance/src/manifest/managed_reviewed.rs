use super::*;

pub(super) const T13_BUILD: &str = "598be239b78ad456a456b3f5b8c33d2dc0e08f4f5f63ab85f7cee05ff7ba015d";
const T13_MANIFEST: &str = "edcd04ed0b5cbcc07834a9f10eff88037301d23bcdd7ca79132c139218936f0e";
const LEGACY_CATALOG: &str = "0c5b6dcc4e2449c719aec657c76679e25b780b88dcfc8f09850bc7e696d34854";
const TARGET_CATALOG: &str = "799ea5ba2d9e4df41c238d9ed9a8a92b77c8bfa2347d52221951046baed99a90";
const MEMORY_ONLY_SOURCES: &[(&str, &str, &str, &str, &str)] = &[
    ("s0189", "core/llm_core/local_deploy/sovits_contract.py", "python:module",
        "196cdc24e9a06141a17084f1210c82a3ae92a5ea2ad8749eacf4a4dbd82e23ee",
        "3cc5dba6a64097bc58669681d72acb9509d2025e7319ef1cdd5f4e5f4a927c69"),
    ("s0247", "core/beichen_hub/application.py", "python:items:method.BeichenApplication.__init__",
        "1952d4113662a2e41288cf7c91eb318b510cebb2a3dca205058562787fdee225",
        "c0af34680ad136b68fe978b13336a85bcda85932cc093a8b02a43ac36a9c0a79"),
];

fn digest(catalog: &PersistentOwnerCatalog) -> MaintenanceResult<String> {
    let value = serde_json::to_value(catalog).map(a08_reviewed_20261104::canonical)
        .map_err(|_| "maintenance.reviewed_catalog_rule_invalid")?;
    let bytes = serde_json::to_vec(&value).map_err(|_| "maintenance.reviewed_catalog_rule_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn exact_t13_source(release: &PortableRelease) -> bool {
    release.build_id.as_deref() == Some(T13_BUILD) && release.manifest_sha256.as_deref() == Some(T13_MANIFEST)
}

pub(super) fn exact_source(release: &PortableRelease) -> bool {
    exact_t13_source(release) || a08_reviewed_20261104::exact_source(release)
}

pub(super) fn exact_legacy_catalog(catalog: &PersistentOwnerCatalog) -> bool {
    digest(catalog).is_ok_and(|value| value == LEGACY_CATALOG)
}

/// This is a declaration proof only. No user store, external directory or credential is rewritten.
pub(super) fn legacy_projection(target: &PersistentOwnerCatalog) -> MaintenanceResult<Option<PersistentOwnerCatalog>> {
    if digest(target)? != TARGET_CATALOG { return Ok(None); }
    let mut projected = target.clone();
    projected.roots.retain(|root| root.root_id != "MANAGED_INSTALLATION");
    projected.owners.retain(|owner| owner.owner != "yichen.maintenance");
    projected.source_bindings.retain(|source| !matches!(source.source_id.as_str(),
        "s0309" | "s0310" | "s0311" | "s0312" | "s0313" | "s0314" | "s0315" | "s0316" | "s0317"));
    for (id, path, selector, before, after) in MEMORY_ONLY_SOURCES {
        let source = projected.source_bindings.iter_mut().find(|source| source.source_id == *id)
            .ok_or("maintenance.reviewed_catalog_rule_invalid")?;
        if source.path != *path || source.selector != *selector || source.sha256 != *after || source.value.is_some() {
            return Err("maintenance.reviewed_catalog_rule_invalid".into());
        }
        source.sha256 = (*before).into();
    }
    if !exact_legacy_catalog(&projected) { return Err("maintenance.reviewed_catalog_rule_invalid".into()); }
    Ok(Some(projected))
}

pub(super) fn admits(previous: &PersistentOwnerCatalog, target: &PersistentOwnerCatalog) -> MaintenanceResult<bool> {
    target.validate()?;
    if target != PersistentOwnerCatalog::bundled()? { return Ok(false); }
    let Some(projected) = legacy_projection(target)? else { return Ok(false); };
    if exact_legacy_catalog(previous) { return Ok(*previous == projected); }
    // Preserve only the already reviewed A08 drawing/media declaration delta, after proving the new delta independently.
    a08_reviewed_20261104::declaration_delta_matches(previous, &projected)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) fn historical_target() -> PersistentOwnerCatalog {
    let catalog = serde_json::from_str(include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/managed-target-20261106.json"))).unwrap();
    assert_eq!(digest(&catalog).unwrap(), TARGET_CATALOG);
    catalog
}
