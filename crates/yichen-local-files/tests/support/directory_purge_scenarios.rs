#[path = "worker_a1_authorization.rs"]
mod authorization;
#[path = "worker_fixture.rs"]
mod fixture;
#[path = "directory_purge_fixture.rs"]
mod helpers;
#[path = "file_recycle_scenarios.rs"]
mod file_scenarios;

use helpers::{*, owner as local_actor};
use sha2::{Digest, Sha256};
use std::{ffi::OsString, fs, os::windows::{ffi::OsStringExt, fs::MetadataExt}, path::PathBuf,
    sync::{Arc, mpsc}, time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_local_files::*;

fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

#[test]
#[ignore = "T4-owned dedicated standalone Ready bootstrap, no native business or PG server start"]
fn prepare_directory_purge_owned_ready_fixture() { fixture::Fixture::prepare_directory_purge(); }

#[test]
#[ignore = "T4-owned dedicated Ready PG and next registered normal worker, owner purge only and original receipts"]
fn owner_directory_purge_bounds_native_steps_preserves_receipts_and_releases_fifo() {
    let fixture = fixture::Fixture::for_directory_purge();
    let registered_count = 257;
    for name in ["large/registered", "destination", "cancel", "readonly", "links", "replace/old", "unknown"] {
        fs::create_dir_all(fixture.files.join(name)).unwrap();
    }
    for index in 0..registered_count {
        fs::create_dir(fixture.files.join(format!("large/registered/folder-{index:04}"))).unwrap();
        fs::write(fixture.files.join(format!("cancel/file-{index:04}.bin")), b"cancel-body").unwrap();
    }
    fs::write(fixture.files.join("large/registered/folder-0000/body.bin"), b"manifested-body").unwrap();
    fs::write(fixture.files.join("readonly/body.bin"), b"readonly-body").unwrap();
    let mut readonly = fs::metadata(fixture.files.join("readonly/body.bin")).unwrap().permissions();
    readonly.set_readonly(true); fs::set_permissions(fixture.files.join("readonly/body.bin"), readonly).unwrap();
    fs::write(fixture.files.join("outside-link.bin"), b"outside-hardlink-body").unwrap();
    fs::hard_link(fixture.files.join("outside-link.bin"), fixture.files.join("links/link.bin")).unwrap();
    let outside_attributes = fs::metadata(fixture.files.join("outside-link.bin")).unwrap().file_attributes();
    fs::write(fixture.files.join("replace/old/body.bin"), b"old-original-body").unwrap();
    for name in ["first.bin", "second.bin"] { fs::write(fixture.files.join("unknown").join(name), b"unknown-body").unwrap(); }

    let owner = owner(&fixture.authorization); let remote = member(&fixture.authorization);
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("fixed next normal purge worker"));
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION);
    assert_eq!(manifest["build"]["worker_proof"], false); assert_eq!(manifest["build"]["read_diagnostics"], false);
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), fixture.authorization.clone(), fixture.binding(),
        FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let (root, owner_root) = fixture.enter_legal_files(&manager, &owner, Some("purge.private"), 990);
    let private_path = fixture.legal_private_path(&root.unwrap());
    let destination = child(&manager, &owner, &owner_root, "destination", 1001);
    let destination_target = bind(&manager, &owner, &destination, "purge.bind.destination", 1002);
    let large = child(&manager, &owner, &owner_root, "large", 1003);
    let large_target = bind(&manager, &owner, &large, "purge.bind.large", 1004);
    let registered = child(&manager, &owner, &large, "registered", 1005);
    bind(&manager, &owner, &registered, "purge.bind.registered", 1006);
    for (index, entry) in children(&manager, &owner, &registered, 1007).iter().enumerate() {
        bind(&manager, &owner, entry, &format!("purge.bind.folder.{index}"), 1007);
    }
    fixture.authorization.set_member_policy(ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        rule("purge-source", &large_target, vec![ServerFileAction::List, ServerFileAction::Delete]),
        rule("purge-target", &destination_target, vec![ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download]) ] }, "purge.policy");

    // The native owner manages a member's host-local result, not the member's
    // data on a different device. No remote result exposes the private token.
    let remote_large = manager.enter_published_directory(&remote, &large_target.directory_anchor, 1008).unwrap();
    let original = manager.mutate(&remote, &delete("purge.delete.large", &remote_large), 1009).unwrap();
    assert_eq!(original.state, LocalFileEffectState::Applied); assert!(original.recycle_id.is_none());
    let original_evidence = original_row(&fixture, "purge.delete.large");
    let original_items = source_rows(&fixture, "purge.delete.large");
    assert_eq!(original_items.len(), registered_count + 2);
    let large_recycled = recycled(&manager, &owner, "purge.delete.large");
    let large_request = request("purge.large.partial", &large_recycled);
    let (denied, denied_work) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(&remote, &large_request, &mut continue_purge, 1010));
    assert_eq!(denied, Err(FileError::Denied)); assert_eq!(denied_work.ipc_requests, 0);
    let mut added = false; let started = Instant::now();
    let (partial, purge_work) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(&owner, &large_request, &mut |progress| {
        if progress.inventory_complete && !added {
            fs::write(private_path.join(&large_recycled.recycle_id).join("new-child.bin"), b"unmanifested-child").unwrap(); added = true;
        }
        LocalFileRecyclePurgeControl::Continue
    }, 1011));
    let large_us = started.elapsed().as_micros(); let partial = partial.unwrap();
    assert!(added); assert_eq!(partial.effect.state, LocalFileEffectState::Applied);
    assert!(matches!(partial.outcome, Some(LocalFileRecyclePurgeOutcome::Partial { reason: LocalFileRecyclePurgeReason::NotEmpty, .. })));
    assert_eq!(partial.progress.manifested, (registered_count + 3) as u64);
    assert_eq!(partial.progress.removed + 1, partial.progress.manifested);
    assert_eq!(purge_work.commands.range_reads, 0); assert_eq!(purge_work.commands.list_requests, 0);
    assert_eq!(fs::read(private_path.join(&large_recycled.recycle_id).join("new-child.bin")).unwrap(), b"unmanifested-child");
    let (replayed, replay_work) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(&owner, &large_request, &mut continue_purge, 1012));
    assert_eq!(replayed.unwrap(), partial); assert_eq!(replay_work.ipc_requests, 0);
    assert_eq!(original_row(&fixture, "purge.delete.large"), original_evidence);
    assert_eq!(source_rows(&fixture, "purge.delete.large"), original_items);
    let (page, page_work) = yichen_file_worker::observe_worker_reads(|| manager.list_recycle(&owner, None, 64));
    let current = page.unwrap().entries.into_iter().find(|entry| entry.recycle_id == large_recycled.recycle_id).unwrap();
    assert_ne!(current.revision, large_recycled.revision);
    assert_eq!(page_work.commands.list_requests, 0); assert_eq!(page_work.commands.range_reads, 0);
    restore(&manager, &owner, &current, &destination, "purge.restore.partial", "partial-restored", 1013);
    assert_eq!(fs::read(fixture.files.join("destination/partial-restored/new-child.bin")).unwrap(), b"unmanifested-child");
    assert_eq!(manager.lookup_effect(&remote, "purge.delete.large").unwrap().unwrap(), original);
    let remaining_count: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.directory_effect_items WHERE operation_id='purge.restore.partial' AND phase='destination_applied'", &[]).unwrap().get(0);
    assert_eq!(remaining_count, 1, "a known purge removes only proven purged metadata from restore");
    let remote_destination = manager.enter_published_directory(&remote, &destination_target.directory_anchor, 1014).unwrap();
    let inherited = child(&manager, &remote, &remote_destination, "partial-restored", 1015);
    let body = child(&manager, &remote, &inherited, "new-child.bin", 1016);
    assert!(body.allowed_actions.contains(&ServerFileAction::Download));

    // A real cancellation boundary leaves the worker control loop free. The
    // intentional six-second no-reply hold is not a scheduler yield promise.
    let cancel = child(&manager, &owner, &owner_root, "cancel", 1020);
    manager.mutate(&owner, &delete("purge.delete.cancel", &cancel), 1021).unwrap();
    let cancel_recycled = recycled(&manager, &owner, "purge.delete.cancel");
    let cancel_request = request("purge.cancel", &cancel_recycled);
    let (write_tx, write_rx) = mpsc::channel(); let mut pending_write = None; let mut paused = false;
    let mut read_us = 0u128; let mut quiet_us = 0u128;
    let cancelled = manager.purge_recycle(&owner, &cancel_request, &mut |progress| {
        if progress.inventory_complete && !paused {
            paused = true;
            let started = Instant::now();
            assert!(children(&manager, &owner, &destination, 1022).iter().any(|entry| entry.display_name == "partial-restored"));
            read_us = started.elapsed().as_micros();
            let generation = manager.native_worker_snapshot().unwrap().generation.unwrap();
            let writer = manager.clone(); let write_owner = owner.clone(); let target = destination.clone(); let sent = write_tx.clone();
            pending_write = Some(std::thread::spawn(move || { let started = Instant::now();
                let result = late_write(&writer, &write_owner, &target, "purge.waiting-write", 1023);
                sent.send((result, started.elapsed().as_micros())).unwrap(); }));
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let queued: bool = fixture.connect_file().query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.effect_queue WHERE operation_id='purge.waiting-write' AND state='queued')", &[]).unwrap().get(0);
                if queued { break; }
                assert!(Instant::now() < deadline, "later owned write did not enter original FIFO");
                std::thread::sleep(Duration::from_millis(10));
            }
            let started = Instant::now(); std::thread::sleep(Duration::from_secs(6)); quiet_us = started.elapsed().as_micros();
            assert_eq!(manager.native_worker_snapshot().unwrap().generation.as_deref(), Some(generation.as_str()));
            assert!(write_rx.try_recv().is_err(), "purge still owns its original FIFO turn");
        }
        if progress.inventory_complete && progress.removed >= 2 {
            let current = manager.lookup_recycle_purge(&owner, "purge.cancel").unwrap().unwrap();
            let revision = current.revision().unwrap();
            let (denied, denied_work) = yichen_file_worker::observe_worker_reads(|| manager.cancel_recycle_purge(&remote, "purge.cancel", &revision));
            assert_eq!(denied, Err(FileError::Denied)); assert_eq!(denied_work.ipc_requests, 0);
            assert_eq!(manager.cancel_recycle_purge(&owner, "purge.cancel", &"0".repeat(64)), Err(FileError::Conflict));
            let (requested, cancel_work) = yichen_file_worker::observe_worker_reads(|| manager.cancel_recycle_purge(&owner, "purge.cancel", &revision));
            assert!(requested.unwrap().cancellation_requested); assert_eq!(cancel_work.ipc_requests, 0);
        }
        LocalFileRecyclePurgeControl::Continue
    }, 1024).unwrap();
    assert!(paused); assert!(matches!(cancelled.outcome, Some(LocalFileRecyclePurgeOutcome::Cancelled { removed: 2, .. })));
    assert!(cancelled.cancellation_requested);
    pending_write.take().unwrap().join().unwrap();
    let (write, write_wait_us) = write_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(write.state, LocalFileEffectState::Applied);
    assert!(write.accepted_sequence > cancelled.effect.accepted_sequence);
    let (receipt, work) = yichen_file_worker::observe_worker_reads(|| manager.lookup_recycle_purge(&owner, "purge.cancel"));
    assert_eq!(receipt.unwrap().unwrap(), cancelled); assert_eq!(work.ipc_requests, 0);
    let cancel_current = recycled(&manager, &owner, "purge.delete.cancel");
    restore(&manager, &owner, &cancel_current, &destination, "purge.restore.cancel", "cancel-restored", 1025);
    assert_eq!(fs::read_dir(fixture.files.join("destination/cancel-restored")).unwrap().count(), registered_count - 2);

    let restored_partial = child(&manager, &owner, &destination, "partial-restored", 1026);
    manager.mutate(&owner, &delete("purge.delete.partial-again", &restored_partial), 1027).unwrap();
    let repeated = recycled(&manager, &owner, "purge.delete.partial-again");
    assert_ne!(repeated.recycle_id, large_recycled.recycle_id);
    let page = manager.list_recycle(&owner, None, 64).unwrap();
    assert!(page.entries.iter().any(|entry| entry.operation_id == "purge.delete.partial-again"));
    assert!(!page.entries.iter().any(|entry| entry.operation_id == "purge.delete.large"));
    let repeated_purge = manager.purge_recycle(&owner, &request("purge.partial-again", &repeated), &mut continue_purge, 1028).unwrap();
    assert!(matches!(repeated_purge.outcome, Some(LocalFileRecyclePurgeOutcome::Completed { removed: 2, .. })));
    assert_eq!(original_row(&fixture, "purge.delete.large"), original_evidence);
    assert_eq!(source_rows(&fixture, "purge.delete.large"), original_items);
    assert_eq!(manager.lookup_effect(&remote, "purge.delete.large").unwrap().unwrap(), original);

    let readonly = child(&manager, &owner, &owner_root, "readonly", 1030);
    manager.mutate(&owner, &delete("purge.delete.readonly", &readonly), 1031).unwrap();
    let readonly_recycled = recycled(&manager, &owner, "purge.delete.readonly");
    let refused = manager.purge_recycle(&owner, &request("purge.readonly", &readonly_recycled), &mut continue_purge, 1032).unwrap();
    assert!(matches!(refused.outcome, Some(LocalFileRecyclePurgeOutcome::Partial { reason: LocalFileRecyclePurgeReason::ReadOnly, removed: 0, .. })));
    assert_eq!(fs::read(private_path.join(&readonly_recycled.recycle_id).join("body.bin")).unwrap(), b"readonly-body");
    assert!(fs::metadata(private_path.join(&readonly_recycled.recycle_id).join("body.bin")).unwrap().permissions().readonly());
    assert_eq!(late_write(&manager, &owner, &destination, "purge.after-readonly", 1033).state, LocalFileEffectState::Applied);

    let links = child(&manager, &owner, &owner_root, "links", 1040);
    manager.mutate(&owner, &delete("purge.delete.links", &links), 1041).unwrap();
    let links_recycled = recycled(&manager, &owner, "purge.delete.links");
    let completed = manager.purge_recycle(&owner, &request("purge.links", &links_recycled), &mut continue_purge, 1042).unwrap();
    assert!(matches!(completed.outcome, Some(LocalFileRecyclePurgeOutcome::Completed { removed: 2, quarantined_metadata: 0 })));
    assert_eq!(fs::read(fixture.files.join("outside-link.bin")).unwrap(), b"outside-hardlink-body");
    assert_eq!(fs::metadata(fixture.files.join("outside-link.bin")).unwrap().file_attributes(), outside_attributes);
    assert!(!private_path.join(&links_recycled.recycle_id).exists());

    let replacement = child(&manager, &owner, &owner_root, "replace", 1050);
    bind(&manager, &owner, &replacement, "purge.bind.replace", 1051);
    let old = child(&manager, &owner, &replacement, "old", 1052); bind(&manager, &owner, &old, "purge.bind.old", 1053);
    manager.mutate(&owner, &delete("purge.delete.replace", &replacement), 1054).unwrap();
    let replaced_recycled = recycled(&manager, &owner, "purge.delete.replace"); let mut changed = false;
    let partial = manager.purge_recycle(&owner, &request("purge.replaced", &replaced_recycled), &mut |progress| {
        if progress.inventory_complete && !changed {
            fs::rename(private_path.join(&replaced_recycled.recycle_id).join("old"), fixture.files.join("saved-original-dir")).unwrap();
            fs::create_dir(private_path.join(&replaced_recycled.recycle_id).join("old")).unwrap();
            fs::write(private_path.join(&replaced_recycled.recycle_id).join("old/new.bin"), b"replacement-body").unwrap(); changed = true;
        }
        LocalFileRecyclePurgeControl::Continue
    }, 1055).unwrap();
    assert!(changed); assert!(matches!(partial.outcome, Some(LocalFileRecyclePurgeOutcome::Partial {
        reason: LocalFileRecyclePurgeReason::VersionChanged, removed: 0, .. })));
    assert_eq!(fs::read(fixture.files.join("saved-original-dir/body.bin")).unwrap(), b"old-original-body");
    let selected = recycled(&manager, &owner, "purge.delete.replace");
    let cleared = manager.purge_recycle(&owner, &request("purge.replaced.explicit-next", &selected), &mut continue_purge, 1056).unwrap();
    assert!(matches!(cleared.outcome, Some(LocalFileRecyclePurgeOutcome::Completed { quarantined_metadata: 1, .. })));
    assert_eq!(fs::read(fixture.files.join("saved-original-dir/body.bin")).unwrap(), b"old-original-body");
    assert!(!children(&manager, &owner, &owner_root, 1057).iter().any(|entry| entry.display_name == "saved-original-dir"));

    let unknown = child(&manager, &owner, &owner_root, "unknown", 1060);
    bind(&manager, &owner, &unknown, "purge.bind.unknown", 1061);
    manager.mutate(&owner, &delete("purge.delete.unknown", &unknown), 1062).unwrap();
    let unknown_recycled = recycled(&manager, &owner, "purge.delete.unknown");
    let unknown_request = request("purge.unknown", &unknown_recycled); let fault = NativeStepReceiptFailure::install(&fixture);
    assert_eq!(manager.purge_recycle(&owner, &unknown_request, &mut continue_purge, 1063), Err(FileError::EffectUncertain));
    drop(fault);
    let uncertain = manager.lookup_recycle_purge(&owner, "purge.unknown").unwrap().unwrap();
    assert_eq!(uncertain.effect.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(uncertain.outcome, Some(LocalFileRecyclePurgeOutcome::ReconcileRequired));
    fs::rename(private_path.join(&unknown_recycled.recycle_id), fixture.files.join("escaped-unknown-dir")).unwrap();
    let survivor = fs::read_dir(fixture.files.join("escaped-unknown-dir")).unwrap().next().unwrap().unwrap().path();
    fs::rename(survivor, fixture.files.join("escaped-unknown-file.bin")).unwrap();
    fs::create_dir(private_path.join(&unknown_recycled.recycle_id)).unwrap();
    let listed = children(&manager, &owner, &owner_root, 1064);
    assert!(!listed.iter().any(|entry| matches!(entry.display_name.as_str(), "escaped-unknown-dir" | "escaped-unknown-file.bin")));
    let (same, same_work) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(&owner, &unknown_request, &mut continue_purge, 1065));
    assert_eq!(same.unwrap(), uncertain); assert_eq!(same_work.ipc_requests, 0);
    let (fresh, fresh_work) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(&owner,
        &request("purge.unknown.forbidden-new", &unknown_recycled), &mut continue_purge, 1066));
    assert_eq!(fresh, Err(FileError::StaleReference)); assert_eq!(fresh_work.ipc_requests, 0);
    let (restored, restore_work) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle(&owner,
        &LocalFileRecycleRestoreRequest { operation_id: "purge.unknown.forbidden-restore".into(), recycle_id: unknown_recycled.recycle_id,
            expected_revision: unknown_recycled.revision, parent_ref: destination.entry_ref.clone(), name: "forbidden".into() }, 1067));
    assert_eq!(restored, Err(FileError::StaleReference)); assert_eq!(restore_work.ipc_requests, 0);
    assert_eq!(fs::read(fixture.files.join("escaped-unknown-file.bin")).unwrap(), b"unknown-body");
    let later = late_write(&manager, &owner, &destination, "purge.after-unknown", 1068);
    assert_eq!(later.state, LocalFileEffectState::Applied); assert!(later.accepted_sequence > uncertain.effect.accepted_sequence);
    file_scenarios::prove_new_file_manifest_original_restore_and_owner_management(&fixture, &manager, &owner, &remote,
        &owner_root, &destination, &private_path);
    idle(&manager); let stop_us = stop(manager);
    println!("{}", serde_json::json!({"purge_gate":"owned-directory-purge","registered_metadata":registered_count+2,
        "manifested":registered_count+3,"large_partial_wall_us":large_us,"read_during_purge_us":read_us,
        "intentional_keepalive_quiet_us":quiet_us,"later_write_wait_us":write_wait_us,"actual_worker_stop_us":stop_us,
        "keepalive_evidence":"same generation over >5s with no native reply; not raw Pong telemetry",
        "fifo_boundary":"original turn held; later write released by cancelled terminal",
        "normal_worker":manifest["build"],"original_unknown_operation":uncertain.effect.operation_id}));
}
use super::*;
