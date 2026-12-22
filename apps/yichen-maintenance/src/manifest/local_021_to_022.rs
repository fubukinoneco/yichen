//! Exact, forward-only local Setup edge. The reviewed data contract is not a
//! license for the old updater to open data subsequently written by the target.
use super::{MaintenanceSupport, PersistentFormatDescriptor, PersistentLeaf, PersistentOwnerCatalog,
    PortableRelease, ProgramOnlyTransition, SHORT_STARTUP_PROTOCOL, a08_reviewed_20261104::canonical, lower_hex};
use crate::MaintenanceResult;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, sync::OnceLock};

const SOURCE_VERSION: &str = "0.2.1";
const SOURCE_BUILD: &str = "5e30d2b0ab78812a504b495162b61c3bdf6947aafe8f45ac426e64bc2fd6bf04";
const SOURCE_MANIFEST: &str = "f6e6faf5d84f0a8d34173ce43bb11d0cd15aa789a892905a7512b2c2fb41f8ca";
const SOURCE_SUPPORT: &str = "6d27602cc763e019fa0f8aa946240898630f97c30a39e55d3592bdda28916368";
const TARGET_VERSION: &str = "0.2.2";
pub(crate) const VERIFIED_SETUP_REQUIRED: &str = "maintenance.local_021_to_022_verified_setup_required";
const UNAPPROVED: &str = "maintenance.local_021_to_022_contract_not_reviewed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewedItem { item: String, evidence_sha256: String }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    schema_version: u32,
    source_build_id: String,
    source_manifest_sha256: String,
    target_version: String,
    // Deliberately absent until the exact owner-by-owner forward review is complete.
    target_support_sha256: Option<String>,
    evidence: Vec<ReviewedItem>,
}

impl Review {
    fn parse(raw: &str) -> MaintenanceResult<Self> {
        let review: Self = serde_json::from_str(raw).map_err(|_| UNAPPROVED)?;
        if review.schema_version != 1 || review.source_build_id != SOURCE_BUILD
            || review.source_manifest_sha256 != SOURCE_MANIFEST || review.target_version != TARGET_VERSION
            || match &review.target_support_sha256 {
                None => !review.evidence.is_empty(),
                Some(hash) => !lower_hex(hash, 64) || review.evidence.is_empty(),
            }
            || review.evidence.windows(2).any(|pair| pair[0].item >= pair[1].item)
            || review.evidence.iter().any(|entry| !lower_hex(&entry.evidence_sha256, 64)) {
            return Err(UNAPPROVED.into());
        }
        Ok(review)
    }

    fn bundled() -> MaintenanceResult<&'static Self> {
        static REVIEW: OnceLock<MaintenanceResult<Review>> = OnceLock::new();
        REVIEW.get_or_init(|| Self::parse(include_str!(
            "../../../../architecture/reviewed_local_upgrade_0_2_2.json"
        ))).as_ref().map_err(Clone::clone)
    }

    fn admits(&self, old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
        let (Some(before), Some(after), Some(approved)) = (&old.persistent_owner_catalog,
            &new.persistent_owner_catalog, &self.target_support_sha256) else { return false; };
        if support_digest(new).as_ref() != Some(approved) { return false; }
        // The actual evidence lives with the release review. Its exact coverage
        // and hashes are bound here, but the hashes alone are not that review.
        affected_items(before, after).is_some_and(|items| !items.is_empty()
            && items.iter().eq(self.evidence.iter().map(|entry| &entry.item)))
    }
}

fn support_digest(value: &impl Serialize) -> Option<String> {
    let value = canonical(serde_json::to_value(value).ok()?);
    Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&value).ok()?)))
}

pub(super) fn validate_archived_source(release: &PortableRelease, support: &MaintenanceSupport) -> MaintenanceResult<bool> {
    if release.version != SOURCE_VERSION || release.build_id.as_deref() != Some(SOURCE_BUILD)
        || release.manifest_sha256() != Some(SOURCE_MANIFEST) { return Ok(false); }
    if support_digest(support).as_deref() != Some(SOURCE_SUPPORT) { return Err(UNAPPROVED.into()); }
    Ok(true)
}

pub(super) fn reserves(previous: &PortableRelease, target: &PortableRelease) -> bool {
    previous.build_id.as_deref() == Some(SOURCE_BUILD)
        && semver::Version::parse(&target.version).is_ok_and(|version| (version.major, version.minor, version.patch) == (0, 2, 2))
}

pub(super) fn classify_bound_pair(target: &PortableRelease, previous: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
    classify_review(target, previous, Review::bundled()?)
}

fn classify_review(target: &PortableRelease, previous: &PortableRelease, review: &Review) -> MaintenanceResult<ProgramOnlyTransition> {
    require_reviewed_pair(target, previous, review)?;
    // Historical approval proves the archived pair, not that this helper may
    // install it. A current package must still declare this helper's catalog.
    if target.maintenance.as_ref().and_then(|new| new.persistent_owner_catalog.as_ref())
        != Some(PersistentOwnerCatalog::bundled()?) {
        return Err(UNAPPROVED.into());
    }
    previous.validate_previous_package()?;
    target.validate_update_package()?;
    Ok(ProgramOnlyTransition::ReviewedLocal021To022)
}

fn require_reviewed_pair(target: &PortableRelease, previous: &PortableRelease, review: &Review) -> MaintenanceResult<()> {
    let old = previous.maintenance.as_ref().ok_or(UNAPPROVED)?;
    let new = target.maintenance.as_ref().ok_or(UNAPPROVED)?;
    if !cfg!(windows) || target.version != TARGET_VERSION || target.manifest_sha256().is_none()
        || ![previous, target].into_iter().all(|release| release.schema_version == 2
            && release.distribution == "portable-release" && !release.temporary_auth_bypass_capable
            && release.release_channel.as_deref() == Some("internal") && release.release_role.as_deref() == Some("update")
            && release.package_profile.as_deref() == Some("internal") && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL)
            && release.has_detached_builtin_models())
        || !target.activation.as_ref().is_some_and(|activation| activation.validated_from_build_ids == [SOURCE_BUILD])
        || !validate_archived_source(previous, old)? || !same_database_contract(old, new)
        || !review.admits(old, new) {
        return Err(UNAPPROVED.into());
    }
    Ok(())
}

fn same_database_contract(old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
    old.schema_version == 3 && new.schema_version == 3 && old.postgres_major_version == 17 && new.postgres_major_version == 17
        && old.design_layout_version == 5 && new.design_layout_version == 5 && old.helper == new.helper
        && old.owner_schema_matrix == new.owner_schema_matrix && old.sidecar_schema_matrix == new.sidecar_schema_matrix
}

fn format_uses_changed_source(format: &PersistentFormatDescriptor, changed: &BTreeSet<&str>) -> bool {
    match format {
        PersistentFormatDescriptor::Integer { source_bindings, .. } | PersistentFormatDescriptor::Literal { source_bindings, .. } =>
            source_bindings.iter().any(|source| changed.contains(source.as_str())),
        PersistentFormatDescriptor::Tuple { fields } => fields.iter().any(|field| format_uses_changed_source(&field.descriptor, changed)),
        _ => false,
    }
}

fn leaf_uses_changed_source(leaf: &PersistentLeaf, changed: &BTreeSet<&str>) -> bool {
    [&leaf.root_binding.construction_sources, &leaf.writer_bindings, &leaf.reader_bindings,
        &leaf.codec_bindings, &leaf.probe_binding.reader_bindings].into_iter().flatten()
        .any(|source| changed.contains(source.as_str())) || format_uses_changed_source(&leaf.format_descriptor, changed)
}

/// No root or old data path can be dropped or moved by this admission. A new
/// authoritative leaf, a changed reader, and a changed dependency each need
/// explicit evidence even when the storage version did not change.
pub(super) fn affected_items(before: &PersistentOwnerCatalog, after: &PersistentOwnerCatalog) -> Option<BTreeSet<String>> {
    if before.schema_version != after.schema_version || before.product != after.product
        || before.coverage_profile != after.coverage_profile { return None; }
    let old_sources: BTreeMap<_, _> = before.source_bindings.iter().map(|entry| (entry.source_id.as_str(), entry)).collect();
    let new_sources: BTreeMap<_, _> = after.source_bindings.iter().map(|entry| (entry.source_id.as_str(), entry)).collect();
    if old_sources.iter().any(|(id, old)| new_sources.get(id).is_none_or(|new| new.path != old.path)) { return None; }
    let changed: BTreeSet<_> = new_sources.iter().filter_map(|(&id, new)| (old_sources.get(id) != Some(new)).then_some(id)).collect();
    let mut affected: BTreeSet<_> = changed.iter().map(|id| format!("source:{id}")).collect();
    if before.roots.iter().any(|root| !after.roots.contains(root)) { return None; }
    let roots: BTreeSet<_> = after.roots.iter().filter(|root| !before.roots.contains(root)
        || root.construction_sources.iter().any(|id| changed.contains(id.as_str())))
        .map(|root| format!("root:{}", root.root_id)).collect();
    affected.extend(roots.iter().cloned());
    if before.owners.iter().any(|owner| !after.owners.iter().any(|entry| entry.owner == owner.owner)) { return None; }
    for owner in &after.owners {
        let old = before.owners.iter().find(|record| record.owner == owner.owner);
        if old.is_some_and(|record| record.leaves.iter().any(|leaf| !owner.leaves.iter().any(|entry| entry.leaf_id == leaf.leaf_id))) {
            return None;
        }
        for leaf in &owner.leaves {
            let previous = old.and_then(|entry| entry.leaves.iter().find(|entry| entry.leaf_id == leaf.leaf_id));
            if previous.is_some_and(|entry| entry.parent != leaf.parent || entry.scope_binding != leaf.scope_binding
                || entry.root_binding.root_id != leaf.root_binding.root_id || entry.preservation != leaf.preservation
                || entry.admission_status != leaf.admission_status
                || entry.root_binding.paths.iter().any(|path| !leaf.root_binding.paths.contains(path))) { return None; }
            if previous != Some(leaf) || leaf_uses_changed_source(leaf, &changed)
                || roots.contains(&format!("root:{}", leaf.root_binding.root_id))
                || leaf.dependencies.iter().any(|dependency| roots.contains(dependency)) {
                affected.insert(format!("leaf:{}/{}", owner.owner, leaf.leaf_id));
            }
        }
    }
    // Review retained dependents of changed authority or pending-responsibility
    // leaves as well; a stable codec is not by itself a stable permission check.
    loop {
        let size = affected.len();
        for owner in &after.owners {
            for leaf in &owner.leaves {
                if leaf.dependencies.iter().any(|dependency| affected.contains(dependency)) {
                    affected.insert(format!("leaf:{}/{}", owner.owner, leaf.leaf_id));
                }
            }
        }
        if affected.len() == size { break; }
    }
    Some(affected)
}

#[cfg(all(test, windows))]
mod tests;
