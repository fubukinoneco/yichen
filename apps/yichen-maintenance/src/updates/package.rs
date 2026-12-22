use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use crate::{BackupRetentionApproval, MaintenanceResult, MaintenanceRequest, managed::{ManagedContext, Lease, archive, download, safe_name},
    manifest::{PortableRelease, RELEASE_MANIFEST, lower_hex}, tree};
use super::{UpdateConfig, OFFICIAL_IDS};

pub const MAX_NOTE: u64 = 256 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseNote {
    pub schema_version: u32,
    pub platform: String,
    pub version: String,
    pub build_id: String,
    pub supported_sources: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_source_manifest", skip_serializing_if = "Option::is_none")]
    pub source_manifest_sha256: Option<String>,
    pub notice: String,
    pub known_risks: Vec<String>,
    pub preserve_policy: String,
    pub user_data_changes: Vec<String>,
    pub official_provider_ids: Vec<String>,
    pub dependency_lock_sha256: String,
    pub manifest_sha256: String,
    pub program: ProgramArchive,
}

fn deserialize_source_manifest<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramArchive {
    pub format: String,
    pub name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub expanded_size_bytes: u64,
    pub parts: Vec<ProgramPart>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramPart { pub name: String, pub size_bytes: u64, pub sha256: String }

fn valid_official_id(id: &str) -> bool {
    let Some((namespace, name)) = id.split_once('.') else { return false; };
    id.len() <= 128 && matches!(namespace, "beichen" | "yichen") && name.split('.').all(|part|
        part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'))
}

impl ReleaseNote {
    pub fn validate(&self) -> MaintenanceResult<()> {
        let source_binding_valid = self.source_manifest_sha256.as_deref().is_none_or(|id|
            self.supported_sources.len() == 1 && lower_hex(id, 64));
        if self.schema_version != 1 || self.platform != "windows-x86_64"
            || semver::Version::parse(&self.version).is_err() || !lower_hex(&self.build_id, 64)
            || !lower_hex(&self.dependency_lock_sha256, 64) || !lower_hex(&self.manifest_sha256, 64)
            || self.supported_sources.len() > 100
            || self.supported_sources.iter().any(|id| !lower_hex(id, 64) || id == &self.build_id)
            || self.supported_sources.iter().collect::<BTreeSet<_>>().len() != self.supported_sources.len()
            || !source_binding_valid
            || self.notice.is_empty() || self.notice.len() > 32 * 1024 || self.notice.contains('\0')
            || self.known_risks.len() > 32 || self.known_risks.iter().any(|risk| risk.len() > 4096 || risk.contains('\0'))
            || self.preserve_policy != "all_user_data_and_external_dependencies"
            // These are signed descriptions, never migration instructions or capability grants.
            || self.user_data_changes.len() > 32 || self.user_data_changes.iter().any(|change|
                change.len() > 4096 || change.trim().is_empty()
                    || change.chars().any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')))
            || self.official_provider_ids.len() > 64
            || self.official_provider_ids.iter().any(|id| !valid_official_id(id))
            || self.official_provider_ids.iter().collect::<BTreeSet<_>>().len() != self.official_provider_ids.len()
            || OFFICIAL_IDS.iter().any(|required| !self.official_provider_ids.iter().any(|id| id == required)) {
            return Err("maintenance.update.notice_contract_not_supported".into());
        }
        let program = &self.program;
        if !safe_name(&program.name) || !program.name.ends_with(".zip") || !lower_hex(&program.sha256, 64)
            || program.size_bytes == 0 || program.size_bytes > 128 * 1024 * 1024 * 1024
            || program.expanded_size_bytes == 0 || program.expanded_size_bytes > 256 * 1024 * 1024 * 1024
            || program.parts.is_empty() || program.parts.len() > 100 {
            return Err("maintenance.update.archive_contract_invalid".into());
        }
        let split = program.format == "7zip_split_zip";
        if !split && program.format != "zip" || split != (program.parts.len() > 1)
            || (!split && program.size_bytes > download::MAX_ASSET) {
            return Err("maintenance.update.archive_format_invalid".into());
        }
        let mut total = 0u64;
        for (index, part) in program.parts.iter().enumerate() {
            let expected = if split { format!("{}.{:03}", program.name, index + 1) } else { program.name.clone() };
            if part.name != expected || !lower_hex(&part.sha256, 64) || part.size_bytes == 0 || part.size_bytes > download::MAX_ASSET {
                return Err("maintenance.update.volume_contract_invalid".into());
            }
            total = total.checked_add(part.size_bytes).ok_or("maintenance.update.volume_contract_invalid")?;
        }
        if total != program.size_bytes { return Err("maintenance.update.volume_contract_invalid".into()); }
        Ok(())
    }
}

pub fn verify_note(config: &UpdateConfig, bytes: &[u8], signature: &[u8]) -> MaintenanceResult<ReleaseNote> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_NOTE || signature.len() > 4096 { return Err("maintenance.update.signed_note_invalid".into()); }
    let key = minisign_verify::PublicKey::from_base64(config.minisign_public_key.as_deref().ok_or("maintenance.update.release_not_configured")?)
        .map_err(|_| "maintenance.update.public_key_invalid")?;
    let signature = std::str::from_utf8(signature).map_err(|_| "maintenance.update.signature_invalid")?;
    let signature = minisign_verify::Signature::decode(signature).map_err(|_| "maintenance.update.signature_invalid")?;
    // Verify the exact publisher bytes, including the trusted minisign comment, before parsing.
    key.verify(bytes, &signature, false).map_err(|_| "maintenance.update.signature_invalid")?;
    let note: ReleaseNote = serde_json::from_slice(bytes).map_err(|_| "maintenance.update.signed_note_invalid")?;
    note.validate()?;
    Ok(note)
}

pub fn admit_source(context: &ManagedContext, note: &ReleaseNote) -> MaintenanceResult<()> {
    note.validate()?;
    let installed = semver::Version::parse(&context.version).map_err(|_| "maintenance.update.version_invalid")?;
    let target = semver::Version::parse(&note.version).map_err(|_| "maintenance.update.version_invalid")?;
    if target.cmp_precedence(&installed).is_le() { return Err("maintenance.update.higher_version_required".into()); }
    if !note.supported_sources.contains(&context.build_id) { return Err("maintenance.update.source_not_supported".into()); }
    if let Some(digest) = &note.source_manifest_sha256 {
        let current = PortableRelease::read(&context.resource_root)?;
        if current.build_id.as_deref() != Some(&context.build_id) || current.version != context.version {
            return Err("maintenance.update.offer_changed".into());
        }
        if current.manifest_sha256() != Some(digest) { return Err("maintenance.update.source_not_supported".into()); }
    }
    Ok(())
}

pub(crate) const DESKTOP_REQUIRED: &str = "maintenance.update.formal_desktop_upgrade_required";

pub(crate) struct DesktopUpgradeAuthorization {
    source_build: String,
    source_manifest: String,
    target_build: String,
    target_manifest: String,
}

impl DesktopUpgradeAuthorization {
    pub(crate) fn require_manifests(&self, previous: &PortableRelease, target: &PortableRelease) -> MaintenanceResult<()> {
        if previous.build_id.as_deref() != Some(&self.source_build) || previous.manifest_sha256() != Some(&self.source_manifest)
            || target.build_id.as_deref() != Some(&self.target_build) || target.manifest_sha256() != Some(&self.target_manifest) {
            return Err("maintenance.update.offer_changed".into());
        }
        Ok(())
    }
}

// Both transports must verify the publisher's exact signed note before binding its manifests.
pub(super) fn authorize_signed_desktop(context: &ManagedContext, note: &ReleaseNote) -> MaintenanceResult<DesktopUpgradeAuthorization> {
    admit_source(context, note)?;
    let current = PortableRelease::read(&context.resource_root)?;
    if current.build_id.as_deref() != Some(&context.build_id) || current.version != context.version
        || note.source_manifest_sha256.as_deref().is_some_and(|digest| current.manifest_sha256() != Some(digest)) {
        return Err("maintenance.update.offer_changed".into());
    }
    Ok(DesktopUpgradeAuthorization { source_build: context.build_id.clone(),
        source_manifest: current.manifest_sha256().ok_or("maintenance.update.source_not_supported")?.into(),
        target_build: note.build_id.clone(), target_manifest: note.manifest_sha256.clone() })
}

pub(crate) fn require_prepare_space(context: &ManagedContext, note: &ReleaseNote) -> MaintenanceResult<()> {
    context.initialize()?;
    let archive_copies = if note.program.parts.len() > 1 { 2 } else { 1 };
    let needed = note.program.size_bytes.checked_mul(archive_copies).and_then(|n| n.checked_add(64 * 1024 * 1024))
        .ok_or("maintenance.update.size_overflow")?;
    archive::require_space(&context.state_root, needed)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedUpdate {
    pub schema_version: u32, pub task_id: String,
    #[serde(serialize_with = "serialize_prepared_notice")]
    pub notice: ReleaseNote,
    pub candidate_root: PathBuf, pub request: MaintenanceRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_offer: Option<crate::BackupRetentionOffer>,
    #[serde(skip)]
    archive: Option<archive::VerifiedProgramArchive>,
    #[serde(skip)]
    formal_desktop: Option<DesktopUpgradeAuthorization>,
    #[cfg(windows)]
    #[serde(skip)]
    pub(super) retained_browser_scope: bool,
}

impl PreparedUpdate {
    pub(crate) fn has_detached_builtin_models(&self) -> bool {
        self.archive.as_ref().is_some_and(|archive| archive.release().has_detached_builtin_models())
    }
}

fn serialize_prepared_notice<S: serde::Serializer>(notice: &ReleaseNote, serializer: S) -> Result<S::Ok, S::Error> {
    // V1 is a diagnostic record, not the signed desktop offer. Preserve its old shape.
    if notice.source_manifest_sha256.is_some() {
        let mut snapshot = notice.clone();
        snapshot.source_manifest_sha256 = None;
        return snapshot.serialize(serializer);
    }
    notice.serialize(serializer)
}

pub(super) fn prepare_local(context: &ManagedContext, note: &ReleaseNote, folder: &Path,
    authorization: DesktopUpgradeAuthorization) -> MaintenanceResult<PreparedUpdate> {
    let folder = tree::canonical_root(folder)?;
    require_prepare_space(context, note)?;
    let _lease = Lease::acquire(context, "program-download.lock")?;
    let paths = note.program.parts.iter().map(|part| folder.join(&part.name)).collect::<Vec<_>>();
    prepare_verified(context, note, &paths, Some(authorization))
}

pub(crate) fn assemble(program: &ProgramArchive, parts: &[PathBuf], target: &Path) -> MaintenanceResult<()> {
    use crate::installer_upgrade::progress;
    use sha2::{Digest, Sha256};
    if parts.len() != program.parts.len() { return Err("maintenance.update.part_missing".into()); }
    // 7-Zip -v creates byte-split .zip.001 volumes, not PKZIP spanned archives.
    // Authenticate the bytes actually copied, through the same writer-excluding
    // input handle. The archive reader subsequently verifies its own input once.
    let mut output = OpenOptions::new().write(true).create_new(true).open(target).map_err(|_| "maintenance.update.staging_conflict")?;
    progress::range(0, 22);
    progress::stage("assembling_volumes");
    progress::work(parts.len() as u64, program.size_bytes);
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut whole_hash = Sha256::new();
    let mut total = 0u64;
    for (path, part) in parts.iter().zip(&program.parts) {
        let mut input = crate::manifest::fast_program::open_bound_file(path)?;
        if input.metadata().map_err(|_| "maintenance.update.part_missing")?.len() != part.size_bytes {
            return Err("maintenance.download.integrity_failed".into());
        }
        let mut part_hash = Sha256::new();
        let mut copied = 0u64;
        loop {
            let count = input.read(&mut buffer).map_err(|_| "maintenance.update.assembly_failed")?;
            if count == 0 { break; }
            copied = copied.checked_add(count as u64).filter(|size| *size <= part.size_bytes)
                .ok_or("maintenance.download.integrity_failed")?;
            part_hash.update(&buffer[..count]);
            whole_hash.update(&buffer[..count]);
            output.write_all(&buffer[..count]).map_err(|_| "maintenance.update.assembly_failed")?;
            progress::advance(0, count as u64);
        }
        if copied != part.size_bytes || format!("{:x}", part_hash.finalize()) != part.sha256 {
            return Err("maintenance.download.integrity_failed".into());
        }
        total = total.checked_add(copied).ok_or("maintenance.update.size_overflow")?;
        progress::advance(1, 0);
    }
    if total != program.size_bytes || format!("{:x}", whole_hash.finalize()) != program.sha256 {
        return Err("maintenance.download.integrity_failed".into());
    }
    output.flush().and_then(|_| output.sync_all()).map_err(|_| "maintenance.update.assembly_failed")?;
    Ok(())
}

pub(super) fn prepare_verified(context: &ManagedContext, note: &ReleaseNote, parts: &[PathBuf],
    formal_desktop: Option<DesktopUpgradeAuthorization>) -> MaintenanceResult<PreparedUpdate> {
    if formal_desktop.is_none() { admit_source(context, note)?; }
    let task_id = crate::new_session_id();
    let work = context.directory(&format!("update/u-{}", &task_id[..12]))?;
    let archive_path = if let ([path], [part]) = (parts, note.program.parts.as_slice()) {
        if part.sha256 != note.program.sha256 { return Err("maintenance.update.archive_contract_invalid".into()); }
        path.clone()
    } else {
        let target = work.join(&note.program.name);
        assemble(&note.program, parts, &target)?;
        target
    };
    crate::installer_upgrade::progress::stage("verifying_update_archive");
    let verified = archive::VerifiedProgramArchive::open(&archive_path, note.program.size_bytes, note.program.expanded_size_bytes,
        &note.program.sha256, &note.manifest_sha256, &note.dependency_lock_sha256)?;
    prepare_bound_archive(context, note, work, task_id, verified, formal_desktop)
}

pub(super) fn prepare_bound_archive(context: &ManagedContext, note: &ReleaseNote, work: PathBuf, task_id: String,
    verified: archive::VerifiedProgramArchive, formal_desktop: Option<DesktopUpgradeAuthorization>) -> MaintenanceResult<PreparedUpdate> {
    if formal_desktop.is_none() { admit_source(context, note)?; }
    let release = verified.release();
    if release.build_id.as_deref() != Some(&note.build_id) || release.version != note.version {
        return Err("maintenance.update.candidate_binding_mismatch".into());
    }
    let candidate = work.join("program");
    fs::create_dir(&candidate).map_err(|_| "maintenance.update.staging_conflict")?;
    let mut metadata = OpenOptions::new().write(true).create_new(true).open(candidate.join(RELEASE_MANIFEST))
        .map_err(|_| "maintenance.update.staging_conflict")?;
    metadata.write_all(verified.manifest_bytes()).and_then(|_| metadata.sync_all())
        .map_err(|_| "maintenance.update.candidate_metadata_write_failed")?;
    drop(metadata);
    let request = MaintenanceRequest { program_root: context.resource_root.clone(), installation_root: Some(context.installation_root.clone()),
        data_root: context.data_root.clone(), candidate_root: candidate.clone(),
        backup_root: context.installation_root.join(crate::automatic_backup::DIRECTORY), session_id: task_id.clone(), expected_build_id: note.build_id.clone() };
    let preview = match formal_desktop.as_ref() {
        Some(authorization) => crate::transaction::inspect_signed_desktop_request(&request, authorization)?,
        None => crate::inspect_request(&request)?,
    };
    if preview.pending.is_some() { return Err("maintenance.previous_update_unresolved".into()); }
    if preview.backup_format != crate::BackupFormat::DataOnlyV2 { return Err("maintenance.update.archive_apply_scope_invalid".into()); }
    let prepared = PreparedUpdate { schema_version: 1, task_id, notice: note.clone(), candidate_root: candidate,
        request: preview.request, retention_offer: preview.retention_offer, archive: Some(verified), formal_desktop,
        #[cfg(windows)]
        retained_browser_scope: preview.transition.uses_browser_module_v2_scope(),
    };
    tree::write_json(&work.join("prepared.json"), &prepared)?;
    Ok(prepared)
}

/// The only update operation is the original whole-release program-only transaction.
pub fn apply_confirmed(context: &ManagedContext, prepared: &mut PreparedUpdate,
    confirmation: Option<BackupRetentionApproval<'_>>) -> MaintenanceResult<crate::MaintenanceJournal> {
    let journal = apply_verified(context, prepared, confirmation, |request, confirmation, archive, authorization| {
        let timeout = std::time::Duration::from_secs(180);
        if let Some(authorization) = authorization {
            crate::transaction::apply_signed_program_update(request, confirmation, timeout, archive, authorization)
        } else {
            crate::transaction::apply_program_update(request, confirmation, timeout, Some(archive))
        }
    })?;
    require_committed(&journal.phase, journal.error_code.as_deref())?;
    Ok(journal)
}

#[cfg(windows)]
pub(crate) fn apply_confirmed_deferred(context: &ManagedContext, prepared: &mut PreparedUpdate,
    confirmation: Option<BackupRetentionApproval<'_>>, check_original: impl Fn() -> MaintenanceResult<()>)
    -> MaintenanceResult<crate::MaintenanceJournal> {
    apply_verified(context, prepared, confirmation, |request, confirmation, archive, authorization| {
        crate::transaction::apply_program_update_deferred(request, confirmation, std::time::Duration::from_secs(180),
            archive, authorization, check_original)
    })
}

#[cfg(all(test, windows))]
pub(super) fn apply_rehearsal(context: &ManagedContext, prepared: &mut PreparedUpdate) -> MaintenanceResult<crate::MaintenanceJournal> {
    apply_confirmed_rehearsal(context, prepared, None, |_| Ok(()))
}

#[cfg(all(test, windows))]
pub(super) fn apply_confirmed_rehearsal(context: &ManagedContext, prepared: &mut PreparedUpdate,
    confirmation: Option<BackupRetentionApproval<'_>>,
    before_commit: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<crate::MaintenanceJournal> {
    apply_verified(context, prepared, confirmation, |request, confirmation, archive, authorization| {
        crate::transaction::apply_signed_fixture(request, confirmation, archive,
            authorization.expect("publisher-bound desktop offer"), before_commit)
    })
}

fn apply_verified<'a>(context: &ManagedContext, prepared: &mut PreparedUpdate,
    confirmation: Option<BackupRetentionApproval<'a>>,
    apply: impl FnOnce(&MaintenanceRequest, Option<BackupRetentionApproval<'a>>, &mut archive::VerifiedProgramArchive,
        Option<&DesktopUpgradeAuthorization>)
        -> MaintenanceResult<crate::MaintenanceJournal>) -> MaintenanceResult<crate::MaintenanceJournal> {
    if prepared.schema_version != 1 || prepared.task_id != prepared.request.session_id
        || prepared.request.installation_root.as_ref() != Some(&context.installation_root)
        || prepared.request.program_root != context.resource_root || prepared.request.data_root != context.data_root
        || prepared.request.candidate_root != prepared.candidate_root || prepared.request.expected_build_id != prepared.notice.build_id {
        return Err("maintenance.update.prepared_scope_invalid".into());
    }
    if prepared.archive.is_none() { return Err("maintenance.update.verified_archive_required".into()); }
    if prepared.formal_desktop.is_none() { admit_source(context, &prepared.notice)?; }
    crate::transaction::retention::require_confirmation(prepared.retention_offer.as_ref(), confirmation)?;
    let _lease = Lease::acquire(context, "program-update.lock")?;
    let release = PortableRelease::read(&prepared.candidate_root)?;
    if release.build_id.as_deref() != Some(prepared.notice.build_id.as_str()) || release.version != prepared.notice.version
        || release.manifest_sha256() != Some(prepared.notice.manifest_sha256.as_str()) {
        return Err("maintenance.update.candidate_binding_mismatch".into());
    }
    let archive = prepared.archive.as_mut().filter(|archive| archive.release().same_manifest(&release))
        .ok_or("maintenance.update.verified_archive_required")?;
    // The transaction persists pending/journal and waits for the original cold-stop contract; it never kills the running app.
    apply(&prepared.request, confirmation, archive, prepared.formal_desktop.as_ref())
}

pub(crate) fn require_committed(phase: &crate::MaintenancePhase, error: Option<&str>) -> MaintenanceResult<()> {
    match phase {
        crate::MaintenancePhase::ActivatedWithoutDataMigration if error.is_none() => Ok(()),
        crate::MaintenancePhase::RolledBack => Err("maintenance.update.failed_and_rolled_back_inspect_journal".into()),
        _ => Err("maintenance.update.not_committed_inspect_journal".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::p17_bootstrap::formal_upgrade;

    #[test]
    fn v1_prepared_record_never_persists_or_rehydrates_the_formal_offer() {
        let session = "a".repeat(64);
        let source = "b".repeat(64);
        let target = "c".repeat(64);
        let source_manifest = "d".repeat(64);
        let target_manifest = "e".repeat(64);
        let archive_digest = "f".repeat(64);
        let mut note = ReleaseNote {
            schema_version: 1, platform: "windows-x86_64".into(), version: "0.1.9".into(),
            build_id: target.clone(), supported_sources: vec![source.clone()], source_manifest_sha256: None,
            notice: "Synthetic prepared record".into(), known_risks: vec![],
            preserve_policy: "all_user_data_and_external_dependencies".into(), user_data_changes: vec![],
            official_provider_ids: OFFICIAL_IDS.iter().map(|value| value.to_string()).collect(),
            dependency_lock_sha256: "1".repeat(64), manifest_sha256: target_manifest.clone(),
            program: ProgramArchive { format: "zip".into(), name: "program.zip".into(), size_bytes: 2,
                sha256: archive_digest.clone(), expanded_size_bytes: 4,
                parts: vec![ProgramPart { name: "program.zip".into(), size_bytes: 2, sha256: archive_digest }] },
        };
        note.validate().unwrap();
        let request = MaintenanceRequest { program_root: "original".into(), installation_root: Some("original".into()),
            data_root: "original/data".into(), candidate_root: "candidate".into(), backup_root: "backup".into(),
            session_id: session.clone(), expected_build_id: target.clone() };
        let mut prepared = PreparedUpdate { schema_version: 1, task_id: session, notice: note.clone(),
            candidate_root: "candidate".into(), request, retention_offer: None, archive: None, formal_desktop: None,
            #[cfg(windows)]
            retained_browser_scope: false,
        };
        let mut ordinary = serde_json::to_value(&prepared).unwrap();
        assert_eq!(ordinary["notice"], serde_json::to_value(&note).unwrap());
        assert!(serde_json::from_value::<PreparedUpdate>(ordinary.clone()).unwrap().notice.validate().is_ok());

        note.version = formal_upgrade::TARGET_VERSION.into();
        note.source_manifest_sha256 = Some(source_manifest.clone());
        note.validate().unwrap();
        assert_eq!(serde_json::to_value(&note).unwrap()["source_manifest_sha256"], source_manifest.as_str());
        prepared.notice = note;
        prepared.formal_desktop = Some(DesktopUpgradeAuthorization { source_build: source, source_manifest,
            target_build: target, target_manifest });
        ordinary["notice"]["version"] = formal_upgrade::TARGET_VERSION.into();
        let projected = serde_json::to_value(&prepared).unwrap();
        assert_eq!(projected, ordinary);
        let reloaded = serde_json::from_value::<PreparedUpdate>(projected).unwrap();
        assert!(reloaded.formal_desktop.is_none() && reloaded.archive.is_none());
        reloaded.notice.validate().unwrap(); // A readable note is not a verified archive or authority.
        prepared.notice.validate().unwrap();
    }
}
