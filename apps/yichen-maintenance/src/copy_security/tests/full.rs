use super::{directory_paths, native_volume, observe};
use crate::install::{copy_private_program_fixture, local_windows_absolute_path};
use crate::manifest::{PortableRelease, RELEASE_MANIFEST};
use crate::tree::{self, TreeFile, TreeInventory};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use yichen_file_native::{NativeDirectory, NativePrivateControlSecurity};

const HEADROOM: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    schema_version: u32,
    build_leaf: String,
    evidence_leaf: String,
    build_id: String,
    manifest_sha256: String,
    program_files: usize,
    program_bytes: u64,
    control_bytes: u64,
    temp_available_bytes: u64,
    target_available_bytes: u64,
}

fn leaf(name: &str) -> &str {
    assert!(
        !name.is_empty()
            && name.len() <= 32
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "fixture names must be short relative leaves"
    );
    name
}

fn sealed(root: &Path, plan: &Plan) -> crate::MaintenanceResult<PortableRelease> {
    let release = PortableRelease::read(root)?;
    if release.build_id.as_deref() != Some(&plan.build_id)
        || release.manifest_sha256_for_copy_fixture() != Some(&plan.manifest_sha256)
        || release.program_files.len() != plan.program_files
    {
        return Err("copy_fixture.seal_changed".into());
    }
    Ok(release)
}

fn expected_inventory(root: &Path, release: &PortableRelease, plan: &Plan) -> TreeInventory {
    let mut files = release
        .program_files
        .iter()
        .map(|member| TreeFile {
            path: member.path.clone(),
            size_bytes: member.size_bytes,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        files.iter().map(|file| file.size_bytes).sum::<u64>(),
        plan.program_bytes
    );
    let mut control_bytes = 0;
    for control in [RELEASE_MANIFEST, "SHA256SUMS.txt"] {
        let path = root.join(control);
        match fs::symlink_metadata(&path) {
            Ok(item) => {
                tree::safe_file(&path).expect("plain control file in sealed source");
                control_bytes += item.len();
                files.push(TreeFile {
                    path: control.into(),
                    size_bytes: item.len(),
                });
            }
            Err(error) if control != RELEASE_MANIFEST && error.kind() == ErrorKind::NotFound => {}
            Err(error) => panic!("sealed source control file unavailable: {error}"),
        }
    }
    assert_eq!(
        control_bytes, plan.control_bytes,
        "approved control file footprint"
    );
    let directories = files
        .iter()
        .flat_map(|file| {
            directory_paths(
                Path::new(&file.path)
                    .parent()
                    .expect("validated program member parent"),
            )
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    files.sort_by(|left, right| left.path.cmp(&right.path));
    TreeInventory { files, directories }
}

fn record(log: &mut File, phase: &str, detail: Value) {
    serde_json::to_writer(&mut *log, &json!({"phase": phase, "detail": detail}))
        .expect("encode bounded fixture evidence");
    log.write_all(b"\n").expect("append owned fixture evidence");
    log.sync_data()
        .expect("retain evidence before the next phase");
    eprintln!("copy_full_fixture:{phase}");
}

fn long_path_units(root: &Path, inventory: &TreeInventory) -> usize {
    inventory
        .files
        .iter()
        .map(|file| root.join(&file.path).as_os_str().encode_wide().count())
        .max()
        .expect("nonempty sealed inventory")
}

#[test]
#[ignore = "Explicit full program copy; requires an approved .validation plan and two spare local volumes"]
fn sealed_program_copy_c_to_i_preserves_manifest() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace");
    let validation =
        tree::canonical_root(&workspace.join(".validation")).expect("owned evidence boundary");
    let plan_name = std::env::var("YICHEN_FULL_COPY_PLAN").expect("explicit fixture plan leaf");
    let plan_path = validation.join(format!("{}.json", leaf(&plan_name)));
    tree::safe_file(&plan_path).expect("ordinary plan file");
    assert!(
        fs::metadata(&plan_path).unwrap().len() <= 4096,
        "bounded plan"
    );
    let plan: Plan = serde_json::from_slice(&fs::read(plan_path).expect("approved plan"))
        .expect("strict fixture plan schema");
    assert_eq!(plan.schema_version, 1);
    let required = plan
        .program_bytes
        .checked_add(plan.control_bytes)
        .and_then(|bytes| bytes.checked_add(HEADROOM))
        .expect("approved capacity budget");
    assert!(plan.temp_available_bytes >= required && plan.target_available_bytes >= required);

    let frozen = tree::canonical_root(&workspace.join("build").join(leaf(&plan.build_leaf)))
        .expect("existing frozen program root");
    let temp = tree::canonical_root(&std::env::temp_dir()).expect("real local temporary root");
    let local_temp =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("ordinary LocalAppData"))
            .join("Temp");
    assert_eq!(
        temp,
        tree::canonical_root(&local_temp).expect("real LocalAppData Temp")
    );
    for path in [&frozen, &validation, &temp] {
        local_windows_absolute_path(path).expect("local path, not a network drive");
    }
    assert_ne!(
        native_volume(&temp),
        native_volume(&validation),
        "actual cross-volume path"
    );
    tree::reject_resource_payload(&frozen).expect("no resource or backup payload");
    for forbidden in ["data", "active-release.json", "releases"] {
        assert_eq!(
            fs::symlink_metadata(frozen.join(forbidden))
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
    }
    let _frozen_anchor = NativeDirectory::open_trusted(&frozen).expect("pin sealed program root");
    let release = sealed(&frozen, &plan).expect("exact planned raw manifest and build identity");
    release
        .validate_update_package()
        .expect("sealed member paths and package policy");
    let expected = expected_inventory(&frozen, &release, &plan);

    let evidence = validation.join(leaf(&plan.evidence_leaf));
    fs::create_dir(&evidence).expect("exclusive evidence root; never replay an existing run");
    assert_eq!(tree::canonical_root(&evidence).unwrap(), evidence);
    let target = evidence.join("new-program");
    fs::create_dir(&target).expect("exclusive stage target");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let temp_name = format!("yc-copy-full-{}-{nonce:x}", std::process::id());
    let source = temp.join(&temp_name);
    let temp_owner = NativeDirectory::open_trusted(&temp).expect("pin local temporary parent");
    let source_owner = temp_owner
        .create_private_directory(&temp_name)
        .expect("exclusive private source");
    assert_eq!(
        source_owner.control_security().unwrap(),
        NativePrivateControlSecurity::LocalOwnerOnly
    );
    assert_eq!(tree::canonical_root(&source).unwrap(), source);
    let mut log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(evidence.join("copy-inventory.jsonl"))
        .expect("exclusive observation log");
    record(
        &mut log,
        "started",
        json!({
            "kind": "sealed_program_copy_fixture",
            "scope": "Program bytes only. No installer, application, models, Data, or activation executed.",
            "frozen": frozen, "source": source, "target": target,
            "build_id": plan.build_id, "manifest_sha256": plan.manifest_sha256,
            "program_files": plan.program_files, "program_bytes": plan.program_bytes,
            "control_files": expected.files.len() - plan.program_files, "control_bytes": plan.control_bytes,
            "expected_directories": expected.directories.len(), "different_native_volumes": true,
            "source_longest_verbatim_path_utf16": long_path_units(&source, &expected),
            "target_longest_verbatim_path_utf16": long_path_units(&target, &expected),
            "capacity_preflight": {
                "required_each_bytes": required,
                "temp_available_bytes": plan.temp_available_bytes,
                "target_available_bytes": plan.target_available_bytes,
            },
        }),
    );

    let start = Instant::now();
    let materialized = copy_private_program_fixture(&frozen, &source, &source_owner, &expected);
    record(
        &mut log,
        "materialization",
        json!({
            "ok": materialized.is_ok(), "error": materialized.as_ref().err(), "elapsed_ms": start.elapsed().as_millis(),
        }),
    );
    materialized.expect("materialize only the planned sealed program members");
    drop(source_owner);
    let start = Instant::now();
    let source_seal = sealed(&source, &plan).and_then(|release| release.verify_program(&source));
    record(
        &mut log,
        "source_manifest",
        json!({
            "ok": source_seal.is_ok(), "error": source_seal.as_ref().err(), "elapsed_ms": start.elapsed().as_millis(),
        }),
    );
    source_seal.expect("one full manifest verification on the temporary copy");

    let start = Instant::now();
    let (copied, trace) =
        tree::with_copy_inventory_trace(|| tree::copy_tree(&source, &target, false));
    let post_copy = tree::inventory(&target, false);
    let inventory = json!({
        "ok": copied.is_ok(), "copy_error": copied.as_ref().err(), "elapsed_ms": start.elapsed().as_millis(),
        "dacl_verification_completed": copied.is_ok(),
        "source_before_copy": trace.source.as_ref().map(|value| observe(&expected, value)),
        "target_after_dat": trace.dat_target.as_ref().map(|value| observe(&expected, value)),
        "target_after_copy_return": post_copy.as_ref().ok().map(|value| observe(&expected, value)),
        "target_inventory_error": post_copy.as_ref().err(),
    });
    record(&mut log, "dat_dacl_copy", inventory.clone());
    copied.expect("the original DAT and strict DACL copy path");
    let start = Instant::now();
    let final_seal = post_copy.and_then(|inventory| {
        sealed(&target, &plan).and_then(|release| {
            release.verify_program_inventory_for_copy_fixture(&target, inventory)
        })
    });
    record(
        &mut log,
        "target_manifest",
        json!({
            "ok": final_seal.is_ok(), "error": final_seal.as_ref().err(), "elapsed_ms": start.elapsed().as_millis(),
        }),
    );
    final_seal.expect("one full manifest verification using the observed final inventory");
    for phase in [
        "source_before_copy",
        "target_after_dat",
        "target_after_copy_return",
    ] {
        assert_eq!(
            inventory[phase]["exact"], true,
            "exact program and control inventory at {phase}"
        );
    }
    record(
        &mut log,
        "complete",
        json!({"ok": true, "copies_retained": true}),
    );
}
