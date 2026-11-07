use super::*;
use serde_json::json;
use std::cell::Cell;

fn receipt(version: &str) -> (PortableRelease, Vec<u8>) {
    let files = ["msedgewebview2.exe", "msedge.dll", "Locales/en-US.pak"]
        .iter()
        .enumerate()
        .map(|(index, path)| json!({"path":path,"length":index + 1,"sha256":"1".repeat(64)}))
        .collect::<Vec<_>>();
    let mut release: PortableRelease = serde_json::from_value(json!({
        "schema_version":1,"product":"YiChen","version":"0.1.0","platform":"windows-x86_64",
        "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate"
    }))
    .unwrap();
    release.program_files = files
        .iter()
        .map(|file| crate::manifest::ReleaseFile {
            path: format!("{RUNTIME}/{}", file["path"].as_str().unwrap()),
            size_bytes: file["length"].as_u64().unwrap(),
            sha256: file["sha256"].as_str().unwrap().into(),
        })
        .collect();
    let raw = serde_json::to_vec(&json!({
        "schema_version":1,"runtime_id":"webview2","runtime_version":version,"platform":"windows-x86_64",
        "distribution_mode":"fixed_version","file_count":3,"total_bytes":6,"files":files
    })).unwrap();
    (release, raw)
}

#[test]
fn webview2_acl_receipt_is_version_agnostic_at_or_above_120_but_binds_the_complete_sealed_prefix() {
    for version in ["120.0.0.1", "140.0.0.1", "200.0.0.1"] {
        let (release, raw) = receipt(version);
        let plan = receipt_plan(&release, &raw).unwrap().unwrap();
        assert_eq!(plan.version, parse_version(version).unwrap());
        assert_eq!(plan.files.len(), 3);
    }
    let (release, raw) = receipt("119.0.0.1");
    assert!(receipt_plan(&release, &raw).unwrap().is_none());
    for version in ["120", "120.0.0", "120.0.0.1 extra", "120.-1.0.1"] {
        let (release, raw) = receipt(version);
        assert!(receipt_plan(&release, &raw).is_err());
    }
    let (mut release, raw) = receipt("120.0.0.1");
    release.program_files[0].sha256 = "2".repeat(64);
    assert!(receipt_plan(&release, &raw).is_err());
    let (mut release, raw) = receipt("120.0.0.1");
    release.program_files.push(crate::manifest::ReleaseFile {
        path: format!("{RUNTIME}/unlisted.dll"),
        size_bytes: 1,
        sha256: "1".repeat(64),
    });
    assert!(receipt_plan(&release, &raw).is_err());
}

#[test]
fn webview2_acl_windows11_is_a_noop_before_receipt_reads_or_acl_preparation() {
    for mode in ["fixed_version", "bundled_preview"] {
        configure_when_selected::<()>(
            mode,
            || Ok(false),
            || panic!("Windows 11 must not load an ACL plan"),
            |_| panic!("Windows 11 must not prepare ACL mutation"),
            |_| panic!("Windows 11 must not apply ACL mutation"),
        )
        .unwrap();
    }
}

#[test]
fn webview2_acl_preview_uses_the_same_sealed_inventory_and_windows10_only_grant() {
    let (mut release, raw) = receipt("157.0.4341.24");
    let mut preview: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    preview["distribution_mode"] = json!("bundled_preview");
    let raw = serde_json::to_vec(&preview).unwrap();
    let writes = Cell::new(0);
    configure_when_selected(
        "bundled_preview",
        || Ok(true),
        || receipt_plan(&release, &raw),
        |plan| {
            assert_eq!(plan.files.len(), 3);
            Ok(())
        },
        |_| {
            writes.set(writes.get() + 1);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(writes.get(), 1);
    release.program_files[0].sha256 = "2".repeat(64);
    assert!(receipt_plan(&release, &raw).is_err());
    preview["distribution_mode"] = json!("system_registered");
    assert!(receipt_plan(&release, &serde_json::to_vec(&preview).unwrap()).is_err());
}

#[test]
fn webview2_acl_system_selection_never_queries_os_or_prepares_fixed_runtime_permissions() {
    configure_when_selected::<()>(
        "system_registered",
        || panic!("system mode must not enter the Fixed Runtime OS/ACL branch"),
        || panic!("system mode must not load a Fixed Runtime receipt"),
        |_| panic!("system mode must not prepare ACL mutation"),
        |_| panic!("system mode must not apply ACL mutation"),
    )
    .unwrap();
    let (release, raw) = receipt("120.0.0.1");
    assert!(bind_selected_version(receipt_plan(&release, &raw).unwrap(), "157.0.4341.16").is_err());
    assert!(bind_selected_version(receipt_plan(&release, &raw).unwrap(), "120.0.0.1").is_ok());
}

#[test]
fn webview2_acl_preflight_failure_and_apply_failure_never_reach_mock_activation() {
    let writes = Cell::new(0);
    let activated = Cell::new(false);
    let (release, raw) = receipt("120.0.0.1");
    let result = configure_when_needed::<()>(
        true,
        || receipt_plan(&release, &raw),
        |_| Err("injected_full_preflight_failure".into()),
        |_| {
            writes.set(writes.get() + 1);
            Ok(())
        },
    );
    if result.is_ok() {
        activated.set(true);
    }
    assert_eq!(result.unwrap_err(), "injected_full_preflight_failure");
    assert_eq!(writes.get(), 0);
    assert!(!activated.get());
    let result = configure_when_needed(
        true,
        || receipt_plan(&release, &raw),
        |_| Ok(()),
        |_| Err("injected_exact_runtime_apply_failure".into()),
    );
    if result.is_ok() {
        activated.set(true);
    }
    assert_eq!(result.unwrap_err(), "injected_exact_runtime_apply_failure");
    assert!(!activated.get());
}

#[test]
fn webview2_acl_older_runtime_and_preflight_receipt_failure_do_not_write() {
    let (release, raw) = receipt("119.0.0.1");
    configure_when_needed::<()>(
        true,
        || receipt_plan(&release, &raw),
        |_| panic!("pre-120 runtime must not prepare ACL mutation"),
        |_| panic!("pre-120 runtime must not apply ACL mutation"),
    )
    .unwrap();
    let (release, mut raw) = receipt("120.0.0.1");
    raw.push(b'x');
    assert!(
        configure_when_needed::<()>(
            true,
            || receipt_plan(&release, &raw),
            |_| panic!("invalid receipt must not prepare ACL mutation"),
            |_| panic!("invalid receipt must not apply ACL mutation")
        )
        .is_err()
    );
}
