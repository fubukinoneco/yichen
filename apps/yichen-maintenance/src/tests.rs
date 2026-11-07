use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use crate::{DataWriterLease, MaintenanceRequest, manifest::{PortableRelease, valid_program_path}, tree};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("yichen-maintenance-test-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
        fs::create_dir(&root).expect("fixture root"); Self(root)
    }
    fn hardlink_in_workspace() -> Self {
        let parent = tree::canonical_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
            .expect("owned workspace fixture boundary");
        let root = parent.join(format!(".yichen-hardlink-test-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
        fs::create_dir(&root).expect("exclusive workspace fixture root");
        Self(root)
    }
    fn directory(&self, name: &str) -> PathBuf {
        let path = self.0.join(name); fs::create_dir_all(&path).expect("fixture directory");
        path.canonicalize().expect("canonical fixture")
    }
}
impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

#[test]
fn resource_data_name_covers_windows_aliases_without_ignoring_other_roots() {
    for name in ["resource-data", "RESOURCE-DATA", "resource-data.", "resource-data "] {
        assert!(tree::is_resource_data_name(name), "{name}");
    }
    for name in ["resource-data-backup", "resource-data.txt", "user-skill", "runtime"] {
        assert!(!tree::is_resource_data_name(name), "{name}");
    }
}

#[test]
fn inventory_paths_cannot_target_data_or_windows_aliases() {
    for bad in ["data/person.json", "resource-data", "RESOURCE-DATA/export.docx", "../owner", "runtime/../../outside", "C:/outside", "runtime\\file", "runtime/NUL.txt", "runtime/file.", "runtime/file:ads"] {
        assert!(!valid_program_path(bad), "{bad}");
    }
    assert!(valid_program_path("runtime/maintenance/yichen-updater.exe"));
}

#[test]
fn normal_test_package_without_embedded_models_still_has_one_verified_schema2_inventory() {
    let fixture = Fixture::new(); let program = fixture.directory("package");
    for name in ["yichen.exe", crate::manifest::HELPER_PATH,
        "runtime/beichen-sidecar/beichen-sidecar.exe", "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
        "runtime/file-worker/yichen-file-worker.exe", "runtime/postgresql/bin/postgres.exe"] {
        let path = program.join(name); fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(path, b"synthetic program, not an executable").expect("program");
    }
    tree::write_json(&program.join(crate::manifest::RELEASE_MANIFEST), &serde_json::json!({
        "schema_version": 1, "product": "\u{6613}\u{8fb0}", "version": "0.1.0", "platform":"windows-x86_64",
        "executable":"yichen.exe", "data_directory":"data", "distribution":"portable-test-candidate",
        "package_profile":"test", "model_assets":"not-staged", "temporary_auth_bypass_capable":false,
        "runtime_directories":["runtime/file-worker","runtime/beichen-sidecar","runtime/llm-workbench-sidecar","runtime/ocr-runtime","runtime/postgresql"]
    })).expect("base manifest");
    let release = PortableRelease::seal(&program, "2026-10-10T00:00:00Z".into(), None).expect("single seal");
    assert_eq!(release.schema_version, 2);
    assert_eq!(release.model_assets.as_deref(), Some("not-staged"));
    release.verify_program(&program).expect("program inventory");
    for (name, kind) in [("resource-data", "empty"), ("ReSoUrCe-DaTa", "directory"), ("resource-data", "file")] {
        let resources = program.join(name);
        if kind == "file" {
            fs::write(&resources, b"user-owned conflicting root file").expect("resource file");
        } else {
            fs::create_dir(&resources).expect("resource directory");
            if kind == "directory" {
                fs::write(resources.join("ordinary.xlsx"), b"user export").expect("resource content");
            }
        }
        release.verify_installed_program(&program).expect("installed user resources are outside program inventory");
        release.verify_replaceable_program(&program).expect("flat installed program permits user resource sibling");
        assert_eq!(release.verify_program(&program).expect_err("candidate must not hide resources"),
            "maintenance.package_contains_user_resources");
        assert_eq!(PortableRelease::seal(&program, "2026-10-26T00:00:00Z".into(), None)
            .expect_err("seal must not turn user resources into an ignored package payload"),
            "maintenance.package_contains_user_resources");
        if kind == "file" { fs::remove_file(resources).expect("fixture file cleanup"); }
        else { fs::remove_dir_all(resources).expect("fixture directory cleanup"); }
    }
    let mut invalid = release.clone();
    invalid.program_files.push(crate::manifest::ReleaseFile { path: "resource-data/user.pdf".into(),
        size_bytes: 1, sha256: "a".repeat(64) });
    assert_eq!(invalid.validate_update_package().expect_err("manifest cannot claim the resource root"),
        "maintenance.program_inventory_invalid");
    invalid = release.clone();
    invalid.runtime_directories.push("RESOURCE-DATA/export".into());
    assert_eq!(invalid.validate_update_package().expect_err("runtime list cannot claim user resources"),
        "maintenance.manifest_invalid");
    fs::write(program.join("user-skill.txt"), b"user material").expect("extension");
    assert_eq!(release.verify_replaceable_program(&program).expect_err("must preserve unknown material"),
        "maintenance.program_extensions_require_manual_preservation");
}

#[test]
fn program_clear_preserves_adjacent_data_and_removes_stale_program() {
    let fixture = Fixture::new(); let program = fixture.directory("program");
    fs::create_dir(program.join("data")).expect("data");
    fs::create_dir(program.join("old-runtime")).expect("runtime");
    fs::write(program.join("data/user.db"), b"owner").expect("data");
    fs::write(program.join("old-runtime/stale.exe"), b"old").expect("program");
    fs::create_dir_all(program.join("resource-data/empty")).expect("user resource directory");
    fs::write(program.join("resource-data/ordinary.docx"), b"user export").expect("user resources");
    tree::clear_tree(&program, false).expect("bounded clear");
    assert_eq!(fs::read(program.join("data/user.db")).expect("data retained"), b"owner");
    assert!(!program.join("old-runtime").exists());
    assert_eq!(fs::read(program.join("resource-data/ordinary.docx")).expect("resources retained"), b"user export");
    assert!(program.join("resource-data/empty").is_dir());
}

#[test]
fn backup_cannot_be_nested_in_program_even_through_canonical_paths() {
    let fixture = Fixture::new(); let program = fixture.directory("program");
    let request = MaintenanceRequest { data_root: fixture.directory("program/data"),
        backup_root: fixture.directory("program/backup"), candidate_root: fixture.directory("candidate"),
        program_root: program, installation_root: None, session_id: "a".repeat(64), expected_build_id: "b".repeat(64) };
    assert_eq!(request.normalize().expect_err("overlap"), "maintenance.roots_overlap");
}

#[test]
fn copy_rejects_hardlinks_instead_of_touching_mapped_real_files() {
    let fixture = Fixture::hardlink_in_workspace(); let source = fixture.directory("source"); let target = fixture.directory("target");
    fs::write(source.join("real"), b"user").expect("file");
    fs::hard_link(source.join("real"), source.join("alias")).expect("hard link");
    assert!(tree::copy_tree(&source, &target, true).is_err());
    assert_eq!(fs::read(source.join("real")).expect("untouched"), b"user");
}

#[cfg(windows)]
#[test]
fn robocopy_arguments_preserve_disk_unc_and_long_paths_without_guessing_device_names() {
    for (source, expected) in [
        (r"\\?\I:\owned root\program", r"I:\owned root\program"),
        (r"I:\owned root\program", r"I:\owned root\program"),
        (r"\\?\UNC\server\share\owned root\program", r"\\server\share\owned root\program"),
        (r"\\server\share\owned root\program", r"\\server\share\owned root\program"),
    ] {
        assert_eq!(tree::robocopy_path(std::path::Path::new(source)).expect("tool path"), PathBuf::from(expected));
    }
    let relative = format!("owned root\\{}\\{}\\payload", "a".repeat(160), "b".repeat(160));
    let verbatim = PathBuf::from(format!(r"\\?\I:\{relative}"));
    let ordinary = PathBuf::from(format!(r"I:\{relative}"));
    assert_eq!(tree::robocopy_path(&verbatim).expect("long disk path"), ordinary);
    let unc = PathBuf::from(format!(r"\\?\UNC\server\share\{relative}"));
    assert_eq!(tree::robocopy_path(&unc).expect("long UNC path"),
        PathBuf::from(format!(r"\\server\share\{relative}")));
    for unsupported in [r"\\?\Volume{00000000-0000-0000-0000-000000000000}\owned", r"\\.\pipe\owned", r"I:relative", r"\\?\I:\owned\NUL"] {
        assert_eq!(tree::robocopy_path(std::path::Path::new(unsupported)).expect_err("do not guess a namespace"),
            "maintenance.copy_path_not_supported");
    }
}

#[test]
fn pg_pid_blocks_cold_proof_without_adopting_or_deleting_pid() {
    let fixture = Fixture::new(); let program = fixture.directory("program"); let data = fixture.directory("data");
    fs::create_dir_all(data.join("postgres/cluster")).expect("pg");
    let pid = data.join("postgres/cluster/postmaster.pid"); fs::write(&pid, b"123\nforeign\n").expect("pid");
    assert!(crate::cold::ColdLease::wait(&program, &data, Duration::ZERO).is_err());
    assert_eq!(fs::read(pid).expect("pid retained"), b"123\nforeign\n");
}

#[cfg(windows)]
#[test]
fn helper_and_app_share_one_exclusive_writer_contract() {
    let fixture = Fixture::new(); let data = fixture.directory("data");
    let first = DataWriterLease::acquire(&data).expect("first writer");
    assert_eq!(DataWriterLease::acquire(&data).expect_err("writer conflict"), "desktop.data_root_writer_lease_unavailable");
    drop(first); assert!(DataWriterLease::acquire(&data).is_ok());
}

#[cfg(windows)]
#[test]
fn cold_stop_waits_for_actual_sidecar_file_release_after_app_lease_is_free() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new(); let program = fixture.directory("program"); let data = fixture.directory("data");
    let path = program.join("sidecar.dll"); fs::write(&path, b"owned sidecar").expect("sidecar");
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(path).expect("held sidecar");
    let (release, released) = std::sync::mpsc::channel();
    let owner = std::thread::spawn(move || { release.send(()).expect("owner ready");
        std::thread::sleep(Duration::from_millis(60)); drop(held); });
    released.recv().expect("held before proof");
    let cold = crate::cold::ColdLease::wait(&program, &data, Duration::from_secs(3)).expect("actual release observed");
    owner.join().expect("owner exited"); drop(cold);
}

#[cfg(windows)]
#[test]
fn cold_data_accepts_readonly_snapshots_but_rejects_live_readers_and_writers() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new(); let program = fixture.directory("program"); let data = fixture.directory("data");
    let snapshot = data.join("ocr/snapshots/root-0/.gitattributes");
    fs::create_dir_all(snapshot.parent().expect("snapshot parent")).expect("snapshot directory");
    fs::write(&snapshot, b"synthetic immutable OCR snapshot").expect("snapshot");
    let original_permissions = fs::metadata(&snapshot).expect("metadata").permissions();
    let mut readonly = original_permissions.clone(); readonly.set_readonly(true);
    fs::set_permissions(&snapshot, readonly).expect("readonly snapshot");
    let reader = fs::OpenOptions::new().read(true).share_mode(7).open(&snapshot).expect("live shared reader");
    assert_eq!(crate::cold::ColdLease::wait(&program, &data, Duration::ZERO).err().as_deref(),
        Some("maintenance.cold_stop_not_proved"));
    drop(reader);
    let database = data.join("live.sqlite"); fs::write(&database, b"synthetic database").expect("database");
    let writer = fs::OpenOptions::new().read(true).write(true).share_mode(7).open(&database).expect("live shared writer");
    assert_eq!(crate::cold::ColdLease::wait(&program, &data, Duration::ZERO).err().as_deref(),
        Some("maintenance.cold_stop_not_proved"));
    drop(writer);
    let cold = crate::cold::ColdLease::wait(&program, &data, Duration::from_secs(1)).expect("released readonly Data is cold");
    assert_eq!(DataWriterLease::acquire(&data).expect_err("cold lease remains exclusive"), "desktop.data_root_writer_lease_unavailable");
    drop(cold);
    assert!(fs::metadata(&snapshot).expect("preserved attributes").permissions().readonly());
    assert_eq!(fs::read(&snapshot).expect("preserved snapshot"), b"synthetic immutable OCR snapshot");
    assert_eq!(fs::read(&database).expect("preserved database"), b"synthetic database");
    fs::set_permissions(&snapshot, original_permissions).expect("restore only the new test fixture for cleanup");
}
