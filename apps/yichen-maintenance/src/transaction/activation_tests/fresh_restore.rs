use super::*;
use std::{collections::BTreeSet, process::Command};

const WITNESS: &str = "round_fresh_restore_owner.py";

fn project_root() -> PathBuf {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"));
    tree::canonical_root(app.parent().unwrap().parent().unwrap()).unwrap()
}

fn owner_process(root: &Path, phase: &str) -> serde_json::Value {
    run_owner_script(root, phase, WITNESS)
}

fn run_owner_script(root: &Path, phase: &str, script: &str) -> serde_json::Value {
    let project = project_root();
    let python = tree::canonical_root(&project.join("var/build-tools/beichen-sidecar/venv/Scripts")).unwrap().join("python.exe");
    tree::safe_file(&python).expect("prepared sidecar Python");
    let temp = root.join("worker-temp");
    if !temp.exists() { fs::create_dir(&temp).unwrap(); }
    let result = Command::new(python)
        .arg("-IB").arg(project.join("tools/verify").join(script))
        .arg(phase).arg(root).current_dir(root)
        .env("TEMP", &temp).env("TMP", &temp).env("TMPDIR", &temp)
        .output().expect("run separate synthetic owner process");
    assert!(result.status.success(), "owner {phase}: {}", String::from_utf8_lossy(&result.stderr));
    let receipt: serde_json::Value = serde_json::from_slice(&result.stdout).expect("one filtered owner receipt");
    assert_eq!(receipt["phase"], phase);
    receipt
}

fn emit_receipt(receipt: &serde_json::Value) {
    if let Some(path) = std::env::var_os("YICHEN_ARTIFACT_EVIDENCE") {
        let evidence = tree::canonical_root(Path::new(&path)).unwrap();
        let managed = project_root().join(".tmp/managed-runs");
        assert!(evidence.ends_with("evidence") && evidence.parent().and_then(Path::parent) == Some(managed.as_path()));
        let output = fs::OpenOptions::new().write(true).create_new(true)
            .open(evidence.join("fresh-owner-readback.json")).expect("new managed evidence file");
        serde_json::to_writer_pretty(&output, receipt).expect("write filtered receipt");
        output.sync_all().expect("persist filtered receipt");
    }
    println!("ROUND-FRESH-RESTORE:{receipt}");
}

#[test]
#[ignore = "requires prepared Windows Python sidecar; creates only isolated cross-owner test data"]
fn fresh_owners_cold_read_native_data_only_backup() {
    crate::manifest::p17_bootstrap::with_historical_browser_support(|support| {
        let fixture = Fixture::new();
        let request = browser_module_v2_same_contract_request(&fixture, Some(support));
        let created = owner_process(&fixture.0, "save");
        let cold = owner_process(&fixture.0, "reopen");
        assert_eq!(created["state"], cold["state"]);

        // The real maintenance transaction runs with inert program bytes. Only
        // the inspector, dependency verdict and post-transaction launch are fixtures.
        let journal = activate_inert(&request).expect("native cold DataOnlyV2 snapshot");
        assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        let session = request.journal_path();
        let session = session.parent().unwrap();
        let inventory = verify_snapshot(session, &journal).expect("original recovery point verifies");
        let scope = BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1;
        assert_eq!(inventory.data_scope, scope);
        assert!(journal.recovery_point.is_some() && inventory.program.is_empty());
        let members = inventory.data.iter().map(|file| file.path.as_str()).collect::<BTreeSet<_>>();
        for member in created["required_members"].as_array().unwrap() {
            let member = member.as_str().unwrap();
            assert!(members.contains(member), "missing protected member: {member}");
        }
        let profile = format!("identities/{}/browser-module-v2/profile", "a".repeat(64));
        assert!(!session.join("old-data").join(&profile).exists());
        assert_eq!(fs::read(request.data_root.join(&profile).join("opaque.marker")).unwrap(), b"local profile marker");
        assert!(fixture.0.join("external-webview/opaque.marker").is_file());
        assert!(!session.join("old-data/external-webview").exists());
        assert!(!session.join("old-data/resource-data").exists());
        assert!(request.installation_root().join("resource-data/opaque.bin").is_file());

        // Materialize for owner readback with the same checked NTFS copier,
        // never open the recovery point for writes or replace any live Data.
        let witness = fixture.0.join("witness/data");
        fs::create_dir(witness.parent().unwrap()).unwrap();
        let private = tree::create_private_copy_target(&witness).unwrap();
        tree::copy_scoped_cold_data(&session.join("old-data"), &witness, &private, scope.snapshot_scope())
            .expect("native snapshot materialization into a separate empty witness");
        verify_unchanged_data_against(&witness, &inventory, true).expect("match the original protected inventory");
        let snapshot = owner_process(&fixture.0, "snapshot-readback");
        assert_eq!(cold["state"], snapshot["state"]);

        let restored = owner_process(&fixture.0, "notebook-restore");
        let restore_read = owner_process(&fixture.0, "notebook-restored-reopen");
        assert_eq!(cold["state"]["beichen_notebook"], restore_read["state"]["beichen_notebook"]);
        let pids = [&created, &cold, &snapshot, &restored, &restore_read].map(|reply| reply["pid"].as_u64().unwrap());
        assert_eq!(pids.into_iter().collect::<BTreeSet<_>>().len(), 5);

        emit_receipt(&serde_json::json!({
            "cold_owner_process_ids": pids,
            "data_only_v2_verified_members": members.len(),
            "scope": scope,
            "inventory_sha256": journal.inventory_sha256,
            "snapshot_state": snapshot["state"],
            "notebook_restore_receipt": restored["state"],
            "data_only_materialization_is_not_a_product_restore_command": true,
            "managed_browser_profile_retained_in_place": true,
            "external_webview_and_resource_data_outside_snapshot": true,
            "authenticated_desktop_readback_performed": false,
        }));
    });
}

#[cfg(windows)]
#[test]
#[ignore = "managed run only; requires a pinned predecessor and installed target sidecars"]
fn packaged_sidecars_read_legacy_then_reopen_distinct_data_after_cold_copy() {
    let evidence = tree::canonical_root(Path::new(&std::env::var_os("YICHEN_ARTIFACT_EVIDENCE").unwrap())).unwrap();
    let managed = project_root().join(".tmp/managed-runs");
    assert!(evidence.ends_with("evidence") && evidence.parent().and_then(Path::parent) == Some(managed.as_path()));
    crate::manifest::p17_bootstrap::with_historical_browser_support(|support| {
        let fixture = Fixture::new();
        let request = browser_module_v2_same_contract_request(&fixture, Some(support));
        let run = |phase| run_owner_script(&fixture.0, phase, "packaged_restore_owners.py");
        let seeded = run("legacy-save");
        let cold = run("legacy-reopen");
        assert_eq!(seeded["state"], cold["state"]);

        // The transaction fixture supplies only the snapshot. The worker
        // executables are pinned separately and never open the recovery point.
        let journal = activate_inert(&request).expect("cold snapshot of both stopped workers");
        assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        let path = request.journal_path();
        let session = path.parent().unwrap();
        let inventory = verify_snapshot(session, &journal).unwrap();
        let scope = BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1;
        assert!(inventory.program.is_empty());
        assert_eq!(inventory.data_scope, scope);
        let files: BTreeSet<_> = inventory.data.iter().map(|file| file.path.as_str()).collect();
        for path in seeded["required_members"].as_array().unwrap() {
            assert!(files.contains(path.as_str().unwrap()), "missing old data member: {path}");
        }
        let changed = run("target-write");
        assert_ne!(changed["state"], cold["state"]);
        let witness = fixture.0.join("witness/data");
        fs::create_dir(witness.parent().unwrap()).unwrap();
        let private = tree::create_private_copy_target(&witness).unwrap();
        tree::copy_scoped_cold_data(&session.join("old-data"), &witness, &private, scope.snapshot_scope()).unwrap();
        verify_unchanged_data_against(&witness, &inventory, true).unwrap();
        let restored = run("legacy-witness");
        assert_eq!(restored["state"], cold["state"]);
        let new = run("target-reopen");
        assert_eq!(changed["state"], new["state"]);
        verify_snapshot(session, &journal).expect("no writes into the original backup");
        let receipt = serde_json::json!({
            "owner_processes": [seeded, cold, changed, restored, new],
            "scope":scope, "backup_files":files.len(), "inventory_sha256":journal.inventory_sha256,
            "snapshot_reverified":true, "inert_program_fixture":true,
            "product_upgrade_or_rollback":false, "real_account_or_provider":false,
        });
        let output = fs::OpenOptions::new().write(true).create_new(true)
            .open(evidence.join("cold-packaged-owners.json")).unwrap();
        serde_json::to_writer_pretty(&output, &receipt).unwrap();
        output.sync_all().unwrap();
    });
}

// Keep the database owner in its own test binary. The updater must not acquire
// Xingshi dependencies or invoke an owner against the pristine recovery point.
#[cfg(windows)]
#[test]
#[ignore = "paired offline owner test; requires a managed run and packaged PostgreSQL 17"]
fn stopped_knowledge_survives_native_data_only_materialization() {
    use std::process::Stdio;
    use std::io::Write;

    let name = std::env::var("YICHEN_TEST_KNOWLEDGE_WORKER").expect("paired libtest filename");
    let suffix = name.strip_prefix("yichen_xingshi_runtime-")
        .and_then(|s| s.strip_suffix(".exe")).expect("Xingshi libtest");
    assert!(suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit()));
    let test_bin = std::env::current_exe().unwrap();
    let worker = test_bin.parent().unwrap().join(name);
    tree::safe_file(&worker).expect("a regular sibling test binary");
    let evidence = tree::canonical_root(Path::new(&std::env::var_os("YICHEN_ARTIFACT_EVIDENCE").unwrap())).unwrap();
    assert!(evidence.ends_with("evidence") &&
        evidence.parent().and_then(Path::parent) == Some(project_root().join(".tmp/managed-runs").as_path()));
    crate::manifest::p17_bootstrap::with_historical_browser_support(|support| {
        let fixture = Fixture::new();
        let request = browser_module_v2_same_contract_request(&fixture, Some(support));
        let secret = new_session_id();
        let run_owner = |phase: &str| {
            let mut child = Command::new(&worker)
                .args(["--ignored", "--exact", "--nocapture",
                    "backup::memory_payload_audit_tests::maintenance_cold_knowledge_owner"])
                .current_dir(&fixture.0)
                .env("YICHEN_TEST_KNOWLEDGE_PHASE", phase)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
                .spawn().unwrap();
            let pid = child.id();
            child.stdin.take().unwrap().write_all(secret.as_bytes()).unwrap();
            let result = child.wait_with_output().unwrap();
            assert!(result.status.success(), "owner {phase}: {}", String::from_utf8_lossy(&result.stderr));
            assert!(String::from_utf8_lossy(&result.stdout).contains("test result: ok. 1 passed;"));
            pid
        };
        let seeded = run_owner("seed-v6");
        let journal = activate_inert(&request).expect("DataOnlyV2 with a real stopped cluster");
        assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
        let path = request.journal_path();
        let session = path.parent().unwrap();
        let inventory = verify_snapshot(session, &journal).unwrap();
        assert!(inventory.program.is_empty());
        let scope = BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1;
        assert_eq!(inventory.data_scope, scope);
        let files: BTreeSet<_> = inventory.data.iter().map(|entry| entry.path.as_str())
            .filter(|path| path.starts_with("postgres/cluster/")).collect();
        assert!(files.contains("postgres/cluster/PG_VERSION"));
        assert!(files.contains("postgres/cluster/global/pg_control"));
        assert!(files.iter().any(|s| s.starts_with("postgres/cluster/base/")));
        assert!(!files.contains("postgres/cluster/postmaster.pid"));

        // Deliberately change the live fixture first; a fallback to it cannot
        // satisfy the V6 witness. Verify the snapshot again after both reads.
        let migrated = run_owner("upgrade-v8");
        let witness = fixture.0.join("witness/data");
        fs::create_dir(witness.parent().unwrap()).unwrap();
        let private = tree::create_private_copy_target(&witness).unwrap();
        tree::copy_scoped_cold_data(&session.join("old-data"), &witness, &private, scope.snapshot_scope()).unwrap();
        verify_unchanged_data_against(&witness, &inventory, true).unwrap();
        let old = run_owner("read-witness-v6");
        let latest = run_owner("reopen-v8");
        verify_snapshot(session, &journal).expect("immutable V6 recovery point after V8 reopen");
        let receipt = serde_json::json!({
            "owner_processes": {"seed_v6":seeded, "upgrade_v8":migrated, "witness_v6":old, "reopen_v8":latest},
            "inventory_sha256": journal.inventory_sha256, "postgres_members":files.len(), "scope":scope,
            "witness_revision":1, "upgraded_revision":2, "snapshot_reverified":true,
            "inert_program_fixture":true, "product_upgrade_or_rollback":false,
        });
        let output = fs::OpenOptions::new().write(true).create_new(true)
            .open(evidence.join("cold-knowledge.json")).unwrap();
        serde_json::to_writer_pretty(&output, &receipt).unwrap();
        output.sync_all().unwrap();
    });
}
