//! Verify the complete program volumes named by an installer-embedded descriptor.
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::managed::{archive, deps::LOCK_FILE, download::MAX_ASSET};
use crate::manifest::{PortableRelease, RELEASE_MANIFEST, lower_hex, sha256_file};
use crate::updates::package::{self, MAX_NOTE, ProgramArchive};
use crate::{MaintenanceResult, tree};

const DESCRIPTOR: &str = "installer-program.json";
const TEMP_HEADROOM: u64 = 64 * 1024 * 1024;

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
    tree::safe_file(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    { use std::os::windows::fs::OpenOptionsExt; options.share_mode(1); }
    let input = options.open(path).map_err(|_| "installer.program_descriptor_unreadable")?;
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
    if args.len() != 7 || args[0] != "prepare-installer-program" || args[1] != "--staging-root"
        || args[3] != "--asset-root" || args[5] != "--descriptor-sha256" {
        return Err("installer.program_arguments_invalid".into());
    }
    let digest = args[6].to_str().filter(|digest| lower_hex(digest, 64)).ok_or("installer.program_arguments_invalid")?;
    let staging = tree::canonical_root(Path::new(&args[2]))?;
    let assets = tree::canonical_container(Path::new(&args[4]))?;
    prepare(&staging, &assets, digest)
}

fn prepare(staging: &Path, assets: &Path, digest: &str) -> MaintenanceResult<ProgramPrepared> {
    if staging.starts_with(assets) || assets.starts_with(staging) {
        return Err("installer.program_staging_overlap".into());
    }
    let descriptor = read_descriptor(&staging.join(DESCRIPTOR), digest)?;
    let program = &descriptor.program;
    let payload = staging.join("payload");
    match fs::symlink_metadata(&payload) {
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        _ => return Err("installer.program_staging_conflict".into()),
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
    let split = program.format == "7zip_split_zip";
    let required = program.expanded_size_bytes.checked_add(TEMP_HEADROOM)
        .and_then(|size| size.checked_add(if split { program.size_bytes } else { 0 }))
        .ok_or("installer.program_size_overflow")?;
    archive::require_space(staging, required)?;
    let archive_path = if split {
        let assembled = staging.join("assembled-program.zip");
        package::assemble(program, &parts, &assembled)?;
        assembled
    } else {
        parts.remove(0)
    };
    fs::create_dir(&payload).map_err(|_| "installer.program_staging_conflict")?;
    archive::extract_zip(&archive_path, &payload, program.expanded_size_bytes, &program.sha256)?;
    if sha256_file(&payload.join(RELEASE_MANIFEST))? != descriptor.manifest_sha256
        || sha256_file(&payload.join(LOCK_FILE))? != descriptor.dependency_lock_sha256 {
        return Err("installer.program_seal_binding_mismatch".into());
    }
    let release = PortableRelease::read(&payload)?;
    if release.build_id.as_deref() != Some(&descriptor.build_id) || release.version != descriptor.version {
        return Err("installer.program_seal_binding_mismatch".into());
    }
    let startup_protocol = release.startup_protocol().filter(|protocol| *protocol == crate::activation::SHORT_STARTUP_PROTOCOL)
        .ok_or("installer.program_startup_protocol_unsupported")?;
    release.verify_program(&payload)?;
    Ok(ProgramPrepared { schema_version: 1, build_id: descriptor.build_id, startup_protocol, descriptor_sha256: digest.into() })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use std::path::PathBuf;
    use serde_json::json;

    fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

    fn fixture(split: bool) -> (PathBuf, PathBuf, String, String) {
        let root = std::env::temp_dir().join(format!("yc-install-program-{}", crate::new_session_id()));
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
            "runtime/postgresql/bin/postgres.exe", "maintenance.ps1", "check-deps.bat", "update-deps.bat", "update.bat", LOCK_FILE,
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
            let bytes = fs::read(source.join(name)).unwrap();
            archive.start_file(name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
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
    fn single_and_split_whole_program_bindings_unpack_before_installation() {
        for split in [false, true] {
            let (staging, assets, digest, build) = fixture(split);
            let result = prepare(&staging, &assets, &digest).unwrap();
            assert_eq!(result.build_id, build);
            assert_eq!(result.startup_protocol, 2);
            assert!(staging.join("payload/update-deps.bat").is_file());
            assert!(!staging.join("payload/data").exists());
            assert_eq!(prepare(&staging, &assets, &digest).err().unwrap(), "installer.program_staging_conflict");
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
            assert!(prepare(&staging, &assets, &digest).is_err());
            assert!(!staging.join("payload").exists());
        }
    }
}
