use super::{MaintenanceSupport, PersistentFormatDescriptor, PersistentOwnerCatalog, PortableRelease, ProgramOnlyTransition,
    a08_reviewed_20261104::canonical, lower_hex};
use crate::{MaintenanceResult, activation::SHORT_STARTUP_PROTOCOL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, sync::OnceLock};

mod target_review;
pub(super) mod forward_codec_review;
pub(crate) mod formal_upgrade;

const SOURCE_OWNER_MATRIX_35: &str = "2eb5d2cd82652394ad2c9c845431c04552412a27518960d5858472518cb0ee09";
const OWNER_MATRIX_36: &str = "52f4820c4ca19692c6e7495f0bc519e935be9d7367dd6c795d91f941f52e8298";
const SOURCE_SIDECAR_MATRIX: &str = "ad750556e1d59c629c81455f58fedc361e1724cc350acbb608af45aa2f01f52e";
const SOURCE_CATALOG_INVALID: &str = "maintenance.reviewed_upgrade_source_catalog_invalid";
const OWNER_MIGRATION_UNSUPPORTED: &str = "maintenance.owner_migration_requires_supported_validator";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewedSources {
    schema_version: u32,
    target_version: String,
    sources: Vec<ReviewedSource>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ReviewedSource {
    version: String,
    build_id: String,
    manifest_sha256: String,
    catalog_sha256: String,
}

impl ReviewedSource {
    fn matches(&self, release: &PortableRelease) -> bool {
        self.matches_identity(&release.version, release.build_id.as_deref(), release.manifest_sha256())
    }

    fn matches_identity(&self, version: &str, build: Option<&str>, manifest: Option<&str>) -> bool {
        version == self.version && build == Some(&self.build_id) && manifest == Some(&self.manifest_sha256)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserModulePredecessors {
    schema_version: u32,
    source_version: String,
    sources: [ReviewedSource; 2],
}

impl BrowserModulePredecessors {
    fn bundled() -> MaintenanceResult<&'static Self> {
        static REVIEWED: OnceLock<MaintenanceResult<BrowserModulePredecessors>> = OnceLock::new();
        REVIEWED.get_or_init(|| {
            let review: Self = serde_json::from_str(include_str!(
                "../../../../architecture/reviewed_browser_module_v2_upgrade_sources.json"
            )).map_err(|_| SOURCE_CATALOG_INVALID)?;
            let [regular, special] = &review.sources;
            if review.schema_version != 1 || review.source_version != ReviewedSources::bundled()?.target_version
                || [regular, special].iter().any(|source| source.version != review.source_version
                    || ![&source.build_id, &source.manifest_sha256].iter().all(|id| lower_hex(id, 64)))
                || regular.build_id == special.build_id || regular.manifest_sha256 == special.manifest_sha256
                || regular.catalog_sha256 != target_review::REVIEWED_0_1_8_REGULAR.catalog_sha256
                || special.catalog_sha256 != target_review::REVIEWED_0_1_8_SPECIAL.catalog_sha256 {
                return Err(SOURCE_CATALOG_INVALID.into());
            }
            Ok(review)
        }).as_ref().map_err(Clone::clone)
    }

    fn source(&self, release: &PortableRelease) -> Option<&ReviewedSource> {
        self.sources.iter().find(|source| source.matches(release))
    }
}

impl ReviewedSources {
    fn bundled() -> MaintenanceResult<&'static Self> {
        static REVIEWED: OnceLock<MaintenanceResult<ReviewedSources>> = OnceLock::new();
        REVIEWED.get_or_init(|| {
            let review = Self::parse(include_str!(
                "../../../../architecture/reviewed_short_slot_upgrade_sources.json"
            ))?;
            if !review.extends(Self::latest_archive()?) {
                return Err(SOURCE_CATALOG_INVALID.into());
            }
            Ok(review)
        }).as_ref().map_err(Clone::clone)
    }

    fn latest_archive() -> MaintenanceResult<&'static Self> {
        static REVIEWED: OnceLock<MaintenanceResult<ReviewedSources>> = OnceLock::new();
        REVIEWED.get_or_init(|| {
            let review = Self::parse(include_str!(
                "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_7.json"
            ))?;
            if !review.extends(Self::previous_delivery()?) {
                return Err(SOURCE_CATALOG_INVALID.into());
            }
            Ok(review)
        }).as_ref().map_err(Clone::clone)
    }

    fn previous_delivery() -> MaintenanceResult<&'static Self> {
        static REVIEWED: OnceLock<MaintenanceResult<ReviewedSources>> = OnceLock::new();
        REVIEWED.get_or_init(|| {
            let review = Self::parse(include_str!(
                "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_6.json"
            ))?;
            if !review.extends(Self::predecessor()?) {
                return Err(SOURCE_CATALOG_INVALID.into());
            }
            Ok(review)
        }).as_ref().map_err(Clone::clone)
    }

    fn predecessor() -> MaintenanceResult<&'static Self> {
        static REVIEWED: OnceLock<MaintenanceResult<ReviewedSources>> = OnceLock::new();
        REVIEWED.get_or_init(|| {
            let review = Self::parse(include_str!(
                "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_5.json"
            ))?;
            if !review.extends(Self::historical()?) {
                return Err(SOURCE_CATALOG_INVALID.into());
            }
            Ok(review)
        }).as_ref().map_err(Clone::clone)
    }

    fn historical() -> MaintenanceResult<&'static Self> {
        static REVIEWED: OnceLock<MaintenanceResult<ReviewedSources>> = OnceLock::new();
        REVIEWED.get_or_init(|| Self::parse(include_str!(
            "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_4.json"
        ))).as_ref().map_err(Clone::clone)
    }

    fn parse(raw: &str) -> MaintenanceResult<Self> {
        let review: Self = serde_json::from_str(raw).map_err(|_| SOURCE_CATALOG_INVALID)?;
        let target = semver::Version::parse(&review.target_version).map_err(|_| SOURCE_CATALOG_INVALID)?;
        let mut builds = BTreeSet::new();
        let mut manifests = BTreeSet::new();
        if review.schema_version != 1 || !(1..=100).contains(&review.sources.len())
            || review.sources.iter().any(|source| {
                !semver::Version::parse(&source.version).is_ok_and(|version| version < target)
                    || ![&source.build_id, &source.manifest_sha256, &source.catalog_sha256]
                        .iter().all(|id| lower_hex(id, 64))
                    || !builds.insert(&source.build_id) || !manifests.insert(&source.manifest_sha256)
            }) {
            return Err(SOURCE_CATALOG_INVALID.into());
        }
        Ok(review)
    }

    fn extends(&self, prior: &Self) -> bool {
        self.sources.len() > prior.sources.len() && self.sources.starts_with(&prior.sources)
            && self.sources[prior.sources.len()..].iter().all(|source| source.version == prior.target_version)
    }

    fn source(&self, release: &PortableRelease) -> Option<&ReviewedSource> {
        self.sources.iter().find(|source| source.matches(release))
    }

    fn matches_builds(&self, builds: &[String]) -> bool {
        self.sources.iter().map(|source| &source.build_id).eq(builds)
    }
}

struct BootstrapCatalogReview<'a> {
    catalog_sha256: &'a str,
    changed_sources: &'a [&'a str],
    added_sources: &'a [&'a str],
    changed_leaves: &'a [(&'a str, &'a str)],
}

struct CurrentTargetReview<'a> {
    catalog_sha256: &'a str,
    rebound_sources: &'a [(&'a str, &'a [&'a str])],
    declares_support_logs: bool,
}

impl<'a> CurrentTargetReview<'a> {
    fn rebound_from(&self, catalog_sha256: &str) -> Option<&'a [&'a str]> {
        self.rebound_sources.iter().find_map(|(source, rebound)| (*source == catalog_sha256).then_some(*rebound))
    }
}

fn digest(value: &impl Serialize) -> Option<String> {
    let value = canonical(serde_json::to_value(value).ok()?);
    Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&value).ok()?)))
}

pub(super) fn validate_previous_source_support(release: &PortableRelease, support: &MaintenanceSupport) -> MaintenanceResult<bool> {
    let Some(source) = ReviewedSources::bundled()?.source(release)
        .or(BrowserModulePredecessors::bundled()?.source(release)) else { return Ok(false); };
    verify_reviewed_source_support(source, support)?;
    Ok(true)
}

fn verify_reviewed_source_support(source: &ReviewedSource, support: &MaintenanceSupport) -> MaintenanceResult<()> {
    let owner_matrix = if ReviewedSources::historical()?.sources.contains(source) {
        SOURCE_OWNER_MATRIX_35
    } else {
        OWNER_MATRIX_36
    };
    if support.schema_version != 3 || support.design_layout_version != 5 || support.postgres_major_version != 17
        || digest(&support.owner_schema_matrix).as_deref() != Some(owner_matrix)
        || support.sidecar_schema_matrix.as_ref().and_then(digest).as_deref() != Some(SOURCE_SIDECAR_MATRIX)
        || support.persistent_owner_catalog.as_ref().and_then(digest).as_deref() != Some(&source.catalog_sha256)
    {
        return Err("maintenance.package_support_declaration_invalid".into());
    }
    Ok(())
}

fn internal_update(release: &PortableRelease) -> bool {
    release.release_channel.as_deref() == Some("internal") && release.release_role.as_deref() == Some("update")
}

fn compatible_layout(previous: &PortableRelease, target: &PortableRelease, old: &MaintenanceSupport,
    new: &MaintenanceSupport) -> bool {
    [previous, target].iter().all(|release| internal_update(release)
        && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL))
        && new.schema_version == 3 && old.design_layout_version == new.design_layout_version
        && old.postgres_major_version == new.postgres_major_version && old.sidecar_schema_matrix == new.sidecar_schema_matrix
}

pub(super) fn exact_archived_target(release: &PortableRelease) -> MaintenanceResult<bool> {
    Ok(BrowserModulePredecessors::bundled()?.source(release).is_some()
        || ReviewedSources::bundled()?.source(release).is_some()
        && [ReviewedSources::historical()?, ReviewedSources::predecessor()?,
            ReviewedSources::previous_delivery()?, ReviewedSources::latest_archive()?]
            .into_iter().any(|family| family.target_version == release.version))
}

pub(super) fn classify_current_target(previous: &PortableRelease, target: &PortableRelease,
    old: &MaintenanceSupport, new: &MaintenanceSupport) -> MaintenanceResult<Option<ProgramOnlyTransition>> {
    let current = ReviewedSources::bundled()?;
    // Historical Setup exceptions are separate from ordinary program-only updates.
    let modern = internal_update(target) && target.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL)
        && semver::Version::parse(&target.version).ok().zip(semver::Version::parse(&current.target_version).ok())
            .is_some_and(|(target, archived)| target > archived);
    if modern && same_browser_module_v2_contract(previous, target, old, new)? {
        return Ok(Some(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    }
    if forward_codec_review::admits(previous, target, old, new)? {
        return Ok(Some(ProgramOnlyTransition::SameBrowserModuleV2Contract));
    }
    if forward_codec_review::is_official_forward_target(target) {
        return Err(OWNER_MIGRATION_UNSUPPORTED.into());
    }
    if formal_upgrade::targets(&target.version) {
        return formal_upgrade::classify(previous, target, old, new).map(Some);
    }
    if !internal_update(target) { return Ok(None); }
    let browser_sources = BrowserModulePredecessors::bundled()?;
    if modern {
        if target.version != target_review::BROWSER_MODULE_V2_FIRST_SWITCH_VERSION {
            return Err("maintenance.owner_migration_requires_supported_validator".into());
        }
        return classify_browser_module_v2(previous, target, old, new, browser_sources).map(Some);
    }
    let special = browser_sources.sources[1].matches(target);
    let (family, review) = if target.version == current.target_version {
        if special { (current, &target_review::REVIEWED_0_1_8_SPECIAL) }
        else if browser_sources.sources[0].matches(target) { (current, &target_review::REVIEWED_0_1_8_REGULAR) }
        else { return Err("maintenance.compatible_combination_not_approved".into()); }
    } else {
        let latest_archive = ReviewedSources::latest_archive()?;
        let previous_delivery = ReviewedSources::previous_delivery()?;
        let predecessor = ReviewedSources::predecessor()?;
        let archived = if target.version == latest_archive.target_version {
            (latest_archive, &target_review::REVIEWED_0_1_7)
        } else if target.version == previous_delivery.target_version {
            (previous_delivery, &target_review::REVIEWED_0_1_6)
        } else if target.version == predecessor.target_version {
            (predecessor, &target_review::REVIEWED_0_1_5)
        } else { return Ok(None); };
        // Keep the sealed historical transition readable, not new targets of that version.
        if current.source(target).is_none() {
            return Err("maintenance.compatible_combination_not_approved".into());
        }
        archived
    };
    let source = family.source(previous).ok_or("maintenance.compatible_combination_not_approved")?;
    if target.activation.as_ref().is_none_or(|activation| {
        let builds = &activation.validated_from_build_ids;
        if special { family.sources.first() != Some(source) || builds.as_slice() != [source.build_id.as_str()] }
        else { !family.matches_builds(builds) }
    }) {
        return Err("maintenance.compatible_combination_not_approved".into());
    }
    if !compatible_layout(previous, target, old, new) {
        return Err(OWNER_MIGRATION_UNSUPPORTED.into());
    }
    previous.validate_previous_package()?;
    classify_reviewed_catalog_transition(source, old, new, review).map(Some)
}

fn classify_reviewed_catalog_transition(source: &ReviewedSource, old: &MaintenanceSupport, new: &MaintenanceSupport,
    review: &CurrentTargetReview<'_>) -> MaintenanceResult<ProgramOnlyTransition> {
    let before = old.persistent_owner_catalog.as_ref().ok_or("maintenance.current_owner_contract_missing")?;
    let after = new.persistent_owner_catalog.as_ref().ok_or("maintenance.package_support_declaration_missing")?;
    if digest(after).as_deref() != Some(review.catalog_sha256) {
        return Err(OWNER_MIGRATION_UNSUPPORTED.into());
    }
    // Compare owners directly when both releases already declare support logs.
    // Only the reviewed addition is projected for releases before 0.1.7.
    let existing;
    let source_declares_support_logs = source.catalog_sha256 == target_review::REVIEWED_0_1_7.catalog_sha256;
    let after = if review.declares_support_logs && !source_declares_support_logs {
        existing = project_catalog_without_added_support_logs(after).ok_or(OWNER_MIGRATION_UNSUPPORTED)?;
        &existing
    } else { after };
    let bootstrap = &target_review::REVIEWED_0_1_4;
    if ReviewedSources::historical()?.sources.contains(source) {
        let rebound = review.rebound_from(bootstrap.catalog_sha256).ok_or(OWNER_MIGRATION_UNSUPPORTED)?;
        if only_server_schema_step(old, new)
            && exact_bootstrap_catalog_delta(before, after, bootstrap, rebound) {
            return Ok(ProgramOnlyTransition::ReviewedP17DeferredServerMigration);
        }
    } else if old.owner_schema_matrix == new.owner_schema_matrix
        && review.rebound_from(&source.catalog_sha256).is_some_and(|rebound| exact_catalog_rebind(before, after, rebound)) {
        return Ok(ProgramOnlyTransition::SameContract);
    }
    Err(OWNER_MIGRATION_UNSUPPORTED.into())
}

fn reviewed_browser_catalog(catalog: &PersistentOwnerCatalog) -> MaintenanceResult<bool> {
    Ok(catalog == PersistentOwnerCatalog::bundled()?
        && digest(catalog).as_deref() == Some(target_review::BROWSER_MODULE_V2_CATALOG_SHA256))
}

fn same_browser_module_v2_contract(previous: &PortableRelease, target: &PortableRelease,
    old: &MaintenanceSupport, new: &MaintenanceSupport) -> MaintenanceResult<bool> {
    let (Ok(previous_version), Ok(target_version)) = (semver::Version::parse(&previous.version),
        semver::Version::parse(&target.version)) else { return Ok(false); };
    if !cfg!(windows) || [&previous_version, &target_version].into_iter()
        .any(|version| !version.pre.is_empty() || !version.build.is_empty())
        || target_version.cmp_precedence(&previous_version).is_le()
        || ![previous, target].into_iter().all(|release| release.release_channel.as_deref() == Some("internal")
            && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL) && release.manifest_sha256().is_some())
        || !matches!(previous.release_role.as_deref(), Some("baseline" | "update"))
        || new.schema_version != 3 || old != new {
        return Ok(false);
    }
    // The caller verifies the target's source declaration. The data contract,
    // not a maintenance digest compiled into an older helper, controls safety.
    previous.validate_previous_package()?;
    Ok(true)
}

fn classify_browser_module_v2(previous: &PortableRelease, target: &PortableRelease, old: &MaintenanceSupport,
    new: &MaintenanceSupport, sources: &BrowserModulePredecessors) -> MaintenanceResult<ProgramOnlyTransition> {
    let source = sources.source(previous).ok_or("maintenance.compatible_combination_not_approved")?;
    if target.version != target_review::BROWSER_MODULE_V2_FIRST_SWITCH_VERSION
        || target.activation.as_ref().is_none_or(|activation|
        !sources.sources.iter().map(|source| &source.build_id).eq(&activation.validated_from_build_ids)) {
        return Err("maintenance.compatible_combination_not_approved".into());
    }
    previous.validate_previous_package()?;
    let before = old.persistent_owner_catalog.as_ref().ok_or(OWNER_MIGRATION_UNSUPPORTED)?;
    let after = new.persistent_owner_catalog.as_ref().ok_or(OWNER_MIGRATION_UNSUPPORTED)?;
    if compatible_layout(previous, target, old, new) && only_browser_switch_schema_steps(old, new)
        && reviewed_browser_catalog(after)?
        && exact_browser_catalog_delta(before, after, source == &sources.sources[1]) {
        return Ok(ProgramOnlyTransition::ReviewedBrowserModuleV2);
    }
    if let Some(review) = target_review::BROWSER_MODULE_V2_OWNER_FORWARD {
        if reviewed_browser_owner_forward(previous, target, old, new, after, &review)? {
            return Ok(ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward);
        }
    }
    Err(OWNER_MIGRATION_UNSUPPORTED.into())
}

fn reviewed_browser_owner_forward(previous: &PortableRelease, target: &PortableRelease, old: &MaintenanceSupport,
    new: &MaintenanceSupport, catalog: &PersistentOwnerCatalog, review: &target_review::BrowserOwnerForwardReview<'_>)
    -> MaintenanceResult<bool> {
    if !cfg!(windows) || ![previous, target].iter().all(|release| internal_update(release)
        && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL) && !release.temporary_auth_bypass_capable)
        || ![old, new].iter().all(|support| support.schema_version == 3
            && support.postgres_major_version == 17 && support.design_layout_version == 5
            && support.helper == super::HELPER_PATH)
        || !only_browser_owner_forward_schema_steps(old, new)
        || catalog != PersistentOwnerCatalog::bundled()?
        || digest(catalog).as_deref() != Some(review.catalog_sha256)
        || digest(&new.owner_schema_matrix).as_deref() != Some(review.postgres_matrix_sha256)
        || new.sidecar_schema_matrix.as_ref().and_then(digest).as_deref() != Some(review.sidecar_matrix_sha256)
    {
        return Ok(false);
    }
    has_bundled_owner_matrices(new)
}

fn has_bundled_owner_matrices(support: &MaintenanceSupport) -> MaintenanceResult<bool> {
    let postgres = serde_json::from_str::<serde_json::Value>(include_str!("../../../../architecture/release_schema_matrix.json"))
        .map_err(|_| "maintenance.owner_matrix_invalid")?;
    let sidecar = serde_json::from_str::<super::SidecarSchemaMatrix>(include_str!("../../../../architecture/sidecar_schema_matrix.json"))
        .map_err(|_| "maintenance.owner_matrix_invalid")?;
    Ok(support.owner_schema_matrix == postgres && support.sidecar_schema_matrix.as_ref() == Some(&sidecar))
}

fn only_browser_owner_forward_schema_steps(old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
    let mut expected_postgres = old.owner_schema_matrix.clone();
    let Some(modules) = expected_postgres.pointer_mut("/database_scopes/workspace/modules")
        .and_then(serde_json::Value::as_array_mut) else { return false; };
    for (name, previous, target) in [("yichen.localfiles", 18, 20), ("yichen.resource", 50, 51), ("yichen.modstore", 4, 6)] {
        let mut rows = modules.iter_mut().filter(|row| row["module"] == name);
        let Some(row) = rows.next() else { return false; };
        if rows.next().is_some() || row["target_version"].as_u64() != Some(previous) { return false; }
        row["target_version"] = target.into();
    }
    let Some(mut expected_sidecar) = old.sidecar_schema_matrix.clone() else { return false; };
    let mut rows = expected_sidecar.families.iter_mut().filter(|row| row.owner == "beichen.runtime_state");
    let Some(row) = rows.next() else { return false; };
    if rows.next().is_some() || row.engine != "sqlite" || row.schema_name != "runtime_state" || row.target_version != 29 {
        return false;
    }
    row.target_version = 31;
    expected_postgres == new.owner_schema_matrix && new.sidecar_schema_matrix.as_ref() == Some(&expected_sidecar)
}

fn only_browser_switch_schema_steps(old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
    let mut expected = old.owner_schema_matrix.clone();
    let Some(modules) = expected.pointer_mut("/database_scopes/workspace/modules")
        .and_then(serde_json::Value::as_array_mut) else { return false; };
    // Setup commits before these migrations. Only the new desktop applies them
    // during authenticated workspace activation, using its existing backup gate.
    for (name, previous, target) in [("yichen.localfiles", 18, 20), ("yichen.resource", 50, 51)] {
        let mut rows = modules.iter_mut().filter(|row| row["module"] == name);
        let Some(row) = rows.next() else { return false; };
        if rows.next().is_some() || row["target_version"].as_u64() != Some(previous) { return false; }
        row["target_version"] = target.into();
    }
    expected == new.owner_schema_matrix
}

fn exact_browser_catalog_delta(before: &PersistentOwnerCatalog, after: &PersistentOwnerCatalog, _special: bool) -> bool {
    const REBOUND: &[&str] = &["s0002", "s0139", "s0199", "s0200", "s0207", "s0321", "s0325", "s0334", "s0335", "s0336", "s0337", "s0342",
        "s0343", "s0348", "s0351", "s0352", "s0353", "s0354", "s0355", "s0356", "s0357", "s0359"];
    const BACKEND_REBOUND: &[&str] = &["s0089", "s0164", "s0189", "s0247", "s0307"];
    let mut projected = after.clone();
    if !project_reviewed_visual_preferences(before, &mut projected)
        || !project_reviewed_persona_apply(before, &mut projected) { return false; }
    projected.source_bindings.retain(|source| !matches!(source.source_id.as_str(), "s0363" | "s0364" | "s0365"));
    for new in &mut projected.source_bindings {
        let id = new.source_id.as_str();
        if !REBOUND.contains(&id) && !BACKEND_REBOUND.contains(&id) { continue; }
        let Some(old) = before.source_bindings.iter().find(|old| old.source_id == new.source_id) else { return false; };
        if old.path != new.path || old.value != new.value
            || ((BACKEND_REBOUND.contains(&id) || matches!(id, "s0348" | "s0351" | "s0352"))
                && old.selector != new.selector) { return false; }
        *new = old.clone();
    }
    for owner in &mut projected.owners {
        owner.leaves.retain(|leaf| !matches!((owner.owner.as_str(), leaf.leaf_id.as_str()),
            ("yichen.browser_service", "module-ownership" | "module-profile" | "retired-legacy")
                | ("yichen.desktop", "browser-cutover" | "browser-layout-retained")));
        for new in &mut owner.leaves {
            let Some(old) = before.owners.iter().find(|entry| entry.owner == owner.owner)
                .and_then(|entry| entry.leaves.iter().find(|leaf| leaf.leaf_id == new.leaf_id)) else { return false; };
            match (owner.owner.as_str(), new.leaf_id.as_str()) {
                ("yichen.browser_service", "artifacts" | "operations" | "recipes" | "settings") => {
                    let expected = match new.leaf_id.as_str() {
                        "artifacts" => "browser-module-v2/browser-service/artifacts/{file}",
                        "operations" => "browser-module-v2/browser-service/operations-v2/{file}",
                        "recipes" => "browser-module-v2/browser-service/managed-recipes.v1.json",
                        "settings" => "browser-module-v2/browser-service/site-ai-policy.json",
                        _ => unreachable!(),
                    };
                    if new.root_binding.paths.as_slice() != [expected] { return false; }
                    new.root_binding.paths = old.root_binding.paths.clone();
                    new.root_binding.construction_sources.retain(|id| !matches!(id.as_str(), "s0363" | "s0364"));
                }
                ("yichen.runtime", "installer-backup" | "maintenance-backup-material" | "maintenance-journal") => {
                    for id in [&mut new.writer_bindings, &mut new.reader_bindings, &mut new.codec_bindings,
                        &mut new.probe_binding.reader_bindings] { id.retain(|id| id != "s0365"); }
                    if new.leaf_id == "maintenance-backup-material" { new.writer_bindings.retain(|id| id != "s0348"); }
                    new.format_descriptor = old.format_descriptor.clone();
                    new.probe_binding.gap = old.probe_binding.gap.clone();
                }
                _ => {}
            }
        }
    }
    &projected == before
}

fn project_reviewed_visual_preferences(before: &PersistentOwnerCatalog, projected: &mut PersistentOwnerCatalog) -> bool {
    const NEW_SOURCES: &[(&str, &str, Option<u64>)] = &[
        ("s0368", "apps/yichen-desktop-ui/src/platform/visual-preferences-storage.ts", None),
        ("s0369", "apps/yichen-desktop-ui/src/design/custom-color-palettes.ts", None),
        ("s0370", "apps/yichen-desktop-ui/src/design/color-themes.ts", None),
        ("s0371", "apps/yichen-desktop-ui/src/design/visual-preferences.ts", Some(6)),
    ];
    for (id, path, value) in NEW_SOURCES {
        if !projected.source_bindings.iter().any(|source| source.source_id == *id
            && source.path == *path && source.value == value.map(serde_json::Value::from)) { return false; }
    }
    projected.source_bindings.retain(|source| !NEW_SOURCES.iter().any(|(id, ..)| source.source_id == *id));
    let Some(old) = before.owners.iter().find(|owner| owner.owner == "yichen.visual_preferences") else { return false; };
    let Some(new) = projected.owners.iter_mut().find(|owner| owner.owner == old.owner) else { return false; };
    let [old_global, old_instance] = old.leaves.as_slice() else { return false; };
    let [palettes, global, instance] = new.leaves.as_slice() else { return false; };

    // V5 and V6 share the per-person key; the new loader retires only the old palette.
    // Instance appearance keeps its V2 codec, and saved palettes are a distinct unversioned value.
    let mut expected_global = old_global.clone();
    expected_global.root_binding.paths = vec!["localStorage/yichen.visual-preferences.v1.{person}".into()];
    expected_global.root_binding.construction_sources = vec!["s0368".into()];
    expected_global.writer_bindings = vec!["s0199".into(), "s0368".into()];
    expected_global.reader_bindings = vec!["s0199".into(), "s0368".into(), "s0370".into()];
    expected_global.codec_bindings = expected_global.reader_bindings.clone();
    expected_global.format_descriptor = PersistentFormatDescriptor::Integer {
        read_versions: vec![5, 6], write_versions: vec![6], source_bindings: vec!["s0199".into(), "s0371".into()],
    };
    expected_global.probe_binding.reader_bindings = vec!["s0368".into()];
    expected_global.probe_binding.gap.clone_from(&global.probe_binding.gap);

    let mut expected_palettes = old_global.clone();
    expected_palettes.leaf_id = "named-palettes".into();
    expected_palettes.root_binding.paths = vec!["localStorage/yichen.visual-palette-presets.v1.{person}".into()];
    expected_palettes.root_binding.construction_sources = vec!["s0369".into()];
    expected_palettes.writer_bindings = vec!["s0369".into(), "s0370".into()];
    expected_palettes.reader_bindings = expected_palettes.writer_bindings.clone();
    expected_palettes.codec_bindings = vec!["s0199".into(), "s0369".into(), "s0370".into()];
    expected_palettes.format_descriptor = PersistentFormatDescriptor::UnversionedCodec;
    expected_palettes.probe_binding.reader_bindings = vec!["s0369".into()];
    expected_palettes.probe_binding.gap.clone_from(&palettes.probe_binding.gap);

    let mut expected_instance = old_instance.clone();
    expected_instance.root_binding.paths = vec![
        "localStorage/yichen.browser-instance-visual.v2.{person}.{owner}".into(),
        "localStorage/yichen.instance-visual.v1.{person}.{owner}".into(),
    ];
    if global != &expected_global || palettes != &expected_palettes || instance != &expected_instance { return false; }
    new.leaves.clone_from(&old.leaves);
    true
}

fn project_reviewed_persona_apply(before: &PersistentOwnerCatalog, projected: &mut PersistentOwnerCatalog) -> bool {
    const RECEIPT_SOURCES: &[(&str, &str)] = &[
        ("s0366", "core/beichen_hub/prompting/persona_store.py"),
        ("s0367", "core/beichen_hub/governance/content_apply.py"),
    ];
    for (id, path) in RECEIPT_SOURCES {
        if !projected.source_bindings.iter().any(|source| source.source_id == *id
            && source.path == *path && source.value.is_none()) { return false; }
    }
    let Some(old) = before.owners.iter().find(|owner| owner.owner == "beichen.settings") else { return false; };
    let Some(old_persona) = old.leaves.iter().find(|leaf| leaf.leaf_id == "persona") else { return false; };
    let Some(new) = projected.owners.iter_mut().find(|owner| owner.owner == old.owner) else { return false; };
    let Some(index) = new.leaves.iter().position(|leaf| leaf.leaf_id == "persona-governed-apply") else { return false; };
    let receipt = &new.leaves[index];
    // This additional V1 record is forward-only pending responsibility, not a
    // replacement persona or a claim that an older reader can reconcile it.
    let mut expected = old_persona.clone();
    expected.leaf_id = "persona-governed-apply".into();
    expected.parent = Some("persona".into());
    expected.root_binding.paths = vec![
        "runtime_state/beichen_hub/beichen_persona.governed-apply/pending.v1.json".into(),
        "runtime_state/beichen_hub/beichen_persona.governed-apply/{file}".into(),
    ];
    expected.root_binding.construction_sources = vec!["s0366".into()];
    expected.writer_bindings = vec!["s0366".into(), "s0367".into()];
    expected.reader_bindings = expected.writer_bindings.clone();
    expected.codec_bindings = expected.writer_bindings.clone();
    expected.format_descriptor = PersistentFormatDescriptor::Integer {
        read_versions: vec![1], write_versions: vec![1], source_bindings: vec!["s0366".into()],
    };
    expected.dependencies = vec!["leaf:beichen.settings/persona".into()];
    expected.preservation = "pending_responsibility".into();
    expected.probe_binding.reader_bindings = expected.reader_bindings.clone();
    expected.probe_binding.gap.clone_from(&receipt.probe_binding.gap);
    if receipt != &expected { return false; }
    new.leaves.remove(index);
    projected.source_bindings.retain(|source| !RECEIPT_SOURCES.iter().any(|(id, _)| source.source_id == *id));
    true
}

pub(super) fn admits_historical(previous: &PortableRelease, target: &PortableRelease, old: &MaintenanceSupport,
    new: &MaintenanceSupport) -> MaintenanceResult<bool> {
    let family = ReviewedSources::historical()?;
    let Some(source) = family.source(previous) else { return Ok(false); };
    if target.version != family.target_version || !compatible_layout(previous, target, old, new)
        || !only_server_schema_step(old, new)
    {
        return Ok(false);
    }
    let Some(activation) = target.activation.as_ref() else { return Ok(false); };
    let builds = &activation.validated_from_build_ids;
    // The actually installed a04 had only p17. New dual-source plans used the
    // ordered historical pair, never a new singleton or an unrelated build.
    if !family.matches_builds(builds) && !(builds.as_slice() == [source.build_id.as_str()]
        && family.sources.first() == Some(source) && ReviewedSources::bundled()?.source(target).is_some()) {
        return Ok(false);
    }
    previous.validate_previous_package()?;
    let before = old.persistent_owner_catalog.as_ref().ok_or("maintenance.current_owner_contract_missing")?;
    let after = new.persistent_owner_catalog.as_ref().ok_or("maintenance.package_support_declaration_missing")?;
    let review = &target_review::REVIEWED_0_1_4;
    Ok(digest(after).as_deref() == Some(review.catalog_sha256)
        && exact_bootstrap_catalog_delta(before, after, review, &[]))
}

fn only_server_schema_step(old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
    let mut expected = old.owner_schema_matrix.clone();
    let Some(modules) = expected["database_scopes"]["workspace"]["modules"].as_array_mut() else { return false; };
    let mut servers = modules.iter_mut().filter(|module| module["module"] == "yichen.server");
    let Some(server) = servers.next() else { return false; };
    if servers.next().is_some() || server["target_version"] != 35 { return false; }
    server["target_version"] = 36.into();
    expected == new.owner_schema_matrix
}

fn project_catalog_without_added_support_logs(catalog: &PersistentOwnerCatalog) -> Option<PersistentOwnerCatalog> {
    const NEW_SOURCES: &[&str] = &["s0358", "s0359", "s0360", "s0361", "s0362"];
    let mut existing = catalog.clone();
    let source_count = existing.source_bindings.len();
    existing.source_bindings.retain(|binding| !NEW_SOURCES.contains(&binding.source_id.as_str()));
    if existing.source_bindings.len() + NEW_SOURCES.len() != source_count { return None; }
    let evidence = existing.owners.iter_mut().find(|owner| owner.owner == "beichen.evidence")?;
    let leaf = evidence.leaves.iter().position(|leaf| leaf.leaf_id == "system-events")?;
    evidence.leaves.remove(leaf);
    let desktop = existing.owners.iter().position(|owner| owner.owner == "yichen.diagnostics"
        && owner.leaves.len() == 1 && owner.leaves[0].leaf_id == "support-log")?;
    existing.owners.remove(desktop);
    Some(existing)
}

fn exact_catalog_rebind(before: &PersistentOwnerCatalog, after: &PersistentOwnerCatalog, rebound_sources: &[&str]) -> bool {
    if before.schema_version != after.schema_version || before.product != after.product
        || before.coverage_profile != after.coverage_profile || before.roots != after.roots || before.owners != after.owners
        || before.source_bindings.len() != after.source_bindings.len() {
        return false;
    }
    let mut changed = Vec::new();
    for (old, new) in before.source_bindings.iter().zip(&after.source_bindings) {
        if old.source_id != new.source_id || old.path != new.path || old.selector != new.selector || old.value != new.value {
            return false;
        }
        if old.sha256 != new.sha256 { changed.push(new.source_id.as_str()); }
    }
    changed == rebound_sources
}

fn exact_bootstrap_catalog_delta(before: &PersistentOwnerCatalog, after: &PersistentOwnerCatalog,
    review: &BootstrapCatalogReview<'_>, rebound_sources: &[&str]) -> bool {
    const REPAIR_ROOT: &str = "INSTALLATION_PARENT";
    const REPAIR_OWNER: &str = "yichen.runtime";
    const REPAIR_LEAF: &str = "repair-material";
    if before.schema_version != after.schema_version || before.product != after.product
        || before.coverage_profile != after.coverage_profile
        || after.roots.len() != before.roots.len() + 1
        || before.roots.iter().ne(after.roots.iter().filter(|root| root.root_id != REPAIR_ROOT))
        || !after.roots.iter().any(|root| root.root_id == REPAIR_ROOT && root.backup_scope == "maintenance_control"
            && root.path_template == "canonical-installation-parent" && root.construction_sources == ["s0346", "s0347"])
        || before.owners.len() != after.owners.len() {
        return false;
    }
    let mut changed_sources = BTreeSet::new();
    let mut added_sources = Vec::new();
    let mut old_sources = before.source_bindings.iter().peekable();
    for new in &after.source_bindings {
        match old_sources.peek() {
            Some(old) if old.source_id == new.source_id => {
                let old = old_sources.next().expect("same source ID");
                if old != new {
                    if old.path != new.path || old.value != new.value
                        || old.source_id != "s0078" && old.selector != new.selector { return false; }
                    changed_sources.insert(new.source_id.as_str());
                }
            }
            Some(old) if old.source_id < new.source_id => return false,
            _ => added_sources.push(new.source_id.as_str()),
        }
    }
    let expected_changes = review.changed_sources.iter().chain(rebound_sources).copied()
        .filter(|source| !review.added_sources.contains(source)).collect::<BTreeSet<_>>();
    if old_sources.next().is_some() || changed_sources != expected_changes || added_sources != review.added_sources {
        return false;
    }
    let mut changed_leaves = Vec::new();
    for (old, new) in before.owners.iter().zip(&after.owners) {
        if old.owner != new.owner || new.leaves.len() != old.leaves.len() + usize::from(old.owner == REPAIR_OWNER) { return false; }
        if old.owner == REPAIR_OWNER {
            let mut repair = new.leaves.iter().filter(|leaf| leaf.leaf_id == REPAIR_LEAF);
            if repair.next().is_none_or(|leaf| leaf.root_binding.root_id != REPAIR_ROOT || leaf.preservation != "pending_responsibility"
                || leaf.scope_binding != "installation" || leaf.parent.is_some()) || repair.next().is_some() { return false; }
        }
        for (previous, target) in old.leaves.iter().zip(new.leaves.iter().filter(|leaf| old.owner != REPAIR_OWNER || leaf.leaf_id != REPAIR_LEAF)) {
            if previous == target { continue; }
            if previous.leaf_id != target.leaf_id || previous.parent != target.parent
                || previous.scope_binding != target.scope_binding || previous.root_binding.root_id != target.root_binding.root_id
                || previous.dependencies != target.dependencies || previous.admission_status != target.admission_status
                || previous.preservation != target.preservation
                || previous.root_binding.paths.iter().any(|path| !target.root_binding.paths.contains(path))
            {
                return false;
            }
            changed_leaves.push((old.owner.as_str(), previous.leaf_id.as_str()));
        }
    }
    changed_leaves == review.changed_leaves
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{historical_browser_catalog_override, reviewed_regular_p17_catalog, with_historical_browser_support,
    with_reviewed_019_support};
#[cfg(all(windows, test))]
pub(crate) use tests::append_public_forward_fixture;
