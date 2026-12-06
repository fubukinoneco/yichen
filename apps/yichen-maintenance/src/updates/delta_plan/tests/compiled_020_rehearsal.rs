use std::{
    fs::{self, File, OpenOptions},
    io::{self, Cursor, Read, Seek, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Instant,
};

use super::*;
use crate::{
    managed::ManagedContext,
    manifest::{RELEASE_MANIFEST, ReleaseFile, fast_program::open_bound_file},
    tree,
    updates::delta_acquire::{acquire, projected_download},
};

const SOURCE_BUILD: &str = "cd831e3000edb347933a56bf2c5ecc85e871c4b78e2875666509d31078cb5c58";
const SOURCE_MANIFEST: &str = "16e818fa312aa2e89f86278c531fadb345d5eaf7db07a4d6bddbe67dbc8709c7";
const MODEL: &str = "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/model.int8.onnx";
const INERT: &[u8] = b"TEST ONLY: noninstallable compiled delta fixture placeholder\n";
const ASSET: &str = "delta-001.bin";
const MAX_BINARY: u64 = 512 * 1024 * 1024;
const MAX_SUBSET: u64 = 768 * 1024 * 1024;

const COMPILED: [(&str, &str); 4] = [
    ("yichen.exe", "yichen-desktop.exe"),
    (HELPER_PATH, "yichen-updater.exe"),
    (
        "runtime/file-worker/yichen-file-worker.exe",
        "yichen-file-worker.exe",
    ),
    (
        "runtime/data-chart/yichen-data-chart-renderer.exe",
        "yichen-data-chart-renderer.exe",
    ),
];
const SENTINELS: [(&str, &[u8]); 2] = [
    ("data/retained.txt", b"synthetic user data"),
    ("resource-data/retained.txt", b"synthetic external resource"),
];

fn managed_path(var: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(var).expect("run via workspace_artifacts.py"));
    tree::canonical_root(&path).unwrap()
}

fn fresh_file(root: &Path, relative: &str) -> File {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
}

fn old_member<'a>(release: &'a PortableRelease, path: &str) -> &'a ReleaseFile {
    release
        .program_files
        .iter()
        .find(|entry| entry.path == path)
        .expect(path)
}

fn open_cargo_exe(release_root: &Path, basename: &str) -> File {
    // Cargo can hard-link a binary to its own build cache. Pin the exact
    // read-only handle for measuring and serving ranges in this fixture only.
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(release_root.join(basename))
        .expect(basename);
    let metadata = file.metadata().unwrap();
    assert!(metadata.is_file() && metadata.file_attributes() & 0x400 == 0);
    assert!((1..=MAX_BINARY).contains(&metadata.len()));
    let mut magic = [0; 2];
    file.read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"MZ", "{basename}");
    file.rewind().unwrap();
    file
}

enum Member {
    File(File),
    Inert,
}

impl Member {
    fn reader(&self) -> io::Result<Box<dyn Read>> {
        Ok(match self {
            Self::File(file) => {
                let mut reader = file.try_clone()?;
                reader.rewind()?;
                Box::new(reader)
            }
            Self::Inert => Box::new(Cursor::new(INERT)),
        })
    }
}

#[test]
#[ignore = "requires freshly compiled 0.2.0 release binaries and managed Windows scratch"]
fn sealed_019_to_compiled_020_subset_acquires_only_changed_members() {
    let elapsed = Instant::now();
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.2.0");
    let workspace = tree::canonical_root(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap(),
    )
    .unwrap();
    let source = tree::canonical_root(&workspace.join("build/v019a02")).unwrap();
    let compiled = tree::canonical_root(&workspace.join("target/release")).unwrap();
    let scratch = managed_path("YICHEN_ARTIFACT_OUTPUT");
    let evidence = managed_path("YICHEN_ARTIFACT_EVIDENCE");
    let run = scratch.parent().unwrap();
    assert_eq!(
        run.parent(),
        Some(workspace.join(".tmp/managed-runs").as_path())
    );
    assert!(lower_hex(run.file_name().unwrap().to_str().unwrap(), 32));
    assert_eq!(scratch.file_name().unwrap(), "scratch");
    assert_eq!(evidence, run.join("evidence"));

    let root = scratch.join("compiled-020-acquisition");
    fs::create_dir(&root).unwrap();
    let installed = root.join("isolated-019-source-subset");
    let staged = root.join("staged-noninstallable-020-subset");
    for path in [&installed, &staged] {
        fs::create_dir(path).unwrap();
    }

    let mut raw_old = Vec::new();
    open_bound_file(&source.join(RELEASE_MANIFEST))
        .unwrap()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw_old)
        .unwrap();
    assert!(raw_old.len() as u64 <= MAX_MANIFEST_BYTES);
    assert_eq!(hash(&raw_old), SOURCE_MANIFEST);
    let base = PortableRelease::decode_manifest(&raw_old).unwrap();
    assert_eq!(base.build_id.as_deref(), Some(SOURCE_BUILD));
    assert_eq!(base.version, "0.1.9");
    fresh_file(&installed, RELEASE_MANIFEST)
        .write_all(&raw_old)
        .unwrap();
    for (path, bytes) in SENTINELS {
        fresh_file(&installed, path).write_all(bytes).unwrap();
    }

    let mut members = BTreeMap::new();
    for path in STARTUP_MEMBERS {
        members.insert(path, Member::Inert);
    }
    for (path, basename) in COMPILED {
        members.insert(path, Member::File(open_cargo_exe(&compiled, basename)));
    }
    for path in [MODEL, LOCK_FILE] {
        let sealed = old_member(&base, path);
        assert!((1..=48 * 1024 * 1024).contains(&sealed.size_bytes));
        let from = open_bound_file(&source.join(path)).unwrap();
        assert_eq!(from.metadata().unwrap().len(), sealed.size_bytes);
        let mut copy = fresh_file(&installed, path);
        assert_eq!(
            io::copy(&mut from.take(sealed.size_bytes + 1), &mut copy).unwrap(),
            sealed.size_bytes
        );
        drop(copy);
        members.insert(
            path,
            Member::File(open_bound_file(&installed.join(path)).unwrap()),
        );
    }

    let mut asset_hash = Sha256::new();
    let mut buf = vec![0; 1024 * 1024];
    let mut offset = 0u64;
    let mut inventory = Vec::new();
    let mut indexed = Vec::new();
    let mut binaries = Vec::new();
    let mut inert_paths = Vec::new();
    let mut reused_paths = vec![MODEL, LOCK_FILE];
    let mut reused_binary_bytes = 0u64;
    for (&path, content) in &members {
        let mut member_hash = Sha256::new();
        let mut reader = content.reader().unwrap();
        let mut bytes = 0u64;
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            bytes += n as u64;
            assert!(offset + bytes <= MAX_SUBSET);
            member_hash.update(&buf[..n]);
            asset_hash.update(&buf[..n]);
        }
        let sha = format!("{:x}", member_hash.finalize());
        if [MODEL, LOCK_FILE].contains(&path) {
            let old = old_member(&base, path);
            assert_eq!((bytes, &sha), (old.size_bytes, &old.sha256));
        } else if let Some((_, basename)) = COMPILED.iter().find(|(name, _)| *name == path) {
            let old = old_member(&base, path);
            let unchanged = (bytes, &sha) == (old.size_bytes, &old.sha256);
            if unchanged {
                assert_ne!(
                    path, "yichen.exe",
                    "desktop output is still the sealed 0.1.9 build"
                );
                // Freshly built helpers without an embedded product version can
                // still be byte-identical. Reuse those exact local bytes too.
                assert_eq!(
                    io::copy(
                        &mut content.reader().unwrap(),
                        &mut fresh_file(&installed, path)
                    )
                    .unwrap(),
                    bytes
                );
                reused_paths.push(path);
                reused_binary_bytes += bytes;
            }
            binaries.push(
                json!({"path":path,"compiled_input":basename,"size_bytes":bytes,
                "sha256":sha,"source_member_sha256":old.sha256,"reused_without_fetch":unchanged}),
            );
        } else {
            inert_paths.push(path);
        }
        inventory.push(json!({"path":path,"size_bytes":bytes,"sha256":sha}));
        indexed.push(
            json!({"path":path,"size_bytes":bytes,"sha256":sha,"offset":offset,"asset":ASSET}),
        );
        offset += bytes;
    }
    let asset_sha = format!("{:x}", asset_hash.finalize());

    let (_, template, _) = fixture();
    let mut target: Value = serde_json::from_slice(&template).unwrap();
    assert_eq!(target["distribution"], "portable-test-candidate");
    assert!(target.get("activation").is_none());
    let build_id = hash(format!("noninstallable-compiled-020-fixture:{asset_sha}").as_bytes());
    target["version"] = json!("0.2.0");
    target["build_id"] = json!(build_id);
    target["program_files"] = json!(inventory);
    let raw = serde_json::to_vec(&target).unwrap();
    let lock = old_member(&base, LOCK_FILE);
    let mut note = note(&hash(&raw), &lock.sha256, raw.len() as u64 + offset);
    note.version = "0.2.0".into();
    note.build_id = build_id;
    note.supported_sources.clear();
    let index = decode(
        &note,
        &json!({"schema_version":1,"kind":"yichen_file_delta_v1",
        "procedure_id":null,"target":{"version":note.version,"build_id":note.build_id,
            "manifest_sha256":note.manifest_sha256,"manifest_size_bytes":raw.len()},
        "assets":[{"name":ASSET,"size_bytes":offset,"sha256":asset_sha}],"files":indexed}),
    )
    .unwrap();
    let release = index.bind_manifest(&note, &raw).unwrap();

    let context = ManagedContext::open(&installed).unwrap();
    assert_eq!(
        context.resource_root,
        tree::canonical_root(&installed).unwrap()
    );
    assert_eq!(context.state_root.parent(), Some(root.as_path()));
    assert_eq!(context.build_id, SOURCE_BUILD);
    let estimated = projected_download(&context, &index).unwrap();
    let expected_members = index
        .files()
        .iter()
        .filter(|file| !reused_paths.contains(&file.path.as_str()))
        .map(|file| (file.path.as_str(), file.offset, file.size_bytes))
        .collect::<Vec<_>>();
    let mut actual_requests = Vec::new();
    let mut actual_members = Vec::new();
    let acquisition = Instant::now();
    let mut archive = acquire(&context, &note, &index, &raw, |asset, start, size| {
        assert_eq!(asset, ASSET);
        let mut end = start;
        let mut reader: Box<dyn Read> = Box::new(io::empty());
        let mut paths = Vec::new();
        for file in index.files().iter().filter(|file| (start..start + size).contains(&file.offset)) {
            assert_eq!(file.offset, end);
            assert!(!reused_paths.contains(&file.path.as_str()), "unchanged member requested");
            actual_members.push((file.path.as_str(), file.offset, file.size_bytes));
            paths.push(file.path.clone());
            let next = members[&*file.path].reader().map_err(|error| error.to_string())?;
            reader = Box::new(reader.chain(next));
            end += file.size_bytes;
        }
        assert_eq!(end, start + size);
        actual_requests.push((paths, start, size));
        Ok(reader)
    })
    .unwrap();
    archive.extract_into(&staged).unwrap();
    drop(archive);
    release.verify_program(&staged).unwrap();
    assert!(
        fs::read_dir(context.state_root.join("delta-scratch"))
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(fs::read(installed.join(RELEASE_MANIFEST)).unwrap(), raw_old);
    assert_eq!(
        ManagedContext::open(&installed).unwrap().build_id,
        SOURCE_BUILD
    );
    for (path, bytes) in SENTINELS {
        assert_eq!(fs::read(installed.join(path)).unwrap(), bytes);
        assert!(!staged.join(path).exists());
    }
    assert_eq!(actual_members, expected_members);
    let served: u64 = actual_requests.iter().map(|row| row.2).sum();
    let model = old_member(&base, MODEL);
    assert_eq!(served, estimated);
    assert_eq!(
        served + model.size_bytes + lock.size_bytes + reused_binary_bytes,
        offset
    );

    let requests = actual_requests.iter().map(|(paths, start, bytes)| json!({
        "paths":paths,"asset":ASSET,"start":start,"end_inclusive":start + bytes - 1,"verified_local_bytes":bytes
    })).collect::<Vec<_>>();
    let report = json!({"status":"passed","scope":"native_delta_acquisition_of_noninstallable_compiled_020_subset",
        "source_version":"0.1.9","source_build_id":SOURCE_BUILD,"source_manifest_sha256":SOURCE_MANIFEST,
        "source_sealed_member_count":base.program_files.len(),"target_version":"0.2.0",
        "target_fixture_id":note.build_id,"target_fixture_manifest_sha256":note.manifest_sha256,
        "compiled_binary_members":binaries,"inert_startup_members":inert_paths,
        "packed_subset_bytes":offset,"predicted_fetch_bytes":estimated,"verified_local_fetch_bytes":served,
        "requests":requests,"reused_model_bytes":model.size_bytes,"reused_dependency_lock_bytes":lock.size_bytes,
        "reused_identical_compiled_binary_bytes":reused_binary_bytes,
        "acquire_extract_verify_ms":acquisition.elapsed().as_millis(),"elapsed_ms":elapsed.elapsed().as_millis(),
        "target_subset_verified":true,"temporary_archive_removed":true,"isolated_source_selection_unchanged":true,
        "synthetic_data_unchanged":true,"real_data_opened":false,"e_drive_used":false,"network_used":false,
        "signature_verified":false,"activation_attempted":false,"app_starts":0});
    serde_json::to_writer_pretty(
        fresh_file(&evidence, "compiled-020-delta-rehearsal.json"),
        &report,
    )
    .unwrap();
    println!(
        "Compiled delta subset: {served} verified local range bytes across {} requests; {} model bytes reused",
        actual_requests.len(),
        model.size_bytes
    );
}
