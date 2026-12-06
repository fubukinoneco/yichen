//! Opt-in profile of the exact cached p17 public program, not an installation.
use super::{DESCRIPTOR, InstallerProgram, LOCK_FILE, read_descriptor};
use crate::installer_upgrade::progress::{self, profile as trace};
use crate::managed::archive;
use crate::manifest::{PortableRelease, lower_hex, sha256_file};
use crate::tree::{self, TreeInventory};
use crate::updates::package;
use crate::{
    MaintenanceResult, activation::SHORT_STARTUP_PROTOCOL, install::copy_private_program_fixture,
};
use serde_json::json;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;
use yichen_file_native::{NativeDirectory, NativePrivateControlSecurity, WindowsCapacityNamespace};

mod parallel_qualification;

const ASSET_DIRECTORY: &str = "build/p17/build/delivery";
const DESCRIPTOR_SHA256: &str = "cdbc70f86a89a920996d659d90090fedea95957906abb1dbc69ad82c96ecd5b0";
const BUILD_ID: &str = "4af344040449ecc39e295eb48fcfe1b55d38c4b97d8822be10a0b5d329df8102";
const COMPRESSED_BYTES: u64 = 3_295_024_091;
const EXPANDED_BYTES: u64 = 5_423_725_483;
const PROGRAM_FILES: usize = 43_848;
const FREE_BYTES: u64 = 24 * 1024 * 1024 * 1024;
const BUDGET: Duration = Duration::from_secs(45 * 60);

fn bound_release(root: &Path, descriptor: &InstallerProgram) -> MaintenanceResult<PortableRelease> {
    for reserved in ["data", tree::RESOURCE_DATA_DIRECTORY] {
        if !matches!(fs::symlink_metadata(root.join(reserved)), Err(e) if e.kind() == ErrorKind::NotFound)
        {
            return Err("p17_profile.unexpected_user_data_root".into());
        }
    }
    let release = PortableRelease::read(root)?;
    if release.manifest_sha256() != Some(descriptor.manifest_sha256.as_str())
        || release.build_id.as_deref() != Some(BUILD_ID)
        || release.version != descriptor.version
        || release.startup_protocol() != Some(SHORT_STARTUP_PROTOCOL)
        || release.program_files.len() != PROGRAM_FILES
    {
        return Err("p17_profile.seal_binding_changed".into());
    }
    Ok(release)
}

fn same_inventory(left: &TreeInventory, right: &TreeInventory) -> bool {
    left.directories == right.directories
        && left
            .files
            .iter()
            .map(|f| (&f.path, f.size_bytes))
            .eq(right.files.iter().map(|f| (&f.path, f.size_bytes)))
}

fn profile_program(
    descriptor: &InstallerProgram,
    parts: &[PathBuf],
    root: &Path,
    owner: &NativeDirectory,
) -> MaintenanceResult<()> {
    trace::step("assemble");
    let assembled = root.join("assembled-program.zip");
    package::assemble(&descriptor.program, parts, &assembled)?;

    trace::step("extract");
    owner
        .create_directory("payload")
        .map_err(|e| format!("p17_profile.payload_create:{e}"))?;
    let payload = root.join("payload");
    archive::extract_zip(
        &assembled,
        &payload,
        EXPANDED_BYTES,
        &descriptor.program.sha256,
    )?;

    trace::step("verify_extracted");
    progress::stage("verifying_program");
    if sha256_file(&payload.join(LOCK_FILE))? != descriptor.dependency_lock_sha256 {
        return Err("p17_profile.lock_binding_changed".into());
    }
    // This is the exact predecessor, not a current-catalog install candidate.
    bound_release(&payload, descriptor)?.verify_previous_program(&payload)?;

    trace::step("fresh_source_inventory");
    let inventory = tree::inventory(&payload, false)?;
    if inventory.files.len() != PROGRAM_FILES + 1
        || inventory.files.iter().map(|f| f.size_bytes).sum::<u64>() != EXPANDED_BYTES
    {
        return Err("p17_profile.extracted_inventory_changed".into());
    }
    trace::detail(
        "inventory",
        json!({
            "files": inventory.files.len(),
            "directories": inventory.directories.len(),
            "bytes": EXPANDED_BYTES,
        }),
    );

    trace::step("fresh_private_copy");
    progress::activity("creating_private_directories");
    let private = owner
        .create_private_directory("fresh")
        .map_err(|e| format!("p17_profile.fresh_create:{e}"))?;
    if private
        .control_security()
        .map_err(|e| format!("p17_profile.fresh_security:{e}"))?
        != NativePrivateControlSecurity::LocalOwnerOnly
    {
        return Err("p17_profile.fresh_not_owner_private".into());
    }
    let fresh = root.join("fresh");
    copy_private_program_fixture(&payload, &fresh, &private, &inventory)?;

    trace::step("verify_fresh_copy");
    progress::stage("verifying_copy");
    bound_release(&fresh, descriptor)?.verify_previous_program(&fresh)?;
    drop(private);

    trace::step("upgrade_dat_dacl_copy");
    owner
        .create_directory("dat")
        .map_err(|e| format!("p17_profile.dat_create:{e}"))?;
    let dat = root.join("dat");
    let (copy, timings) =
        tree::with_copy_inventory_trace(|| tree::copy_tree(&payload, &dat, false));
    let source_exact = timings
        .source
        .as_ref()
        .is_some_and(|actual| same_inventory(&inventory, actual));
    let target_exact = timings
        .dat_target
        .as_ref()
        .is_some_and(|actual| same_inventory(&inventory, actual));
    trace::detail(
        "copy_tree",
        json!({
            "phases": timings.timings,
            "source_inventory_exact": source_exact,
            "post_dat_inventory_exact": target_exact,
            "copy_succeeded": copy.is_ok(),
        }),
    );
    copy?;
    if !source_exact || !target_exact {
        return Err("p17_profile.copy_trace_inventory_changed".into());
    }

    trace::step("verify_upgrade_copy");
    progress::stage("verifying_copy");
    bound_release(&dat, descriptor)?.verify_previous_program(&dat)?;
    Ok(())
}

#[test]
#[ignore = "creates approximately 20 GB of retained public-program fixtures; run explicitly on an idle machine"]
fn cached_p17_program_stage_profile() {
    assert!(
        !cfg!(debug_assertions),
        "use the optimized release test binary"
    );
    let run = std::env::var("YICHEN_P17_PROFILE_RUN_ID").expect("explicit unique run ID");
    assert!(
        lower_hex(&run, 32),
        "run ID must contain 32 lower-case hex characters"
    );
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let assets = tree::canonical_root(&repo.join(ASSET_DIRECTORY))
        .expect("cached public delivery directory");
    let descriptor = read_descriptor(&assets.join(DESCRIPTOR), DESCRIPTOR_SHA256)
        .expect("exact cached p17 descriptor");
    assert_eq!(descriptor.build_id, BUILD_ID);
    assert_eq!(descriptor.version, "0.1.2");
    assert_eq!(descriptor.program.size_bytes, COMPRESSED_BYTES);
    assert_eq!(descriptor.program.expanded_size_bytes, EXPANDED_BYTES);
    assert_eq!(descriptor.program.parts.len(), 2);
    let parts = descriptor
        .program
        .parts
        .iter()
        .map(|part| assets.join(&part.name))
        .collect::<Vec<_>>();

    let validation =
        tree::canonical_root(&repo.join(".validation")).expect("existing fixture container");
    let container = NativeDirectory::open_trusted(&validation).expect("native fixture container");
    let capacity = container
        .available_to_caller_space()
        .expect("native fixture capacity");
    assert!(matches!(
        capacity.namespace,
        WindowsCapacityNamespace::LocalVolume { .. }
    ));
    assert!(
        capacity.available_to_caller >= FREE_BYTES,
        "at least 24 GiB required"
    );
    let leaf = format!("p17-prof-{run}");
    let owner = container
        .create_directory(&leaf)
        .expect("new isolated profile root");
    let root = validation.join(leaf);
    let _profile = trace::begin(
        &root.join("profile.jsonl"),
        BUDGET,
        json!({
            "scope": "cached public program only; no installation, activation, or Data",
            "asset_root": assets,
            "descriptor_sha256": DESCRIPTOR_SHA256,
            "build_id": BUILD_ID,
            "compressed_bytes": COMPRESSED_BYTES,
            "expanded_bytes": EXPANDED_BYTES,
            "available_to_caller_bytes": capacity.available_to_caller,
            "output_root": root,
        }),
    );
    eprintln!("p17_profile_root={}", root.display());
    let result = profile_program(&descriptor, &parts, &root, &owner);
    trace::outcome(&result);
    result.expect("full cached p17 program profile");
}
