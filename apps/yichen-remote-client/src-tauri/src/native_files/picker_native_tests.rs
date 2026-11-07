use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

use yichen_contracts::TransferActor;
use yichen_file_worker::FileWorkerConfig;
use yichen_transfer::core::TransferSource;

use super::{choices::ChoiceScope, owner::NativeOwner, picker::{FilePicker, HeldChoice}, picker_contract::FilePickPurpose};

/// Real held selection and native lifecycle only. The selected paths and
/// authentication below are owned fixture inputs, not evidence of OS dialog UI.
#[test]
#[ignore = "requires the production worker and one serialized owned native slot"]
fn native_picker_holds_exact_entities_and_owner_retains_live_tail_without_replacement() {
    let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit production worker"));
    assert!(executable.is_absolute());
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let root = workspace.join(".validation").join(format!("thin-native-picker-{}",
        yichen_interconnect::client::random_hex::<16>().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    let source_path = root.join("source.bin");
    std::fs::write(&source_path, b"owned picker source").unwrap();

    let owner = NativeOwner::default();
    let config = || FileWorkerConfig::production(executable.clone());
    let native = owner.acquire(&root, config()).unwrap();
    let repeated = owner.acquire(&root, config()).unwrap();
    assert!(Arc::ptr_eq(&native, &repeated));
    let lifecycle = native.lifecycle();
    eprintln!("thin picker actual startup snapshot={:?}", lifecycle.snapshot());
    let picker = FilePicker::default();
    let scope = ChoiceScope { identity_epoch: "fixture-epoch".into(), source_id: "fixture-source".into(),
        source_revision: "fixture-revision".into(), actor: TransferActor::ServerMember {
            member_id: "fixture-member".into(), device_id: "fixture-device".into() },
        storage_owner: "fixture-native-owner".into(), session_digest: [1; 32] };
    let admission = picker.begin().unwrap();
    let selected = picker.publish(&admission, &native, scope.clone(), FilePickPurpose::UploadSource,
        source_path.clone(), || Ok(())).unwrap();
    assert_eq!(selected.display_name, "source.bin");
    assert_eq!(selected.size_bytes, Some(19));
    let mut wrong = scope.clone(); wrong.session_digest = [2; 32];
    assert!(matches!(picker.take(&selected.reference, &wrong, FilePickPurpose::UploadSource),
        Err("remote.request_context_changed")));
    let HeldChoice::Source { mut source, native_locator } = picker.take(&selected.reference, &scope,
        FilePickPurpose::UploadSource).unwrap() else { panic!("source choice") };
    assert_eq!(native_locator, source_path);
    let snapshot = source.describe().unwrap();
    assert_eq!(source.read_chunk(&snapshot.object, 0, 19).unwrap(), b"owned picker source");
    assert!(matches!(picker.publish(&admission, &native, scope.clone(), FilePickPurpose::DownloadDestination,
        source_path, || Ok(())), Err("transfer.conflict")));
    let destination = root.join("new-download.bin");
    let selected = picker.publish(&admission, &native, scope.clone(), FilePickPurpose::DownloadDestination,
        destination.clone(), || Ok(())).unwrap();
    let HeldChoice::Destination(target) = picker.take(&selected.reference, &scope,
        FilePickPurpose::DownloadDestination).unwrap() else { panic!("destination choice") };
    target.verify().unwrap();
    assert_eq!(target.file_name, "new-download.bin");
    assert_eq!(target.parent_path, root);
    assert!(!destination.exists(), "picker qualification never creates staging or a target");
    drop(target); drop(source); drop(admission);
    picker.clear_unused();

    assert!(!owner.shutdown_until(Instant::now()), "live holders cannot count as joined");
    assert!(owner.acquire(&root, config()).is_err(), "closed admission cannot replace live worker");
    drop(repeated); drop(native);
    let stopped = owner.shutdown_until(Instant::now() + Duration::from_secs(10));
    let actual = lifecycle.snapshot();
    eprintln!("thin picker final stopped={stopped} snapshot={actual:?}");
    assert!(stopped);
    assert!(lifecycle.actual_exit());
    assert_eq!(actual.host_io_threads, 0);
    assert_eq!(actual.host_supervisor_threads, 0);
    assert_eq!(std::fs::read(root.join("source.bin")).unwrap(), b"owned picker source");
    eprintln!("owned picker fixture retained at {}", root.display());
}
