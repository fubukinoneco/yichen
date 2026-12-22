//! Publisher-attested, program-only forward edges. A new leaf may declare a
//! disjoint, backed data path; it does not authorize migration or re-ownership.
use super::*;
use crate::manifest::{PersistentLeaf, valid_program_path};
use std::collections::BTreeMap;

const MAX_DELTA: usize = 256;
const MAX_REVIEW: u64 = 65536;
const EXCLUDED_BROWSERS: &[&str] = &[
    "identities/{person}/browser-profile",
    "identities/{person}/browser-service",
    "identities/{person}/.browser-profile-retired-v1",
    "identities/{person}/.browser-service-retired-v1",
    "identities/{person}/browser-module-v2/profile",
];

#[derive(Serialize)]
pub(super) struct Review<'a> {
    kind: &'static str,
    source_version: &'a str,
    source_build_id: &'a str,
    source_manifest_sha256: &'a str,
    target_version: &'a str,
    target_source_revision: &'a str,
    evidence_sha256: &'a str,
    changes: Vec<(&'a str, &'a str, &'a str)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_package_profile: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_catalog_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    added_sources: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    added_leaves: Option<Vec<(&'a str, &'a str)>>,
}

fn stable_version(release: &PortableRelease) -> Option<semver::Version> {
    let version = semver::Version::parse(&release.version).ok()?;
    (version.pre.is_empty() && version.build.is_empty()).then_some(version)
}

fn reviewed_release(release: &PortableRelease) -> bool {
    cfg!(windows) && release.schema_version == 2 && release.distribution == "portable-release"
        && !release.temporary_auth_bypass_capable && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL)
        && release.manifest_sha256().is_some()
}

fn internal_release(release: &PortableRelease) -> bool {
    release.release_channel.as_deref() == Some("internal") && release.package_profile.as_deref() == Some("internal")
        && matches!(release.release_role.as_deref(), Some("baseline" | "update"))
}

pub(super) fn is_official_forward_target(release: &PortableRelease) -> bool {
    // GitHub visibility is independent of the on-disk profile. The established
    // official manifest has neither internal channel nor internal role fields.
    reviewed_release(release) && release.release_channel.is_none() && release.release_role.is_none()
        && release.package_profile.as_deref() == Some("official")
        && stable_version(release).is_some_and(|v| v >= semver::Version::new(0, 2, 3))
}

pub(in crate::manifest) fn review_members<'a>(target: &'a PortableRelease, source: &str) ->
    Option<(&'a crate::manifest::ReleaseFile, &'a crate::manifest::ReleaseFile)> {
    let base = format!("docs/maintenance/forward/{source}");
    let path = |name| format!("{base}/{name}");
    let proof = path("review.json");
    let evidence = path("evidence.json");
    let entry = |path: &str| target.program_files.iter().find(|f| f.path == path
        && (1..=MAX_REVIEW).contains(&f.size_bytes) && lower_hex(&f.sha256, 64));
    Some((entry(&proof)?, entry(&evidence)?))
}

pub(in crate::manifest) fn carries_review(target: &PortableRelease) -> bool {
    reviewed_release(target) && (is_official_forward_target(target)
        || internal_release(target) && internal_update(target)
            && stable_version(target).is_some_and(|v| v >= semver::Version::new(0, 2, 3)))
        && target.activation.as_ref().is_some_and(|activation|
            activation.validated_from_build_ids.iter().any(|source|
                lower_hex(source, 64) && review_members(target, source).is_some()))
}

fn data_paths(catalog: &PersistentOwnerCatalog, leaf: &PersistentLeaf) -> Option<Vec<String>> {
    let root = catalog.roots.iter().find(|root| root.root_id == leaf.root_binding.root_id
        && root.backup_scope == "whole_data")?;
    let paths = &leaf.root_binding.paths;
    if root.root_id == "DATA" {
        Some(paths.clone())
    } else {
        Some(paths.iter().map(|path| format!("{}/{path}", root.path_template)).collect())
    }
}

fn possible_overlap(left: &str, right: &str) -> bool {
    for (a, b) in left.split('/').zip(right.split('/')) {
        // "file" can stand for a subtree, not just one component.
        if [a, b].iter().any(|s| s.contains("{file}") || s.contains("{filename}")) { return true; }
        if !a.contains('{') && !b.contains('{') && a.to_uppercase() != b.to_uppercase() { return false; }
    }
    // Identical paths or a file/directory prefix cannot prove disjointness.
    true
}

pub(super) fn review<'a>(previous: &'a PortableRelease, target: &'a PortableRelease,
    old: &'a MaintenanceSupport, new: &'a MaintenanceSupport, evidence: &'a str) -> Option<Review<'a>> {
    let from = stable_version(previous)?;
    let to = stable_version(target)?;
    let official = is_official_forward_target(target);
    if from < semver::Version::new(0, 2, 1) || to <= from
        || ![previous, target].into_iter().all(reviewed_release)
        || !(internal_release(previous) || official && is_official_forward_target(previous))
        || !(official || internal_release(target) && internal_update(target))
        || !lower_hex(evidence, 64)
        || ![old, new].iter().all(|s| s.schema_version == 3 && s.postgres_major_version == 17
            && s.design_layout_version == 5 && s.helper == crate::manifest::HELPER_PATH
            && s.sidecar_schema_matrix.as_ref().is_some_and(|m| m.schema_version == 2))
        || old.owner_schema_matrix != new.owner_schema_matrix || old.sidecar_schema_matrix != new.sidecar_schema_matrix {
        return None;
    }
    let source = previous.build_id.as_deref()?;
    let revision = target.source_revision.as_deref()?;
    if !target.activation.as_ref()?.validated_from_build_ids.iter().any(|b| b == source)
        || revision.is_empty() || revision.len() > 160 || !revision.is_ascii() { return None; }
    let before = old.persistent_owner_catalog.as_ref()?;
    let after = new.persistent_owner_catalog.as_ref()?;
    if before.schema_version != after.schema_version || before.product != after.product
        || before.coverage_profile != after.coverage_profile || before.roots != after.roots
        || before.owners.iter().map(|o| &o.owner).ne(after.owners.iter().map(|o| &o.owner)) {
        return None;
    }

    let old_sources: BTreeMap<_, _> = before.source_bindings.iter().map(|s| (s.source_id.as_str(), s)).collect();
    let new_sources: BTreeMap<_, _> = after.source_bindings.iter().map(|s| (s.source_id.as_str(), s)).collect();
    let mut changes = Vec::new();
    for (&id, a) in &old_sources {
        let b = new_sources.get(id)?;
        if a.path != b.path || a.selector != b.selector || a.value != b.value { return None; }
        if a.sha256 != b.sha256 {
            changes.push((id, a.sha256.as_str(), b.sha256.as_str()));
        }
    }
    let added_sources: Vec<_> = new_sources.keys().copied().filter(|id| !old_sources.contains_key(id)).collect();
    let mut added_leaves = Vec::new();
    for (old_owner, new_owner) in before.owners.iter().zip(&after.owners) {
        let old_leaves: BTreeMap<_, _> = old_owner.leaves.iter().map(|l| (l.leaf_id.as_str(), l)).collect();
        let new_leaves: BTreeMap<_, _> = new_owner.leaves.iter().map(|l| (l.leaf_id.as_str(), l)).collect();
        if old_leaves.iter().any(|(id, old)| new_leaves.get(id) != Some(old)) { return None; }
        added_leaves.extend(new_leaves.into_iter().filter(|(id, _)| !old_leaves.contains_key(id))
            .map(|(id, leaf)| (new_owner.owner.as_str(), id, leaf)));
    }
    if changes.len() + added_sources.len() + added_leaves.len() > MAX_DELTA { return None; }
    let extended = official || !added_sources.is_empty() || !added_leaves.is_empty();
    if extended {
        if from < semver::Version::new(0, 2, 2) || to < semver::Version::new(0, 2, 3)
            || !revision.bytes().all(|b| b.is_ascii_graphic()) { return None; }
        let mut occupied: Vec<_> = before.owners.iter().flat_map(|o| &o.leaves)
            .filter_map(|l| data_paths(before, l)).flatten().chain(EXCLUDED_BROWSERS.iter().map(|p| p.to_string())).collect();
        let mut path_count = 0;
        for (_, _, leaf) in &added_leaves {
            let paths = data_paths(after, leaf)?;
            path_count += paths.len();
            if path_count > MAX_DELTA || paths.is_empty() || leaf.admission_status != "same_contract_only" { return None; }
            for path in &paths {
                if !path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_.-{}".contains(&b))
                    || !valid_program_path(&format!("forward-data/{path}"))
                    || occupied.iter().any(|old_path| possible_overlap(old_path, path)) { return None; }
            }
            // A single owner may have multiple templates for the same new leaf.
            occupied.extend(paths);
        }
    } else if changes.is_empty() { return None; }
    Some(Review { kind: if extended { "yichen.program-only-codec-review.v2" } else { "yichen.program-only-codec-review.v1" },
        source_version: &previous.version,
        source_build_id: source, source_manifest_sha256: previous.manifest_sha256()?,
        target_version: &target.version, target_source_revision: revision, evidence_sha256: evidence, changes,
        target_package_profile: if extended { target.package_profile.as_deref() } else { None },
        target_catalog_sha256: if extended { Some(digest(after)?) } else { None },
        added_sources: extended.then_some(added_sources),
        added_leaves: extended.then(|| added_leaves.into_iter().map(|(owner, id, _)| (owner, id)).collect()),
    })
}

pub(super) fn admits(previous: &PortableRelease, target: &PortableRelease, old: &MaintenanceSupport,
    new: &MaintenanceSupport) -> MaintenanceResult<bool> {
    if old == new && !is_official_forward_target(target) { return Ok(false); }
    let Some(source) = previous.build_id.as_deref() else { return Ok(false) };
    let Some((proof, evidence)) = review_members(target, source) else { return Ok(false) };
    let Some(document) = review(previous, target, old, new, &evidence.sha256) else { return Ok(false) };
    let v2 = document.added_leaves.is_some();
    let bytes = serde_json::to_vec(&document).map_err(|_| OWNER_MIGRATION_UNSUPPORTED)?;
    if proof.size_bytes != bytes.len() as u64 || proof.sha256 != format!("{:x}", Sha256::digest(&bytes)) {
        return Ok(false);
    }
    if v2 && new.validate_sidecar_declaration().is_ok() {
        previous.validate_forward_previous_package()?;
    } else {
        previous.validate_previous_package()?;
    }
    Ok(true)
}
