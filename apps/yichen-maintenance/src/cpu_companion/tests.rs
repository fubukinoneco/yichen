use super::*;
use crate::manifest::{HELPER_PATH, RELEASE_MANIFEST};
use serde_json::json;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;

struct Fixture { root: PathBuf, source: PathBuf, candidate: PathBuf, archive: PathBuf, release: PortableRelease }

impl Fixture {
    fn new(missing_required: bool) -> Self {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("yichen-cpu-companion-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        let write = |name: &str, raw: &[u8]| {
            let path = source.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, raw).unwrap();
        };
        for name in ["yichen.exe", HELPER_PATH, "runtime/beichen-sidecar/beichen-sidecar.exe",
            "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/file-worker/yichen-file-worker.exe",
            "runtime/postgresql/bin/postgres.exe"] { write(name, b"inert fixture, never executed"); }
        write("release-source-inputs.json", br#"{"schema_version":1,"fixture_only":true,"not_a_real_source_snapshot":true}"#);
        for prefix in CPU_ROOTS { write(&format!("{prefix}/fixture.bin"), b"CPU"); }
        let core = ["desktop-runtime", "beichen-runtime", "workbench-runtime", "postgresql-runtime", "webview2-runtime", "data-chart-runtime", "vc-runtime"];
        let optional = ["speech-runtime", "speech-tts", "speech-stt", "ocr-runtime", "sovits-runtime-cpu", "sovits-weights",
            "llama-runtime", "local-llm-weights", "sovits-runtime-gpu", "nvidia-driver"];
        let artifacts = core.iter().chain(&optional).map(|id| {
            let cpu = match *id { "sovits-runtime-cpu" => Some(CPU_ROOTS[0]), "sovits-weights" => Some(CPU_ROOTS[1]), _ => None };
            let probe = if let Some(prefix) = cpu {
                json!({"kind":"locked_files", "files":[{"path":format!("{prefix}/fixture.bin"), "size_bytes":3,
                    "sha256":format!("{:x}", Sha256::digest(b"CPU"))}],
                    "required_paths":[format!("{prefix}/{}", if missing_required { "missing.bin" } else { "fixture.bin" })]})
            } else if *id == "webview2-runtime" { json!({"kind":"webview2_registry"}) }
            else { json!({"kind":"release_files", "paths":["yichen.exe"]}) };
            json!({"id":id, "kind":if core.contains(id) {"core_runtime"} else {"optional_runtime"},
                "profiles":if core.contains(id) {vec!["core_only","cpu","gpu_fp32","gpu_fp16"]} else {vec!["cpu"]},
                "version":null,"license":null,"redistribution":if cpu.is_some() {"blocked"} else {"unknown"},
                "compressed_size_bytes":null,"archive_sha256":null,"installed_size_bytes":null,
                "packaging_preference":"synthetic_fixture_only","source_urls":[],"guidance":[],"depends_on":[],"probe":probe})
        }).collect::<Vec<_>>();
        write("dependency-catalog.json", &serde_json::to_vec(&json!({"schema_version":1,"platform":"windows-x86_64",
            "sources":[],"artifacts":artifacts,"automatic_download":false,"automatic_install":false,"offline_import_supported":false})).unwrap());
        write(RELEASE_MANIFEST, &serde_json::to_vec(&json!({"schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.0",
            "platform":"windows-x86_64","executable":"yichen.exe","data_directory":"data","distribution":"portable-release",
            "package_profile":"internal","release_channel":"internal","release_role":"baseline","temporary_auth_bypass_capable":false})).unwrap());
        let release = PortableRelease::seal(&source, "2026-11-02T00:00:00Z".into(), None).unwrap();
        let candidate = root.join("payload");
        fs::create_dir(&candidate).unwrap();
        for name in release.program_files.iter().filter(|file| !cpu_path(&file.path)).map(|file| file.path.as_str())
            .chain([RELEASE_MANIFEST]) {
            let destination = candidate.join(name);
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::copy(source.join(name), destination).unwrap();
        }
        let archive = root.join("installer.exe.cpu-data.zip");
        Self { root, source, candidate, archive, release }
    }

    fn entries(&self) -> Vec<(String, Vec<u8>)> {
        self.release.program_files.iter().filter(|file| cpu_path(&file.path))
            .map(|file| (file.path.clone(), fs::read(self.source.join(&file.path)).unwrap())).collect()
    }

    fn zip(&self, entries: &[(String, Vec<u8>)]) {
        let mut archive = zip::ZipWriter::new(File::create(&self.archive).unwrap());
        for (name, raw) in entries {
            archive.start_file(name, SimpleFileOptions::default().large_file(true)
                .compression_method(CompressionMethod::Deflated).unix_permissions(0o644)).unwrap();
            archive.write_all(raw).unwrap();
        }
        archive.finish().unwrap();
    }

    fn request(&self) -> CpuCompanionRequest {
        CpuCompanionRequest { candidate_root: self.candidate.clone(), archive: self.archive.clone(),
            length: fs::metadata(&self.archive).unwrap().len(), sha256: crate::manifest::sha256_file(&self.archive).unwrap(),
            build_id: self.release.build_id.clone().unwrap(), installer_report: self.root.join("dependencies.txt") }
    }

    fn core_untouched(&self) {
        assert_eq!(fs::read(self.candidate.join("yichen.exe")).unwrap(), b"inert fixture, never executed");
        assert!(!self.candidate.join("data").exists());
        assert!(!self.candidate.join("active-release.json").exists());
    }
}

// Fresh tiny temporary fixtures are kept for diagnostics; no existing release or user data is opened.
#[test]
fn cpu_companion_disk_root_archive_parent_is_not_a_managed_root() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let mut request = fixture.request();
    let disk = fixture.root.ancestors().last().unwrap();
    for container in [disk.to_path_buf(), disk.canonicalize().unwrap()] {
        assert_eq!(tree::canonical_container(&container).unwrap(), disk.canonicalize().unwrap());
        assert_eq!(tree::canonical_root(&container).unwrap_err(), "maintenance.root_invalid");
        // Do not write to the disk root. A unique absent file proves the archive-file check is reached.
        request.archive = container.join(format!("{}.absent.cpu-data.zip", fixture.root.file_name().unwrap().to_string_lossy()));
        assert!(!request.archive.exists());
        assert_eq!(prepare(&request).unwrap_err(), "maintenance.path_unavailable");
        assert!(CPU_ROOTS.iter().all(|prefix| !fixture.candidate.join(prefix).exists()));
    }
    request.candidate_root = disk.to_path_buf();
    assert_eq!(prepare(&request).unwrap_err(), "maintenance.root_invalid");
    fixture.core_untouched();
}

#[test]
fn cpu_companion_archive_parent_still_rejects_ambiguous_and_escape_paths() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let mut request = fixture.request();
    for archive in [PathBuf::from("relative.zip"), PathBuf::from(r"C:relative.zip"),
        PathBuf::from(r"\relative.zip"), PathBuf::from(r"\\server\share\archive.zip"),
        fixture.root.join("../archive.zip")] {
        request.archive = archive;
        assert_eq!(prepare(&request).unwrap_err(), "maintenance.root_invalid");
        assert!(CPU_ROOTS.iter().all(|prefix| !fixture.candidate.join(prefix).exists()));
    }
    fixture.core_untouched();
}

#[test]
fn cpu_companion_forced_zip64_assembles_exact_candidate_and_keeps_blocked_license_visible() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let raw = fs::read(&fixture.archive).unwrap();
    assert_eq!(&raw[..4], b"PK\x03\x04");
    assert_eq!(u16::from_le_bytes(raw[4..6].try_into().unwrap()), 45, "forced ZIP64 local header");
    let request = fixture.request();
    let receipt = prepare(&request).unwrap();
    assert_eq!(receipt.extracted_files, 2);
    assert_eq!(receipt.extracted_bytes, 6);
    assert!(receipt.program_inventory_verified && receipt.cpu_sovits_required_files_ready && !receipt.model_inference_tested);
    fixture.release.verify_program(&fixture.candidate).unwrap();
    let report = crate::dependencies::inspect_dependencies(&fixture.candidate, crate::dependencies::DependencyProfile::Cpu).unwrap();
    assert!(report.cpu_sovits_required_files_ready && !report.selected_profile_ready);
    assert!(report.artifacts.iter().filter(|row| row.id.starts_with("sovits-") && row.id != "sovits-runtime-gpu")
        .all(|row| row.state == crate::dependencies::DependencyState::LicenseNotAdmitted && row.redistribution == "blocked"));
    assert_eq!(&fs::read(&request.installer_report).unwrap()[..2], &[255, 254]);
    fixture.core_untouched();
}

#[test]
fn cpu_companion_missing_changed_or_wrong_build_never_creates_cpu_roots() {
    for failure in ["missing", "hash", "length", "build"] {
        let fixture = Fixture::new(false);
        fixture.zip(&fixture.entries());
        let mut request = fixture.request();
        match failure {
            "missing" => request.archive = fixture.root.join("missing.zip"),
            "hash" => request.sha256 = "b".repeat(64),
            "length" => request.length += 1,
            "build" => request.build_id = "c".repeat(64),
            _ => unreachable!(),
        }
        assert!(prepare(&request).is_err(), "{failure}");
        assert!(CPU_ROOTS.iter().all(|prefix| !fixture.candidate.join(prefix).exists()));
        fixture.core_untouched();
    }
}

#[test]
fn cpu_companion_rejects_escape_manifest_core_and_case_alias_paths_before_writes() {
    for path in ["../outside.txt", "C:/outside.txt", "yichen.exe", RELEASE_MANIFEST, "data/owner.json",
        "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/FIXTURE.bin"] {
        let fixture = Fixture::new(false);
        let mut entries = fixture.entries();
        entries[0].0 = path.into();
        fixture.zip(&entries);
        assert!(prepare(&fixture.request()).is_err(), "{path}");
        assert!(CPU_ROOTS.iter().all(|prefix| !fixture.candidate.join(prefix).exists()));
        assert!(!fixture.root.join("outside.txt").exists());
        fixture.core_untouched();
    }
}

#[test]
fn cpu_companion_rejects_directory_file_and_junction_conflicts_without_removing_anything() {
    for kind in ["directory", "file", "junction"] {
        let fixture = Fixture::new(false);
        fixture.zip(&fixture.entries());
        let conflict = fixture.candidate.join(CPU_ROOTS[0]);
        fs::create_dir_all(conflict.parent().unwrap()).unwrap();
        if kind == "file" { fs::write(&conflict, b"held file").unwrap(); }
        else if kind == "directory" { fs::create_dir(&conflict).unwrap(); }
        else {
            let outside = fixture.root.join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("held.txt"), b"unchanged").unwrap();
            let output = std::process::Command::new("cmd").args(["/C", "mklink", "/J"])
                .arg(conflict.to_string_lossy().replace('/', "\\")).arg(outside.to_string_lossy().replace('/', "\\"))
                .output().unwrap();
            assert!(output.status.success(), "junction fixture must execute, not skip: {} {}",
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        }
        assert_eq!(prepare(&fixture.request()).unwrap_err(), "maintenance.cpu_companion.destination_conflict");
        assert!(fs::symlink_metadata(conflict).is_ok());
        if kind == "junction" { assert_eq!(fs::read(fixture.root.join("outside/held.txt")).unwrap(), b"unchanged"); }
        fixture.core_untouched();
    }
}

#[test]
fn cpu_companion_rejects_duplicate_central_entries_hidden_by_zip_name_index() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let raw = fs::read(&fixture.archive).unwrap();
    let end = raw.len() - 22;
    let start = u32::from_le_bytes(raw[end + 16..end + 20].try_into().unwrap()) as usize;
    let row_length = 46 + u16::from_le_bytes(raw[start + 28..start + 30].try_into().unwrap()) as usize
        + u16::from_le_bytes(raw[start + 30..start + 32].try_into().unwrap()) as usize;
    let mut changed = raw[..end].to_vec();
    changed.extend_from_slice(&raw[start..start + row_length]);
    let mut footer = raw[end..].to_vec();
    footer[8..10].copy_from_slice(&3u16.to_le_bytes());
    footer[10..12].copy_from_slice(&3u16.to_le_bytes());
    footer[12..16].copy_from_slice(&((end - start + row_length) as u32).to_le_bytes());
    changed.extend_from_slice(&footer);
    fs::write(&fixture.archive, changed).unwrap();
    assert_eq!(prepare(&fixture.request()).unwrap_err(), "maintenance.cpu_companion.duplicate_or_noncanonical_header");
    fixture.core_untouched();
}

#[test]
fn cpu_companion_zip_symlink_cannot_create_a_link_or_escape_the_candidate() {
    let fixture = Fixture::new(false);
    let entries = fixture.entries();
    let mut archive = zip::ZipWriter::new(File::create(&fixture.archive).unwrap());
    archive.add_symlink(&entries[0].0, "../../outside", SimpleFileOptions::default()).unwrap();
    archive.start_file(&entries[1].0, SimpleFileOptions::default()).unwrap();
    archive.write_all(&entries[1].1).unwrap();
    archive.finish().unwrap();
    assert_eq!(prepare(&fixture.request()).unwrap_err(), "maintenance.cpu_companion.entry_invalid");
    assert!(CPU_ROOTS.iter().all(|prefix| !fixture.candidate.join(prefix).exists()));
    fixture.core_untouched();
}

#[test]
fn cpu_companion_rejects_non_candidate_locations_and_report_redirection() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let mut request = fixture.request();
    request.candidate_root = fixture.source.clone();
    assert_eq!(prepare(&request).unwrap_err(), "maintenance.cpu_companion.private_temporary_candidate_required");
    request.candidate_root = fixture.candidate.clone();
    request.installer_report = fixture.candidate.join("overwrite-core.txt");
    assert_eq!(prepare(&request).unwrap_err(), "maintenance.cpu_companion.report_path_invalid");
    fs::create_dir(fixture.candidate.join("data")).unwrap();
    assert_eq!(prepare(&fixture.request()).unwrap_err(), "maintenance.cpu_companion.destination_conflict");
    assert_eq!(fs::read(fixture.candidate.join("yichen.exe")).unwrap(), b"inert fixture, never executed");
}

#[test]
fn cpu_companion_member_digest_and_required_probe_failures_never_start_maintenance() {
    for required in [false, true] {
        let fixture = Fixture::new(required);
        let mut entries = fixture.entries();
        if !required { entries[0].1 = b"BAD".to_vec(); }
        fixture.zip(&entries);
        let error = prepare(&fixture.request()).unwrap_err();
        assert!(if required { error == "maintenance.cpu_companion.required_files_not_ready" }
            else { error.starts_with("maintenance.program_file_changed:") }, "{error}");
        fixture.core_untouched();
    }
}

#[test]
fn cpu_companion_u64_lengths_are_not_truncated_to_zip32_or_nsis_int() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let length = (1u64 << 32) + 17;
    let arguments = ["prepare-installer-cpu-data".into(), "--candidate-root".into(), fixture.candidate.as_os_str().to_owned(),
        "--archive".into(), fixture.archive.as_os_str().to_owned(), "--sha256".into(), "a".repeat(64).into(),
        "--length".into(), length.to_string().into(), "--build-id".into(), "b".repeat(64).into(),
        "--installer-report".into(), fixture.root.join("status.txt").into_os_string()];
    assert_eq!(parse(&arguments).unwrap().length, length);
    let mut release = fixture.release.clone();
    release.program_files.iter_mut().find(|file| cpu_path(&file.path)).unwrap().size_bytes = (1u64 << 32) + 3;
    let file = File::open(&fixture.archive).unwrap();
    let mut directory = file.try_clone().unwrap();
    let mut archive = ZipArchive::new(file).unwrap();
    assert_eq!(checked_entries(&mut archive, &mut directory, &release).unwrap_err(), "maintenance.cpu_companion.entry_invalid");
}

#[test]
fn cpu_companion_reads_the_production_python_zip64_central_directory_with_tiny_files() {
    let fixture = Fixture::new(false);
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = std::process::Command::new(std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into()))
        .args(["-B", "-c", "import sys,zipfile; from pathlib import Path; sys.path.insert(0,sys.argv[1]); from installer_cpu_companion import create_companion; zipfile.ZIP64_LIMIT=32; create_companion(Path(sys.argv[2]),Path(sys.argv[3]),assets_local_only=True)"])
        .arg(repository.join("tools/release")).arg(&fixture.source).arg(&fixture.archive).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let raw = fs::read(&fixture.archive).unwrap();
    assert!(raw.windows(4).any(|bytes| bytes == b"PK\x06\x06"), "real ZIP64 end record");
    assert!(prepare(&fixture.request()).unwrap().cpu_sovits_required_files_ready);
    fixture.core_untouched();
}

#[test]
fn cpu_companion_zip64_declared_over_four_gib_is_u64_and_short_data_fails_bounded() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let mut raw = fs::read(&fixture.archive).unwrap();
    let end = raw.len() - 22;
    let central = u32::from_le_bytes(raw[end + 16..end + 20].try_into().unwrap()) as usize;
    assert_eq!(u32::from_le_bytes(raw[central + 24..central + 28].try_into().unwrap()), u32::MAX);
    let name_length = u16::from_le_bytes(raw[central + 28..central + 30].try_into().unwrap()) as usize;
    let extra = central + 46 + name_length;
    assert_eq!(&raw[extra..extra + 4], &[1, 0, 16, 0]);
    let huge = (1u64 << 32) + 3;
    raw[extra + 4..extra + 12].copy_from_slice(&huge.to_le_bytes());
    fs::write(&fixture.archive, raw).unwrap();
    let mut release = fixture.release.clone();
    let first = release.program_files.iter_mut().find(|file| cpu_path(&file.path)).unwrap();
    first.size_bytes = huge;
    let name = first.path.clone();
    let file = File::open(&fixture.archive).unwrap();
    let mut directory = file.try_clone().unwrap();
    let mut archive = ZipArchive::new(file).unwrap();
    assert_eq!(archive.by_index_raw(0).unwrap().size(), huge);
    let (expected, total) = checked_entries(&mut archive, &mut directory, &release).unwrap();
    assert_eq!(total, huge + 3);
    assert!(extract(&mut archive, &fixture.candidate, &expected).is_err());
    assert!(fs::metadata(fixture.candidate.join(name)).unwrap().len() <= 3, "no giant allocation or zero filling");
    fixture.core_untouched();
}

#[test]
fn cpu_companion_same_verified_handle_blocks_write_and_replacement_until_zip_read_finishes() {
    let fixture = Fixture::new(false);
    fixture.zip(&fixture.entries());
    let request = fixture.request();
    drop(OpenOptions::new().write(true).open(&fixture.archive).expect("fixture is writable before the read lease"));
    let moved = fixture.root.join("same-owner-rename.zip");
    fs::rename(&fixture.archive, &moved).expect("fixture is movable before the read lease");
    fs::rename(&moved, &fixture.archive).unwrap();
    let file = verified_archive(&request).unwrap();
    assert!(OpenOptions::new().write(true).open(&fixture.archive).is_err(), "write must be denied after hash");
    assert!(fs::rename(&fixture.archive, &moved).is_err(), "replacement/rename must be denied after hash");
    let mut archive = ZipArchive::new(file).unwrap();
    let mut body = Vec::new();
    archive.by_index(0).unwrap().read_to_end(&mut body).unwrap();
    assert_eq!(body, b"CPU", "decoder reads the very same verified file object");
    drop(archive);
    drop(OpenOptions::new().write(true).open(&fixture.archive).expect("read lease was released"));
    fixture.core_untouched();
}
