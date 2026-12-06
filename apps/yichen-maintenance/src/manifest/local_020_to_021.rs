use super::{MaintenanceSupport, PortableRelease, ProgramOnlyTransition, SHORT_STARTUP_PROTOCOL,
    a08_reviewed_20261104::canonical, lower_hex};
use crate::MaintenanceResult;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

const SOURCE_VERSION: &str = "0.2.0";
const SOURCE_BUILD: &str = "eb2d54e38009d4b65cf4c6ec8c4478a6c5b7952eb24e3605967d7eeaabc5ad93";
const SOURCE_MANIFEST: &str = "c680db7dc080988003b8e05d99285628ded14f1cf4f2f024f6c7540bfdfa51ae";
const SOURCE_SUPPORT: &str = "3384411750856ac8c70b6b6906b6eca600f1087380430634a18ea8f13968c42b";
const TARGET_VERSION: &str = "0.2.1";
pub(crate) const VERIFIED_SETUP_REQUIRED: &str = "maintenance.local_020_to_021_verified_setup_required";
const UNAPPROVED: &str = "maintenance.local_020_to_021_contract_not_reviewed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review { schema_version: u32, target_version: String, target_support_sha256: String }

fn review() -> MaintenanceResult<&'static Review> {
    static REVIEW: OnceLock<MaintenanceResult<Review>> = OnceLock::new();
    REVIEW.get_or_init(|| {
        let review: Review = serde_json::from_str(include_str!("../../../../architecture/reviewed_local_upgrade_0_2_1.json"))
            .map_err(|_| UNAPPROVED)?;
        if review.schema_version != 1 || review.target_version != TARGET_VERSION || !lower_hex(&review.target_support_sha256, 64) {
            return Err(UNAPPROVED.into());
        }
        Ok(review)
    }).as_ref().map_err(Clone::clone)
}

fn support_digest(value: &impl Serialize) -> Option<String> {
    let value = canonical(serde_json::to_value(value).ok()?);
    Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&value).ok()?)))
}

pub(super) fn validate_archived_source(release: &PortableRelease, support: &MaintenanceSupport) -> MaintenanceResult<bool> {
    if release.version != SOURCE_VERSION || release.build_id.as_deref() != Some(SOURCE_BUILD)
        || release.manifest_sha256() != Some(SOURCE_MANIFEST) {
        return Ok(false);
    }
    if support_digest(support).as_deref() != Some(SOURCE_SUPPORT) { return Err(UNAPPROVED.into()); }
    Ok(true)
}

pub(super) fn reserves(previous: &PortableRelease, target: &PortableRelease) -> bool {
    previous.build_id.as_deref() == Some(SOURCE_BUILD)
        && semver::Version::parse(&target.version).is_ok_and(|version| (version.major, version.minor, version.patch) == (0, 2, 1))
}

/// Only the embedded Setup helper or authenticated data-only recovery can use the reviewed pair.
pub(crate) fn classify_bound_pair(target: &PortableRelease, previous: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
    if !reserves(previous, target) { return target.classify_program_only_transition(previous); }
    require_reviewed_pair(target, previous)?;
    previous.validate_previous_package()?;
    target.validate_update_package()?;
    Ok(ProgramOnlyTransition::ReviewedLocal020To021)
}

fn require_reviewed_pair(target: &PortableRelease, previous: &PortableRelease) -> MaintenanceResult<()> {
    let approved = review()?;
    let old = previous.maintenance.as_ref().ok_or(UNAPPROVED)?;
    let new = target.maintenance.as_ref().ok_or(UNAPPROVED)?;
    if !cfg!(windows) || target.version != TARGET_VERSION || target.manifest_sha256().is_none()
        || ![previous, target].into_iter().all(|release| release.distribution == "portable-release"
            && release.release_channel.as_deref() == Some("internal") && release.release_role.as_deref() == Some("update")
            && release.package_profile.as_deref() == Some("internal") && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL))
        || !target.activation.as_ref().is_some_and(|activation| activation.validated_from_build_ids == [SOURCE_BUILD])
        || previous.has_detached_builtin_models() || !target.has_detached_builtin_models()
        || !validate_archived_source(previous, old)? || support_digest(new).as_deref() != Some(&approved.target_support_sha256)
        || !same_owner_data_contract(old, new) {
        return Err(UNAPPROVED.into());
    }
    Ok(())
}

fn same_owner_data_contract(old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
    old.schema_version == 3 && new.schema_version == 3 && old.postgres_major_version == new.postgres_major_version
        && old.design_layout_version == new.design_layout_version && old.helper == new.helper
        && old.owner_schema_matrix == new.owner_schema_matrix && old.sidecar_schema_matrix == new.sidecar_schema_matrix
        && new.persistent_owner_catalog.is_some() && old.persistent_owner_catalog != new.persistent_owner_catalog
}

#[cfg(test)]
pub(super) fn archived_support_fixture() -> &'static MaintenanceSupport {
    static SOURCE: OnceLock<MaintenanceSupport> = OnceLock::new();
    SOURCE.get_or_init(|| {
        use std::io::Read;
        let compressed = include_bytes!("../../tests/fixtures/reviewed-020-maintenance.json.gz");
        let source: MaintenanceSupport = serde_json::from_reader(flate2::read::GzDecoder::new(compressed.as_slice())
            .take(1024 * 1024)).unwrap();
        assert_eq!(support_digest(&source).as_deref(), Some(SOURCE_SUPPORT));
        source
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::manifest::fast_program::STARTUP_MEMBERS;
    use serde_json::json;

    fn package(version: &str, support: MaintenanceSupport, sources: &[&str], detached: bool) -> PortableRelease {
        let mut paths = STARTUP_MEMBERS.into_iter().chain(crate::activation::REQUIRED_ROOT_SCRIPTS)
            .chain(["release-source-inputs.json"]).collect::<Vec<_>>();
        if detached { paths.push(crate::builtin_models::CATALOG); }
        let raw = serde_json::to_vec(&json!({
            "schema_version": 2, "product": "\u{6613}\u{8fb0}", "version": version, "platform": "windows-x86_64",
            "distribution": "portable-release", "executable": "yichen.exe", "data_directory": "data",
            "package_profile": "internal", "release_channel": "internal", "release_role": "update",
            "temporary_auth_bypass_capable": false, "built_at_utc": "2026-11-20T00:00:00Z",
            "maintenance": support, "activation": {"schema_version": 1, "startup_protocol": 2,
                "maintenance_policy": "program_only_no_migration", "selection": "whole_release", "validated_from_build_ids": sources},
            "program_files": paths.iter().map(|path| json!({"path":path,"size_bytes":1,"sha256":"f".repeat(64)})).collect::<Vec<_>>(),
        })).unwrap();
        let mut release = PortableRelease::decode_manifest(&raw).unwrap();
        release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&release).unwrap())));
        PortableRelease::decode_manifest(&serde_json::to_vec(&release).unwrap()).unwrap()
    }

    fn target_support() -> MaintenanceSupport {
        use std::io::Read;
        let compressed = include_bytes!("../../tests/fixtures/reviewed-021-maintenance.json.gz");
        let support = serde_json::from_reader(flate2::read::GzDecoder::new(compressed.as_slice())
            .take(1024 * 1024)).unwrap();
        assert_eq!(support_digest(&support).as_deref(), Some(review().unwrap().target_support_sha256.as_str()));
        support
    }

    #[test]
    fn reviewed_local_upgrade_requires_exact_predecessor_and_real_target_contract() {
        let archived = archived_support_fixture();
        let mut current = package(SOURCE_VERSION, archived.clone(), &[&"c".repeat(64)], false);
        current.build_id = Some(SOURCE_BUILD.into());
        current.manifest_sha256 = Some(SOURCE_MANIFEST.into());
        let support = target_support();
        let target = package(TARGET_VERSION, support.clone(), &[SOURCE_BUILD], true);
        // The historical Setup's target declaration is not a new package for this helper.
        let mut contemporary = support.clone();
        contemporary.persistent_owner_catalog = Some(super::super::PersistentOwnerCatalog::bundled().unwrap().clone());
        assert_ne!(support.persistent_owner_catalog, contemporary.persistent_owner_catalog);
        assert_eq!(target.validate_update_package(), Err("maintenance.package_support_declaration_invalid".into()));
        let control = package(TARGET_VERSION, contemporary, &[SOURCE_BUILD], true);
        control.validate_update_package().unwrap();
        assert_eq!(require_reviewed_pair(&control, &current), Err(UNAPPROVED.into()));
        assert_eq!(target.classify_program_only_transition(&current), Err(VERIFIED_SETUP_REQUIRED.into()));
        assert!(require_reviewed_pair(&target, &current).is_ok());
        assert_eq!(classify_bound_pair(&target, &current), Err("maintenance.manifest_build_binding_changed".into()));

        let mut other_release = current.clone();
        other_release.manifest_sha256 = Some("d".repeat(64));
        assert!(classify_bound_pair(&target, &other_release).is_err());
        let mut changed_support = support.clone();
        changed_support.persistent_owner_catalog.as_mut().unwrap().source_bindings[0].sha256 = "a".repeat(64);
        let mut data_schema_change = support.clone();
        data_schema_change.owner_schema_matrix["schema_version"] = 2.into();
        assert!(!same_owner_data_contract(archived, &data_schema_change));
        for invalid in [package("0.2.1-rc.1", support.clone(), &[SOURCE_BUILD], true),
            package(TARGET_VERSION, support.clone(), &[SOURCE_BUILD, &"e".repeat(64)], true),
            package(TARGET_VERSION, support.clone(), &[SOURCE_BUILD], false),
            package(TARGET_VERSION, archived.clone(), &[SOURCE_BUILD], true),
            package(TARGET_VERSION, changed_support, &[SOURCE_BUILD], true)] {
            assert!(require_reviewed_pair(&invalid, &current).is_err());
        }
    }

    #[test]
    #[ignore = "reads the exact retained 0.2.0 program manifest; never uses personal data"]
    fn reviewed_local_upgrade_recognizes_the_retained_source_without_admitting_an_old_target() {
        let root = std::path::PathBuf::from(std::env::var_os("YICHEN_LOCAL_020_TEST_PROGRAM").expect("retained 0.2.0 program"));
        let current = PortableRelease::read(&root).unwrap();
        let target = package(TARGET_VERSION, target_support(), &[SOURCE_BUILD], true);
        assert!(require_reviewed_pair(&target, &current).is_ok());
        current.validate_previous_package().unwrap();
        assert_eq!(classify_bound_pair(&target, &current), Err("maintenance.package_support_declaration_invalid".into()));
    }
}
