use super::*;

pub(crate) const SOURCE_BUILD: &str = "d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73";
const SOURCE_MANIFEST: &str = "d2f50a55a90c6d0a50ebb157021db44e03786a5ae12a83a3f97584963b50dd0b";
// Exact handoff target; publisher-wheel source handling changes only s0310/s0311.
const TARGET_CATALOG: &str = "bebc7c3aa8040309fc7fa75b1af61ab091c2f79a11f9f848d2c3838525deabed";

pub(crate) fn exact_source(release: &PortableRelease) -> bool {
    release.build_id.as_deref() == Some(SOURCE_BUILD) && release.manifest_sha256.as_deref() == Some(SOURCE_MANIFEST)
}

pub(crate) fn legacy_base(release: &PortableRelease) -> bool {
    release.exact_a07_source() || exact_source(release)
}

pub(crate) fn previous_long_slot(release: &PortableRelease) -> bool {
    a08_reviewed_20261104::exact_source(release)
}

pub(super) fn admits(target: &PersistentOwnerCatalog) -> MaintenanceResult<bool> {
    if target != PersistentOwnerCatalog::bundled()? { return Ok(false); }
    let value = serde_json::to_value(target).map(a08_reviewed_20261104::canonical)
        .map_err(|_| "maintenance.reviewed_catalog_rule_invalid")?;
    let bytes = serde_json::to_vec(&value).map_err(|_| "maintenance.reviewed_catalog_rule_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)) == TARGET_CATALOG)
}
