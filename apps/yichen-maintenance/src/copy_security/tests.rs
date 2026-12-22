use super::*;
use std::fs;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};
use crate::{DataWriterLease, tree};

mod cross_volume;
mod private_data;

fn fingerprint(path: &Path) -> [u8; 32] {
    let parent = NativeDirectory::open_trusted(path.parent().expect("member parent")).expect("held parent");
    parent.capture_child_copy_security(path.file_name().expect("member name"), path.is_dir())
        .expect("read exact member DACL").dacl_fingerprint()
}

#[test]
#[ignore = "Explicit two-volume diagnostic; not a default single-volume CI requirement"]
fn two_stage_c_to_i_runtime_copy_diagnostic_keeps_strict_security() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent)
        .expect("workspace").join(".validation");
    let i_boundary = tree::canonical_root(&workspace).expect("owned I fixture boundary");
    let c_boundary = tree::canonical_root(&PathBuf::from(std::env::var_os("LOCALAPPDATA")
        .expect("ordinary user LocalAppData")).join("Temp")).expect("ordinary C Temp boundary");
    let name = format!("yichen-copy-ci-{}-{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos());
    let c_root = c_boundary.join(&name); let i_root = i_boundary.join(&name);
    fs::create_dir(&c_root).expect("create-only C fixture");
    fs::create_dir(&i_root).expect("create-only I fixture");
    assert!(tree::canonical_root(&c_root).expect("C fixture scope").starts_with(&c_boundary));
    assert!(tree::canonical_root(&i_root).expect("I fixture scope").starts_with(&i_boundary));
    let payload = c_root.join("payload"); let staged = c_root.join("new-program"); let slot = i_root.join("slot");
    for directory in [payload.join("runtime/beichen-sidecar"), payload.join("runtime/llm-workbench-sidecar"),
        payload.join("assets"), staged.clone(), slot.clone()] {
        fs::create_dir_all(directory).expect("tiny inert fixture directory");
    }
    let members = ["yichen.exe", "runtime/beichen-sidecar/beichen-sidecar.exe",
        "runtime/llm-workbench-sidecar/payload.bin", "assets/sample.txt"];
    for member in members { fs::write(payload.join(member), b"synthetic inert copy diagnostic").expect("inert source bytes"); }
    eprintln!("copy_ci_diagnostic:c_root={c_root:?}:i_root={i_root:?}:files={}", members.len());
    tree::copy_tree(&payload, &staged, false).expect("first normal C payload -> C stage DAT and strict DACL");
    {
        let source = NativeDirectory::open_trusted(&staged).expect("staged source anchor");
        let target = NativeDirectory::open_trusted(&slot).expect("I slot anchor");
        let volume = |identity| match identity {
            yichen_file_native::ObjectIdentity::WindowsFileId128 { volume, .. } => volume,
            yichen_file_native::ObjectIdentity::WindowsFileIndex64 { volume, .. } => u64::from(volume),
        };
        assert_ne!(volume(source.snapshot().expect("C source identity").identity),
            volume(target.snapshot().expect("I target identity").identity), "diagnostic must actually cross volumes");
        let before = source.metadata(std::ffi::OsStr::new("runtime")).expect("runtime source before slot");
        let result = tree::copy_tree(&staged, &slot, false);
        let after = source.metadata(std::ffi::OsStr::new("runtime")).expect("runtime source after slot");
        eprintln!("copy_ci_diagnostic:runtime_before={before:?}:runtime_after={after:?}:result={result:?}");
        result.expect("second normal C stage -> I slot DAT and strict DACL");
        assert_eq!(before, after, "the original complete source snapshot remains strict");
        for member in members {
            assert_eq!(fs::read(staged.join(member)).expect("staged fixture bytes"),
                fs::read(slot.join(member)).expect("slot fixture bytes"));
            assert_eq!(fingerprint(&staged.join(member)), fingerprint(&slot.join(member)));
        }
        assert_eq!(fingerprint(&staged.join("runtime")), fingerprint(&slot.join("runtime")));
    }
    assert!(tree::canonical_root(&c_root).expect("C cleanup scope").starts_with(&c_boundary));
    assert!(tree::canonical_root(&i_root).expect("I cleanup scope").starts_with(&i_boundary));
    fs::remove_dir_all(c_root).expect("only this C fixture cleanup");
    fs::remove_dir_all(i_root).expect("only this I fixture cleanup");
}

#[test]
fn private_origin_program_and_data_copy_keep_exact_security_and_excluded_objects() {
    let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("owned boundary");
    let root = boundary.join(format!("yichen-private-copy-security-{}-{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
    fs::create_dir(&root).expect("exclusive owned fixture");
    assert!(tree::canonical_root(&root).expect("fixture boundary").starts_with(&boundary));
    let source = root.join("source-program"); let target = root.join("target-program");
    {
        let anchor = NativeDirectory::open_trusted(&root).expect("fixture anchor");
        drop(anchor.create_private_directory("source-program").expect("fresh-install program root"));
        let program = NativeDirectory::open_trusted(&source).expect("private program root");
        let runtime = program.create_private_directory("runtime").expect("private runtime");
        let mut application = runtime.create_private_staging("application.exe", 64).expect("private inert program");
        application.write_all(b"inert program bytes").expect("program bytes");
        application.sync().expect("program durable");
        drop(application);
        let data_private = program.create_private_directory("data").expect("private data root");
        let mut existing = data_private.create_private_staging("existing.bin", 64).expect("private data member");
        existing.write_all(b"source existing data").expect("data member bytes");
        existing.sync().expect("data member durable");
        let data = NativeDirectory::open_trusted(&source.join("data")).expect("private source data");
        let system = data.create_private_directory("system").expect("private source system");
        let mut writer = system.create_private_staging("data-root-writer.lock", 64).expect("source writer file");
        writer.write_all(b"source coordination").expect("writer bytes");
        writer.sync().expect("writer durable");
        let unknown = data.create_private_directory("unknown-owner").expect("private unknown owner fixture");
        let mut sentinel = unknown.create_private_staging("sentinel.bin", 64).expect("private sentinel");
        sentinel.write_all(b"synthetic unknown data").expect("sentinel bytes");
        sentinel.sync().expect("sentinel durable");
        let unknown = NativeDirectory::open_trusted(&source.join("data/unknown-owner")).expect("private owner parent");
        drop(unknown.create_private_directory("empty").expect("unknown private empty directory"));
    }
    fs::create_dir_all(target.join("data/system")).expect("ordinary target containers");
    fs::write(target.join("data/existing.bin"), b"retained until data stage").expect("existing target data");
    fs::write(target.join("data").join(tree::WRITER_LOCK), b"target coordination").expect("excluded target writer");
    let container_before = fingerprint(&target);
    let data_before = fingerprint(&target.join("data"));
    let writer_before = fingerprint(&target.join("data").join(tree::WRITER_LOCK));
    tree::copy_tree(&source, &target, false).expect("real DAT plus exact private program DACL copy");
    for relative in ["runtime", "runtime/application.exe"] {
        assert_eq!(fingerprint(&source.join(relative)), fingerprint(&target.join(relative)));
    }
    assert_eq!(fs::read(target.join("runtime/application.exe")).expect("copied inert program"), b"inert program bytes");
    assert_eq!(fingerprint(&target), container_before);
    assert_eq!(fingerprint(&target.join("data")), data_before);
    assert_eq!(fs::read(target.join("data/existing.bin")).expect("excluded data body"), b"retained until data stage");
    let lease = DataWriterLease::acquire(&target.join("data")).expect("actual owned writer lease");
    tree::copy_tree(&source.join("data"), &target.join("data"), true).expect("private data strict security copy");
    drop(lease);
    for relative in ["existing.bin", "system", "unknown-owner", "unknown-owner/sentinel.bin", "unknown-owner/empty"] {
        assert_eq!(fingerprint(&source.join("data").join(relative)), fingerprint(&target.join("data").join(relative)));
    }
    assert_eq!(fingerprint(&target), container_before);
    assert_eq!(fingerprint(&target.join("data")), data_before);
    assert_eq!(fingerprint(&target.join("data").join(tree::WRITER_LOCK)), writer_before);
    assert_eq!(fs::read(target.join("data").join(tree::WRITER_LOCK)).expect("excluded coordination bytes"), b"target coordination");
    assert!(target.join("data/unknown-owner/empty").read_dir().expect("empty unknown directory").next().is_none());
    assert!(tree::canonical_root(&root).expect("cleanup boundary").starts_with(&boundary));
    fs::remove_dir_all(root).expect("only owned fixture cleanup");
}

#[test]
fn copy_security_preserves_excluded_data_writer_and_container_dacls() {
    let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("owned boundary");
    let root = boundary.join(format!("yichen-copy-security-{}-{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
    fs::create_dir(&root).expect("exclusive owned fixture");
    assert!(tree::canonical_root(&root).expect("fixture boundary").starts_with(&boundary));
    let source = root.join("source-program"); let target = root.join("target-program");
    for directory in [source.join("data/system"), target.join("data/system"), source.join("runtime")] {
        fs::create_dir_all(directory).expect("owned directories");
    }
    fs::write(source.join("runtime/application.exe"), b"program bytes").expect("source program");
    fs::write(source.join("data/owner.bin"), b"owner bytes").expect("source owner");
    fs::write(source.join("data").join(tree::WRITER_LOCK), b"source coordination").expect("source lock");
    fs::write(target.join("data/owner.bin"), b"old owner bytes").expect("target owner");
    fs::write(target.join("data").join(tree::WRITER_LOCK), b"target coordination").expect("target lock");
    let container_before = fingerprint(&target);
    let data_before = fingerprint(&target.join("data"));
    let owner_before = fingerprint(&target.join("data/owner.bin"));
    let writer_before = fingerprint(&target.join("data").join(tree::WRITER_LOCK));
    tree::copy_tree(&source, &target, false).expect("DAT plus mandatory S program copy");
    assert_eq!(fs::read(target.join("runtime/application.exe")).expect("copied program"), b"program bytes");
    assert_eq!(fs::read(target.join("data/owner.bin")).expect("excluded data bytes"), b"old owner bytes");
    assert_eq!(fingerprint(&target), container_before);
    assert_eq!(fingerprint(&target.join("data")), data_before);
    assert_eq!(fingerprint(&target.join("data/owner.bin")), owner_before);
    assert_eq!(fingerprint(&target.join("data").join(tree::WRITER_LOCK)), writer_before);
    let source_data = source.join("data"); let target_data = target.join("data");
    let lease = DataWriterLease::acquire(&target_data).expect("actual sole writer lease on owned target");
    tree::copy_tree(&source_data, &target_data, true).expect("mandatory S skips held writer lock");
    drop(lease);
    assert_eq!(fs::read(target.join("data/owner.bin")).expect("copied owner bytes"), b"owner bytes");
    assert_eq!(fs::read(target.join("data").join(tree::WRITER_LOCK)).expect("excluded writer bytes"), b"target coordination");
    assert_eq!(fingerprint(&target.join("data")), data_before);
    assert_eq!(fingerprint(&target.join("data").join(tree::WRITER_LOCK)), writer_before);
    assert!(tree::canonical_root(&root).expect("cleanup boundary").starts_with(&boundary));
    fs::remove_dir_all(root).expect("only owned fixture cleanup");
}

#[test]
fn parallel_file_copy_preserves_all_members_and_source_inventory() {
    let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let root = boundary.join(format!("copy-{}", crate::new_session_id()));
    fs::create_dir(&root).unwrap();
    assert!(tree::canonical_root(&root).unwrap().starts_with(&boundary));
    let source = root.join("source");
    let target = root.join("target");
    fs::create_dir_all(source.join("runtime/empty")).unwrap();
    fs::create_dir(&target).unwrap();
    for index in 0..32 {
        fs::write(source.join(format!("runtime/{index}.bin")), vec![index as u8; index * 1024]).unwrap();
    }
    let before = tree::inventory(&source, false).unwrap();
    tree::copy_tree(&source, &target, false).unwrap();
    assert_eq!(serde_json::to_value(&before).unwrap(), serde_json::to_value(tree::inventory(&source, false).unwrap()).unwrap());
    assert_eq!(serde_json::to_value(&before).unwrap(), serde_json::to_value(tree::inventory(&target, false).unwrap()).unwrap());
    for entry in &before.files {
        assert_eq!(fs::read(source.join(&entry.path)).unwrap(), fs::read(target.join(&entry.path)).unwrap());
        assert_eq!(fingerprint(&source.join(&entry.path)), fingerprint(&target.join(&entry.path)));
    }
    assert!(target.join("runtime/empty").is_dir());
    assert!(tree::canonical_root(&root).unwrap().starts_with(&boundary));
    fs::remove_dir_all(root).unwrap();
}
