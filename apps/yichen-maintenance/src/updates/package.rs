use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use crate::{MaintenanceResult, MaintenanceRequest, managed::{ManagedContext, Lease, archive, download, safe_name},
    manifest::{PortableRelease, lower_hex, sha256_file}, tree};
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
    pub notice: String,
    pub known_risks: Vec<String>,
    pub preserve_policy: String,
    pub user_data_changes: Vec<String>,
    pub official_provider_ids: Vec<String>,
    pub dependency_lock_sha256: String,
    pub manifest_sha256: String,
    pub program: ProgramArchive,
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

impl ReleaseNote {
    pub fn validate(&self) -> MaintenanceResult<()> {
        if self.schema_version != 1 || self.platform != "windows-x86_64"
            || semver::Version::parse(&self.version).is_err() || !lower_hex(&self.build_id, 64)
            || !lower_hex(&self.dependency_lock_sha256, 64) || !lower_hex(&self.manifest_sha256, 64)
            || self.supported_sources.is_empty() || self.supported_sources.len() > 100
            || self.supported_sources.iter().any(|id| !lower_hex(id, 64) || id == &self.build_id)
            || self.supported_sources.iter().collect::<BTreeSet<_>>().len() != self.supported_sources.len()
            || self.notice.is_empty() || self.notice.len() > 32 * 1024 || self.notice.contains('\0')
            || self.known_risks.len() > 32 || self.known_risks.iter().any(|risk| risk.len() > 4096 || risk.contains('\0'))
            || self.preserve_policy != "all_user_data_and_external_dependencies"
            || !self.user_data_changes.is_empty() || self.official_provider_ids != OFFICIAL_IDS {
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
    if !note.supported_sources.contains(&context.build_id) { return Err("maintenance.update.source_not_supported".into()); }
    if semver::Version::parse(&note.version).map_err(|_| "maintenance.update.version_invalid")?
        < semver::Version::parse(&context.version).map_err(|_| "maintenance.update.version_invalid")? {
        return Err("maintenance.update.downgrade_not_supported".into());
    }
    Ok(())
}

pub(crate) fn require_prepare_space(context: &ManagedContext, note: &ReleaseNote) -> MaintenanceResult<()> {
    context.initialize()?;
    let needed = note.program.size_bytes.checked_mul(2).and_then(|n| n.checked_add(note.program.expanded_size_bytes))
        .ok_or("maintenance.update.size_overflow")?;
    archive::require_space(&context.state_root, needed)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedUpdate {
    pub schema_version: u32, pub task_id: String, pub notice: ReleaseNote,
    pub candidate_root: PathBuf, pub request: MaintenanceRequest,
}

pub fn prepare_local(context: &ManagedContext, note: &ReleaseNote, folder: &Path) -> MaintenanceResult<PreparedUpdate> {
    admit_source(context, note)?;
    let folder = tree::canonical_root(folder)?;
    require_prepare_space(context, note)?;
    let _lease = Lease::acquire(context, "program-download.lock")?;
    let paths = note.program.parts.iter().map(|part| folder.join(&part.name)).collect::<Vec<_>>();
    prepare_verified(context, note, &paths)
}

pub(crate) fn assemble(program: &ProgramArchive, parts: &[PathBuf], target: &Path) -> MaintenanceResult<()> {
    if parts.len() != program.parts.len() { return Err("maintenance.update.part_missing".into()); }
    // 7-Zip -v creates byte-split .zip.001 volumes, not PKZIP spanned archives.
    // The final complete ZIP is fed to the existing mature ZIP parser.
    for (path, part) in parts.iter().zip(&program.parts) { download::verify_file(path, part.size_bytes, &part.sha256)?; }
    let mut output = OpenOptions::new().write(true).create_new(true).open(target).map_err(|_| "maintenance.update.staging_conflict")?;
    for path in parts {
        let mut input = File::open(path).map_err(|_| "maintenance.update.part_missing")?;
        std::io::copy(&mut input, &mut output).map_err(|_| "maintenance.update.assembly_failed")?;
    }
    output.flush().and_then(|_| output.sync_all()).map_err(|_| "maintenance.update.assembly_failed")?;
    drop(output);
    download::verify_file(target, program.size_bytes, &program.sha256)
}

pub(crate) fn prepare_verified(context: &ManagedContext, note: &ReleaseNote, parts: &[PathBuf]) -> MaintenanceResult<PreparedUpdate> {
    admit_source(context, note)?;
    let task_id = crate::new_session_id();
    let work = context.directory(&format!("update/u-{}", &task_id[..12]))?;
    let archive_path = work.join(&note.program.name);
    assemble(&note.program, parts, &archive_path)?;
    let candidate = work.join("program");
    fs::create_dir(&candidate).map_err(|_| "maintenance.update.staging_conflict")?;
    archive::extract_zip(&archive_path, &candidate, note.program.expanded_size_bytes, &note.program.sha256)?;
    if sha256_file(&candidate.join("yichen-release-manifest.json"))? != note.manifest_sha256
        || sha256_file(&candidate.join(super::super::managed::deps::LOCK_FILE))? != note.dependency_lock_sha256 {
        return Err("maintenance.update.candidate_binding_mismatch".into());
    }
    let release = PortableRelease::read(&candidate)?;
    if release.build_id.as_deref() != Some(&note.build_id) || release.version != note.version {
        return Err("maintenance.update.candidate_binding_mismatch".into());
    }
    release.verify_program(&candidate)?;
    let request = MaintenanceRequest { program_root: context.resource_root.clone(), installation_root: Some(context.installation_root.clone()),
        data_root: context.data_root.clone(), candidate_root: candidate.clone(),
        backup_root: context.installation_root.join(crate::automatic_backup::DIRECTORY), session_id: task_id.clone(), expected_build_id: note.build_id.clone() };
    let preview = crate::inspect_request(&request)?;
    if preview.pending.is_some() { return Err("maintenance.previous_update_unresolved".into()); }
    let prepared = PreparedUpdate { schema_version: 1, task_id, notice: note.clone(), candidate_root: candidate, request: preview.request };
    tree::write_json(&work.join("prepared.json"), &prepared)?;
    Ok(prepared)
}

/// The only update operation is the original whole-release program-only transaction.
pub fn apply_confirmed(context: &ManagedContext, prepared: &PreparedUpdate) -> MaintenanceResult<crate::MaintenanceJournal> {
    if prepared.schema_version != 1 || prepared.task_id != prepared.request.session_id
        || prepared.request.installation_root.as_ref() != Some(&context.installation_root)
        || prepared.request.program_root != context.resource_root || prepared.request.data_root != context.data_root
        || prepared.request.candidate_root != prepared.candidate_root || prepared.request.expected_build_id != prepared.notice.build_id {
        return Err("maintenance.update.prepared_scope_invalid".into());
    }
    admit_source(context, &prepared.notice)?;
    let _lease = Lease::acquire(context, "program-update.lock")?;
    // apply_update persists pending/journal and waits for the original cold-stop contract; never kills the running app.
    let journal = crate::apply_update(&prepared.request, std::time::Duration::from_secs(180))?;
    require_committed(&journal.phase, journal.error_code.as_deref())?;
    Ok(journal)
}

pub(crate) fn require_committed(phase: &crate::MaintenancePhase, error: Option<&str>) -> MaintenanceResult<()> {
    match phase {
        crate::MaintenancePhase::ActivatedWithoutDataMigration if error.is_none() => Ok(()),
        crate::MaintenancePhase::RolledBack => Err("maintenance.update.failed_and_rolled_back_inspect_journal".into()),
        _ => Err("maintenance.update.not_committed_inspect_journal".into()),
    }
}
