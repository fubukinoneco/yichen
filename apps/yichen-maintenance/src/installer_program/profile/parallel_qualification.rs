//! Compares the actual target inventory modes on the same small DAT payload.
use super::same_inventory;
use crate::manifest::{PortableRelease, ReleaseFile, lower_hex, sha256_file};
use crate::tree;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::os::windows::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const PROFILE: &str = ".validation/p17-prof-34fd62f971e849c8a1cc41f795521666/payload";
const SAMPLE: &str = ".validation/p17-probe-c448acb871e84ae0a1e4e5a625317d41/sample";
const MANIFEST_SHA256: &str = "041af031c4d3592ae7ce6cdf58b33792d07275fc4d9a8164ce35e0d8830125cf";
const FILES: usize = 192;
const BYTES: u64 = 6_916_046;

fn failure_controls(root: &Path) -> Vec<Value> {
    let mut results = Vec::new();
    for (index, busy_first) in [true, false].into_iter().enumerate() {
        let target = root.join(format!("failure-{index}"));
        let child = target.join("child");
        fs::create_dir_all(&child).unwrap();
        // The DFS completes the root before inspecting anything in the child.
        let (busy, linked, expected) = if busy_first {
            (
                target.join("busy.bin"),
                child.join("linked.bin"),
                "maintenance.file_in_use",
            )
        } else {
            (
                child.join("busy.bin"),
                target.join("linked.bin"),
                "maintenance.hard_link_not_supported",
            )
        };
        fs::write(&busy, b"held without share-read").unwrap();
        fs::write(&linked, b"deliberately aliased").unwrap();
        fs::hard_link(&linked, root.join(format!("alias-{index}.bin"))).unwrap();
        let _held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&busy)
            .unwrap();
        for was_empty in [false, true] {
            let effect = root.join(format!("effect-{index}.must-not-exist"));
            let failure = tree::inventory_after_dat(&target, false, was_empty)
                .map(|_| {
                    File::create_new(&effect).expect("observe an unexpected effect");
                })
                .unwrap_err();
            assert_eq!(
                failure, expected,
                "keep the first failure in traversal order"
            );
            assert!(!effect.exists(), "no effect on a failed qualification");
            results.push(json!({ "batched": was_empty, "error": failure, "effect": false }));
        }
    }
    results
}

fn selected_members(release: &PortableRelease) -> Vec<&ReleaseFile> {
    let groups: [(&str, &[&str], usize); 4] = [
        ("runtime/postgresql/", &["exe", "dll"], 32),
        ("runtime/ocr-runtime/", &["exe", "dll", "pyd"], 32),
        ("runtime/ocr-runtime/", &["py"], 96),
        ("runtime/postgresql/", &["sql", "txt", "sample"], 32),
    ];
    let mut selected = Vec::new();
    for (prefix, extensions, count) in groups {
        let pool = release
            .program_files
            .iter()
            .filter(|file| {
                (1..=262_144).contains(&file.size_bytes)
                    && file.path.starts_with(prefix)
                    && Path::new(&file.path)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            extensions.iter().any(|item| ext.eq_ignore_ascii_case(item))
                        })
            })
            .collect::<Vec<_>>();
        assert!(pool.len() >= count);
        selected.extend((0..count).map(|index| pool[index * pool.len() / count]));
    }
    selected.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(selected.len(), FILES);
    assert_eq!(
        selected.iter().map(|file| file.size_bytes).sum::<u64>(),
        BYTES
    );
    selected
}

fn copy_dat(source: &Path, target: &Path) {
    let system = PathBuf::from(std::env::var_os("SystemRoot").expect("system root"));
    let tool = system.join("System32/robocopy.exe");
    tree::plain_file(&tool).expect("plain system Robocopy executable");
    let mut child = Command::new(tool)
        .arg(tree::robocopy_path(source).unwrap())
        .arg(tree::robocopy_path(target).unwrap())
        .args([
            "/E",
            "/COPY:DAT",
            "/DCOPY:DAT",
            "/MT:4",
            "/R:0",
            "/W:0",
            "/XJ",
            "/NFL",
            "/NDL",
            "/NJH",
            "/NJS",
            "/NP",
        ])
        .creation_flags(0x0800_0000)
        .spawn()
        .expect("owned small DAT process");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().expect("observe owned small DAT process") {
            assert!(
                status.code().is_some_and(|code| (0..8).contains(&code)),
                "{status}"
            );
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("small DAT observation cap exceeded; retain isolated evidence");
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn measure(
    arm: usize,
    batched: bool,
    root: &Path,
    sample: &Path,
    selected: &[&ReleaseFile],
    expected: &tree::TreeInventory,
) -> Value {
    let target = root.join(format!("target-{arm}"));
    fs::create_dir(&target).expect("new independent target");
    copy_dat(sample, &target);
    let started = Instant::now();
    let actual = tree::inventory_after_dat(&target, false, batched)
        .expect("complete readable ordinary files");
    let inventoried = Instant::now();
    assert!(
        same_inventory(expected, &actual),
        "unchanged exact tree inventory"
    );
    for member in selected {
        assert_eq!(
            sha256_file(&target.join(&member.path)).unwrap(),
            member.sha256
        );
    }
    let finished = Instant::now();
    json!({
        "arm": arm,
        "batched": batched,
        "inventory_us": (inventoried - started).as_micros(),
        "readback_us": (finished - inventoried).as_micros(),
        "total_us": (finished - started).as_micros(),
    })
}

#[test]
#[ignore = "opt-in 192-file Windows post-DAT inventory benchmark on retained public fixtures"]
fn cached_p17_post_dat_serial_and_batched_inventory() {
    assert!(
        !cfg!(debug_assertions),
        "use an optimized release test binary"
    );
    let run = std::env::var("YICHEN_P17_PARALLEL_RUN_ID").expect("explicit unique run ID");
    assert!(lower_hex(&run, 32));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let profile = tree::canonical_root(&repo.join(PROFILE)).unwrap();
    let release = PortableRelease::read(&profile).unwrap();
    assert_eq!(release.manifest_sha256(), Some(MANIFEST_SHA256));
    let selected = selected_members(&release);
    let sample = tree::canonical_root(&repo.join(SAMPLE)).unwrap();
    let inventory = tree::inventory(&sample, false).unwrap();
    assert_eq!(inventory.files.len(), FILES);
    for (entry, member) in inventory.files.iter().zip(&selected) {
        assert_eq!(
            (&entry.path, entry.size_bytes),
            (&member.path, member.size_bytes)
        );
        assert_eq!(
            sha256_file(&sample.join(&entry.path)).unwrap(),
            member.sha256
        );
    }

    let container = tree::canonical_root(&repo.join(".validation")).unwrap();
    let root = container.join(format!("p17-par4-{run}"));
    fs::create_dir(&root).expect("new isolated diagnostic root");
    let controls = failure_controls(&root);
    let arms = [false, true, true, false]
        .into_iter()
        .enumerate()
        .map(|(arm, batched)| measure(arm, batched, &root, &sample, &selected, &inventory))
        .collect::<Vec<_>>();
    let report = json!({
        "files": FILES, "bytes": BYTES, "sample": sample, "controls": controls, "arms": arms,
        "readback_verified": true, "production_effects": false,
    });
    let output = File::create_new(root.join("parallel-qualification.json")).unwrap();
    serde_json::to_writer_pretty(output, &report).unwrap();
    println!("{}\n{report:#}", root.display());
}
