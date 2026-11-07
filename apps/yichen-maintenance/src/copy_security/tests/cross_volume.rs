use super::fingerprint;
use crate::tree::{self, TreeFile, TreeInventory};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use yichen_file_native::{NativeDirectory, ObjectIdentity};

#[path = "full.rs"]
mod full;

const LONG_OCR_FILE: &str = concat!(
    "runtime/ocr-runtime/python/Lib/site-packages/paddlex/inference/pipelines/ocr/",
    "components/document_layout_analysis/geometry/image_projection/",
    "shape_normalization/interpolation/__pycache__/representative_geometry_compatibility.cpython-313.pyc",
);
const MEMBERS: &[&str] = &[
    "README.txt",
    "README-INTERCONNECT-TEST.txt",
    "docs/pixel-room/ARCHITECTURE.md",
    "runtime/file-worker/yichen-file-worker.exe",
    "runtime/model-assets/models/ocr/pp-ocrv5/det/inference.yml",
    "runtime/ocr-runtime/python/Lib/site-packages/addict/addict.py",
    "runtime/ocr-runtime/python/Lib/site-packages/fixture/data/sample.dat",
    LONG_OCR_FILE,
];
const EMPTY_DIRECTORY: &str = "runtime/ocr-runtime/fonts/empty";

fn native_volume(path: &Path) -> u64 {
    let handle = NativeDirectory::open_trusted(path).expect("pin fixture root without reparses");
    match handle.snapshot().expect("fixture root identity").identity {
        ObjectIdentity::WindowsFileId128 { volume, .. } => volume,
        ObjectIdentity::WindowsFileIndex64 { volume, .. } => u64::from(volume),
    }
}

fn files(inventory: &TreeInventory) -> BTreeMap<&str, u64> {
    inventory
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.size_bytes))
        .collect()
}

fn sample(values: impl Iterator<Item = impl serde::Serialize>) -> Value {
    let mut count = 0usize;
    let mut examples = Vec::new();
    for value in values {
        count += 1;
        if examples.len() < 6 {
            examples.push(json!(value));
        }
    }
    json!({"count": count, "sample": examples})
}

fn observe(expected: &TreeInventory, actual: &TreeInventory) -> Value {
    let expected_files = files(expected);
    let actual_files = files(actual);
    let expected_dirs: BTreeSet<_> = expected.directories.iter().collect();
    let actual_dirs: BTreeSet<_> = actual.directories.iter().collect();
    json!({
        "exact": expected_files == actual_files && expected_dirs == actual_dirs,
        "files": actual.files.len(),
        "directories": actual.directories.len(),
        "bytes": actual_files.values().sum::<u64>(),
        "missing_files": sample(expected_files.keys().filter(|path| !actual_files.contains_key(*path))),
        "extra_files": sample(actual_files.keys().filter(|path| !expected_files.contains_key(*path))),
        "size_mismatches": sample(expected_files.iter().filter_map(|(path, expected_bytes)| {
            let actual_bytes = actual_files.get(path)?;
            (expected_bytes != actual_bytes).then(|| json!({
                "path": path, "expected_bytes": expected_bytes, "actual_bytes": actual_bytes,
            }))
        })),
        "missing_directories": sample(expected_dirs.difference(&actual_dirs)),
        "extra_directories": sample(actual_dirs.difference(&expected_dirs)),
    })
}

fn member_bytes(index: usize) -> Vec<u8> {
    format!("synthetic inert copy fixture {index}\n").into_bytes()
}

fn write_new(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .expect("create only under the owned fixture");
    file.write_all(bytes).expect("write fixture or observation");
    file.sync_all().expect("persist fixture or observation");
}

fn directory_paths(relative: &Path) -> impl Iterator<Item = String> + '_ {
    relative
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| {
            path.to_str()
                .expect("ASCII fixture path")
                .replace('\\', "/")
        })
}

#[test]
#[ignore = "Explicit normal-token cross-volume diagnostic using a new .validation/copy-1106 directory"]
fn ordinary_temp_to_external_stage_preserves_copy_inventory() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace")
        .join(".validation");
    let i_boundary = tree::canonical_root(&workspace).expect("workspace validation boundary");
    let c_boundary = tree::canonical_root(&std::env::temp_dir()).expect("local temporary boundary");
    let local_temp =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("ordinary user LocalAppData"))
            .join("Temp");
    assert_eq!(
        c_boundary,
        tree::canonical_root(&local_temp).expect("LocalAppData Temp boundary")
    );
    crate::install::local_windows_absolute_path(&c_boundary).expect("local temporary volume");
    crate::install::local_windows_absolute_path(&i_boundary).expect("local workspace volume");

    let evidence = i_boundary.join("copy-1106");
    fs::create_dir(&evidence)
        .expect("exclusive new evidence directory; do not reuse an existing run");
    assert_eq!(tree::canonical_root(&evidence).unwrap(), evidence);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let fixture = c_boundary.join(format!("yc-copy-{}-{nonce:x}", std::process::id()));
    fs::create_dir(&fixture).expect("exclusive new temporary fixture");
    assert_eq!(tree::canonical_root(&fixture).unwrap(), fixture);
    let source = fixture.join("payload");
    let target = evidence.join("new-program");
    fs::create_dir(&source).expect("ordinary temporary source ACL");
    fs::create_dir(&target).expect("ordinary stage target ACL");
    assert_ne!(
        native_volume(&source),
        native_volume(&target),
        "actual native volume boundary"
    );
    let source_root_dacl = fingerprint(&source);
    let target_root_dacl = fingerprint(&target);

    let mut expected = TreeInventory {
        files: Vec::new(),
        directories: Vec::new(),
    };
    let mut directories = directory_paths(Path::new(EMPTY_DIRECTORY)).collect::<BTreeSet<_>>();
    fs::create_dir_all(source.join(EMPTY_DIRECTORY)).expect("empty owned fixture directory");
    for (index, &relative) in MEMBERS.iter().enumerate() {
        let path = Path::new(relative);
        let parent = path.parent().expect("fixture member parent");
        fs::create_dir_all(source.join(parent)).expect("owned fixture directory");
        directories.extend(directory_paths(parent));
        let bytes = member_bytes(index);
        write_new(&source.join(relative), &bytes);
        expected.files.push(TreeFile {
            path: relative.into(),
            size_bytes: bytes.len() as u64,
        });
    }
    expected.directories = directories.into_iter().collect();
    let wide_length = |root: &Path| {
        tree::robocopy_path(&root.join(LONG_OCR_FILE))
            .expect("normal-namespace long path")
            .as_os_str()
            .encode_wide()
            .count()
    };
    let source_length = wide_length(&source);
    let target_length = wide_length(&target);
    assert!(
        source_length > 260 && target_length > 260,
        "exercise real Win32 long paths"
    );

    let (copied, trace) =
        tree::with_copy_inventory_trace(|| tree::copy_tree(&source, &target, false));
    let source_after = tree::inventory(&source, false);
    let target_after = tree::inventory(&target, false);
    let receipt = json!({
        "schema_version": 1,
        "kind": "synthetic_windows_dat_dacl_copy_diagnostic",
        "scope": "Inert program members only; not an installer, application, or real release replay.",
        "source": source,
        "target": target,
        "different_native_volumes": true,
        "long_file_source_utf16": source_length,
        "long_file_target_utf16": target_length,
        "expected_files": expected.files.len(),
        "expected_directories": expected.directories.len(),
        "copy_error": copied.as_ref().err(),
        "dacl_verification_completed": copied.is_ok(),
        "source_before_copy": trace.source.as_ref().map(|value| observe(&expected, value)),
        "target_after_dat": trace.dat_target.as_ref().map(|value| observe(&expected, value)),
        "target_after_copy_return": target_after.as_ref().ok().map(|value| observe(&expected, value)),
        "target_after_copy_inventory_error": target_after.as_ref().err(),
        "source_after_copy_return": source_after.as_ref().ok().map(|value| observe(&expected, value)),
        "source_after_copy_inventory_error": source_after.as_ref().err(),
    });
    let receipt_path = evidence.join("copy-inventory.json");
    write_new(
        &receipt_path,
        &serde_json::to_vec_pretty(&receipt).expect("copy observation JSON"),
    );
    eprintln!("copy_inventory_diagnostic:receipt={receipt_path:?}");
    copied.expect("production DAT and strict DACL path");
    for stage in [
        "source_before_copy",
        "target_after_dat",
        "target_after_copy_return",
        "source_after_copy_return",
    ] {
        assert_eq!(
            receipt[stage]["exact"], true,
            "exact stage inventory; see {receipt_path:?}"
        );
    }
    assert_eq!(
        fingerprint(&source),
        source_root_dacl,
        "source root ACL unchanged"
    );
    assert_eq!(
        fingerprint(&target),
        target_root_dacl,
        "target root ACL unchanged"
    );
    for (index, &relative) in MEMBERS.iter().enumerate() {
        assert_eq!(
            fs::read(source.join(relative)).expect("original inert member"),
            member_bytes(index)
        );
        assert_eq!(
            fs::read(target.join(relative)).expect("copied inert member"),
            member_bytes(index)
        );
        assert_eq!(
            fingerprint(&source.join(relative)),
            fingerprint(&target.join(relative))
        );
    }
    assert_eq!(
        fingerprint(&source.join(EMPTY_DIRECTORY)),
        fingerprint(&target.join(EMPTY_DIRECTORY))
    );
}
