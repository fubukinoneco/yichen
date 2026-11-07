use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{FreshInstallRequest, install_fresh};
use crate::{manifest::{HELPER_PATH, PortableRelease, RELEASE_MANIFEST}, tree};

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    parent: PathBuf,
    target: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let parent = std::env::temp_dir().canonicalize().expect("temporary parent");
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let root = parent.join(format!("yichen-fresh-install-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).expect("exclusive new fixture");
        let root = root.canonicalize().expect("fixture root");
        assert_eq!(root.parent(), Some(parent.as_path()));
        let source = root.join("source");
        let parent = root.join("destinations");
        fs::create_dir(&source).expect("source");
        fs::create_dir(&parent).expect("target parent");
        for name in ["yichen.exe", HELPER_PATH,
            "runtime/beichen-sidecar/beichen-sidecar.exe", "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
            "runtime/file-worker/yichen-file-worker.exe", "runtime/postgresql/bin/postgres.exe"] {
            let path = source.join(name);
            fs::create_dir_all(path.parent().expect("program parent")).expect("program directories");
            fs::write(path, b"synthetic program data; never executed").expect("synthetic program");
        }
        tree::write_json(&source.join(RELEASE_MANIFEST), &serde_json::json!({
            "schema_version":1, "product":"\u{6613}\u{8fb0}", "version":"0.1.0", "platform":"windows-x86_64",
            "executable":"yichen.exe", "data_directory":"data", "distribution":"portable-test-candidate",
            "package_profile":"test", "model_assets":"not-staged", "temporary_auth_bypass_capable":false
        })).expect("base manifest");
        PortableRelease::seal(&source, "2026-10-16T00:00:00Z".into(), None).expect("seal tiny program");
        let target = parent.join("New Installation");
        Self { root, source, parent, target }
    }

    fn request(&self) -> FreshInstallRequest {
        FreshInstallRequest { source_root: self.source.clone(), target_root: self.target.clone() }
    }

    fn stages(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.parent).unwrap().map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with(".yichen-install-stage-"))
            .collect()
    }
}

// These fresh synthetic trees are retained for diagnostics, including failed
// private stages. No test removes or adopts any earlier fixture directory.

#[test]
fn fresh_install_publishes_exact_sealed_tree_without_data_or_extra_markers() {
    let fixture = Fixture::new();
    let before = tree::inventory(&fixture.source, true).unwrap();
    let release = PortableRelease::read(&fixture.source).unwrap();
    let receipt = install_fresh(&fixture.request()).expect("fresh install");
    assert_eq!(receipt.schema_version, 1);
    assert_eq!(receipt.status, "installed");
    assert_eq!(receipt.build_id, release.build_id.unwrap());
    assert_eq!(receipt.version, "0.1.0");
    assert_eq!(receipt.target_root, fixture.target);
    assert_eq!(receipt.program_file_count, 6);
    assert_eq!(receipt.manifest_sha256, crate::manifest::sha256_file(&fixture.source.join(RELEASE_MANIFEST)).unwrap());
    assert!(!receipt.data_created && !receipt.application_started && !receipt.overwrote_existing);
    assert!(!fixture.target.join("data").exists());
    assert!(fixture.stages().is_empty());
    assert_eq!(serde_json::to_value(&before).unwrap(), serde_json::to_value(tree::inventory(&fixture.target, true).unwrap()).unwrap());
    assert_eq!(serde_json::to_value(&before).unwrap(), serde_json::to_value(tree::inventory(&fixture.source, true).unwrap()).unwrap());
    PortableRelease::read(&fixture.target).unwrap().verify_program(&fixture.target).unwrap();
    let installed = yichen_file_native::NativeDirectory::open_trusted(&fixture.parent).unwrap();
    let target = installed.open_directory(fixture.target.file_name().unwrap()).unwrap();
    let private = installed.open_private_directory(fixture.target.file_name().unwrap(), target.snapshot().unwrap().identity).unwrap();
    assert_eq!(private.control_security().unwrap(), yichen_file_native::NativePrivateControlSecurity::LocalOwnerOnly);
}

#[test]
fn fresh_install_rejects_existing_empty_data_and_unknown_targets_unchanged() {
    for kind in ["empty", "data", "unknown-file"] {
        let fixture = Fixture::new();
        if kind == "unknown-file" {
            fs::write(&fixture.target, b"unknown existing file").unwrap();
        } else {
            fs::create_dir(&fixture.target).unwrap();
            if kind == "data" {
                fs::create_dir(fixture.target.join("data")).unwrap();
                fs::write(fixture.target.join("data/owner.sqlite3"), b"existing owner data").unwrap();
            }
        }
        assert_eq!(install_fresh(&fixture.request()).unwrap_err(), "installer.target_exists");
        assert!(fixture.stages().is_empty());
        match kind {
            "data" => assert_eq!(fs::read(fixture.target.join("data/owner.sqlite3")).unwrap(), b"existing owner data"),
            "unknown-file" => assert_eq!(fs::read(&fixture.target).unwrap(), b"unknown existing file"),
            _ => assert_eq!(fs::read_dir(&fixture.target).unwrap().count(), 0),
        }
    }
}

#[test]
fn fresh_install_rejects_invalid_nonlocal_and_data_paths_before_creating_any_stage() {
    let fixture = Fixture::new();
    for target in [PathBuf::from("relative-install"), PathBuf::from(r"C:relative"), PathBuf::from(r"C:\"),
        PathBuf::from(r"\\server\share\new"), fixture.parent.join("new:stream"), fixture.parent.join("NUL")] {
        let request = FreshInstallRequest { target_root: target, ..fixture.request() };
        assert!(install_fresh(&request).is_err());
    }
    let data = fixture.parent.join("DaTa");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("owner"), b"old owner").unwrap();
    let request = FreshInstallRequest { target_root: data.join("new-program"), ..fixture.request() };
    assert_eq!(install_fresh(&request).unwrap_err(), "installer.data_target_not_allowed");
    assert_eq!(fs::read(data.join("owner")).unwrap(), b"old owner");
    assert!(fixture.stages().is_empty());
}

#[test]
fn fresh_install_rejects_source_parent_overlap_and_missing_parent() {
    let fixture = Fixture::new();
    for target in [fixture.source.join("nested-target"), fixture.source.join("runtime/nested-target")] {
        assert_eq!(install_fresh(&FreshInstallRequest { target_root: target, ..fixture.request() }).unwrap_err(),
            "installer.roots_overlap");
    }
    let missing = fixture.root.join("missing-parent");
    assert!(install_fresh(&FreshInstallRequest { target_root: missing.join("new"), ..fixture.request() }).is_err());
    assert!(!missing.exists());
    assert!(fixture.stages().is_empty());
}

#[test]
fn fresh_install_accepts_default_shape_with_payload_below_the_target_parent() {
    let fixture = Fixture::new();
    let target = fixture.root.join("Default Installation");
    let receipt = install_fresh(&FreshInstallRequest { target_root: target.clone(), ..fixture.request() })
        .expect("shared LocalAppData-style ancestor is not payload/target overlap");
    assert_eq!(receipt.target_root, target);
    assert!(!target.join("data").exists());
    PortableRelease::read(&target).unwrap().verify_program(&target).unwrap();
    PortableRelease::read(&fixture.source).unwrap().verify_program(&fixture.source).unwrap();
    assert!(fs::read_dir(&fixture.root).unwrap().all(|entry|
        !entry.unwrap().file_name().to_string_lossy().starts_with(".yichen-install-stage-")));
}

#[test]
fn fresh_install_disk_root_is_a_read_only_parent_not_a_target() {
    let fixture = Fixture::new();
    let mut checked = 0;
    for target in [PathBuf::from(r"C:\New Installation"), PathBuf::from(r"D:\yichen-text"),
        fixture.root.ancestors().last().unwrap().join("New Installation")] {
        let parent = target.parent().unwrap();
        assert_eq!(parent.parent(), None);
        assert_eq!(tree::canonical_root(parent).unwrap_err(), "maintenance.root_invalid");
        if !parent.is_dir() { continue; }
        let canonical = super::windows::canonical_install_parent(parent).expect("disk root parent");
        assert_eq!(canonical, parent.canonicalize().unwrap());
        let native = yichen_file_native::NativeDirectory::open_trusted(&canonical)
            .expect("read-only pinned disk root capability");
        native.snapshot().unwrap();
        assert_eq!(super::local_windows_absolute_path(parent).unwrap_err(), "installer.path_invalid");
        checked += 1;
    }
    assert!(checked > 0);
    for invalid in [PathBuf::from("relative"), PathBuf::from(r"C:"), PathBuf::from(r"\\server\share\")] {
        assert!(super::windows::canonical_install_parent(&invalid).is_err());
    }
}

#[test]
fn fresh_install_keeps_sibling_installations_independent() {
    let fixture = Fixture::new();
    let first = install_fresh(&fixture.request()).expect("first sibling installation");
    let before = tree::inventory(&fixture.target, true).unwrap();
    let second_target = fixture.parent.join("Another Installation");
    let second = install_fresh(&FreshInstallRequest { target_root: second_target.clone(), ..fixture.request() })
        .expect("second sibling installation");
    assert_eq!(first.target_root, fixture.target);
    assert_eq!(second.target_root, second_target);
    assert_eq!(first.build_id, second.build_id);
    for target in [&fixture.target, &second_target] {
        assert!(!target.join("data").exists());
        PortableRelease::read(target).unwrap().verify_program(target).unwrap();
        assert_eq!(serde_json::to_value(&before).unwrap(),
            serde_json::to_value(tree::inventory(target, true).unwrap()).unwrap());
    }
    assert!(fixture.stages().is_empty());
}

#[test]
fn fresh_install_space_budget_uses_all_bytes_headroom_and_checked_u64() {
    let inventory = tree::TreeInventory {
        files: vec![tree::TreeFile { path: "large.bin".into(), size_bytes: 3 * 1024 * 1024 * 1024 },
            tree::TreeFile { path: RELEASE_MANIFEST.into(), size_bytes: 2049 }],
        directories: Vec::new(),
    };
    let required = 3 * 1024 * 1024 * 1024 + 2049 + 64 * 1024 * 1024;
    assert_eq!(super::windows::require_install_space(&inventory, required - 1).unwrap_err(),
        "installer.insufficient_target_space");
    super::windows::require_install_space(&inventory, required).unwrap();
    super::windows::require_install_space(&inventory, required + 1).unwrap();
    for lengths in [[u64::MAX, 1], [u64::MAX - 1024, 0]] {
        let overflowing = tree::TreeInventory { files: lengths.into_iter().enumerate()
            .map(|(index, size_bytes)| tree::TreeFile { path: format!("{index}.bin"), size_bytes }).collect(),
            directories: Vec::new() };
        assert_eq!(super::windows::require_install_space(&overflowing, u64::MAX).unwrap_err(),
            "installer.space_budget_overflow");
    }
}

#[test]
fn fresh_install_insufficient_space_leaves_target_and_parent_unchanged() {
    let fixture = Fixture::new();
    let source = tree::inventory(&fixture.source, true).unwrap();
    super::AVAILABLE_SPACE.with(|value| value.set(Some(0)));
    let result = install_fresh(&fixture.request());
    super::AVAILABLE_SPACE.with(|value| value.set(None));
    assert_eq!(result.unwrap_err(), "installer.insufficient_target_space");
    assert!(!fixture.target.exists());
    assert!(fixture.stages().is_empty());
    assert_eq!(serde_json::to_value(source).unwrap(),
        serde_json::to_value(tree::inventory(&fixture.source, true).unwrap()).unwrap());
}

#[test]
fn fresh_install_rejects_bad_manifest_extra_file_and_changed_sealed_program() {
    for change in ["manifest", "extra", "program"] {
        let fixture = Fixture::new();
        match change {
            "manifest" => fs::write(fixture.source.join(RELEASE_MANIFEST), b"{}").unwrap(),
            "extra" => fs::write(fixture.source.join("unsealed.txt"), b"unknown content").unwrap(),
            _ => fs::write(fixture.source.join("yichen.exe"), b"changed program").unwrap(),
        }
        assert!(install_fresh(&fixture.request()).is_err(), "reject {change}");
        assert!(!fixture.target.exists());
        assert!(fixture.stages().is_empty());
    }
}

#[test]
fn fresh_install_never_strips_source_data_to_disguise_an_old_installation() {
    let fixture = Fixture::new();
    let data = fixture.source.join("DaTa");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("old.sqlite3"), b"not installer payload").unwrap();
    assert_eq!(install_fresh(&fixture.request()).unwrap_err(), "installer.source_data_not_allowed");
    assert_eq!(fs::read(data.join("old.sqlite3")).unwrap(), b"not installer payload");
    assert!(!fixture.target.exists());
    assert!(fixture.stages().is_empty());
}

fn junction(fixture: &Fixture, name: &str, target: &str) -> PathBuf {
    use std::os::windows::process::CommandExt;
    assert!(matches!(name, "parent-link" | "source-link" | "existing-link"));
    assert!(matches!(target, "destinations" | "source"));
    let command = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let link = tree::robocopy_path(&fixture.root.join(name)).unwrap();
    let destination = tree::robocopy_path(&fixture.root.join(target)).unwrap();
    // A fixed fixture operation receives paths as scalar child environment
    // values, never as script source or a caller-selected command.
    let result = std::process::Command::new(command).args(["-NoProfile", "-NonInteractive", "-Command",
        "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:YICHEN_INSTALL_FIXTURE_LINK -Target $env:YICHEN_INSTALL_FIXTURE_TARGET | Out-Null"])
        .env("YICHEN_INSTALL_FIXTURE_LINK", &link).env("YICHEN_INSTALL_FIXTURE_TARGET", &destination)
        .current_dir(tree::robocopy_path(&fixture.root).unwrap()).creation_flags(0x0800_0000)
        .output().expect("new fixture junction");
    assert!(result.status.success(), "junction fixture: link={link:?}, target={destination:?}: {}", String::from_utf8_lossy(&result.stderr));
    fixture.root.join(name)
}

#[test]
fn fresh_install_rejects_reparse_source_and_parent_without_following_their_targets() {
    let fixture = Fixture::new();
    let source = junction(&fixture, "source-link", "source");
    let parent = junction(&fixture, "parent-link", "destinations");
    assert!(install_fresh(&FreshInstallRequest { source_root: source, ..fixture.request() }).is_err());
    assert!(install_fresh(&FreshInstallRequest { target_root: parent.join("new"), ..fixture.request() }).is_err());
    assert!(!fixture.target.exists());
    assert!(fixture.stages().is_empty());
    PortableRelease::read(&fixture.source).unwrap().verify_program(&fixture.source).unwrap();
}

#[test]
fn fresh_install_rejects_hardlinked_program_members() {
    let fixture = Fixture::new();
    let alias = fixture.root.join("hardlink.exe");
    fs::hard_link(fixture.source.join("yichen.exe"), &alias).unwrap();
    assert!(install_fresh(&fixture.request()).is_err());
    assert_eq!(fs::read(&alias).unwrap(), b"synthetic program data; never executed");
    assert!(!fixture.target.exists());
    assert!(fixture.stages().is_empty());
}

#[test]
fn fresh_install_copy_failure_keeps_only_its_private_stage() {
    let fixture = Fixture::new();
    super::FAIL_COPY.with(|flag| flag.set(true));
    let result = install_fresh(&fixture.request());
    super::FAIL_COPY.with(|flag| flag.set(false));
    assert_eq!(result.unwrap_err(), "installer.copy_failed:injected_test_failure");
    assert!(!fixture.target.exists());
    let stages = fixture.stages();
    assert_eq!(stages.len(), 1);
    assert!(!tree::inventory(&stages[0], true).unwrap().files.is_empty());
    PortableRelease::read(&fixture.source).unwrap().verify_program(&fixture.source).unwrap();
}

#[test]
fn fresh_install_activation_collision_preserves_the_new_competing_directory_and_its_data() {
    let fixture = Fixture::new();
    let target = fixture.target.clone();
    super::BEFORE_ACTIVATION.with(|hook| *hook.borrow_mut() = Some(Box::new(move || {
        fs::create_dir(&target).unwrap();
        fs::create_dir(target.join("data")).unwrap();
        fs::write(target.join("data/owner.sqlite3"), b"competing owner").unwrap();
    })));
    let result = install_fresh(&fixture.request());
    super::BEFORE_ACTIVATION.with(|hook| { hook.borrow_mut().take(); });
    assert_eq!(result.unwrap_err(), "installer.target_exists");
    assert_eq!(fs::read(fixture.target.join("data/owner.sqlite3")).unwrap(), b"competing owner");
    assert!(!fixture.target.join("yichen.exe").exists());
    assert_eq!(fixture.stages().len(), 1);
    PortableRelease::read(&fixture.source).unwrap().verify_program(&fixture.source).unwrap();
}
