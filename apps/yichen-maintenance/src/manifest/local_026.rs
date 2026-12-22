//! Local Setup is the only ingress for 0.2.6. Its updater must be able to read
//! both shipped catalogs, but an old updater must not consume this transition.
use super::{
    MaintenanceSupport, PortableRelease, ProgramOnlyTransition, SHORT_STARTUP_PROTOCOL,
    a08_reviewed_20261104::canonical, lower_hex,
};
use crate::MaintenanceResult;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub(super) const REQUIRED: &str = "maintenance.local_026_verified_setup_required";
const DENIED: &str = "maintenance.local_026_contract_not_reviewed";
const TARGET: &str = "0.2.6";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    version: String,
    build_id: String,
    manifest_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    schema_version: u32,
    target_version: String,
    predecessors: [Source; 2],
    source_support_sha256: String,
    target_support_sha256: Option<String>,
}

#[derive(Serialize)]
struct Review<'a> {
    kind: &'static str,
    source_version: &'a str,
    source_build_id: &'a str,
    source_manifest_sha256: &'a str,
    target_version: &'static str,
    target_source_revision: &'a str,
    evidence_sha256: &'a str,
    source_support_sha256: &'a str,
    target_support_sha256: &'a str,
}

impl Policy {
    fn bundled() -> MaintenanceResult<&'static Self> {
        #[cfg(all(test, windows))]
        if let Some(policy) = rolling_fixture::test_policy() { return Ok(policy); }
        static POLICY: OnceLock<MaintenanceResult<Policy>> = OnceLock::new();
        POLICY.get_or_init(|| {
            let policy: Self = serde_json::from_str(include_str!("../../../../architecture/windows_local_setup_0_2_6.json"))
                .map_err(|_| DENIED)?;
            let [q1, a25] = &policy.predecessors;
            if policy.schema_version != 1 || policy.target_version != TARGET
                || q1.version != "0.2.4" || a25.version != "0.2.5"
                || q1.build_id == a25.build_id || q1.manifest_sha256 == a25.manifest_sha256
                || !policy.predecessors.iter().all(|s| lower_hex(&s.build_id, 64) && lower_hex(&s.manifest_sha256, 64))
                || !lower_hex(&policy.source_support_sha256, 64)
                || policy.target_support_sha256.as_deref().is_some_and(|h| !lower_hex(h, 64) || h == policy.source_support_sha256)
            {
                return Err(DENIED.into());
            }
            Ok(policy)
        }).as_ref().map_err(Clone::clone)
    }

    fn source(&self, release: &PortableRelease) -> bool {
        self.predecessors.iter().any(|s| s.version == release.version
            && release.build_id.as_ref() == Some(&s.build_id)
            && release.manifest_sha256() == Some(s.manifest_sha256.as_str()))
    }

    fn proof(&self, source: &Source, revision: &str, evidence: &str) -> Option<Vec<u8>> {
        serde_json::to_vec(&Review {
            kind: "yichen.local-setup-no-install-migration.v1",
            source_version: &source.version,
            source_build_id: &source.build_id,
            source_manifest_sha256: &source.manifest_sha256,
            target_version: TARGET,
            target_source_revision: revision,
            evidence_sha256: evidence,
            source_support_sha256: &self.source_support_sha256,
            target_support_sha256: self.target_support_sha256.as_deref()?,
        }).ok()
    }

    fn admits(&self, target: &PortableRelease, previous: &PortableRelease) -> bool {
        let (Some(old), Some(new), Some(expected), Some(activation), Some(revision)) =
            (&previous.maintenance, &target.maintenance, &self.target_support_sha256, &target.activation,
                target.source_revision.as_deref()) else { return false };
        if !self.source(previous) || target.version != TARGET || target.manifest_sha256().is_none()
            || ![previous, target].into_iter().all(|release| {
                release.schema_version == 2 && release.distribution == "portable-release"
                    && !release.temporary_auth_bypass_capable
                    && release.release_channel.as_deref() == Some("internal")
                    && release.release_role.as_deref() == Some("update")
                    && release.package_profile.as_deref() == Some("internal")
                    && release.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL)
                    && release.has_detached_builtin_models()
            })
            || revision.is_empty() || revision.len() > 160 || !revision.bytes().all(|b| b.is_ascii_graphic())
            || activation.validated_from_build_ids.len() != self.predecessors.len()
            || old.owner_schema_matrix != new.owner_schema_matrix || !notebook_only(old, new)
            || old.helper != new.helper || old.postgres_major_version != new.postgres_major_version
            || old.design_layout_version != new.design_layout_version || old.schema_version != new.schema_version
            || support_digest(old).as_ref() != Some(&self.source_support_sha256)
            || support_digest(new).as_ref() != Some(expected)
        {
            return false;
        }
        // The two reviews are independent. Do not infer the other one from their
        // identical source schema, or require the other program to be installed.
        self.predecessors.iter().all(|source| {
            let Some((review, evidence)) = super::p17_bootstrap::forward_codec_review::review_members(
                target, &source.build_id) else { return false };
            activation.validated_from_build_ids.contains(&source.build_id)
                && self.proof(source, revision, &evidence.sha256).is_some_and(|bytes|
                    bytes.len() as u64 == review.size_bytes && format!("{:x}", Sha256::digest(bytes)) == review.sha256)
        })
    }
}

fn notebook_only(old: &MaintenanceSupport, new: &MaintenanceSupport) -> bool {
    let Some(mut expected) = old.sidecar_schema_matrix.clone() else { return false; };
    if expected.validate().is_err() || expected.schema_version != 2 { return false; }
    let Some(notebook) = expected.families.iter_mut().find(|row| row.owner == "yichen.notebook") else { return false; };
    if notebook.target_version != 2 { return false; }
    notebook.target_version = 3;
    new.sidecar_schema_matrix.as_ref() == Some(&expected)
}

fn support_digest(support: &MaintenanceSupport) -> Option<String> {
    let typed = canonical(serde_json::to_value(support).ok()?);
    Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&typed).ok()?)))
}

pub(super) fn targets(target: &PortableRelease) -> bool {
    semver::Version::parse(&target.version)
        .is_ok_and(|v| (v.major, v.minor, v.patch) == (0, 2, 6))
}

pub(super) fn validate_archived_source(release: &PortableRelease, support: &MaintenanceSupport) -> MaintenanceResult<bool> {
    if !matches!(release.version.as_str(), "0.2.4" | "0.2.5") { return Ok(false); }
    let policy = Policy::bundled()?;
    if !policy.source(release) { return Ok(false); }
    if support_digest(support).as_ref() != Some(&policy.source_support_sha256) { return Err(DENIED.into()); }
    Ok(true)
}

pub(super) fn classify_bound_pair(target: &PortableRelease, previous: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
    if !cfg!(windows) || !Policy::bundled()?.admits(target, previous) { return Err(DENIED.into()); }
    previous.validate_previous_package()?;
    target.validate_update_package()?;
    Ok(ProgramOnlyTransition::ReviewedLocal026)
}

#[cfg(all(test, windows))]
mod tests;
#[cfg(all(test, windows))]
pub(super) mod rolling_fixture;
