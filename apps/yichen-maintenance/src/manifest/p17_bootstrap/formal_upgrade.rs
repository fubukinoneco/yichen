use super::{BrowserModulePredecessors, MaintenanceSupport, OWNER_MIGRATION_UNSUPPORTED,
    OnceLock, PersistentOwnerCatalog, PortableRelease, ProgramOnlyTransition, SHORT_STARTUP_PROTOCOL,
    SOURCE_CATALOG_INVALID, digest, has_bundled_owner_matrices, internal_update, lower_hex,
    only_browser_owner_forward_schema_steps, target_review};
use crate::MaintenanceResult;
use serde::Deserialize;

pub(crate) const TARGET_VERSION: &str = "0.2.0";
const UNAPPROVED: &str = "maintenance.compatible_combination_not_approved";
const REVIEW_REQUIRED: &str = "maintenance.formal_upgrade_review_required";
const BASELINE_CORE: (u64, u64, u64) = (0, 2, 0);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    schema_version: u32,
    target_version: String,
    target_support_sha256: Option<String>,
    desktop_source: Option<DesktopSource>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopSource { version: String, build_id: String, manifest_sha256: String }

impl Policy {
    fn bundled(sources: &BrowserModulePredecessors) -> MaintenanceResult<&'static Self> {
        static POLICY: OnceLock<MaintenanceResult<Policy>> = OnceLock::new();
        POLICY.get_or_init(|| Self::parse(include_str!(
            "../../../../../architecture/reviewed_formal_upgrade_0_2_0.json"
        ), sources)).as_ref().map_err(Clone::clone)
    }

    pub(super) fn parse(raw: &str, sources: &BrowserModulePredecessors) -> MaintenanceResult<Self> {
        let review: Self = serde_json::from_str(raw).map_err(|_| SOURCE_CATALOG_INVALID)?;
        if review.target_version != TARGET_VERSION {
            return Err(SOURCE_CATALOG_INVALID.into());
        }
        match (review.schema_version, &review.desktop_source, &review.target_support_sha256) {
            (1 | 2, None, None) => {}
            (2, None, Some(support)) if lower_hex(support, 64) => {}
            (1, Some(source), Some(support)) if source.version == target_review::BROWSER_MODULE_V2_FIRST_SWITCH_VERSION
                && [&source.build_id, &source.manifest_sha256, support].iter().all(|id| lower_hex(id, 64))
                && sources.sources.iter().all(|known| known.build_id != source.build_id
                    && known.manifest_sha256 != source.manifest_sha256) => {}
            _ => return Err(SOURCE_CATALOG_INVALID.into()),
        }
        Ok(review)
    }

    fn require_support(&self, support: &MaintenanceSupport) -> MaintenanceResult<()> {
        let approved = self.target_support_sha256.as_deref().ok_or(REVIEW_REQUIRED)?;
        if digest(support).as_deref() != Some(approved) || !exact_current_support(support)? {
            return Err(OWNER_MIGRATION_UNSUPPORTED.into());
        }
        Ok(())
    }
}

fn version_core(version: &semver::Version) -> (u64, u64, u64) {
    (version.major, version.minor, version.patch)
}

// Reserve SemVer spellings of the same target; only the exact stable version is admitted.
pub(crate) fn targets(version: &str) -> bool {
    semver::Version::parse(version).is_ok_and(|version| version_core(&version) == BASELINE_CORE)
}

pub(crate) fn needs_verified_entry(release: &PortableRelease) -> bool {
    release.distribution == "portable-release" && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL)
        && semver::Version::parse(&release.version).is_ok_and(|version| version_core(&version) >= BASELINE_CORE)
}

pub(crate) fn classify(previous: &PortableRelease, target: &PortableRelease, old: &MaintenanceSupport,
    new: &MaintenanceSupport) -> MaintenanceResult<ProgramOnlyTransition> {
    let sources = BrowserModulePredecessors::bundled()?;
    classify_review(previous, target, old, new, sources, Policy::bundled(sources)?)
}

fn internal_short_release(release: &PortableRelease) -> bool {
    internal_update(release) && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL)
        && release.package_profile.as_deref() == Some("internal") && release.distribution == "portable-release"
        && !release.temporary_auth_bypass_capable
}

fn declarations_match(target: &PortableRelease, sources: &BrowserModulePredecessors, desktop: Option<&str>) -> bool {
    target.activation.as_ref().is_some_and(|activation| {
        sources.sources.iter().map(|source| source.build_id.as_str()).chain(desktop)
            .eq(activation.validated_from_build_ids.iter().map(String::as_str))
    })
}

fn exact_current_support(support: &MaintenanceSupport) -> MaintenanceResult<bool> {
    Ok(support.schema_version == 3 && support.postgres_major_version == 17 && support.design_layout_version == 5
        && support.helper == super::super::HELPER_PATH
        && support.persistent_owner_catalog.as_ref() == Some(PersistentOwnerCatalog::bundled()?)
        && has_bundled_owner_matrices(support)?)
}

pub(crate) fn verify_desktop_source(release: &PortableRelease) -> MaintenanceResult<()> {
    let sources = BrowserModulePredecessors::bundled()?;
    let review = Policy::bundled(sources)?;
    verify_reviewed_desktop_source(release, sources, review)
}

fn verify_reviewed_desktop_source(release: &PortableRelease, sources: &BrowserModulePredecessors,
    review: &Policy) -> MaintenanceResult<()> {
    // The signed legacy note is readable, but cannot mint authority without an
    // explicitly reviewed schema-1 exercise. Schema 2 has no Desktop predecessor.
    let registered = review.desktop_source.as_ref().ok_or(UNAPPROVED)?;
    if !cfg!(windows) || !internal_short_release(release) || registered.version != release.version
        || release.build_id.as_deref() != Some(&registered.build_id)
        || release.manifest_sha256() != Some(&registered.manifest_sha256)
        || !declarations_match(release, sources, None) {
        return Err(UNAPPROVED.into());
    }
    release.validate_previous_package()?;
    review.require_support(release.maintenance.as_ref().ok_or(OWNER_MIGRATION_UNSUPPORTED)?)
}

pub(super) fn classify_review(previous: &PortableRelease, target: &PortableRelease, old: &MaintenanceSupport, new: &MaintenanceSupport,
    sources: &BrowserModulePredecessors, review: &Policy) -> MaintenanceResult<ProgramOnlyTransition> {
    let desktop_build = review.desktop_source.as_ref().map(|source| source.build_id.as_str());
    if !cfg!(windows) || target.version != TARGET_VERSION || target.manifest_sha256().is_none()
        || ![previous, target].into_iter().all(internal_short_release)
        || !declarations_match(target, sources, desktop_build) {
        return Err(UNAPPROVED.into());
    }
    review.require_support(new)?;
    if sources.source(previous).is_some() {
        previous.validate_previous_package()?;
        return if only_browser_owner_forward_schema_steps(old, new) {
            Ok(ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward)
        } else { Err(OWNER_MIGRATION_UNSUPPORTED.into()) };
    }
    verify_reviewed_desktop_source(previous, sources, review)?;
    if old != new { return Err(OWNER_MIGRATION_UNSUPPORTED.into()); }
    Ok(ProgramOnlyTransition::SameBrowserModuleV2Contract)
}

