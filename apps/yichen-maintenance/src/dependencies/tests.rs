use super::*;
use serde_json::json;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

#[test]
fn installer_report_is_explicit_utf16_and_create_only() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..").canonicalize().unwrap()
        .join(".validation/r13-20261016/dependencies")
        .join(format!("installer-report-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::create_dir(&root).unwrap();
    let path = root.join("report.txt");
    let text = "\u{6838}\u{5fc3} / CORE: \u{5df2}\u{6ee1}\u{8db3}\n\u{1f4c4} Unicode report";
    write_installer_report(&path, text).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..2], &[0xff, 0xfe]);
    let words = bytes[2..].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>();
    assert_eq!(String::from_utf16(&words).unwrap(), format!("{text}\n"));
    let long = format!("{}\u{1f4c4}{}", "x".repeat(767), "y".repeat(40));
    let long_path = root.join("long-report.txt");
    write_installer_report(&long_path, &long).unwrap();
    let long_bytes = fs::read(&long_path).unwrap();
    let long_words = long_bytes[2..].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>();
    let wrapped = String::from_utf16(&long_words).unwrap();
    assert_eq!(wrapped.replace('\n', ""), long);
    assert!(wrapped.lines().all(|line| line.encode_utf16().count() <= INSTALLER_REPORT_LINE_WORDS));
    assert_eq!(write_installer_report(&path, "replacement").unwrap_err(), "maintenance.dependency_report_create_failed");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(write_installer_report(Path::new("relative-report.txt"), text).is_err());
    assert!(write_installer_report(&root.join("report.txt:stream"), text).is_err());
    let invalid = root.join("invalid.txt");
    assert!(write_installer_report(&invalid, "invalid\0text").is_err());
    assert!(!invalid.exists());
    assert!(write_installer_report(&invalid, &"x".repeat(MAX_INSTALLER_REPORT_BYTES)).is_err());
    assert!(!invalid.exists());
    fs::remove_dir_all(root).unwrap();
}

fn fixed_source_fixture() -> serde_json::Value {
    json!({
        "schema_version":1,"product":"Microsoft Edge WebView2 Runtime","version":"120.0.0.1",
        "platform":"windows-x86_64","distribution_provider":"Microsoft","distribution_mode":"fixed_version",
        "archive_file":"synthetic-test-only.cab","archive_size_bytes":999,"archive_sha256":"1".repeat(64),
        "archive_root":"Microsoft.WebView2.FixedVersionRuntime.120.0.0.1.x64/",
        "required_files":["msedgewebview2.exe","msedge.dll","icudtl.dat","resources.pak","v8_context_snapshot.bin",
            "Locales/en-US.pak","Locales/zh-CN.pak","show_third_party_software_licenses.bat"],
        "release_directory":"runtime/webview2","source_page":"https://example.invalid/synthetic-test-only",
        "distribution_documentation":"https://example.invalid/synthetic-test-only","test_fixture_only":true
    })
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_webview2(true)
    }

    fn with_webview2(bundled: bool) -> Self {
        Self::with_selection(true, bundled)
    }

    fn with_selection(fixed: bool, bundled: bool) -> Self {
        Self::with_schema_selection(fixed, bundled, 1)
    }

    fn with_schema(schema_version: u32) -> Self {
        Self::with_schema_selection(true, true, schema_version)
    }

    fn with_schema_selection(fixed: bool, bundled: bool, schema_version: u32) -> Self {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        let root = repo
            .join(".validation/r13-20261016/dependencies")
            .join(format!(
                "fixture-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root).unwrap();
        let fixture = Self { root };
        for name in [
            "yichen.exe",
            "runtime/maintenance/yichen-updater.exe",
            "runtime/file-worker/yichen-file-worker.exe",
            "runtime/beichen-sidecar/beichen-sidecar.exe",
            "runtime/beichen-sidecar/_internal/vcruntime140.dll",
            "runtime/beichen-sidecar/_internal/vcruntime140_1.dll",
            "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
        ] {
            fixture.write(name, b"synthetic executable or DLL - never executed");
        }
        let postgres: serde_json::Value = serde_json::from_slice(
            &fs::read(repo.join("third_party/postgresql/windows-x86_64.json")).unwrap(),
        )
        .unwrap();
        for path in postgres["required_files"].as_array().unwrap() {
            fixture.write(
                &format!("runtime/postgresql/{}", path.as_str().unwrap()),
                b"synthetic PostgreSQL file - never executed",
            );
        }
        let pin = fixed_source_fixture();
        fixture.write(
            "fixture-fixed-source.json",
            &serde_json::to_vec(&pin).unwrap(),
        );
        let policy = if fixed {
            json!({"schema_version":1,"platform":"windows-x86_64",
                "distribution_mode":"fixed_version","required_version":pin["version"],
                "channel":"stable","acceptance":"runtime_validation_pending"})
        } else {
            json!({"schema_version":1,"platform":"windows-x86_64",
                "distribution_mode":"system_registered","required_version":"157.0.4341.24",
                "channel":"beta","acceptance":"local_validation_only"})
        };
        fixture.write(
            "fixture-webview2-selection-source.json",
            &serde_json::to_vec(&policy).unwrap(),
        );
        let selection_source = fixture.root.join("fixture-webview2-selection-source.json");
        // Small isolated chart inputs prove the real generator/inspector contract, never execution.
        let mut chart_node: serde_json::Value = serde_json::from_slice(
            &fs::read(repo.join("third_party/node/windows-x86_64.json")).unwrap(),
        )
        .unwrap();
        chart_node["test_fixture_only"] = json!(true);
        let mut chart_files = Vec::new();
        for entry in chart_node["files"].as_array_mut().unwrap() {
            let name = entry["path"].as_str().unwrap().to_owned();
            let raw = format!("synthetic chart Node.js {name} - never executed").into_bytes();
            let digest = format!("{:x}", Sha256::digest(&raw));
            fixture.write(&format!("runtime/data-chart/node/{name}"), &raw);
            entry["size_bytes"] = json!(raw.len());
            entry["sha256"] = json!(digest);
            chart_files
                .push(json!({"path":format!("node/{name}"),"length":raw.len(),"sha256":digest}));
        }
        fixture.write(
            "fixture-chart-node-source.json",
            &serde_json::to_vec(&chart_node).unwrap(),
        );
        for (name, raw) in [
            (
                "yichen-data-chart-renderer.exe",
                b"synthetic first-party chart helper - never executed".to_vec(),
            ),
            (
                "runtime-selection.json",
                fs::read(&selection_source).unwrap(),
            ),
        ] {
            fixture.write(&format!("runtime/data-chart/{name}"), &raw);
            chart_files.push(json!({"path":name,"length":raw.len(),"sha256":format!("{:x}", Sha256::digest(&raw))}));
        }
        fixture.write(
            "runtime/data-chart-runtime-manifest.json",
            &serde_json::to_vec(&json!({
                "schema_version":1,"runtime_id":"data-chart","platform":"windows-x86_64",
                "node_version":chart_node["version"],"source_pin":"dependency-sources/node-windows-x86_64.json",
                "shared_webview2_selection":WEBVIEW2_SELECTION,"runtime_acceptance":"not_yet_verified",
                "file_count":chart_files.len(),
                "total_bytes":chart_files.iter().map(|file| file["length"].as_u64().unwrap()).sum::<u64>(),
                "files":chart_files
            }))
            .unwrap(),
        );
        if bundled {
            let raw = b"synthetic Fixed WebView2 file - never executed";
            let files = pin["required_files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|path| {
                    let path = path.as_str().unwrap();
                    fixture.write(&format!("runtime/webview2/{path}"), raw);
                    json!({"path":path,"length":raw.len(),"sha256":format!("{:x}", Sha256::digest(raw))})
                })
                .collect::<Vec<_>>();
            // This fixture proves sealed-file inspection, not CAB/signature/runtime acceptance.
            fixture.write(
                WEBVIEW2_MANIFEST,
                &serde_json::to_vec(&json!({
                    "schema_version":1,"runtime_id":"webview2","runtime_version":pin["version"],
                    "platform":"windows-x86_64","distribution_mode":"fixed_version",
                    "source_pin":"dependency-sources/webview2-windows-x86_64.json",
                    "archive_file":pin["archive_file"],"archive_size_bytes":pin["archive_size_bytes"],
                    "archive_sha256":pin["archive_sha256"],"runtime_acceptance":"not_yet_verified",
                    "file_count":files.len(),"total_bytes":files.len() * raw.len(),"files":files
                }))
                .unwrap(),
            );
        }
        let output = Command::new(
            std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into()),
        )
        .arg("-B")
        .arg("-c")
        .arg(concat!(
            "import importlib.util, sys, hashlib, json\nfrom pathlib import Path\n",
            "spec = importlib.util.spec_from_file_location('fixture_catalog', sys.argv[1])\n",
            "module = importlib.util.module_from_spec(spec)\nspec.loader.exec_module(module)\n",
            "module.WEBVIEW2_SELECTION_REPOSITORY = Path(sys.argv[3])\n",
            "module.WEBVIEW2_SOURCE_REPOSITORY = Path(sys.argv[4])\n",
            "module.DATA_CHART_NODE_SOURCE_REPOSITORY = Path(sys.argv[5])\n",
            "root = Path(sys.argv[2])\n",
            "def put(name, raw):\n",
            "    path = root / name\n    path.parent.mkdir(parents=True, exist_ok=True)\n",
            "    path.write_bytes(raw)\n    return path\n",
            "digest = lambda raw: hashlib.sha256(raw).hexdigest()\n",
            "payload = {name: f'Synthetic media fixture - never execute {name}\\n'.encode() for name in module.MEDIA_FILES}\n",
            "media = {'schema_version': 1, 'test_fixture_only': True,\n",
            "    'files': {name: digest(raw) for name, raw in payload.items()},\n",
            "    'tools': {key: {'path': name, 'sha256': digest(payload[name]), 'version': 'synthetic fixture - never run'}\n",
            "        for key, name in (('ffmpeg', 'ffmpeg.exe'), ('ffprobe', 'ffprobe.exe'), ('yt_dlp', 'yt-dlp.exe'))},\n",
            "    'sources': [{'Name': name, 'Hash': '1' * 64, 'Url': f'https://github.com/example/media-fixture/{name}'}\n",
            "        for name in ('ffmpeg.zip', 'yt-dlp.exe')], 'redistribution_review': module.MEDIA_REVIEW}\n",
            "media_raw = (json.dumps(media, sort_keys=True, indent=2) + '\\n').encode()\n",
            "module.MEDIA_MANIFEST_REPOSITORY = put('fixture-media-source.json', media_raw)\n",
            "for name, raw in payload.items():\n    put(f'{module.MEDIA}/{name}', raw)\n",
            "put(module.MEDIA_MANIFEST, media_raw)\n",
            "records = [{'path': name, 'length': len(raw), 'sha256': digest(raw)}\n",
            "    for name, raw in {**payload, 'manifest.json': media_raw}.items()]\n",
            "receipt = {'schema_version': 1, 'runtime_id': 'media', 'platform': 'windows-x86_64',\n",
            "    'package_profile': 'test', 'distribution_scope': 'internal_testing_only',\n",
            "    'source_manifest': module.MEDIA_MANIFEST, 'redistribution_review': module.MEDIA_REVIEW,\n",
            "    'runtime_acceptance': 'not_yet_verified', 'file_count': len(records),\n",
            "    'total_bytes': sum(row['length'] for row in records), 'files': records}\n",
            "put(module.MEDIA_RECEIPT, json.dumps(receipt).encode())\n",
            "module.generate(Path(sys.argv[2]), schema_version=int(sys.argv[6]))\n"
        ))
        .arg(repo.join("tools/release/generate-dependency-catalog.py"))
        .arg(&fixture.root)
        .arg(selection_source)
        .arg(fixture.root.join("fixture-fixed-source.json"))
        .arg(fixture.root.join("fixture-chart-node-source.json"))
        .arg(schema_version.to_string())
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fixture.write("yichen-release-manifest.json", &serde_json::to_vec(&json!({
            "schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.0","platform":"windows-x86_64",
            "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate"
        })).unwrap());
        fixture.seal();
        fixture
    }

    fn write(&self, relative: &str, raw: &[u8]) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, raw).unwrap();
    }

    fn provide_ocr(&self) {
        self.write("runtime/ocr-runtime/python-runtime/paddle/__init__.py",
            b"synthetic required PP-OCR module - never imported");
        self.seal();
    }

    fn seal(&self) {
        PortableRelease::seal(&self.root, "2026-10-16T00:00:00Z".into(), None).unwrap();
    }

    fn catalog(&self) -> DependencyCatalog {
        serde_json::from_slice(&fs::read(self.root.join(DEPENDENCY_CATALOG)).unwrap()).unwrap()
    }

    fn change_catalog(&self, change: impl FnOnce(&mut DependencyCatalog)) {
        let mut catalog = self.catalog();
        change(&mut catalog);
        self.write(DEPENDENCY_CATALOG, &serde_json::to_vec(&catalog).unwrap());
        self.seal();
    }

    fn inspect(&self, profile: DependencyProfile) -> DependencyReport {
        inspect_with_system(
            &self.root,
            profile,
            &system::SystemObservation {
                webview2_version: Some("150.0.1.2".into()),
                vc_version: None,
            },
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Every fixture root was freshly created below this test's owned path.
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn row<'a>(report: &'a DependencyReport, id: &str) -> &'a ArtifactStatus {
    report.artifacts.iter().find(|row| row.id == id).unwrap()
}

#[test]
fn real_generator_seal_probe_missing_optional_does_not_block_core() {
    let fixture = Fixture::new();
    let report = fixture.inspect(DependencyProfile::Cpu);
    assert!(report.core_ready);
    assert_eq!(
        row(&report, "data-chart-runtime").state,
        DependencyState::Satisfied
    );
    assert!(
        !report.selected_profile_ready && !report.offline_core_closure && !report.inference_tested
    );
    assert_eq!(
        row(&report, "sovits-runtime-cpu").state,
        DependencyState::Missing
    );
    assert_eq!(
        row(&report, "sovits-weights").state,
        DependencyState::Missing
    );
    assert_eq!(row(&report, "ocr-runtime").state, DependencyState::Missing);
    assert!(!row(&report, "nvidia-driver").selected);
    assert!(report.blockers.is_empty());
    assert!(report.render_text().contains("CPU does not require CUDA"));
    assert!(report.render_text().contains("No download, installation"));
    assert!(
        report
            .render_text()
            .contains("\u{6838}\u{5fc3}\u{72b6}\u{6001}")
    );
    assert!(report.render_text().contains("\u{7f3a}\u{5931} / missing"));
    assert!(
        report
            .render_text()
            .contains("maintenance.dependencies.files_missing")
    );
    assert!(
        report
            .render_text()
            .contains("\u{5b98}\u{65b9}\u{6765}\u{6e90}\u{ff0f}\u{6559}\u{7a0b}")
    );
    assert!(
        !report
            .render_text()
            .contains(&fixture.root.to_string_lossy().to_string())
    );
}

#[test]
fn core_only_does_not_claim_unselected_models_installed_or_require_gpu() {
    let fixture = Fixture::new();
    let report = fixture.inspect(DependencyProfile::CoreOnly);
    assert!(report.core_ready && report.selected_profile_ready);
    assert!(
        report
            .artifacts
            .iter()
            .filter(|row| !row.required_for_core)
            .all(|row| row.state == DependencyState::NotSelected)
    );
    assert!(
        !report.automatic_download && !report.automatic_install && !report.offline_import_supported
    );
}

#[test]
fn gpu_selection_keeps_unvalidated_environment_unknown_not_installed() {
    let fixture = Fixture::new();
    for profile in [DependencyProfile::GpuFp32, DependencyProfile::GpuFp16] {
        let report = fixture.inspect(profile);
        assert!(report.core_ready && !report.selected_profile_ready);
        assert_eq!(
            row(&report, "sovits-runtime-gpu").state,
            DependencyState::UserActionRequired
        );
        assert_eq!(
            row(&report, "nvidia-driver").state,
            DependencyState::UserActionRequired
        );
    }
}

#[test]
fn settings_all_scope_checks_cpu_and_gpu_without_repeating_shared_files() {
    let fixture = Fixture::new();
    let report = inspect_scope(&fixture.root, DependencyProfile::Cpu, &system::SystemObservation::default(), true).unwrap();
    assert!(report.artifacts.iter().all(|row| row.selected));
    assert_ne!(row(&report, "sovits-runtime-cpu").state, DependencyState::NotSelected);
    assert_ne!(row(&report, "sovits-runtime-gpu").state, DependencyState::NotSelected);
    let release = PortableRelease::read(&fixture.root).unwrap();
    assert!(report.files_hashed <= release.program_files.len() as u64);
    assert!(!report.automatic_install && !report.automatic_download);
}

#[test]
fn bundled_fixed_runtime_needs_no_system_registration_but_is_not_runtime_acceptance() {
    let fixture = Fixture::new();
    let report = inspect_with_system(
        &fixture.root,
        DependencyProfile::CoreOnly,
        &system::SystemObservation::default(),
    )
    .unwrap();
    assert!(report.core_ready);
    assert!(report.blockers.is_empty());
    assert_eq!(
        row(&report, "webview2-runtime").state,
        DependencyState::Satisfied
    );
    assert!(row(&report, "webview2-runtime").observed_version.is_none());
    assert!(!report.offline_core_closure);
    assert_eq!(
        report.offline_core_gaps,
        vec![
            "webview2_fixed_runtime_execution_not_validated",
            "clean_windows_loader_closure_not_tested",
        ]
    );
}

#[test]
fn system_registered_target_requires_the_exact_sdk_available_version_without_claiming_bundled_closure()
 {
    let fixture = Fixture::with_selection(false, false);
    assert!(!fixture.root.join(WEBVIEW2_PREFIX).exists());
    for (version, state) in [
        (Some("157.0.4341.24"), DependencyState::Satisfied),
        (Some("120.0.0.1"), DependencyState::Incompatible),
        (Some("158.0.0.1"), DependencyState::Incompatible),
        (None, DependencyState::Missing),
    ] {
        let report = inspect_with_system(
            &fixture.root,
            DependencyProfile::CoreOnly,
            &system::SystemObservation {
                webview2_version: version.map(str::to_owned),
                vc_version: None,
            },
        )
        .unwrap();
        assert_eq!(row(&report, "webview2-runtime").state, state);
        assert_eq!(report.core_ready, state == DependencyState::Satisfied);
        assert!(!report.offline_core_closure);
        assert!(
            report
                .offline_core_gaps
                .contains(&"webview2_system_registered_runtime_not_bundled".into())
        );
        assert!(report.render_text().contains("not a bundled Fixed Runtime"));
    }
}

#[test]
fn system_registered_probe_is_numeric_versioned_and_bound_to_the_sealed_selection_policy() {
    let fixture = Fixture::with_selection(false, false);
    for version in ["unversioned", "157.0.4341", "0.0.0.0", "157.0.4341.16 beta"] {
        let mut catalog = fixture.catalog();
        let artifact = catalog
            .artifacts
            .iter_mut()
            .find(|row| row.id == "webview2-runtime")
            .unwrap();
        artifact.version = Some(version.into());
        artifact.probe = DependencyProbe::Webview2SystemRegistered {
            required_version: version.into(),
        };
        assert!(catalog.validate().is_err());
    }
    fixture.change_catalog(|catalog| {
        let artifact = catalog
            .artifacts
            .iter_mut()
            .find(|row| row.id == "webview2-runtime")
            .unwrap();
        artifact.version = Some("158.0.0.1".into());
        artifact.probe = DependencyProbe::Webview2SystemRegistered {
            required_version: "158.0.0.1".into(),
        };
    });
    assert!(
        inspect_with_system(
            &fixture.root,
            DependencyProfile::CoreOnly,
            &system::SystemObservation::default()
        )
        .unwrap_err()
        .contains("webview2_selection_binding_invalid")
    );
}

#[test]
fn system_registration_cannot_substitute_for_missing_bundled_fixed_runtime() {
    let fixture = Fixture::with_webview2(false);
    let report = fixture.inspect(DependencyProfile::CoreOnly);
    assert!(!report.core_ready);
    assert_eq!(
        report.blockers,
        vec!["webview2-runtime", "data-chart-runtime"]
    );
    assert_eq!(
        row(&report, "data-chart-runtime").state,
        DependencyState::Incompatible
    );
    assert_eq!(
        row(&report, "data-chart-runtime").reason_code,
        "maintenance.dependencies.required_artifact_unavailable"
    );
    assert_eq!(
        row(&report, "webview2-runtime").state,
        DependencyState::Missing
    );
    assert_eq!(
        row(&report, "webview2-runtime").reason_code,
        "maintenance.dependencies.webview2_fixed_runtime_not_bundled"
    );
    assert!(
        report
            .offline_core_gaps
            .contains(&"webview2_offline_runtime_not_bundled_or_validated".into())
    );
}

#[test]
fn legacy_registry_probe_is_readable_but_never_proves_a_bundled_runtime() {
    let fixture = Fixture::new();
    fixture.change_catalog(|catalog| {
        catalog
            .artifacts
            .iter_mut()
            .find(|row| row.id == "webview2-runtime")
            .unwrap()
            .probe = DependencyProbe::Webview2Registry;
    });
    let report = fixture.inspect(DependencyProfile::CoreOnly);
    assert!(!report.core_ready);
    assert_eq!(
        row(&report, "webview2-runtime").state,
        DependencyState::Missing
    );
    assert_eq!(
        row(&report, "webview2-runtime").observed_version.as_deref(),
        Some("150.0.1.2")
    );
}

#[test]
fn fixed_runtime_locks_must_match_the_complete_sealed_prefix() {
    let fixture = Fixture::new();
    fixture.write(
        "runtime/webview2/unlisted.dll",
        b"unexpected sealed runtime file",
    );
    fixture.seal();
    assert_eq!(
        row(
            &fixture.inspect(DependencyProfile::CoreOnly),
            "webview2-runtime"
        )
        .state,
        DependencyState::IntegrityError
    );

    let fixture = Fixture::new();
    fixture.change_catalog(|catalog| {
        let artifact = catalog
            .artifacts
            .iter_mut()
            .find(|row| row.id == "webview2-runtime")
            .unwrap();
        let DependencyProbe::LockedFiles { files, .. } = &mut artifact.probe else {
            panic!()
        };
        files
            .iter_mut()
            .find(|file| file.path == "runtime/webview2/msedgewebview2.exe")
            .unwrap()
            .sha256 = "0".repeat(64);
    });
    assert_eq!(
        row(
            &fixture.inspect(DependencyProfile::CoreOnly),
            "webview2-runtime"
        )
        .state,
        DependencyState::IntegrityError
    );

    let fixture = Fixture::new();
    fs::remove_file(fixture.root.join("runtime/webview2/msedgewebview2.exe")).unwrap();
    assert_eq!(
        row(
            &fixture.inspect(DependencyProfile::CoreOnly),
            "webview2-runtime"
        )
        .state,
        DependencyState::Missing
    );
}

#[test]
fn core_integrity_error_stops_readiness_and_unsealed_or_modified_catalog_fails_closed() {
    let fixture = Fixture::new();
    fixture.write("yichen.exe", b"changed");
    assert_eq!(
        row(
            &fixture.inspect(DependencyProfile::CoreOnly),
            "desktop-runtime"
        )
        .state,
        DependencyState::IntegrityError
    );
    fixture.write(DEPENDENCY_CATALOG, b"{}");
    assert!(
        inspect_with_system(
            &fixture.root,
            DependencyProfile::CoreOnly,
            &system::SystemObservation::default()
        )
        .unwrap_err()
        .contains("catalog_integrity_failed")
    );
}

#[test]
fn chart_node_helper_license_and_selection_are_required_core_files() {
    for relative in [
        "runtime/data-chart/node/node.exe",
        "runtime/data-chart/node/LICENSE",
        "runtime/data-chart/yichen-data-chart-renderer.exe",
        "runtime/data-chart/runtime-selection.json",
    ] {
        let fixture = Fixture::new();
        fs::remove_file(fixture.root.join(relative)).unwrap();
        let report = fixture.inspect(DependencyProfile::CoreOnly);
        assert!(!report.core_ready, "{relative}");
        assert_eq!(
            row(&report, "data-chart-runtime").state,
            DependencyState::Missing
        );
    }
    let fixture = Fixture::new();
    fs::remove_file(
        fixture
            .root
            .join("runtime/data-chart-runtime-manifest.json"),
    )
    .unwrap();
    assert!(
        inspect_with_system(
            &fixture.root,
            DependencyProfile::CoreOnly,
            &system::SystemObservation::default()
        )
        .unwrap_err()
        .contains("source_binding_invalid")
    );
}

#[test]
fn schema_downgrade_core_reclassification_and_arbitrary_command_probe_are_rejected() {
    let fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    catalog.schema_version = 999;
    assert!(catalog.validate().is_err());
    let mut catalog = fixture.catalog();
    catalog.artifacts[0].kind = ArtifactKind::OptionalRuntime;
    assert!(catalog.validate().is_err());
    let mut catalog = fixture.catalog();
    catalog.artifacts[0].id = "unapproved-new-runtime".into();
    assert!(catalog.validate().is_err());
    let mut raw = serde_json::to_value(fixture.catalog()).unwrap();
    raw["artifacts"][0]["probe"] = json!({"kind":"shell","command":"whoami"});
    assert!(serde_json::from_value::<DependencyCatalog>(raw).is_err());
    let mut catalog = fixture.catalog();
    catalog.artifacts[0].probe = DependencyProbe::ReleaseFiles {
        paths: vec!["../private".into()],
    };
    assert!(catalog.validate().is_err());
}

#[test]
fn unknown_lock_does_not_equal_installed_and_blocked_license_is_visible() {
    let fixture = Fixture::new();
    fixture.write("runtime/synthetic-environment.bin", b"fixture environment");
    fixture.change_catalog(|catalog| {
        let artifact = catalog
            .artifacts
            .iter_mut()
            .find(|row| row.id == "sovits-runtime-cpu")
            .unwrap();
        artifact.probe = DependencyProbe::LockedFiles {
            files: vec![],
            required_paths: vec!["runtime/synthetic-environment.bin".into()],
        };
    });
    assert_eq!(
        row(
            &fixture.inspect(DependencyProfile::Cpu),
            "sovits-runtime-cpu"
        )
        .state,
        DependencyState::Unknown
    );
    fixture.change_catalog(|catalog| {
        let artifact = catalog
            .artifacts
            .iter_mut()
            .find(|row| row.id == "sovits-runtime-cpu")
            .unwrap();
        artifact.probe = DependencyProbe::LockedFiles {
            files: vec![FileLock {
                path: "runtime/synthetic-environment.bin".into(),
                size_bytes: 19,
                sha256: format!("{:x}", Sha256::digest(b"fixture environment")),
            }],
            required_paths: vec![],
        };
        artifact.redistribution = "blocked".into();
    });
    let report = fixture.inspect(DependencyProfile::Cpu);
    assert!(report.core_ready);
    assert_eq!(
        row(&report, "sovits-runtime-cpu").state,
        DependencyState::LicenseNotAdmitted
    );
}

#[test]
fn optional_locked_probe_cannot_read_data_or_outside_resource_root() {
    let fixture = Fixture::new();
    fixture.change_catalog(|catalog| {
        let artifact = catalog
            .artifacts
            .iter_mut()
            .find(|row| row.id == "sovits-runtime-cpu")
            .unwrap();
        artifact.probe = DependencyProbe::LockedFiles {
            files: vec![FileLock {
                path: "data/private".into(),
                size_bytes: 0,
                sha256: format!("{:x}", Sha256::digest(b"")),
            }],
            required_paths: vec![],
        };
    });
    assert!(
        inspect_with_system(
            &fixture.root,
            DependencyProfile::Cpu,
            &system::SystemObservation::default()
        )
        .is_err()
    );
}

#[test]
fn v1_keeps_legacy_catalog_report_fields_and_ocr_selection() {
    let fixture = Fixture::new();
    let raw = serde_json::to_value(fixture.catalog()).unwrap();
    assert_eq!(raw["schema_version"], 1);
    assert!(raw["artifacts"].as_array().unwrap().iter().all(|row| {
        row.as_object().unwrap().len() == 14 && row.get("startup_required").is_none()
    }));
    let report = fixture.inspect(DependencyProfile::CoreOnly);
    assert_eq!(report.schema_version, 1);
    assert!(report.core_ready && report.selected_profile_ready);
    assert_eq!(row(&report, "ocr-runtime").state, DependencyState::NotSelected);
    assert!(!row(&report, "ocr-runtime").required_for_core);
    let value = serde_json::to_value(&report).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 15);
    assert!(value["artifacts"].as_array().unwrap().iter().all(|row| {
        row.as_object().unwrap().len() == 15 && row.get("startup_required").is_none()
    }));
    assert!(!report.render_text().contains("release packaging policy"));
    assert!(report.render_text().contains("[\u{53ef}\u{9009} / OPTIONAL] ocr-runtime"));
}

#[test]
fn v2_real_generator_core_only_requires_ocr_but_not_bundled_models() {
    let fixture = Fixture::with_schema(2);
    let report = fixture.inspect(DependencyProfile::CoreOnly);
    assert_eq!(report.schema_version, 2);
    assert!(!report.core_ready && !report.selected_profile_ready);
    assert_eq!(report.blockers, vec!["ocr-runtime"]);
    let ocr = row(&report, "ocr-runtime");
    assert_eq!(ocr.kind, ArtifactKind::OptionalRuntime);
    assert_eq!(ocr.startup_required, Some(true));
    assert!(ocr.required_for_core && ocr.selected);
    assert_eq!(ocr.packaging_preference, "must_bundle");
    assert_eq!(ocr.state, DependencyState::Missing);
    for id in ["speech-tts", "speech-stt", "sovits-weights"] {
        let model = row(&report, id);
        assert_eq!(model.kind, ArtifactKind::ModelWeights);
        assert_eq!(model.startup_required, Some(false));
        assert_eq!(model.packaging_preference, "must_bundle");
        assert!(!model.required_for_core && !model.selected);
        assert_eq!(model.state, DependencyState::NotSelected);
    }
    let value = serde_json::to_value(&report).unwrap();
    assert!(value["artifacts"].as_array().unwrap().iter()
        .all(|row| row["startup_required"].is_boolean()));
    let text = report.render_text();
    assert!(text.contains("STARTUP REQUIRED] ocr-runtime"));
    assert!(text.contains("BUNDLED POLICY] speech-runtime"));
    assert!(text.contains("MODEL] speech-stt"));
    assert!(text.contains("Policy is not proof of current presence"));
    fixture.provide_ocr();
    let ready = fixture.inspect(DependencyProfile::CoreOnly);
    assert!(ready.core_ready && ready.selected_profile_ready);
    assert!(ready.blockers.is_empty());
    assert_eq!(row(&ready, "ocr-runtime").state, DependencyState::Satisfied);
    assert!(!ready.inference_tested && !ready.offline_core_closure);
}

#[test]
fn v2_gpu_and_driver_policy_never_claim_an_installed_or_validated_environment() {
    let fixture = Fixture::with_schema(2);
    fixture.provide_ocr();
    for profile in [DependencyProfile::GpuFp32, DependencyProfile::GpuFp16] {
        let report = fixture.inspect(profile);
        assert!(report.core_ready && !report.selected_profile_ready);
        assert!(!report.automatic_download && !report.automatic_install
            && !report.offline_import_supported && !report.inference_tested);
        let gpu = row(&report, "sovits-runtime-gpu");
        assert_eq!(gpu.state, DependencyState::UserActionRequired);
        assert_eq!(gpu.packaging_preference, "optional_external");
        assert_eq!(gpu.startup_required, Some(false));
        assert!(gpu.declared_version.is_none() && gpu.compressed_size_bytes.is_none()
            && gpu.installed_size_bytes.is_none());
        let driver = row(&report, "nvidia-driver");
        assert_eq!(driver.kind, ArtifactKind::DriverGuidance);
        assert_eq!(driver.packaging_preference, "guidance_only");
        assert_eq!(driver.state, DependencyState::UserActionRequired);
        assert_eq!(driver.startup_required, Some(false));
    }
}

#[test]
fn v2_metadata_and_gpu_claims_fail_closed_without_weakening_v1_or_unknown_fields() {
    let fixture = Fixture::with_schema(2);
    let raw = serde_json::to_value(fixture.catalog()).unwrap();
    let index = |id: &str| raw["artifacts"].as_array().unwrap().iter()
        .position(|row| row["id"] == id).unwrap();
    let ocr = index("ocr-runtime");
    let model = index("speech-stt");
    let gpu = index("sovits-runtime-gpu");
    let driver = index("nvidia-driver");
    let rejected = |value| serde_json::from_value::<DependencyCatalog>(value)
        .map_or(true, |catalog| catalog.validate().is_err());
    for value in [json!(null), json!("true"), json!(1), json!(false)] {
        let mut invalid = raw.clone();
        invalid["artifacts"][ocr]["startup_required"] = value;
        assert!(rejected(invalid));
    }
    let mut invalid = raw.clone();
    invalid["artifacts"][ocr].as_object_mut().unwrap().remove("startup_required");
    assert!(rejected(invalid));
    let mut invalid = raw.clone();
    invalid["artifacts"][model]["startup_required"] = json!(true);
    assert!(rejected(invalid));
    let mut invalid = raw.clone();
    invalid["artifacts"][ocr]["packaging_preference"] = json!("optional_external");
    assert!(rejected(invalid));
    let mut invalid = raw.clone();
    invalid["artifacts"][driver]["kind"] = json!("optional_runtime");
    assert!(rejected(invalid));
    let mut invalid = raw.clone();
    invalid["artifacts"][gpu]["version"] = json!("2.10.0+cu128");
    assert!(rejected(invalid));
    let mut invalid = raw.clone();
    invalid["artifacts"][gpu]["probe"] = json!({"kind":"locked_files","files":[],"required_paths":[]});
    assert!(rejected(invalid));
    let mut invalid = raw.clone();
    invalid["artifacts"][model]["probe"]["files"][0]["path"] = json!("../private");
    assert!(rejected(invalid));
    let mut invalid = raw.clone();
    invalid["artifacts"][model]["probe"]["files"][0]["sha256"] = json!("invalid");
    assert!(rejected(invalid));
    for at_artifact in [false, true] {
        let mut invalid = raw.clone();
        if at_artifact { invalid["artifacts"][ocr]["download_command"] = json!("whoami"); }
        else { invalid["download_command"] = json!("whoami"); }
        assert!(rejected(invalid));
    }
    let mut invalid = raw.clone();
    invalid["schema_version"] = json!(3);
    assert!(rejected(invalid));
    let v1 = Fixture::new();
    for value in [json!(true), json!(false), json!(null)] {
        let mut invalid = serde_json::to_value(v1.catalog()).unwrap();
        invalid["artifacts"][0]["startup_required"] = value;
        assert!(rejected(invalid));
    }
}

#[test]
fn v2_required_ocr_still_honors_original_hash_and_license_checks() {
    let fixture = Fixture::with_schema(2);
    fixture.provide_ocr();
    fixture.write("runtime/ocr-runtime/python-runtime/paddle/__init__.py", b"tampered");
    let report = fixture.inspect(DependencyProfile::CoreOnly);
    assert!(!report.core_ready);
    assert_eq!(row(&report, "ocr-runtime").state, DependencyState::IntegrityError);
    let fixture = Fixture::with_schema(2);
    fixture.provide_ocr();
    fixture.change_catalog(|catalog| {
        catalog.artifacts.iter_mut().find(|row| row.id == "ocr-runtime").unwrap()
            .redistribution = "blocked".into();
    });
    let report = fixture.inspect(DependencyProfile::CoreOnly);
    assert!(!report.core_ready);
    assert_eq!(report.blockers, vec!["ocr-runtime"]);
    assert_eq!(row(&report, "ocr-runtime").state, DependencyState::LicenseNotAdmitted);
}
