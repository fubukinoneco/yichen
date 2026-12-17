use super::*;
use crate::{manifest::{HELPER_PATH, RELEASE_MANIFEST, sha256_file}, updates::{CONFIG_FILE, UpdateConfig, package}};
use std::{fs, process::Command};

const W23_BUILD: &str = "c67bfdade9399a799bda7115653ca515fcc8fb74c75ee2e172431d4a5286bccf";
const W23_MANIFEST: &str = "83c835a9446df19d0d8f798562bb4b5f3fef2697d056317dc0f97dcc9d8c7e60";

fn formal_target(support: &mut MaintenanceSupport) -> &mut serde_json::Value {
    &mut support.owner_schema_matrix["database_scopes"].as_object_mut().unwrap().values_mut()
        .filter_map(|scope| scope["modules"].as_array_mut()).flatten()
        .find(|row| row["module"] == "yichen.xingshi.formal").unwrap()["target_version"]
}

#[test]
#[ignore = "requires the exact local W23T03 retained release and its historical detached signatures"]
fn round_desktop_release_retained_updater_refuses_the_matrix_change_and_fresh_baseline() {
    let archive = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../build/yichen-0.2.3-w23t03").canonicalize().unwrap();
    let program = archive.join("program");
    let signed = archive.join("signed-delta");
    let previous = PortableRelease::read(&program).unwrap();
    assert_eq!(previous.version, "0.2.3");
    assert_eq!(previous.build_id.as_deref(), Some(W23_BUILD));
    assert_eq!(previous.manifest_sha256(), Some(W23_MANIFEST));
    for path in [CONFIG_FILE, HELPER_PATH] {
        let bound = previous.program_files.iter().find(|row| row.path == path).unwrap();
        let member = program.join(path);
        assert_eq!(fs::metadata(&member).unwrap().len(), bound.size_bytes);
        assert_eq!(sha256_file(&member).unwrap(), bound.sha256);
    }
    let config: UpdateConfig = serde_json::from_slice(&fs::read(program.join(CONFIG_FILE)).unwrap()).unwrap();
    config.validate().unwrap();
    let note = package::verify_note(&config, &fs::read(signed.join("update.json")).unwrap(),
        &fs::read(signed.join("update.json.minisig")).unwrap()).unwrap();
    assert_eq!((&note.version, note.build_id.as_str(), note.manifest_sha256.as_str()),
        (&previous.version, W23_BUILD, W23_MANIFEST));
    let delta = fs::read(signed.join("update-delta.json")).unwrap();
    let signature = fs::read_to_string(signed.join("update-delta.json.minisig")).unwrap();
    let key = minisign_verify::PublicKey::from_base64(config.minisign_public_key.as_deref().unwrap()).unwrap();
    key.verify(&delta, &minisign_verify::Signature::decode(&signature).unwrap(), false).unwrap();
    let delta: serde_json::Value = serde_json::from_slice(&delta).unwrap();
    assert_eq!(delta["target"]["build_id"], W23_BUILD);
    assert_eq!(delta["target"]["manifest_sha256"], W23_MANIFEST);

    let mut old_support = previous.maintenance.as_ref().unwrap().clone();
    let mut current = current_browser_support();
    assert_eq!(formal_target(&mut old_support).as_u64(), Some(6));
    assert_eq!(formal_target(&mut current).as_u64(), Some(8));
    assert!(!has_bundled_owner_matrices(&old_support).unwrap());
    assert!(has_bundled_owner_matrices(&current).unwrap());
    assert!(!has_bundled_owner_matrices(reviewed_019_support()).unwrap());

    // These declarations exist only in this test. No signing or packaging code is invoked.
    let model_catalog = previous.program_files.iter()
        .find(|row| row.path == crate::builtin_models::CATALOG).unwrap();
    let declare = |version, support, from| {
        let mut target = formal_test_release(version, support, from);
        target.program_files.push(model_catalog.clone());
        bind(&mut target);
        PortableRelease::decode_manifest(&serde_json::to_vec(&target).unwrap()).unwrap()
    };
    let fixture = tempfile::Builder::new().prefix("round-desktop-release-").tempdir().unwrap();
    let fixture_manifest = fixture.path().join(RELEASE_MANIFEST);
    let old_verdict = |target: &PortableRelease| {
        fs::write(&fixture_manifest, serde_json::to_vec(target).unwrap()).unwrap();
        let result = Command::new(program.join(HELPER_PATH)).current_dir(fixture.path())
            .arg("check-forward-edge").arg(&program).arg(fixture.path()).output().unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        String::from_utf8(result.stderr).unwrap().trim().to_owned()
    };
    let mut baseline = declare("0.2.3", current.clone(), vec![]);
    baseline.release_role = Some("baseline".into());
    bind(&mut baseline);
    baseline.validate_update_package().unwrap();
    assert_eq!(baseline.validate_program_only_transition(&previous).unwrap_err(),
        "maintenance.compatible_combination_not_approved");
    let baseline_block = old_verdict(&baseline);
    assert!(matches!(baseline_block.as_str(), "maintenance.compatible_combination_not_approved"
        | "maintenance.package_support_declaration_invalid"), "{baseline_block}");

    let changed = declare("0.2.4", current, vec![W23_BUILD.into()]);
    changed.validate_update_package().unwrap();
    assert_eq!(changed.validate_program_only_transition(&previous).unwrap_err(),
        crate::manifest::local_023_to_024::VERIFIED_SETUP_REQUIRED);
    let all_changes_block = old_verdict(&changed);
    assert!(matches!(all_changes_block.as_str(), OWNER_MIGRATION_UNSUPPORTED
        | "maintenance.package_support_declaration_invalid"), "{all_changes_block}");

    *formal_target(&mut old_support) = 8.into();
    let matrix_only = declare("0.2.4", old_support, vec![W23_BUILD.into()]);
    assert_eq!(old_verdict(&matrix_only), OWNER_MIGRATION_UNSUPPORTED);
    println!("{}", serde_json::json!({"retained_build": W23_BUILD, "retained_manifest": W23_MANIFEST,
        "retained_note_and_delta_signatures_verified": true, "retained_helper_matches_manifest": true,
        "fresh_baseline_declaration_only": true, "old_baseline_refusal": baseline_block,
        "old_current_contract_refusal": all_changes_block, "old_matrix_only_refusal": OWNER_MIGRATION_UNSUPPORTED,
        "original_formal_target": 6, "current_formal_target": 8, "installation_or_network": false}));
}
