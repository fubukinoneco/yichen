use super::*;
use serde_json::json;
use std::cell::Cell;

fn selection(mode: &str, version: &str) -> RuntimeSelection {
    RuntimeSelection {
        schema_version: 1,
        platform: "windows-x86_64".into(),
        distribution_mode: mode.into(),
        required_version: version.into(),
        channel: if mode == "bundled_preview" { "beta" } else { "stable" }.into(),
    }
}

fn fixed_plan(release: &PortableRelease, raw: &[u8], version: &str) -> MaintenanceResult<Option<RuntimePlan>> {
    receipt_plan(release, raw, &selection("fixed_version", version))
}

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
        let plan = fixed_plan(&release, &raw, version).unwrap().unwrap();
        assert_eq!(plan.version, parse_version(version).unwrap());
        assert_eq!(plan.files.len(), 3);
    }
    let (release, raw) = receipt("119.0.0.1");
    assert!(fixed_plan(&release, &raw, "119.0.0.1").unwrap().is_none());
    for version in ["120", "120.0.0", "120.0.0.1 extra", "120.-1.0.1"] {
        let (release, raw) = receipt(version);
        assert!(fixed_plan(&release, &raw, version).is_err());
    }
    let (mut release, raw) = receipt("120.0.0.1");
    release.program_files[0].sha256 = "2".repeat(64);
    assert!(fixed_plan(&release, &raw, "120.0.0.1").is_err());
    let (mut release, raw) = receipt("120.0.0.1");
    release.program_files.push(crate::manifest::ReleaseFile {
        path: format!("{RUNTIME}/unlisted.dll"),
        size_bytes: 1,
        sha256: "1".repeat(64),
    });
    assert!(fixed_plan(&release, &raw, "120.0.0.1").is_err());
}

#[test]
fn webview2_acl_windows11_is_a_noop_before_receipt_reads_or_acl_preparation() {
    configure_when_needed::<()>(
        false,
        || panic!("Windows 11 must not load an ACL plan"),
        |_| panic!("Windows 11 must not prepare ACL mutation"),
        |_| panic!("Windows 11 must not apply ACL mutation"),
    ).unwrap();
}

#[test]
fn webview2_acl_preview_uses_the_same_sealed_inventory_and_windows10_only_grant() {
    let (mut release, raw) = receipt("157.0.4341.24");
    let mut preview: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    preview["distribution_mode"] = json!("bundled_preview");
    let raw = serde_json::to_vec(&preview).unwrap();
    let writes = Cell::new(0);
    let approved = selection("bundled_preview", "157.0.4341.24");
    configure_when_needed(
        true,
        || receipt_plan(&release, &raw, &approved),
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
    assert!(receipt_plan(&release, &raw, &approved).is_err());
    preview["distribution_mode"] = json!("system_registered");
    assert!(receipt_plan(&release, &serde_json::to_vec(&preview).unwrap(), &approved).is_err());
}

#[test]
fn webview2_acl_target_selection_is_bound_to_sealed_bytes_mode_and_inventory() {
    const TARGET: &str = "157.0.4341.61";
    let root = std::env::temp_dir().join(format!("yc-acl-target-{}", crate::new_session_id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(root.join("runtime/webview2/Locales")).unwrap();
    let (mut release, mut raw) = receipt(TARGET);
    // These inert members describe the exact inventory; no mock PE is ever
    // handed to the native DACL capability.
    let mut json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    for (i, member) in release.program_files.iter_mut().enumerate() {
        let bytes = vec![b'a'; member.size_bytes as usize];
        member.sha256 = format!("{:x}", Sha256::digest(&bytes));
        json["files"][i]["sha256"] = json!(member.sha256);
        fs::write(root.join(&member.path), bytes).unwrap();
    }
    raw = serde_json::to_vec(&json).unwrap();
    put_sealed(&root, &mut release, RECEIPT, &raw);
    let target_selection = |mode, version| serde_json::to_vec(&json!({
        "schema_version":1, "platform":"windows-x86_64", "distribution_mode":mode,
        "required_version":version, "channel":"stable"
    })).unwrap();
    put_sealed(&root, &mut release, SELECTION, &target_selection("fixed_version", TARGET));
    assert_eq!(load_plan(&root, &release).unwrap().unwrap().version, [157, 0, 4341, 61]);
    fs::write(root.join(SELECTION), target_selection("fixed_version", "157.0.4341.24")).unwrap();
    assert_eq!(load_plan(&root, &release).err().as_deref(), Some(INVALID_SELECTION));
    put_sealed(&root, &mut release, SELECTION, &target_selection("fixed_version", "157.0.4341.24"));
    assert_eq!(load_plan(&root, &release).err().as_deref(), Some("maintenance.webview2_acl.selection_version_mismatch"));
    put_sealed(&root, &mut release, SELECTION, &target_selection("bundled_preview", TARGET));
    assert_eq!(load_plan(&root, &release).err().as_deref(), Some(INVALID_SELECTION));
    put_sealed(&root, &mut release, SELECTION, &target_selection("system_registered", TARGET));
    assert_eq!(load_plan(&root, &release).err().as_deref(), Some(INVALID_SELECTION));
    let system = root.join("system");
    fs::create_dir_all(system.join("runtime")).unwrap();
    release.program_files.clear();
    put_sealed(&system, &mut release, SELECTION, &target_selection("system_registered", TARGET));
    assert!(load_plan(&system, &release).unwrap().is_none());
    // Leave artifacts to the scoped workspace test runner.
}

fn put_sealed(root: &Path, release: &mut PortableRelease, path: &str, bytes: &[u8]) {
    fs::write(root.join(path), bytes).unwrap();
    release.program_files.retain(|file| file.path != path);
    release.program_files.push(crate::manifest::ReleaseFile {
        path: path.into(), size_bytes: bytes.len() as u64, sha256: format!("{:x}", Sha256::digest(bytes)),
    });
}

#[test]
fn webview2_acl_preflight_failure_and_apply_failure_never_reach_mock_activation() {
    let writes = Cell::new(0);
    let activated = Cell::new(false);
    let (release, raw) = receipt("120.0.0.1");
    let result = configure_when_needed::<()>(
        true,
        || fixed_plan(&release, &raw, "120.0.0.1"),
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
        || fixed_plan(&release, &raw, "120.0.0.1"),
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
        || fixed_plan(&release, &raw, "119.0.0.1"),
        |_| panic!("pre-120 runtime must not prepare ACL mutation"),
        |_| panic!("pre-120 runtime must not apply ACL mutation"),
    )
    .unwrap();
    let (release, mut raw) = receipt("120.0.0.1");
    raw.push(b'x');
    assert!(
        configure_when_needed::<()>(
            true,
            || fixed_plan(&release, &raw, "120.0.0.1"),
            |_| panic!("invalid receipt must not prepare ACL mutation"),
            |_| panic!("invalid receipt must not apply ACL mutation")
        )
        .is_err()
    );
}
