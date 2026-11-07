#![cfg(windows)]

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use yichen_maintenance::installer_upgrade::InstallerUpgradePlan;
use yichen_maintenance::manifest::{HELPER_PATH, PortableRelease, RELEASE_MANIFEST};

const A07_BUILD: &str = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";

struct Fixture {
    root: PathBuf,
    installed: PathBuf,
    candidate: PathBuf,
    controls: PathBuf,
    source_bytes: Vec<u8>,
}

impl Fixture {
    fn new(unapproved_source: bool) -> Self {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .unwrap();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = parent.join(format!(
            ".installer-preview-cli-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let installed = root.join("installed");
        let candidate = root.join("candidate");
        let controls = root.join("controls");
        fs::create_dir(&controls).unwrap();
        if unapproved_source {
            Self::package(&installed, "0.1.0", Vec::new());
        } else {
            fs::create_dir(&installed).unwrap();
            // The real sealed declaration is unchanged; preview does not claim to verify its program inventory.
            fs::copy(
                parent.join("tests/fixtures/a07").join(RELEASE_MANIFEST),
                installed.join(RELEASE_MANIFEST),
            )
            .unwrap();
        }
        let source_bytes = fs::read(installed.join(RELEASE_MANIFEST)).unwrap();
        fs::create_dir_all(installed.join("data/system")).unwrap();
        fs::write(
            installed.join("data/owner-sentinel.bin"),
            b"isolated owner sentinel",
        )
        .unwrap();
        Self::package(&candidate, "0.1.1", vec![A07_BUILD.into()]);
        Self {
            root,
            installed,
            candidate,
            controls,
            source_bytes,
        }
    }

    fn package(root: &Path, version: &str, from: Vec<String>) {
        for member in [
            "yichen.exe",
            HELPER_PATH,
            "runtime/beichen-sidecar/beichen-sidecar.exe",
            "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
            "runtime/file-worker/yichen-file-worker.exe",
            "runtime/postgresql/bin/postgres.exe",
        ] {
            let path = root.join(member);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            if member == HELPER_PATH {
                fs::copy(env!("CARGO_BIN_EXE_yichen-updater"), path).unwrap();
            } else {
                fs::write(path, b"inert fixture member; never executed").unwrap();
            }
        }
        fs::write(root.join(RELEASE_MANIFEST), serde_json::to_vec(&serde_json::json!({
            "schema_version":1, "product":"\u{6613}\u{8fb0}", "version":version, "platform":"windows-x86_64",
            "executable":"yichen.exe", "data_directory":"data", "distribution":"portable-test-candidate",
            "package_profile":"test", "model_assets":"not-staged", "temporary_auth_bypass_capable":false
        })).unwrap()).unwrap();
        PortableRelease::seal_with_compatibility(root, "2026-11-03T00:00:00Z".into(), None, from)
            .unwrap();
    }

    fn candidate(&self) -> PortableRelease {
        PortableRelease::read(&self.candidate).unwrap()
    }

    fn replace_candidate(&self, mut release: PortableRelease) {
        release.build_id = None;
        release.build_id = Some(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&release).unwrap())
        ));
        fs::write(
            self.candidate.join(RELEASE_MANIFEST),
            serde_json::to_vec_pretty(&release).unwrap(),
        )
        .unwrap();
    }

    fn preview(&self) -> Output {
        Command::new(self.candidate.join(HELPER_PATH))
            .arg("installer-preview")
            .arg("--installation-root")
            .arg(&self.installed)
            .arg("--candidate-root")
            .arg(&self.candidate)
            .arg("--backup-root")
            .arg(&self.controls)
            .arg("--receipt")
            .arg(self.controls.join("preview.json"))
            .arg("--ui-output")
            .arg(self.controls.join("preview.ini"))
            .env_remove("YICHEN_DATA_ROOT")
            .current_dir(&self.root)
            .creation_flags(0x0800_0000)
            .output()
            .unwrap()
    }

    fn assert_no_transaction(&self) {
        assert_eq!(
            fs::read(self.installed.join(RELEASE_MANIFEST)).unwrap(),
            self.source_bytes
        );
        assert_eq!(
            fs::read(self.installed.join("data/owner-sentinel.bin")).unwrap(),
            b"isolated owner sentinel"
        );
        assert!(!self.installed.join("active-release.json").exists());
        assert!(!self.installed.join("releases").exists());
        assert_eq!(
            fs::read_dir(self.installed.join("data/system"))
                .unwrap()
                .count(),
            0
        );
        let mut outputs = fs::read_dir(&self.controls)
            .unwrap()
            .map(|row| row.unwrap().file_name())
            .collect::<Vec<_>>();
        outputs.sort();
        assert!(
            outputs.is_empty()
                || outputs == ["preview.ini", "preview.json"].map(std::ffi::OsString::from)
        );
    }

    fn assert_rejected(&self, code: &str) {
        let output = self.preview();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["outcome"], "rejected");
        assert_eq!(result["error_code"], code);
        assert_eq!(result["application_started"], false);
        assert!(result["session_id"].is_null());
        assert!(result["journal_path"].is_null());
        assert_eq!(fs::read_dir(&self.controls).unwrap().count(), 0);
        self.assert_no_transaction();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .unwrap();
        assert_eq!(
            self.root.canonicalize().unwrap().parent(),
            Some(parent.as_path())
        );
        assert!(
            self.root
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".installer-preview-cli-")
        );
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn installer_preview_cli_accepts_the_real_302_source_and_strict_303_candidate_without_a_transaction()
 {
    let fixture = Fixture::new(false);
    let previous = PortableRelease::read(&fixture.installed).unwrap();
    assert_eq!(previous.build_id.as_deref(), Some(A07_BUILD));
    assert_eq!(
        previous
            .maintenance
            .as_ref()
            .unwrap()
            .persistent_owner_catalog
            .as_ref()
            .unwrap()
            .source_bindings
            .len(),
        302
    );
    assert!(
        previous.validate_update_package().is_err(),
        "old source must not become a new-package baseline"
    );
    let candidate = fixture.candidate();
    assert_eq!(
        candidate
            .maintenance
            .as_ref()
            .unwrap()
            .persistent_owner_catalog
            .as_ref()
            .unwrap()
            .source_bindings
            .len(),
        303
    );
    candidate.validate_update_package().unwrap();
    let output = fixture.preview();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let plan: InstallerUpgradePlan = serde_json::from_slice(&output.stdout).unwrap();
    assert!(plan.ready);
    assert_eq!(plan.current_build_id, A07_BUILD);
    assert_eq!(
        Some(plan.candidate_build_id.as_str()),
        candidate.build_id.as_deref()
    );
    assert_eq!(
        plan.data_root,
        fixture.installed.canonicalize().unwrap().join("data")
    );
    assert_eq!(
        serde_json::from_slice::<InstallerUpgradePlan>(
            &fs::read(fixture.controls.join("preview.json")).unwrap()
        )
        .unwrap(),
        plan
    );
    assert!(fixture.controls.join("preview.ini").is_file());
    fixture.assert_no_transaction();
}

#[test]
fn installer_preview_cli_rejects_changed_source_bytes_even_with_the_real_a07_build_id() {
    let mut fixture = Fixture::new(false);
    fixture.source_bytes.insert(0, b' ');
    fs::write(
        fixture.installed.join(RELEASE_MANIFEST),
        &fixture.source_bytes,
    )
    .unwrap();
    assert_eq!(
        PortableRelease::read(&fixture.installed)
            .unwrap()
            .build_id
            .as_deref(),
        Some(A07_BUILD)
    );
    fixture.assert_rejected("maintenance.package_support_declaration_invalid");
}

#[test]
fn installer_preview_cli_rejects_a_valid_but_unapproved_source_build() {
    let fixture = Fixture::new(true);
    let source = PortableRelease::read(&fixture.installed).unwrap();
    source.validate_update_package().unwrap();
    assert_ne!(source.build_id.as_deref(), Some(A07_BUILD));
    fixture.assert_rejected("maintenance.compatible_combination_not_approved");
}

#[test]
fn installer_preview_cli_does_not_accept_the_old_catalog_as_a_candidate() {
    let fixture = Fixture::new(false);
    let previous = PortableRelease::read(&fixture.installed).unwrap();
    let mut candidate = fixture.candidate();
    candidate
        .maintenance
        .as_mut()
        .unwrap()
        .persistent_owner_catalog = previous.maintenance.unwrap().persistent_owner_catalog;
    fixture.replace_candidate(candidate);
    fixture.assert_rejected("maintenance.package_support_declaration_invalid");
}

#[test]
fn installer_preview_cli_still_requires_the_candidate_validated_from_allowlist() {
    let fixture = Fixture::new(false);
    let mut candidate = fixture.candidate();
    candidate
        .activation
        .as_mut()
        .unwrap()
        .validated_from_build_ids = vec!["e".repeat(64)];
    fixture.replace_candidate(candidate);
    fixture.assert_rejected("maintenance.compatible_combination_not_approved");
}
