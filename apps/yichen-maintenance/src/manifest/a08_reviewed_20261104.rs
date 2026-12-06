use super::*;

pub(crate) const SOURCE_BUILD: &str = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8";
pub(crate) const SOURCE_MANIFEST: &str = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea";
pub(crate) const SOURCE_CATALOG: &str = "be140773b031d83eb1108979fff898ca9e6e0192940c33fe62273d0713b46ac9";
const CHART_SOURCE_PATH: &str = "artifacts/data-chart/{hash}/sources/{hash}.json";
const ADDED_BINDINGS: &[(&str, &str, &str)] = &[
    ("s0304", "core/beichen_hub/multimedia_toolkit/cache.py", "python:items:class.MaterialCache,function.caller_scope"),
    ("s0305", "core/beichen_hub/multimedia_toolkit/service.py", "python:items:class.MultimediaService,class._DeadlineContext"),
    ("s0306", "core/beichen_hub/multimedia_toolkit/provider.py", "python:items:method.MultimediaCapabilityProvider.__init__"),
    ("s0307", "core/beichen_hub/multimedia_toolkit/sources.py", "python:items:class.MediaSources,function._public_headers,function.download_public,function.validate_public_url"),
    ("s0308", "core/beichen_hub/multimedia_toolkit/subtitles.py", "python:items:function.parse_subtitles,function.seconds"),
];

pub(super) fn canonical(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => values.into_iter().map(canonical).collect(),
        serde_json::Value::Object(values) => {
            let mut fields: Vec<_> = values.into_iter().collect();
            fields.sort_by(|left, right| left.0.cmp(&right.0));
            serde_json::Value::Object(fields.into_iter().map(|(key, value)| (key, canonical(value))).collect())
        }
        value => value,
    }
}

pub(super) fn exact_source(release: &PortableRelease) -> bool {
    release.build_id.as_deref() == Some(SOURCE_BUILD) && release.manifest_sha256.as_deref() == Some(SOURCE_MANIFEST)
}

pub(super) fn exact_source_catalog(catalog: &PersistentOwnerCatalog) -> bool {
    serde_json::to_value(catalog).ok().map(canonical).and_then(|value| serde_json::to_vec(&value).ok())
        .is_some_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == SOURCE_CATALOG)
}

pub(super) fn declaration_delta_matches(previous: &PersistentOwnerCatalog, target: &PersistentOwnerCatalog) -> MaintenanceResult<bool> {
    if !exact_source_catalog(previous) { return Ok(false); }
    let approved: PersistentOwner = serde_json::from_str(include_str!("a08-reviewed-multimedia-20261104.json"))
        .map_err(|_| "maintenance.reviewed_catalog_rule_invalid")?;
    let mut reduced = target.clone();
    let additions: Vec<_> = reduced.source_bindings.iter().filter(|binding|
        ADDED_BINDINGS.iter().any(|(id, _, _)| binding.source_id == *id)).collect();
    if additions.len() != ADDED_BINDINGS.len() || ADDED_BINDINGS.iter().any(|(id, path, selector)| {
        additions.iter().filter(|binding| binding.source_id == *id && binding.path == *path && binding.selector == *selector
            && binding.value.is_none() && lower_hex(&binding.sha256, 64)).count() != 1
    }) { return Ok(false); }
    reduced.source_bindings.retain(|binding| !ADDED_BINDINGS.iter().any(|(id, _, _)| binding.source_id == *id));
    if reduced.source_bindings.len() != previous.source_bindings.len() { return Ok(false); }
    for (binding, old) in reduced.source_bindings.iter_mut().zip(&previous.source_bindings) {
        if (&binding.source_id, &binding.path, &binding.selector, &binding.value) != (&old.source_id, &old.path, &old.selector, &old.value)
            || !lower_hex(&binding.sha256, 64) { return Ok(false); }
        // Only a trusted target's code hash may differ; the entire old catalog is independently pinned above.
        binding.sha256.clone_from(&old.sha256);
    }
    if reduced.owners.iter().filter(|owner| owner.owner == approved.owner).count() != 1
        || reduced.owners.iter().find(|owner| owner.owner == approved.owner) != Some(&approved) { return Ok(false); }
    reduced.owners.retain(|owner| owner.owner != approved.owner);
    let Some(chart) = reduced.owners.iter_mut().find(|owner| owner.owner == "beichen.data_chart")
        .and_then(|owner| owner.leaves.iter_mut().find(|leaf| leaf.leaf_id == "source-files")) else { return Ok(false); };
    if chart.root_binding.paths.iter().filter(|path| path.as_str() == CHART_SOURCE_PATH).count() != 1 { return Ok(false); }
    chart.root_binding.paths.retain(|path| path != CHART_SOURCE_PATH);
    Ok(reduced == *previous)
}

pub(super) fn admits(previous: &PersistentOwnerCatalog, target: &PersistentOwnerCatalog) -> MaintenanceResult<bool> {
    target.validate()?;
    if target != PersistentOwnerCatalog::bundled()? { return Ok(false); }
    let projected = managed_reviewed::legacy_projection(target)?;
    declaration_delta_matches(previous, projected.as_ref().unwrap_or(target))
}

#[cfg(test)]
mod tests;
