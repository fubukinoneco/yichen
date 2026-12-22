//! The full local Setup edge from the exact public W23T03 release.
//! Admission does not give the old executable access to target-written Data.
use super::{
    HELPER_PATH, MaintenanceSupport, PersistentOwnerCatalog, PortableRelease,
    ProgramOnlyTransition, SHORT_STARTUP_PROTOCOL, a08_reviewed_20261104::canonical,
    local_021_to_022::affected_items, lower_hex,
};
use crate::MaintenanceResult;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

const SOURCE_VERSION: &str = "0.2.3";
const SOURCE_BUILD: &str = "c67bfdade9399a799bda7115653ca515fcc8fb74c75ee2e172431d4a5286bccf";
const SOURCE_MANIFEST: &str = "83c835a9446df19d0d8f798562bb4b5f3fef2697d056317dc0f97dcc9d8c7e60";
const SOURCE_SUPPORT: &str = "e0fbb6e489be1d4353927b9260fa5331bb613d5671ee65ab61447575e28c958b";
const TARGET_VERSION: &str = "0.2.4";
const WORKSPACE_POSTGRES_ADVANCES: [(&str, u64, u64); 2] =
    [("yichen.server", 36, 37), ("yichen.xingshi.formal", 6, 8)];
pub(super) const VERIFIED_SETUP_REQUIRED: &str =
    "maintenance.local_023_to_024_verified_setup_required";
const UNAPPROVED: &str = "maintenance.local_023_to_024_contract_not_reviewed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewedItem {
    item: String,
    evidence_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    schema_version: u32,
    source_build_id: String,
    source_manifest_sha256: String,
    target_version: String,
    target_support_sha256: Option<String>,
    evidence: Vec<ReviewedItem>,
}

impl Review {
    fn parse(raw: &str) -> MaintenanceResult<Self> {
        let review: Self = serde_json::from_str(raw).map_err(|_| UNAPPROVED)?;
        if review.schema_version != 1
            || review.source_build_id != SOURCE_BUILD
            || review.source_manifest_sha256 != SOURCE_MANIFEST
            || review.target_version != TARGET_VERSION
            || match &review.target_support_sha256 {
                None => !review.evidence.is_empty(),
                Some(hash) => !lower_hex(hash, 64) || review.evidence.is_empty(),
            }
            || review
                .evidence
                .windows(2)
                .any(|pair| pair[0].item >= pair[1].item)
            || review
                .evidence
                .iter()
                .any(|entry| !lower_hex(&entry.evidence_sha256, 64))
        {
            return Err(UNAPPROVED.into());
        }
        Ok(review)
    }

    fn bundled() -> MaintenanceResult<&'static Self> {
        static REVIEW: OnceLock<MaintenanceResult<Review>> = OnceLock::new();
        REVIEW
            .get_or_init(|| Self::parse(include_str!("reviewed_local_upgrade_0_2_4.json")))
            .as_ref()
            .map_err(Clone::clone)
    }

    fn admits(&self, old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
        let (Some(before), Some(after), Some(approved)) = (
            &old.persistent_owner_catalog,
            &new.persistent_owner_catalog,
            &self.target_support_sha256,
        ) else {
            return false;
        };
        if support_digest(new).as_ref() != Some(approved) {
            return false;
        }
        let Some(mut affected) = affected_items(before, after) else {
            return false;
        };
        affected.extend(
            WORKSPACE_POSTGRES_ADVANCES
                .map(|(module, _, _)| format!("postgres:workspace/{module}")),
        );
        affected
            .iter()
            .eq(self.evidence.iter().map(|entry| &entry.item))
    }
}

fn support_digest(value: &MaintenanceSupport) -> Option<String> {
    let value = canonical(serde_json::to_value(value).ok()?);
    Some(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&value).ok()?)
    ))
}

fn exact_source(release: &PortableRelease) -> bool {
    release.version == SOURCE_VERSION
        && release.build_id.as_deref() == Some(SOURCE_BUILD)
        && release.manifest_sha256() == Some(SOURCE_MANIFEST)
}

pub(super) fn validate_archived_source(
    release: &PortableRelease,
    support: &MaintenanceSupport,
) -> MaintenanceResult<bool> {
    if !exact_source(release) {
        return Ok(false);
    }
    if support_digest(support).as_deref() != Some(SOURCE_SUPPORT) {
        return Err(UNAPPROVED.into());
    }
    Ok(true)
}

// Reserve spellings of the target (including prereleases and build metadata),
// but the bound pair below only accepts the exact stable version.
pub(super) fn targets(target: &PortableRelease) -> bool {
    semver::Version::parse(&target.version)
        .is_ok_and(|version| (version.major, version.minor, version.patch) == (0, 2, 4))
}

pub(super) fn reserves(previous: &PortableRelease, target: &PortableRelease) -> bool {
    targets(target)
        && (previous.build_id.as_deref() == Some(SOURCE_BUILD)
            || target.activation.as_ref().is_some_and(|activation| {
                activation
                    .validated_from_build_ids
                    .iter()
                    .any(|build| build == SOURCE_BUILD)
            }))
}

pub(super) fn classify_bound_pair(
    target: &PortableRelease,
    previous: &PortableRelease,
) -> MaintenanceResult<ProgramOnlyTransition> {
    classify_review(target, previous, Review::bundled()?)
}

fn classify_review(
    target: &PortableRelease,
    previous: &PortableRelease,
    review: &Review,
) -> MaintenanceResult<ProgramOnlyTransition> {
    let old = previous.maintenance.as_ref().ok_or(UNAPPROVED)?;
    let new = target.maintenance.as_ref().ok_or(UNAPPROVED)?;
    if !cfg!(windows)
        || !exact_source(previous)
        || target.version != TARGET_VERSION
        || target.manifest_sha256().is_none()
        || ![previous, target].into_iter().all(|release| {
            release.schema_version == 2
                && release.distribution == "portable-release"
                && !release.temporary_auth_bypass_capable
                && release.release_channel.as_deref() == Some("internal")
                && release.release_role.as_deref() == Some("update")
                && release.package_profile.as_deref() == Some("internal")
                && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL)
                && release.has_detached_builtin_models()
        })
        || !target
            .activation
            .as_ref()
            .is_some_and(|activation| activation.validated_from_build_ids == [SOURCE_BUILD])
        || !only_reviewed_database_advances(old, new)
        || new.persistent_owner_catalog.as_ref() != Some(PersistentOwnerCatalog::bundled()?)
        || !review.admits(old, new)
    {
        return Err(UNAPPROVED.into());
    }
    previous.validate_previous_package()?;
    target.validate_update_package()?;
    Ok(ProgramOnlyTransition::ReviewedLocal023To024)
}

fn only_reviewed_database_advances(old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
    if ![old, new].into_iter().all(|support| {
        support.schema_version == 3
            && support.postgres_major_version == 17
            && support.design_layout_version == 5
            && support.helper == HELPER_PATH
    }) || old.sidecar_schema_matrix != new.sidecar_schema_matrix
        || !old
            .sidecar_schema_matrix
            .as_ref()
            .is_some_and(|matrix| matrix.schema_version == 2)
    {
        return false;
    }
    let mut expected = old.owner_schema_matrix.clone();
    let Some(modules) = expected
        .pointer_mut("/database_scopes/workspace/modules")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return false;
    };
    for (module, previous, target) in WORKSPACE_POSTGRES_ADVANCES {
        let mut rows = modules.iter_mut().filter(|row| row["module"] == module);
        let Some(row) = rows.next() else {
            return false;
        };
        if rows.next().is_some() || row["target_version"].as_u64() != Some(previous) {
            return false;
        }
        row["target_version"] = target.into();
    }
    expected == new.owner_schema_matrix
}

#[cfg(all(test, windows))]
pub(super) mod tests;
