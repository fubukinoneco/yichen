use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use yichen_contracts::{
    MOD_REPOSITORY_SCHEMA_VERSION, ModPackageKind, ModPackageManifest, ModPendingInstallRecord,
    ModPendingInstallStatus,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

use super::model::*;
use super::tests::{evidence, feature, material};
use crate::{ModStoreErrorKind, OwnedArchiveBinding, OwnedArchiveReceipt, PostgresModStore, mod_store_migration_set, sha256_hex};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

fn owner() -> RuntimeOwnerIdentity {
    RuntimeOwnerIdentity {
        person_id: "owner.person".to_owned(),
        workspace_id: "workspace.personal".to_owned(),
    }
}

fn pending_record(id: &str, version: &str, bytes: &[u8]) -> ModPendingInstallRecord {
    ModPendingInstallRecord {
        pending_id: id.to_owned(),
        package: ModPackageManifest {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            package_id: "user.runtime-package".to_owned(),
            package_kind: ModPackageKind::Component,
            display_name: "Runtime fixture".to_owned(),
            version_label: version.to_owned(),
            description: "Isolated database test material".to_owned(),
            zip_sha256: sha256_hex(bytes),
            zip_size_bytes: bytes.len() as u64,
            install_handbook_ref: "handbooks/component_install.md".to_owned(),
        },
        zip_reference_id: format!("zip.{id}"),
        status: ModPendingInstallStatus::NeedsLlmReview,
        imported_at_unix_ms: 1,
        llm_install_notes: None,
    }
}

fn add_pending(store: &PostgresModStore, id: &str, version: &str, bytes: &[u8]) {
    store
        .add_pending_install(&pending_record(id, version, bytes))
        .expect("pending metadata");
}

fn review_and_confirm(
    store: &PostgresModStore,
    id: &str,
    material: &RuntimePackageMaterial,
    zip: &[u8],
) -> RuntimeLocalConfirmation {
    store
        .freeze_runtime_pending(&owner(), id, material, zip, 2)
        .expect("freeze original pending bytes");
    let mut review = evidence(&format!("review:{id}"));
    review.material.original_request["business_input"] = json!({"package_review":{"pending_id":id,
        "zip_sha256":sha256_hex(zip),"version_digest":material.version_digest,"permissions_digest":material.permissions_digest().unwrap()}});
    store
        .record_runtime_review_material(&owner(), id, &review.material)
        .expect("durable original material before ACK");
    assert_eq!(
        store
            .runtime_review_material(&owner(), &review.material.review_id)
            .unwrap(),
        review.material
    );
    let confirmation = RuntimeLocalConfirmation {
        confirmation_id: format!("confirm:{id}"),
        review_id: review.material.review_id.clone(),
        pending_id: id.to_owned(),
        zip_sha256: sha256_hex(zip),
        version_digest: material.version_digest.clone(),
        permissions_digest: material.permissions_digest().unwrap(),
        approved_features: vec![feature("read")],
        confirmed_previous_head: store
            .runtime_activation_expectation(&owner(), &material.component_id)
            .unwrap()
            .previous_head,
        confirmed_at_unix_ms: 12,
    };
    let material_only = store.runtime_saved_reviews(&owner(), id, 1, None).unwrap();
    assert_eq!(material_only.reviews.len(), 1);
    assert!(!material_only.reviews[0].accepted_ack_stored);
    assert_eq!(
        material_only.reviews[0].review_id,
        review.material.review_id
    );
    assert!(
        store
            .confirm_runtime_install(&owner(), &confirmation)
            .is_err(),
        "saved material without the original ACK is not installable"
    );
    assert!(
        store
            .runtime_saved_confirmations(&owner(), id, &review.material.review_id, 1, None)
            .unwrap()
            .confirmations
            .is_empty()
    );
    let other_owner = RuntimeOwnerIdentity {
        person_id: "other.person".to_owned(),
        ..owner()
    };
    assert!(
        store
            .runtime_saved_reviews(&other_owner, id, 1, None)
            .is_err()
    );
    assert!(store.runtime_saved_reviews(&owner(), id, 0, None).is_err());
    let after = RuntimeSavedReviewCursor {
        collected_at_unix_ms: review.material.collected_at_unix_ms,
        review_id: review.material.review_id.clone(),
    };
    assert!(
        store
            .runtime_saved_reviews(&owner(), id, 1, Some(&after))
            .unwrap()
            .reviews
            .is_empty()
    );
    store
        .record_runtime_review(&owner(), id, &review)
        .expect("native-owner review persistence");
    assert!(
        store
            .runtime_saved_reviews(&owner(), id, 1, None)
            .unwrap()
            .reviews[0]
            .accepted_ack_stored
    );
    store
        .confirm_runtime_install(&owner(), &confirmation)
        .expect("exact trusted local confirmation");
    let saved = store
        .runtime_saved_confirmations(&owner(), id, &review.material.review_id, 1, None)
        .unwrap();
    assert_eq!(saved.confirmations.len(), 1);
    assert_eq!(saved.confirmations[0].confirmation, confirmation);
    assert!(saved.confirmations[0].receipt.is_none());
    confirmation
}

fn admission(
    id: &str,
    kind: RuntimePinKind,
    parent: Option<&str>,
    generation: u64,
    host: &str,
    session: &str,
) -> RuntimePinAdmission {
    RuntimePinAdmission {
        pin_id: id.to_owned(),
        component_id: "user.runtime-test".to_owned(),
        expected_generation: generation,
        kind,
        parent_pin_id: parent.map(str::to_owned),
        host_session_ref: host.to_owned(),
        session_ref: session.to_owned(),
        admitted_at_unix_ms: 20,
    }
}

#[test]
#[ignore = "requires prepared PostgreSQL Windows runtime; creates an exclusively owned isolated cluster"]
fn runtime_v4_nonempty_upgrade_atomic_activation_pins_drain_and_abnormal_history() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PG runtime"))
            .canonicalize()
            .expect("canonical prepared runtime");
    let boundary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("crate workspace boundary");
    let root = boundary.join(format!(
        "modstore-v4-fixture-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("new exclusively owned fixture directory");
    let root = root.canonicalize().expect("canonical fixture");
    assert!(root.starts_with(&boundary));
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("test credential");
    let cluster = root.join("cluster");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated PG");

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().expect("catalog");
        let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("workspace key");
        catalog
            .ensure_workspace_database(&key)
            .expect("workspace DB");
        let target = DatabaseTarget::workspace(&key);
        let all = mod_store_migration_set().expect("current migration");
        let v4 = MigrationSet::new(all.module().clone(), all.migrations()[..4].to_vec())
            .expect("unchanged historical v4");
        let old = MigrationSet::new(all.module().clone(), all.migrations()[..3].to_vec())
            .expect("unchanged historical v3");
        let empty_key = WorkspaceDatabaseKey::new("e".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&empty_key).unwrap();
        let empty_target = DatabaseTarget::workspace(&empty_key);
        assert_eq!(
            catalog
                .migration_status(&empty_target, &all)
                .unwrap()
                .pending_versions,
            vec![1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            catalog
                .apply_migrations(&empty_target, &all)
                .unwrap()
                .current_version,
            6
        );
        catalog
            .apply_migrations(&target, &old)
            .expect("original v3");
        let mut inspect = catalog.connect(&target).expect("inspection connection");
        inspect.execute("INSERT INTO yichen_mod_store.installed_packages (
            installed_id,package_id,package_kind,display_name,display_name_unique,display_name_was_renamed,
            package_manifest_json,installed_at_unix_ms,active)
            VALUES ('legacy.installed','legacy.component','component','Legacy','Legacy',FALSE,'{}',1,TRUE)",&[])
            .expect("nonempty legacy installation row");
        let old_history = inspect
            .query(
                "SELECT version,checksum FROM yichen_runtime.schema_migrations
            WHERE module_name='yichen.modstore' ORDER BY version",
                &[],
            )
            .unwrap()
            .into_iter()
            .map(|row| (row.get::<_, i32>(0), row.get::<_, String>(1)))
            .collect::<Vec<_>>();
        let applied = catalog
            .apply_migrations(&target, &v4)
            .expect("nonempty v3 to v4");
        assert_eq!(applied.applied_versions, vec![4]);
        let history = inspect
            .query(
                "SELECT version,checksum FROM yichen_runtime.schema_migrations
            WHERE module_name='yichen.modstore' ORDER BY version",
                &[],
            )
            .unwrap();
        for (row, original) in history.iter().take(3).zip(&old_history) {
            assert_eq!((row.get::<_, i32>(0), row.get::<_, String>(1)), *original);
        }
        let legacy=inspect.query_one("SELECT display_name,active FROM yichen_mod_store.installed_packages WHERE installed_id='legacy.installed'",&[]).unwrap();
        assert_eq!(legacy.get::<_, &str>(0), "Legacy");
        assert!(legacy.get::<_, bool>(1));
        let v5 = MigrationSet::new(all.module().clone(), all.migrations()[..5].to_vec()).unwrap();
        let plugin_upgrade = catalog.apply_migrations(&target, &v5).expect("v4 to v5");
        assert_eq!(plugin_upgrade.applied_versions, vec![5]);
        inspect.batch_execute("INSERT INTO yichen_mod_store.repositories
            (repository_id,kind,display_name,enabled) VALUES ('fixture.local','local_import','Fixture',TRUE);
            INSERT INTO yichen_mod_store.repository_packages
            (repository_id,package_id,package_kind,display_name,version_label,package_manifest_json,
             search_text,zip_sha256,zip_size_bytes,published_at_unix_ms)
            VALUES ('fixture.local','example.plugin','conversation_plugin','Plugin','1','{}',
                    'plugin',repeat('a',64),1,1);")
            .expect("v5 permits a distinct plugin inventory row without activating it");
        let kind: String = inspect.query_one("SELECT package_kind FROM yichen_mod_store.repository_packages
            WHERE repository_id='fixture.local' AND package_id='example.plugin'", &[]).unwrap().get(0);
        assert_eq!(kind, "conversation_plugin");
        assert_eq!(catalog.apply_migrations(&target, &all).expect("v5 to v6").applied_versions, vec![6]);
        assert!(
            catalog
                .apply_migrations(&target, &all)
                .unwrap()
                .applied_versions
                .is_empty()
        );
        let store = PostgresModStore::new(catalog.connect(&target).expect("store connection"));
        for (index, kind, handbook, active) in [
            (1_u32, ModPackageKind::ConversationPlugin, "handbooks/conversation_plugin_install.md", false),
            (2, ModPackageKind::BeichenCapabilityProtocol, "handbooks/beichen_capability_protocol_install.md", true),
        ] {
            let pending_id = format!("pending.archive.{index}");
            let mut record = pending_record(&pending_id, "1.0.0", b"fixture archive bytes");
            record.package.package_kind = kind;
            record.package.install_handbook_ref = handbook.into();
            record.package.package_id = format!("user.archive.{index}");
            store.stage_owned_archive_import(&owner(), &record, b"fixture archive bytes").unwrap();
            store.stage_owned_archive_import(&owner(), &record, b"fixture archive bytes").unwrap();
            assert_eq!(store.pending_owned_archive_zip(&owner(), &pending_id).unwrap(), b"fixture archive bytes");
            let foreign = RuntimeOwnerIdentity { person_id: "foreign.person".into(), ..owner() };
            assert_eq!(store.pending_owned_archive_zip(&foreign, &pending_id).unwrap_err().kind(), ModStoreErrorKind::Unauthorized);
            let binding = OwnedArchiveBinding { pending_id: pending_id.clone(), package_kind: kind,
                package_id: record.package.package_id.clone(), version: record.package.version_label.clone(),
                zip_sha256: record.package.zip_sha256.clone(), owner_content_sha256: "9".repeat(64), handbook_ref: handbook.into(),
                members: vec![RuntimeMemberDigest { path: "manifest.json".into(), sha256: "3".repeat(64), size_bytes: 7 }] };
            let mut original = evidence(&format!("review:archive.{index}"));
            original.material.original_request["business_input"] = json!({"package_review":{"owned_archive": binding}});
            let delivery_id = format!("{index:032x}");
            assert!(store.begin_owned_archive_delivery(&owner(), &binding, &original.material.review_id, &delivery_id, 50).is_err());
            store.record_owned_archive_review_material(&owner(), &binding, &original.material).unwrap();
            assert!(!store.owned_archive_reviews(&owner(), &pending_id).unwrap()[0].accepted_ack_stored);
            assert!(store.begin_owned_archive_delivery(&owner(), &binding, &original.material.review_id, &delivery_id, 50).is_err());
            store.accept_owned_archive_review(&owner(), &binding, &original).unwrap();
            let start = store.begin_owned_archive_delivery(&owner(), &binding, &original.material.review_id, &delivery_id, 50).unwrap();
            assert!(store.begin_owned_archive_delivery(&owner(), &binding, &original.material.review_id, &"8".repeat(32), 51).is_err());
            assert_eq!(store.owned_archive_delivery(&owner(), &pending_id).unwrap(), Some((start.clone(), None)));
            assert!(store.owned_archive_delivery(&foreign, &pending_id).unwrap().is_none());
            let receipt = OwnedArchiveReceipt { delivery_id: delivery_id.clone(), package_kind: kind,
                package_id: binding.package_id.clone(), version: binding.version.clone(), owner_content_sha256: binding.owner_content_sha256.clone(),
                owner_record_ref: format!("owner.archive.{index}"), active };
            let mut wrong = receipt.clone();
            wrong.owner_content_sha256 = "1".repeat(64);
            assert!(store.complete_owned_archive_delivery(&owner(), &start, &wrong, 53).is_err());
            store.complete_owned_archive_delivery(&owner(), &start, &receipt, 53).unwrap();
            store.complete_owned_archive_delivery(&owner(), &start, &receipt, 54).unwrap();
            assert_eq!(store.owned_archive_delivery(&owner(), &pending_id).unwrap(), Some((start, Some(receipt))));
            let installed: bool = inspect.query_one("SELECT active FROM yichen_mod_store.installed_packages WHERE installed_id=$1",
                &[&format!("owned.{delivery_id}")]).unwrap().get(0);
            assert_eq!(installed, active);
            assert_eq!(store.stage_owned_archive_import(&owner(), &record, b"fixture archive bytes").unwrap_err().kind(),
                ModStoreErrorKind::StateConflict);
            assert_eq!(store.pending_install_record(&pending_id).unwrap_err().kind(), ModStoreErrorKind::NotFound);
            let remaining: i64 = inspect.query_one("SELECT count(*) FROM yichen_mod_store.owned_archive_imports WHERE pending_id=$1",
                &[&pending_id]).unwrap().get(0);
            assert_eq!(remaining, 0);
        }
        assert!(
            store
                .runtime_catalog_snapshot(&owner())
                .unwrap()
                .heads
                .is_empty(),
            "old active rows do not grant runtime trust"
        );

        // This is the real database owner contract, not ZIP/AI/App acceptance.
        let (v1, members1) = material("1.0.0", b"v1 actual immutable code");
        let zip1 = b"already verified native ZIP fixture v1";
        let atomic_id = "pending.atomic";
        let mut atomic_record = pending_record(atomic_id, "1.0.0", zip1);
        inspect
            .batch_execute(
                "ALTER TABLE yichen_mod_store.component_runtime_pending
                 ADD CONSTRAINT injected_freeze_failure CHECK (pending_id <> 'pending.atomic')",
            )
            .expect("fault at the second write");
        assert!(store.freeze_local_runtime_pending(&owner(), &atomic_record, &v1, zip1, 2).is_err());
        let reopened = PostgresModStore::new(catalog.connect(&target).expect("read after rollback"));
        assert_eq!(
            reopened.pending_install_record(atomic_id).unwrap_err().kind(),
            ModStoreErrorKind::NotFound,
            "frozen material failure rolls back the newly inserted metadata"
        );
        inspect
            .batch_execute(
                "ALTER TABLE yichen_mod_store.component_runtime_pending
                 DROP CONSTRAINT injected_freeze_failure",
            )
            .expect("restore isolated table");
        let first = reopened
            .freeze_local_runtime_pending(&owner(), &atomic_record, &v1, zip1, 3)
            .expect("retry original key");
        atomic_record.imported_at_unix_ms = 9;
        let replay = store
            .freeze_local_runtime_pending(&owner(), &atomic_record, &v1, zip1, 9)
            .expect("replay committed original key");
        assert_eq!(replay.pending_id, first.pending_id);
        assert_eq!(replay.material, first.material);
        assert_eq!(replay.zip_bytes.as_ref(), zip1);
        assert_eq!(store.pending_install_record(atomic_id).unwrap().imported_at_unix_ms, 1);
        atomic_record.zip_reference_id = "zip.other".into();
        assert_eq!(
            store.freeze_local_runtime_pending(&owner(), &atomic_record, &v1, zip1, 9)
                .err().expect("mismatched original key").kind(),
            ModStoreErrorKind::StateConflict
        );
        add_pending(&store, "pending.v1", "1.0.0", zip1);
        store
            .freeze_runtime_pending(&owner(), "pending.v1", &v1, zip1, 2)
            .unwrap();
        let mut other_owner = owner();
        other_owner.person_id = "other.person".to_owned();
        assert!(
            store
                .runtime_pending_snapshot(&other_owner, "pending.v1")
                .is_err()
        );
        let expected1 = store
            .runtime_activation_expectation(&owner(), &v1.component_id)
            .unwrap();
        assert!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v1",
                    "confirm:missing",
                    "activate:unreviewed",
                    &v1,
                    &members1,
                    &expected1,
                    3,
                    || Ok::<(), ()>(())
                )
                .is_err()
        );
        let confirmation1 = review_and_confirm(&store, "pending.v1", &v1, zip1);
        let receipt1 = store
            .activate_runtime_package_guarded(
                &owner(),
                "pending.v1",
                &confirmation1.confirmation_id,
                "activate:v1",
                &v1,
                &members1,
                &expected1,
                13,
                || Ok::<(), ()>(()),
            )
            .unwrap();
        let repeated = store
            .activate_runtime_package_guarded(
                &owner(),
                "pending.v1",
                &confirmation1.confirmation_id,
                "activate:v1",
                &v1,
                &members1,
                &expected1,
                99,
                || Ok::<(), ()>(()),
            )
            .unwrap();
        assert_eq!(
            receipt1, repeated,
            "original activation ID is read back, not republished"
        );
        let saved_install = store
            .runtime_saved_confirmations(&owner(), "pending.v1", &confirmation1.review_id, 20, None)
            .unwrap();
        assert_eq!(
            saved_install.confirmations[0].receipt.as_ref(),
            Some(&receipt1)
        );
        let snapshot = store
            .runtime_version_snapshot(&owner(), &v1.component_id, "1.0.0")
            .unwrap();
        assert_eq!(snapshot.members, members1);
        let instance1 = store
            .admit_runtime_pin(
                &owner(),
                &admission(
                    "pin:instance1",
                    RuntimePinKind::Instance,
                    None,
                    receipt1.generation,
                    "host:one",
                    "host:one",
                ),
            )
            .unwrap();
        let task1 = store
            .admit_runtime_pin(
                &owner(),
                &admission(
                    "pin:task1",
                    RuntimePinKind::Task,
                    Some(&instance1.pin_id),
                    receipt1.generation,
                    "host:one",
                    "wb:one",
                ),
            )
            .unwrap();
        let pin_readback = store
            .runtime_pin_snapshot(&owner(), &instance1.pin_id)
            .unwrap()
            .unwrap();
        assert_eq!(pin_readback.pin, instance1);
        assert_eq!(pin_readback.lifecycle, RuntimePinLifecycle::Live);
        assert_eq!(
            store
                .runtime_pin_snapshot(&other_owner, &instance1.pin_id)
                .unwrap_err()
                .kind(),
            crate::ModStoreErrorKind::Unauthorized
        );
        assert!(
            store
                .runtime_pin_snapshot(&owner(), "pin:never-admitted")
                .unwrap()
                .is_none(),
            "absence is only a read-only fact, not a NoEffect result"
        );

        let (v2, members2) = material("2.0.0", b"v2 actual immutable code");
        let zip2 = b"already verified native ZIP fixture v2";
        add_pending(&store, "pending.v2", "2.0.0", zip2);
        let confirmation2 = review_and_confirm(&store, "pending.v2", &v2, zip2);
        let expected2 = store
            .runtime_activation_expectation(&owner(), &v2.component_id)
            .unwrap();
        assert_eq!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v2",
                    &confirmation2.confirmation_id,
                    "activate:revoked",
                    &v2,
                    &members2,
                    &expected2,
                    29,
                    || Err::<(), _>("original owner epoch revoked")
                )
                .unwrap_err()
                .kind(),
            crate::ModStoreErrorKind::Unauthorized
        );
        assert!(
            store
                .runtime_version_snapshot(&owner(), &v2.component_id, "2.0.0")
                .is_err()
        );
        // An injected failure after the version/blob writes but before commit
        // proves that no partial catalog or code version becomes visible.
        inspect.batch_execute("CREATE FUNCTION yichen_mod_store.reject_test_activation() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN RAISE EXCEPTION 'owned activation crash-point fixture'; END $$;
            CREATE TRIGGER reject_test_activation BEFORE INSERT ON yichen_mod_store.component_runtime_activations
            FOR EACH ROW EXECUTE FUNCTION yichen_mod_store.reject_test_activation();").unwrap();
        assert!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v2",
                    &confirmation2.confirmation_id,
                    "activate:v2",
                    &v2,
                    &members2,
                    &expected2,
                    30,
                    || Ok::<(), ()>(())
                )
                .is_err()
        );
        assert!(
            store
                .runtime_version_snapshot(&owner(), &v2.component_id, "2.0.0")
                .is_err()
        );
        assert_eq!(
            store.runtime_catalog_snapshot(&owner()).unwrap().heads[0].component_version,
            "1.0.0"
        );
        let orphan_count: i64 = inspect
            .query_one(
                "SELECT COUNT(*) FROM yichen_mod_store.component_runtime_blobs WHERE sha256=$1",
                &[&sha256_hex(b"v2 actual immutable code")],
            )
            .unwrap()
            .get(0);
        assert_eq!(
            orphan_count, 0,
            "uncommitted code rolls back with activation"
        );
        inspect.batch_execute("DROP TRIGGER reject_test_activation ON yichen_mod_store.component_runtime_activations;
            DROP FUNCTION yichen_mod_store.reject_test_activation();").unwrap();
        let receipt2 = store
            .activate_runtime_package_guarded(
                &owner(),
                "pending.v2",
                &confirmation2.confirmation_id,
                "activate:v2",
                &v2,
                &members2,
                &expected2,
                31,
                || Ok::<(), ()>(()),
            )
            .unwrap();
        assert_eq!(
            store
                .runtime_version_snapshot(&owner(), &v1.component_id, "1.0.0")
                .unwrap()
                .members,
            members1
        );
        let instance2 = store
            .admit_runtime_pin(
                &owner(),
                &admission(
                    "pin:instance2",
                    RuntimePinKind::Instance,
                    None,
                    receipt2.generation,
                    "host:one",
                    "host:one",
                ),
            )
            .unwrap();
        assert_eq!(instance2.component_version, "2.0.0");
        assert_eq!(task1.component_version, "1.0.0");
        let draining = store
            .request_runtime_stop(
                &owner(),
                &v2.component_id,
                receipt2.generation,
                RuntimeStopAction::Uninstall,
                40,
            )
            .unwrap();
        assert_eq!(
            draining.admission_state,
            RuntimeAdmissionState::DrainingUninstall
        );
        assert!(
            store
                .admit_runtime_pin(
                    &owner(),
                    &admission(
                        "pin:new-task",
                        RuntimePinKind::Task,
                        Some(&instance1.pin_id),
                        draining.generation,
                        "host:one",
                        "wb:one"
                    )
                )
                .is_err()
        );
        let handoff = store
            .admit_runtime_pin(
                &owner(),
                &admission(
                    "pin:handoff",
                    RuntimePinKind::Handoff,
                    Some(&task1.pin_id),
                    draining.generation,
                    "host:one",
                    "wb:one",
                ),
            )
            .unwrap();
        for pin in [&handoff, &task1, &instance1, &instance2] {
            store.finalize_runtime_pin(pin,&json!({"original_owner_evidence":"closed by the fixture's actual native owner","pin":pin.pin_id}),41).unwrap();
        }
        let finalized = store
            .runtime_pin_snapshot(&owner(), &task1.pin_id)
            .unwrap()
            .unwrap();
        assert_eq!(finalized.pin, task1);
        assert_eq!(finalized.lifecycle, RuntimePinLifecycle::Finalized);
        assert!(
            store
                .admit_runtime_pin(
                    &owner(),
                    &admission(
                        &instance1.pin_id,
                        RuntimePinKind::Instance,
                        None,
                        receipt1.generation,
                        "host:one",
                        "host:one"
                    )
                )
                .is_err(),
            "closed original ID cannot mint another pin"
        );
        assert_eq!(
            store.runtime_catalog_snapshot(&owner()).unwrap().heads[0].admission_state,
            RuntimeAdmissionState::Uninstalled
        );
        assert_eq!(
            store
                .runtime_version_snapshot(&owner(), &v1.component_id, "1.0.0")
                .unwrap()
                .members,
            members1,
            "uninstall never deletes old code or business data"
        );

        // Fresh explicit install, then an actual native host generation change:
        // old pins are Unknown history, not an executable task recovery queue.
        add_pending(&store, "pending.v2again", "2.0.0", zip2);
        let confirmation_again = review_and_confirm(&store, "pending.v2again", &v2, zip2);
        let expected_again = store
            .runtime_activation_expectation(&owner(), &v2.component_id)
            .unwrap();
        let active = store
            .activate_runtime_package_guarded(
                &owner(),
                "pending.v2again",
                &confirmation_again.confirmation_id,
                "activate:again",
                &v2,
                &members2,
                &expected_again,
                50,
                || Ok::<(), ()>(()),
            )
            .unwrap();
        let old_instance = store
            .admit_runtime_pin(
                &owner(),
                &admission(
                    "pin:old-instance",
                    RuntimePinKind::Instance,
                    None,
                    active.generation,
                    "host:old",
                    "host:old",
                ),
            )
            .unwrap();
        let old_task = store
            .admit_runtime_pin(
                &owner(),
                &admission(
                    "pin:old-task",
                    RuntimePinKind::Task,
                    Some(&old_instance.pin_id),
                    active.generation,
                    "host:old",
                    "wb:old",
                ),
            )
            .unwrap();
        assert_eq!(
            store
                .abandon_previous_runtime_host_sessions(&owner(), "host:new", 60)
                .unwrap(),
            2
        );
        let old_row=inspect.query_one("SELECT lifecycle,closed_at_unix_ms,settlement_json FROM yichen_mod_store.component_runtime_pins WHERE pin_id=$1",
            &[&old_task.pin_id]).unwrap();
        assert_eq!(old_row.get::<_, &str>(0), "abandoned_unknown");
        assert!(old_row.get::<_, Option<i64>>(1).is_none());
        assert!(old_row.get::<_, Option<String>>(2).is_none());
        let abandoned = store
            .runtime_pin_snapshot(&owner(), &old_task.pin_id)
            .unwrap()
            .unwrap();
        assert_eq!(abandoned.pin, old_task);
        assert_eq!(abandoned.lifecycle, RuntimePinLifecycle::AbandonedUnknown);
        assert!(
            store
                .admit_runtime_pin(
                    &owner(),
                    &admission(
                        &old_task.pin_id,
                        RuntimePinKind::Task,
                        Some(&old_instance.pin_id),
                        active.generation,
                        "host:old",
                        "wb:old"
                    )
                )
                .is_err(),
            "historical Unknown ID never resumes its old task or grants"
        );
        assert_eq!(
            store.runtime_catalog_snapshot(&owner()).unwrap().heads[0].open_pins,
            0
        );
        let fresh = store
            .admit_runtime_pin(
                &owner(),
                &admission(
                    "pin:fresh",
                    RuntimePinKind::Instance,
                    None,
                    active.generation,
                    "host:new",
                    "host:new",
                ),
            )
            .unwrap();
        assert_eq!(fresh.component_version, "2.0.0");
        assert!(
            store
                .finalize_runtime_pin(&old_task, &json!({"fake_old_completion":true}), 61)
                .is_err()
        );

        let (v3, members3) = material("3.0.0", b"v3 CAS candidate code");
        let zip3 = b"already verified native ZIP fixture v3";
        add_pending(&store, "pending.v3", "3.0.0", zip3);
        let confirmation3 = review_and_confirm(&store, "pending.v3", &v3, zip3);
        let stale_expected3 = store
            .runtime_activation_expectation(&owner(), &v3.component_id)
            .unwrap();

        // Two independent connections attempt initial activation against the
        // same source generation. The original source-row lock has one winner.
        let (mut candidate_a, bytes_a) = material("1.0.0", b"independent initial CAS A");
        candidate_a.component_id = "user.cas-initial-a".to_owned();
        let (mut candidate_b, bytes_b) = material("1.0.0", b"independent initial CAS B");
        candidate_b.component_id = "user.cas-initial-b".to_owned();
        let zip_a = b"verified CAS archive A";
        let zip_b = b"verified CAS archive B";
        add_pending(&store, "pending.cas-a", "1.0.0", zip_a);
        add_pending(&store, "pending.cas-b", "1.0.0", zip_b);
        let confirm_a = review_and_confirm(&store, "pending.cas-a", &candidate_a, zip_a);
        let confirm_b = review_and_confirm(&store, "pending.cas-b", &candidate_b, zip_b);
        let expected_a = store
            .runtime_activation_expectation(&owner(), &candidate_a.component_id)
            .unwrap();
        let expected_b = store
            .runtime_activation_expectation(&owner(), &candidate_b.component_id)
            .unwrap();
        assert_eq!(expected_a, expected_b);
        assert!(expected_a.previous_head.is_none());
        let store_a = PostgresModStore::new(catalog.connect(&target).unwrap());
        let store_b = PostgresModStore::new(catalog.connect(&target).unwrap());
        let barrier = std::sync::Barrier::new(2);
        let (result_a, result_b) = std::thread::scope(|threads| {
            let a = threads.spawn(|| {
                barrier.wait();
                store_a.activate_runtime_package_guarded(
                    &owner(),
                    "pending.cas-a",
                    &confirm_a.confirmation_id,
                    "activate:cas-a",
                    &candidate_a,
                    &bytes_a,
                    &expected_a,
                    70,
                    || Ok::<(), ()>(()),
                )
            });
            let b = threads.spawn(|| {
                barrier.wait();
                store_b.activate_runtime_package_guarded(
                    &owner(),
                    "pending.cas-b",
                    &confirm_b.confirmation_id,
                    "activate:cas-b",
                    &candidate_b,
                    &bytes_b,
                    &expected_b,
                    70,
                    || Ok::<(), ()>(()),
                )
            });
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(
            [&result_a, &result_b]
                .iter()
                .filter(|result| result.is_ok())
                .count(),
            1
        );
        for result in [&result_a, &result_b] {
            if let Err(error) = result {
                assert_eq!(error.kind(), crate::ModStoreErrorKind::StateConflict);
            }
        }
        let (loser, pending, confirmation, activation, bytes) = if result_a.is_err() {
            (
                &candidate_a,
                "pending.cas-a",
                &confirm_a,
                "activate:cas-a",
                &bytes_a,
            )
        } else {
            (
                &candidate_b,
                "pending.cas-b",
                &confirm_b,
                "activate:cas-b",
                &bytes_b,
            )
        };
        assert!(
            store
                .runtime_version_snapshot(&owner(), &loser.component_id, &loser.component_version)
                .is_err(),
            "CAS loser writes no code version"
        );
        let fresh_loser_expectation = store
            .runtime_activation_expectation(&owner(), &loser.component_id)
            .unwrap();
        store
            .activate_runtime_package_guarded(
                &owner(),
                pending,
                &confirmation.confirmation_id,
                activation,
                loser,
                bytes,
                &fresh_loser_expectation,
                71,
                || Ok::<(), ()>(()),
            )
            .unwrap();

        assert_eq!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v3",
                    &confirmation3.confirmation_id,
                    "activate:stale-global",
                    &v3,
                    &members3,
                    &stale_expected3,
                    72,
                    || Ok::<(), ()>(())
                )
                .unwrap_err()
                .kind(),
            crate::ModStoreErrorKind::StateConflict
        );
        assert!(
            store
                .runtime_version_snapshot(&owner(), &v3.component_id, "3.0.0")
                .is_err()
        );
        let fresh_expected3 = store
            .runtime_activation_expectation(&owner(), &v3.component_id)
            .unwrap();
        let mut wrong_version = fresh_expected3.clone();
        wrong_version
            .previous_head
            .as_mut()
            .unwrap()
            .component_version = "9.9.9".to_owned();
        assert!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v3",
                    &confirmation3.confirmation_id,
                    "activate:wrong-version",
                    &v3,
                    &members3,
                    &wrong_version,
                    73,
                    || Ok::<(), ()>(())
                )
                .is_err()
        );
        let mut wrong_digest = fresh_expected3.clone();
        wrong_digest.previous_head.as_mut().unwrap().version_digest = "f".repeat(64);
        assert!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v3",
                    &confirmation3.confirmation_id,
                    "activate:wrong-digest",
                    &v3,
                    &members3,
                    &wrong_digest,
                    73,
                    || Ok::<(), ()>(())
                )
                .is_err()
        );

        let draining3 = store
            .request_runtime_stop(
                &owner(),
                &v3.component_id,
                fresh_expected3.previous_head.as_ref().unwrap().generation,
                RuntimeStopAction::Uninstall,
                80,
            )
            .unwrap();
        assert_eq!(
            draining3.admission_state,
            RuntimeAdmissionState::DrainingUninstall
        );
        let expected_draining = store
            .runtime_activation_expectation(&owner(), &v3.component_id)
            .unwrap();
        assert!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v3",
                    &confirmation3.confirmation_id,
                    "activate:during-drain",
                    &v3,
                    &members3,
                    &expected_draining,
                    81,
                    || Ok::<(), ()>(())
                )
                .is_err()
        );
        store
            .finalize_runtime_pin(
                &fresh,
                &json!({"original_instance_owner":"no remaining accepted Task"}),
                82,
            )
            .unwrap();
        let after_stop = store
            .runtime_activation_expectation(&owner(), &v3.component_id)
            .unwrap();
        assert_eq!(
            after_stop.previous_head.as_ref().unwrap().admission_state,
            RuntimeAdmissionState::Uninstalled
        );
        assert!(
            store
                .activate_runtime_package_guarded(
                    &owner(),
                    "pending.v3",
                    &confirmation3.confirmation_id,
                    "activate:old-confirmation",
                    &v3,
                    &members3,
                    &after_stop,
                    83,
                    || Ok::<(), ()>(())
                )
                .is_err(),
            "fresh preflight cannot revive an old confirmation"
        );
        let mut reconfirmed = confirmation3.clone();
        reconfirmed.confirmation_id = "confirm:explicit-after-stop".to_owned();
        reconfirmed.confirmed_previous_head = after_stop.previous_head.clone();
        reconfirmed.confirmed_at_unix_ms = 2; // A clock rollback is not an authority rule.
        store
            .confirm_runtime_install(&owner(), &reconfirmed)
            .unwrap();
        let activated3 = store
            .activate_runtime_package_guarded(
                &owner(),
                "pending.v3",
                &reconfirmed.confirmation_id,
                "activate:after-new-confirmation",
                &v3,
                &members3,
                &after_stop,
                3,
                || Ok::<(), ()>(()),
            )
            .unwrap();
        let original_readback = store
            .activate_runtime_package_guarded(
                &owner(),
                "pending.v3",
                &reconfirmed.confirmation_id,
                "activate:after-new-confirmation",
                &v3,
                &members3,
                &stale_expected3,
                99,
                || Ok::<(), ()>(()),
            )
            .unwrap();
        assert_eq!(
            activated3, original_readback,
            "original committed activation ID is a readback, not a fresh activation"
        );

        // A broken blob must fail closed, never fall back to a dev directory.
        inspect
            .execute(
                "UPDATE yichen_mod_store.component_runtime_blobs SET bytes=$2 WHERE sha256=$1",
                &[
                    &sha256_hex(b"v1 actual immutable code"),
                    &b"v1 broken immutable code".as_slice(),
                ],
            )
            .unwrap();
        assert!(
            store
                .runtime_version_snapshot(&owner(), &v1.component_id, "1.0.0")
                .is_err()
        );
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("normal owned PG shutdown");
    let resolved = root.canonicalize().expect("fixture root still owned");
    assert!(resolved.starts_with(&boundary) && resolved == root);
    fs::remove_dir_all(&resolved).expect("remove only the owned isolated fixture");
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
