//! Verify the complete program volumes named by an installer-embedded descriptor.
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::managed::{archive::{self, VerifiedProgramArchive}, download::MAX_ASSET};
use crate::manifest::{PortableRelease, fast_program, lower_hex};
use crate::managed::deps::LOCK_FILE;
#[cfg(windows)]
use crate::manifest::{HELPER_PATH, RELEASE_MANIFEST};
#[cfg(all(test, windows))]
use crate::manifest::sha256_file;
use crate::updates::package::{self, MAX_NOTE, ProgramArchive};
use crate::{MaintenanceResult, tree, installer_upgrade::progress};

const DESCRIPTOR: &str = "installer-program.json";
const TEMP_HEADROOM: u64 = 64 * 1024 * 1024;

#[cfg(all(test, windows))]
mod profile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallerProgram {
    schema_version: u32,
    kind: String,
    build_id: String,
    version: String,
    manifest_sha256: String,
    dependency_lock_sha256: String,
    program: ProgramArchive,
}

#[derive(Serialize)]
pub struct ProgramPrepared {
    schema_version: u32,
    build_id: String,
    startup_protocol: u32,
    descriptor_sha256: String,
}

fn read_descriptor(path: &Path, digest: &str) -> MaintenanceResult<InstallerProgram> {
    let input = fast_program::open_bound_file(path).map_err(|_| "installer.program_descriptor_unreadable")?;
    let mut bytes = Vec::new();
    input.take(MAX_NOTE + 1).read_to_end(&mut bytes).map_err(|_| "installer.program_descriptor_unreadable")?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_NOTE || format!("{:x}", Sha256::digest(&bytes)) != digest {
        return Err("installer.program_descriptor_binding_mismatch".into());
    }
    let data: InstallerProgram = serde_json::from_slice(&bytes).map_err(|_| "installer.program_descriptor_invalid")?;
    if data.schema_version != 1 || data.kind != "installer_whole_program_archive"
        || !lower_hex(&data.build_id, 64) || !lower_hex(&data.manifest_sha256, 64)
        || !lower_hex(&data.dependency_lock_sha256, 64) || semver::Version::parse(&data.version).is_err()
        || data.program.name != "program.zip" {
        return Err("installer.program_descriptor_invalid".into());
    }
    validate_archive(&data.program)?;
    Ok(data)
}

fn validate_archive(program: &ProgramArchive) -> MaintenanceResult<()> {
    let split = program.format == "7zip_split_zip";
    let invalid = "installer.program_archive_contract_invalid";
    if (!split && program.format != "zip") || split != (program.parts.len() > 1)
        || program.parts.is_empty() || program.parts.len() > 100 || !lower_hex(&program.sha256, 64)
        || !(1..=128 * 1024 * 1024 * 1024).contains(&program.size_bytes)
        || !(1..=256 * 1024 * 1024 * 1024).contains(&program.expanded_size_bytes) {
        return Err(invalid.into());
    }
    let mut total = 0u64;
    for (index, part) in program.parts.iter().enumerate() {
        let name = if split { format!("program.zip.{:03}", index + 1) } else { "program.zip".into() };
        if part.name != name || !lower_hex(&part.sha256, 64) || (!split && part.sha256 != program.sha256)
            || !(1..=MAX_ASSET).contains(&part.size_bytes) {
            return Err(invalid.into());
        }
        total = total.checked_add(part.size_bytes).ok_or(invalid)?;
    }
    if total != program.size_bytes { return Err(invalid.into()); }
    Ok(())
}

pub fn prepare_from_args(args: &[OsString]) -> MaintenanceResult<ProgramPrepared> {
    if !(7..=9).contains(&args.len())
        || args[0] != "prepare-installer-program" || args[1] != "--staging-root"
        || args[3] != "--asset-root" || args[5] != "--descriptor-sha256" {
        return Err("installer.program_arguments_invalid".into());
    }
    let mut observed = false;
    let mut preview_only = false;
    for flag in &args[7..] {
        match flag.to_str() {
            Some("--installer-progress") if !observed => observed = true,
            Some("--preview-metadata-only") if !preview_only => preview_only = true,
            _ => return Err("installer.program_arguments_invalid".into()),
        }
    }
    let digest = args[6].to_str().filter(|digest| lower_hex(digest, 64)).ok_or("installer.program_arguments_invalid")?;
    let staging = tree::canonical_root(Path::new(&args[2]))?;
    let assets = find_asset_root(Path::new(&args[4]))?;
    if staging.starts_with(&assets) || assets.starts_with(&staging) {
        return Err("installer.program_staging_overlap".into());
    }
    let progress_path = observed.then(|| staging.join("program-progress.ini"));
    let _progress = progress::begin(progress_path.as_deref());
    prepare(&staging, &assets, digest, preview_only)
}

pub fn fresh_from_args(args: &[OsString]) -> MaintenanceResult<crate::FreshInstallReceipt> {
    if args.get(1).is_some_and(|arg| arg == "--staging-root") {
        if !(args.len() == 9 || (args.len() == 10 && args[9] == "--installer-progress"))
            || args[0] != "install-fresh" || args[3] != "--asset-root"
            || args[5] != "--descriptor-sha256" || args[7] != "--target-root" {
            return Err("installer.program_arguments_invalid".into());
        }
        let staging = tree::canonical_root(Path::new(&args[2]))?;
        let digest = args[6].to_str().filter(|value| lower_hex(value, 64)).ok_or("installer.program_arguments_invalid")?;
        return crate::install::install_fresh_archive(Path::new(&args[8]), &staging, args.len() == 10,
            || open_installer_archive(&staging, Path::new(&args[4]), digest));
    }
    if !(args.len() == 5 || (args.len() == 6 && args[5] == "--installer-progress"))
        || args[0] != "install-fresh" || args[1] != "--source-root" || args[3] != "--target-root" {
        return Err("Usage: yichen-updater install-fresh --source-root <payload-root> --target-root <new-empty-location>".into());
    }
    let source_root = std::path::PathBuf::from(&args[2]);
    let target_root = std::path::PathBuf::from(&args[4]);
    let progress_path = if args.len() == 6 {
        // The optional observation file belongs to installer staging, never the
        // program tree being verified or the requested installation target.
        if source_root.file_name().is_none_or(|name| name != "payload") {
            return Err("installer.progress_source_invalid".into());
        }
        crate::install::local_windows_absolute_path(&target_root)?;
        let target = tree::canonical_container(target_root.parent().ok_or("installer.progress_source_invalid")?)?
            .join(target_root.file_name().ok_or("installer.progress_source_invalid")?);
        let path = tree::canonical_root(&source_root)?.parent()
            .ok_or("installer.progress_source_invalid")?.join("install-progress.ini");
        if path.to_string_lossy().eq_ignore_ascii_case(&target.to_string_lossy()) {
            return Err("installer.progress_target_overlap".into());
        }
        Some(path)
    } else { None };
    let _progress = progress::begin(progress_path.as_deref());
    crate::install_fresh(&crate::FreshInstallRequest { source_root, target_root })
}

fn find_asset_root(installer_root: &Path) -> MaintenanceResult<std::path::PathBuf> {
    let root = tree::canonical_container(installer_root)?;
    let payload = root.join("payload");
    match fs::symlink_metadata(&payload) {
        // Historical/inner build outputs still place program volumes beside the EXE.
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(root),
        Err(_) => Err("installer.program_payload_unreadable".into()),
        // A present payload, including an invalid or incomplete one, owns the
        // entire lookup. Never combine locations or fall back on verification failure.
        Ok(_) => tree::canonical_root(&payload),
    }
}

pub(crate) fn open_installer_archive(staging: &Path, asset_container: &Path, digest: &str)
    -> MaintenanceResult<VerifiedProgramArchive> {
    let staging = tree::canonical_root(staging)?;
    let assets = find_asset_root(asset_container)?;
    open_archive(&staging, &assets, digest)
}

/// Preparation has authenticated the full archive. Rebind the staged manifest
/// and exact volume set without assembling or hashing the full program again.
pub(crate) fn bind_installer_preview(staging: &Path, asset_container: &Path, digest: &str, candidate: &PortableRelease)
    -> MaintenanceResult<()> {
    let assets = find_asset_root(asset_container)?;
    require_disjoint_archive_paths(staging, &assets)?;
    let descriptor = read_descriptor(&staging.join(DESCRIPTOR), digest)?;
    require_descriptor_release(&descriptor, candidate)?;
    archive_part_paths(&assets, &descriptor.program)?;
    Ok(())
}

fn require_disjoint_archive_paths(staging: &Path, assets: &Path) -> MaintenanceResult<()> {
    if tree::overlaps(staging, assets)? { return Err("installer.program_staging_overlap".into()); }
    Ok(())
}

fn require_descriptor_release(descriptor: &InstallerProgram, release: &PortableRelease) -> MaintenanceResult<()> {
    if release.build_id.as_deref() != Some(&descriptor.build_id) || release.version != descriptor.version
        || release.manifest_sha256() != Some(&descriptor.manifest_sha256)
        || !release.program_files.iter().any(|file| file.path == LOCK_FILE && file.sha256 == descriptor.dependency_lock_sha256) {
        return Err("installer.program_seal_binding_mismatch".into());
    }
    release.startup_protocol().filter(|protocol| *protocol == crate::activation::SHORT_STARTUP_PROTOCOL)
        .ok_or("installer.program_startup_protocol_unsupported")?;
    Ok(())
}

fn archive_part_paths(assets: &Path, program: &ProgramArchive) -> MaintenanceResult<Vec<std::path::PathBuf>> {
    let expected_names: std::collections::BTreeSet<_> = program.parts.iter()
        .map(|part| part.name.clone()).collect();
    let mut actual_names = std::collections::BTreeSet::new();
    for entry in fs::read_dir(assets).map_err(|_| "installer.program_payload_unreadable")? {
        let name = entry.map_err(|_| "installer.program_payload_unreadable")?.file_name();
        if name.to_string_lossy().to_ascii_lowercase().starts_with("program.zip") {
            actual_names.insert(name.to_string_lossy().into_owned());
        }
    }
    if actual_names != expected_names {
        return Err("installer.program_volume_set_mismatch".into());
    }
    let mut parts = Vec::with_capacity(program.parts.len());
    for part in &program.parts {
        let path = assets.join(&part.name);
        tree::safe_file(&path)?;
        if fs::metadata(&path).map_err(|_| "installer.program_volume_unreadable")?.len() != part.size_bytes {
            return Err("installer.program_volume_size_mismatch".into());
        }
        parts.push(path);
    }
    Ok(parts)
}

fn open_archive(staging: &Path, assets: &Path, digest: &str) -> MaintenanceResult<VerifiedProgramArchive> {
    require_disjoint_archive_paths(staging, assets)?;
    let descriptor = read_descriptor(&staging.join(DESCRIPTOR), digest)?;
    let parts = archive_part_paths(assets, &descriptor.program)?;
    open_archive_parts(staging, &descriptor, parts, true)
}

fn open_archive_parts(staging: &Path, descriptor: &InstallerProgram, mut parts: Vec<std::path::PathBuf>,
    allow_assembled: bool) -> MaintenanceResult<VerifiedProgramArchive> {
    let program = &descriptor.program;
    let split = program.format == "7zip_split_zip";
    let archive_path = if split {
        let assembled = staging.join("assembled-program.zip");
        match fs::symlink_metadata(&assembled) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let needed = program.size_bytes.checked_add(TEMP_HEADROOM).ok_or("installer.program_size_overflow")?;
                archive::require_space(staging, needed)?;
                package::assemble(program, &parts, &assembled)?;
            }
            Err(_) => return Err("installer.program_staging_conflict".into()),
            // Preview may have assembled the volumes. Reopen and authenticate
            // the complete archive, not a marker or the preview's payload.
            Ok(_) if allow_assembled => (),
            Ok(_) => return Err("installer.program_staging_conflict".into()),
        }
        assembled
    } else {
        parts.remove(0)
    };
    let verified = VerifiedProgramArchive::open_installer(&archive_path, program.size_bytes, program.expanded_size_bytes,
        &program.sha256, &descriptor.manifest_sha256, &descriptor.dependency_lock_sha256)?;
    require_descriptor_release(descriptor, verified.release())?;
    Ok(verified)
}

#[cfg(windows)]
pub(crate) struct InstallerRecoveryMedia {
    pub(crate) archive: VerifiedProgramArchive,
    _inputs: Vec<fs::File>,
}

#[cfg(windows)]
pub(crate) fn open_recovery_media(staging: &Path, asset_container: &Path, digest: &str, executable: &Path)
    -> MaintenanceResult<InstallerRecoveryMedia> {
    let assets = find_asset_root(asset_container)?;
    require_disjoint_archive_paths(staging, &assets)?;
    let image = staging.join("yichen-updater.exe");
    if executable.canonicalize().ok().as_ref() != Some(&image) {
        return Err("installer.candidate_helper_required".into());
    }
    let helper = fast_program::open_bound_file(&image)?;
    let descriptor_path = staging.join(DESCRIPTOR);
    let mut inputs = vec![fast_program::open_bound_file(&descriptor_path)?];
    let descriptor = read_descriptor(&descriptor_path, digest)?;
    let parts = archive_part_paths(&assets, &descriptor.program)?;
    // A resume is bound to the volumes actually present next to Setup, not a
    // cached assembled ZIP. Keep the inputs locked through human confirmation.
    for part in &parts {
        inputs.push(fast_program::open_bound_file(part)?);
    }
    let archive = open_archive_parts(staging, &descriptor, parts, false)?;
    let member = archive.release().program_files.iter().find(|member| member.path == HELPER_PATH)
        .ok_or("installer.candidate_helper_required")?;
    if helper.metadata().map_err(|_| "installer.candidate_helper_required")?.len() != member.size_bytes
        || crate::manifest::sha256_file(&image)? != member.sha256 {
        return Err("installer.candidate_helper_required".into());
    }
    inputs.push(helper);
    Ok(InstallerRecoveryMedia { archive, _inputs: inputs })
}

fn prepare(staging: &Path, assets: &Path, digest: &str, preview_only: bool) -> MaintenanceResult<ProgramPrepared> {
    #[cfg(windows)]
    {
        use std::collections::BTreeSet;
        use yichen_file_native::NativeDirectory;
        let payload = staging.join("payload");
        match fs::symlink_metadata(&payload) {
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            _ => return Err("installer.program_staging_conflict".into()),
        }
        let mut archive = open_archive(staging, assets, digest)?;
        let needed = if preview_only {
            let helper = archive.release().program_files.iter().find(|file| file.path == HELPER_PATH)
                .ok_or("installer.candidate_helper_required")?;
            helper.size_bytes.checked_add(archive.manifest_bytes().len() as u64)
                .ok_or("installer.program_size_overflow")?
        } else { archive.expanded_size_bytes() };
        archive::require_space(staging, needed.checked_add(TEMP_HEADROOM).ok_or("installer.program_size_overflow")?)?;
        let native = NativeDirectory::open_trusted(staging).map_err(|_| "installer.program_staging_conflict")?;
        let owner = native.create_private_directory("payload").map_err(|_| "installer.program_staging_conflict")?;
        progress::range(30, 42);
        if preview_only {
            archive.extract_selected_into_private(&payload, &owner,
                &BTreeSet::from([HELPER_PATH.to_owned(), RELEASE_MANIFEST.to_owned()]))?;
        } else {
            archive.extract_into_private(&payload, &owner)?;
        }
        progress::range(42, 49);
        progress::stage("verifying_program");
        if preview_only {
            fast_program::verify_manifest(archive.release(), &payload)?;
            fast_program::verify_member(archive.release(), &payload, HELPER_PATH)?;
        } else { archive.verify_extracted(&payload)?; }
        Ok(ProgramPrepared { schema_version: 1,
            build_id: archive.release().build_id.clone().ok_or("installer.sealed_release_required")?,
            startup_protocol: crate::activation::SHORT_STARTUP_PROTOCOL, descriptor_sha256: digest.into() })
    }
    #[cfg(not(windows))]
    { let _ = (staging, assets, digest, preview_only); Err("installer.platform_not_supported".into()) }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use serde_json::json;

    fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

    fn fixture(split: bool) -> (PathBuf, PathBuf, String, String) {
        fixture_with_changed_member(split, None)
    }

    fn fixture_with_changed_member(split: bool, changed_member: Option<&str>) -> (PathBuf, PathBuf, String, String) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!("yc-install-program-{}-{}", crate::new_session_id(),
            NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&root).unwrap();
        let source = root.join("source");
        let assets = root.join("assets");
        let staging = root.join("staging");
        for path in [&source, &assets, &staging] { fs::create_dir(path).unwrap(); }
        let write = |name: &str, bytes: &[u8]| {
            let path = source.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        };
        for name in ["yichen.exe", "runtime/maintenance/yichen-updater.exe", "runtime/beichen-sidecar/beichen-sidecar.exe",
            "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/file-worker/yichen-file-worker.exe",
            "runtime/postgresql/bin/postgres.exe", "maintenance.ps1", "update.bat", LOCK_FILE,
            "release-source-inputs.json"] {
            write(name, b"inert fixture, never executed");
        }
        write(RELEASE_MANIFEST, &serde_json::to_vec(&json!({"schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.2",
            "platform":"windows-x86_64","executable":"yichen.exe","data_directory":"data","distribution":"portable-release",
            "package_profile":"internal","release_channel":"internal","release_role":"baseline","temporary_auth_bypass_capable":false})).unwrap());
        let release = PortableRelease::seal_with_startup_protocol(&source, "2026-11-07T00:00:00Z".into(), None,
            vec![], crate::activation::SHORT_STARTUP_PROTOCOL).unwrap();
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut expanded = 0;
        for name in release.program_files.iter().map(|row| row.path.as_str()).chain([RELEASE_MANIFEST]) {
            let mut bytes = fs::read(source.join(name)).unwrap();
            if Some(name) == changed_member { bytes[0] ^= 1; }
            archive.start_file(name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
            archive.write_all(&bytes).unwrap();
            expanded += bytes.len();
        }
        let bytes = archive.finish().unwrap().into_inner();
        let volumes = if split { vec![&bytes[..bytes.len() / 2], &bytes[bytes.len() / 2..]] } else { vec![bytes.as_slice()] };
        let parts = volumes.iter().enumerate().map(|(index, volume)| {
            let name = if split { format!("program.zip.{:03}", index + 1) } else { "program.zip".into() };
            fs::write(assets.join(&name), volume).unwrap();
            json!({"name":name,"size_bytes":volume.len(),"sha256":hash(volume)})
        }).collect::<Vec<_>>();
        let build = release.build_id.unwrap();
        let descriptor = serde_json::to_vec(&json!({"schema_version":1,"kind":"installer_whole_program_archive","build_id":build,
            "version":"0.1.2","manifest_sha256":sha256_file(&source.join(RELEASE_MANIFEST)).unwrap(),
            "dependency_lock_sha256":sha256_file(&source.join(LOCK_FILE)).unwrap(),"program":{
                "format":if split {"7zip_split_zip"} else {"zip"},"name":"program.zip","size_bytes":bytes.len(),
                "sha256":hash(&bytes),"expanded_size_bytes":expanded,"parts":parts}})).unwrap();
        fs::write(staging.join(DESCRIPTOR), &descriptor).unwrap();
        (staging, assets, hash(&descriptor), build)
    }

    #[test]
    fn installer_archive_preview_rebinds_the_staged_release_and_cold_apply_rechecks_bytes() {
        let (staging, assets, digest, _) = fixture(false);
        prepare(&staging, &assets, &digest, true).unwrap();
        let mut candidate = PortableRelease::read(&staging.join("payload")).unwrap();
        bind_installer_preview(&staging, &assets, &digest, &candidate).unwrap();
        assert_eq!(bind_installer_preview(&staging, &assets, &"a".repeat(64), &candidate),
            Err("installer.program_descriptor_binding_mismatch".into()));
        let original = candidate.build_id.replace("b".repeat(64));
        assert_eq!(bind_installer_preview(&staging, &assets, &digest, &candidate),
            Err("installer.program_seal_binding_mismatch".into()));
        candidate.build_id = original;

        let archive = assets.join("program.zip");
        let mut bytes = fs::read(&archive).unwrap();
        bytes[0] ^= 1;
        fs::write(&archive, &bytes).unwrap();
        bind_installer_preview(&staging, &assets, &digest, &candidate).unwrap();
        assert!(open_installer_archive(&staging, &assets, &digest).is_err(), "commit must authenticate bytes independently");
        fs::write(archive, &bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(bind_installer_preview(&staging, &assets, &digest, &candidate),
            Err("installer.program_volume_size_mismatch".into()));
    }

    #[test]
    fn single_and_split_whole_program_bindings_unpack_before_installation() {
        for split in [false, true] {
            let (staging, assets, digest, build) = fixture(split);
            let result = prepare(&staging, &assets, &digest, false).unwrap();
            assert_eq!(result.build_id, build);
            assert_eq!(result.startup_protocol, 2);
            assert!(staging.join("payload/update.bat").is_file());
            assert!(!staging.join("payload/check-deps.bat").exists());
            assert!(!staging.join("payload/update-deps.bat").exists());
            assert!(!staging.join("payload/data").exists());
            assert_eq!(prepare(&staging, &assets, &digest, false).err().unwrap(), "installer.program_staging_conflict");
        }
    }

    #[test]
    fn missing_mixed_and_unbound_volumes_do_not_create_payload() {
        for scenario in ["missing", "mixed", "descriptor"] {
            let (staging, assets, digest, _) = fixture(true);
            let part = assets.join("program.zip.002");
            match scenario {
                "missing" => fs::remove_file(part).unwrap(),
                "mixed" => {
                    let mut bytes = fs::read(&part).unwrap();
                    bytes[0] ^= 1;
                    fs::write(&part, bytes).unwrap();
                }
                _ => fs::write(staging.join(DESCRIPTOR), b"{}").unwrap(),
            }
            assert!(prepare(&staging, &assets, &digest, false).is_err());
            assert!(!staging.join("payload").exists());
        }
    }

    #[test]
    fn human_payload_directory_is_exclusive_and_legacy_root_still_works() {
        let (staging, root, digest, _) = fixture(true);
        let legacy = find_asset_root(&root).unwrap();
        assert_eq!(legacy, root.canonicalize().unwrap());
        let payload = root.join("payload");
        fs::write(&payload, b"not a directory").unwrap();
        assert!(find_asset_root(&root).is_err());
        fs::remove_file(&payload).unwrap();
        fs::create_dir(&payload).unwrap();
        let selected = find_asset_root(&root).unwrap();
        assert_eq!(selected, payload.canonicalize().unwrap());
        fs::copy(root.join("program.zip.001"), payload.join("program.zip.001")).unwrap();
        assert!(prepare(&staging, &selected, &digest, false).is_err());
        assert!(!staging.join("payload").exists());
        fs::copy(root.join("program.zip.002"), payload.join("program.zip.002")).unwrap();
        fs::write(payload.join("program.zip.003"), b"extra volume").unwrap();
        assert!(prepare(&staging, &selected, &digest, false).is_err());
        fs::remove_file(payload.join("program.zip.003")).unwrap();
        assert!(prepare(&staging, &selected, &digest, false).is_ok());
    }

    fn fresh(staging: &Path, assets: &Path, digest: &str, target: &Path) -> MaintenanceResult<crate::FreshInstallReceipt> {
        fresh_from_args(&[
            "install-fresh".into(), "--staging-root".into(), staging.as_os_str().into(),
            "--asset-root".into(), assets.as_os_str().into(), "--descriptor-sha256".into(), digest.into(),
            "--target-root".into(), target.as_os_str().into(), "--installer-progress".into(),
        ])
    }

    #[test]
    fn archive_fresh_installs_directly_and_does_not_trust_preview_files() {
        let (staging, assets, digest, build) = fixture(true);
        let root = staging.parent().unwrap();
        let target = root.join("new-installation");
        let preview = prepare(&staging, &assets, &digest, true).unwrap();
        assert_eq!(preview.build_id, build);
        let payload = staging.join("payload");
        let metadata = tree::inventory(&payload, false).unwrap();
        assert_eq!(metadata.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(),
            [HELPER_PATH, RELEASE_MANIFEST]);
        assert!(!payload.join("yichen.exe").exists());
        fs::write(payload.join(HELPER_PATH), b"untrusted preview member").unwrap();
        let receipt = fresh(&staging, &assets, &digest, &target).unwrap();
        assert_eq!(receipt.build_id, build);
        assert!(!receipt.data_created && !receipt.application_started && !receipt.overwrote_existing);
        assert!(!target.join("data").exists());
        assert!(!payload.join("yichen.exe").exists());
        PortableRelease::read(&target).unwrap().verify_program(&target).unwrap();
        assert!(fs::read_dir(root).unwrap().all(|entry|
            !entry.unwrap().file_name().to_string_lossy().starts_with(".yichen-install-stage-")));
    }

    #[test]
    fn archive_fresh_rejects_bad_crc_before_publication_even_when_archive_hash_matches() {
        let (staging, assets, _, _) = fixture(false);
        let target = staging.parent().unwrap().join("new-installation");
        let path = assets.join("program.zip");
        let mut bytes = fs::read(&path).unwrap();
        let data_start = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap()
            .by_name("release-source-inputs.json").unwrap().data_start() as usize;
        bytes[data_start] ^= 1;
        fs::write(path, &bytes).unwrap();
        let descriptor = staging.join(DESCRIPTOR);
        let mut document: serde_json::Value = serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
        document["program"]["sha256"] = json!(hash(&bytes));
        document["program"]["parts"][0]["sha256"] = json!(hash(&bytes));
        let descriptor_bytes = serde_json::to_vec(&document).unwrap();
        fs::write(&descriptor, &descriptor_bytes).unwrap();
        assert_eq!(fresh(&staging, &assets, &hash(&descriptor_bytes), &target).unwrap_err(),
            "maintenance.archive.entry_unreadable");
        assert!(!target.exists());
        assert!(!staging.join("payload").exists());
    }

    #[test]
    fn archive_fresh_checks_critical_sha_but_leaves_noncritical_sha_to_deep_verification() {
        for (name, critical) in [("yichen.exe", true), ("release-source-inputs.json", false)] {
            let (staging, assets, digest, _) = fixture_with_changed_member(false, Some(name));
            let target = staging.parent().unwrap().join("new-installation");
            let result = fresh(&staging, &assets, &digest, &target);
            if critical {
                assert_eq!(result.unwrap_err(), format!("maintenance.program_file_changed:{name}"));
                assert!(!target.exists());
            } else {
                result.unwrap();
                let release = PortableRelease::read(&target).unwrap();
                assert_eq!(release.verify_program(&target).unwrap_err(), format!("maintenance.program_file_changed:{name}"));
            }
            assert!(!staging.join("payload").exists());
        }
    }
}
