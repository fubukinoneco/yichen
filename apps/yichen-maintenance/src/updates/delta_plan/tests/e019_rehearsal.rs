use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use super::*;
use crate::{
    managed::ManagedContext,
    manifest::{RELEASE_MANIFEST, fast_program::open_bound_file},
    tree,
    updates::delta_acquire::{acquire, projected_download},
};

const SOURCE_BUILD: &str = "cd831e3000edb347933a56bf2c5ecc85e871c4b78e2875666509d31078cb5c58";
const SOURCE_MANIFEST: &str = "16e818fa312aa2e89f86278c531fadb345d5eaf7db07a4d6bddbe67dbc8709c7";
const MODEL: &str = "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/model.int8.onnx";
const CHANGED: &str = "README.txt";
const INERT: &[u8] = b"TEST ONLY: not a Windows executable\n";
const REPLACEMENT: &[u8] = b"Synthetic delta rehearsal; not a product release.\n";

fn environment_root(key: &str) -> PathBuf {
    tree::canonical_root(&PathBuf::from(
        std::env::var_os(key).expect("explicit rehearsal root"),
    ))
    .unwrap()
}

fn read_bound(path: &Path, limit: u64) -> Vec<u8> {
    let file = open_bound_file(path).expect("ordinary, read-only program file");
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).unwrap();
    assert!(bytes.len() as u64 <= limit);
    bytes
}

fn source_member(root: &Path, release: &PortableRelease, name: &str, limit: u64) -> Vec<u8> {
    let member = release
        .program_files
        .iter()
        .find(|row| row.path == name)
        .expect("sealed member");
    let bytes = read_bound(&root.join(name), limit);
    assert_eq!(bytes.len() as u64, member.size_bytes);
    assert_eq!(hash(&bytes), member.sha256);
    bytes
}

fn save(root: &Path, name: &str, raw: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
        .write_all(raw)
        .unwrap();
}

fn selected_span(file: &DeltaFile) -> (String, u64, u64) {
    (file.path.clone(), file.offset, file.size_bytes)
}

#[test]
#[ignore = "requires the exact E: sealed 0.1.9 program and workspace_artifacts managed scratch; no app starts"]
fn exact_e019_program_members_rehearse_delta_acquisition_and_repair() {
    let elapsed = Instant::now();
    let source = environment_root("YICHEN_E019_REHEARSAL_SOURCE");
    assert_eq!(
        source,
        tree::canonical_root(Path::new(r"E:\YiChen")).unwrap()
    );
    let workspace = tree::canonical_root(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap(),
    )
    .unwrap();
    let scratch = environment_root("YICHEN_ARTIFACT_OUTPUT");
    let evidence = environment_root("YICHEN_ARTIFACT_EVIDENCE");
    assert!(scratch.starts_with(workspace.join(".tmp/managed-runs")));
    assert_eq!(scratch.parent(), evidence.parent());
    assert_eq!(scratch.file_name().unwrap(), "scratch");
    assert_eq!(evidence.file_name().unwrap(), "evidence");
    let root = scratch.join("e019-acquisition");
    fs::create_dir(&root).unwrap();
    let installed = root.join("installed-program-subset");
    let staged = root.join("staged-synthetic-target");
    let repaired = root.join("repaired-synthetic-target");
    for dir in [&installed, &staged, &repaired] {
        fs::create_dir(dir).unwrap();
    }

    let source_raw = read_bound(&source.join(RELEASE_MANIFEST), 16 * 1024 * 1024);
    assert_eq!(hash(&source_raw), SOURCE_MANIFEST);
    let base = PortableRelease::decode_manifest(&source_raw).unwrap();
    assert_eq!(base.version, "0.1.9");
    assert_eq!(base.build_id.as_deref(), Some(SOURCE_BUILD));
    let model = source_member(&source, &base, MODEL, 48 * 1024 * 1024);
    let lock = source_member(&source, &base, LOCK_FILE, 128 * 1024);
    let original_text = source_member(&source, &base, CHANGED, 128 * 1024);
    assert_ne!(original_text, REPLACEMENT);
    for (name, raw) in [
        (RELEASE_MANIFEST, source_raw.as_slice()),
        (MODEL, &model),
        (LOCK_FILE, &lock),
        (CHANGED, &original_text),
    ] {
        save(&installed, name, raw);
    }
    save(&installed, "data/retained.txt", b"old synthetic workspace");
    save(
        &installed,
        "resource-data/retained.txt",
        b"old synthetic external resource",
    );

    let (_, mock, _) = fixture();
    let mut target: Value = serde_json::from_slice(&mock).unwrap();
    target["version"] = json!("0.2.0");
    let mut members: BTreeMap<&str, &[u8]> = STARTUP_MEMBERS
        .into_iter()
        .map(|path| (path, INERT))
        .collect();
    members.extend([
        (MODEL, model.as_slice()),
        (LOCK_FILE, lock.as_slice()),
        (CHANGED, REPLACEMENT),
    ]);
    let mut packing = Vec::new();
    let mut sealed = Vec::new();
    let mut rows = Vec::new();
    for (&path, &bytes) in &members {
        let digest = hash(bytes);
        sealed.push(json!({"path": path, "size_bytes": bytes.len(), "sha256": digest}));
        rows.push(
            json!({"path": path, "size_bytes": bytes.len(), "sha256": digest,
            "asset": "delta-001.bin", "offset": packing.len()}),
        );
        packing.extend_from_slice(bytes);
    }
    target["program_files"] = json!(sealed);
    let raw = serde_json::to_vec(&target).unwrap();
    let mut notice = note(
        &hash(&raw),
        &hash(&lock),
        (raw.len() + packing.len()) as u64,
    );
    notice.version = "0.2.0".into();
    notice.supported_sources.clear();
    let index = decode(&notice, &json!({"schema_version": 1, "kind": "yichen_file_delta_v1",
        "procedure_id": null, "target": {"version": notice.version, "build_id": notice.build_id,
        "manifest_sha256": notice.manifest_sha256, "manifest_size_bytes": raw.len()},
        "assets": [{"name": "delta-001.bin", "size_bytes": packing.len(), "sha256": hash(&packing)}],
        "files": rows})).unwrap();
    let release = index.bind_manifest(&notice, &raw).unwrap();
    let context = ManagedContext::open(&installed).unwrap();

    let read_range = |asset: &str, offset: u64, size: u64| -> MaintenanceResult<Cursor<&[u8]>> {
        assert_eq!(asset, "delta-001.bin");
        Ok(Cursor::new(&packing[offset as usize..(offset + size) as usize]))
    };
    let covered = |offset, size| index.files().iter().filter(|file| (offset..offset + size).contains(&file.offset))
        .map(selected_span).collect::<Vec<_>>();
    let mut requests = Vec::new();
    let mut covered_members = Vec::new();
    let assemble_started = Instant::now();
    let expected = projected_download(&context, &index).unwrap();
    let mut package = acquire(&context, &notice, &index, &raw, |asset, offset, size| {
        let members = covered(offset, size);
        assert_eq!(members.iter().map(|row| row.2).sum::<u64>(), size);
        covered_members.extend(members);
        requests.push((asset.to_owned(), offset, size));
        read_range(asset, offset, size)
    })
    .unwrap();
    package.extract_into(&staged).unwrap();
    drop(package);
    release.verify_program(&staged).unwrap();
    assert_eq!(
        expected,
        (STARTUP_MEMBERS.len() * INERT.len() + REPLACEMENT.len()) as u64
    );
    assert_eq!(covered_members.len(), STARTUP_MEMBERS.len() + 1);
    assert_eq!(requests.iter().map(|row| row.2).sum::<u64>(), expected);
    assert!(
        covered_members
            .iter()
            .all(|row| row.0 == CHANGED || STARTUP_MEMBERS.contains(&row.0.as_str()))
    );
    let acquire_elapsed = assemble_started.elapsed().as_millis();

    save(
        &staged,
        "data/retained.txt",
        b"synthetic evidence stays local",
    );
    fs::write(staged.join(CHANGED), vec![b'!'; REPLACEMENT.len()]).unwrap();
    let repair = ManagedContext::open(&staged).unwrap();
    assert_eq!(
        projected_download(&repair, &index).unwrap(),
        0,
        "manifest preview cannot see local damage"
    );
    let mut repair_requests = Vec::new();
    let mut package = acquire(&repair, &notice, &index, &raw, |asset, offset, size| {
        repair_requests.extend(covered(offset, size));
        read_range(asset, offset, size)
    })
    .unwrap();
    package.extract_into(&repaired).unwrap();
    drop(package);
    release.verify_program(&repaired).unwrap();
    assert_eq!(repair_requests.len(), 1);
    assert_eq!(repair_requests[0].0, CHANGED);
    assert_eq!(repair_requests[0].2, REPLACEMENT.len() as u64);

    let error = acquire(&repair, &notice, &index, &raw, |asset, offset, size| {
        assert_eq!(asset, "delta-001.bin");
        assert_eq!(covered(offset, size), repair_requests);
        Ok(Cursor::new(vec![b'!'; size as usize]))
    })
    .err()
    .expect("same-length corrupted response");
    assert_eq!(error, "maintenance.update.delta_integrity_failed");
    for owner in [&context, &repair] {
        assert!(
            fs::read_dir(owner.state_root.join("delta-scratch"))
                .unwrap()
                .next()
                .is_none()
        );
    }
    assert_eq!(
        fs::read(installed.join(RELEASE_MANIFEST)).unwrap(),
        source_raw
    );
    assert_eq!(fs::read(installed.join(CHANGED)).unwrap(), original_text);
    assert_eq!(
        fs::read(installed.join("data/retained.txt")).unwrap(),
        b"old synthetic workspace"
    );
    assert_eq!(
        fs::read(installed.join("resource-data/retained.txt")).unwrap(),
        b"old synthetic external resource"
    );
    assert_eq!(
        fs::read(staged.join("data/retained.txt")).unwrap(),
        b"synthetic evidence stays local"
    );
    assert_eq!(
        fs::read(staged.join(CHANGED)).unwrap(),
        vec![b'!'; REPLACEMENT.len()]
    );
    assert!(!repaired.join("data").exists());

    let report = json!({"status": "passed", "scope": "exact_e019_manifest_and_three_program_members_only",
        "source_build_id": SOURCE_BUILD, "source_manifest_sha256": SOURCE_MANIFEST,
        "source_manifest_members": base.program_files.len(), "copied_source_members": 3,
        "model_bytes_reused_without_range": model.len(), "lock_bytes_reused_without_range": lock.len(),
        "assembled_target": "non_installable_portable_test_candidate", "synthetic_range_total_bytes": packing.len(),
        "upgrade_preview_bytes": expected, "upgrade_ranges": requests, "repair_ranges": repair_requests,
        "acquire_and_verify_elapsed_ms": acquire_elapsed, "elapsed_ms": elapsed.elapsed().as_millis(),
        "corrupt_range_error": error, "scratch_clean": true, "synthetic_data_unchanged": true,
        "real_data_opened": false, "network_used": false, "update_signature_verified_by_this_test": false,
        "activation_attempted": false, "app_starts": 0});
    save(
        &evidence,
        "e019-delta-acquisition.json",
        &serde_json::to_vec_pretty(&report).unwrap(),
    );
    println!("{report}");
}
