use std::{fs, path::PathBuf};

use postgres::Client;
use yichen_contracts::{
    MOD_OFFICIAL_REPOSITORY_ID, MOD_REPOSITORY_SCHEMA_VERSION, ModInstallCompleteRequest,
    ModInstallPlanDraftRequest, ModPackageKind, ModPackageManifest, ModPendingInstallRecord,
    ModPendingInstallStatus, ModRepositoryDownloadRequest, ModRepositoryEntry, ModRepositoryKind,
    ModRepositoryPackageListRequest,
};
use yichen_postgres_runtime::{
    BackupKind, BootstrapCredential, DatabaseTarget, MigrationSet, PostgresBackupService,
    PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

use crate::{ModStoreErrorKind, PostgresModStore, default_repositories, mod_store_migration_set, sha256_hex};

fn original_rows(connection: &mut Client) -> serde_json::Value {
    let canonical: String = connection
        .query_one(
            "SELECT jsonb_build_object(
                'repositories', (SELECT jsonb_agg(to_jsonb(t) ORDER BY repository_id)
                    FROM yichen_mod_store.repositories t),
                'packages', (SELECT jsonb_agg(to_jsonb(t) ORDER BY repository_id,package_id)
                    FROM yichen_mod_store.repository_packages t),
                'blobs', (SELECT jsonb_agg(to_jsonb(t) ORDER BY repository_id,package_id)
                    FROM yichen_mod_store.repository_package_blobs t),
                'handbooks', (SELECT jsonb_agg(to_jsonb(t) ORDER BY package_kind)
                    FROM yichen_mod_store.install_handbooks t),
                'installed', (SELECT jsonb_agg(to_jsonb(t) ORDER BY installed_id)
                    FROM yichen_mod_store.installed_packages t),
                'pending', (SELECT jsonb_agg(to_jsonb(t) ORDER BY pending_id)
                    FROM yichen_mod_store.pending_installs t)
            )::text",
            &[],
        )
        .unwrap()
        .get(0);
    serde_json::from_str(&canonical).unwrap()
}

fn history(connection: &mut Client) -> Vec<(i32, String)> {
    connection
        .query(
            "SELECT version,checksum FROM yichen_runtime.schema_migrations
             WHERE module_name='yichen.modstore' ORDER BY version",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

const PACKAGE_BYTES: &[u8] = &[0, 1, 254, 255];

fn seed_v4(connection: &mut Client, store: &PostgresModStore) -> ModPackageManifest {
    let repositories = [ModRepositoryEntry {
        display_name: "Legacy label".to_owned(), enabled: false, ..default_repositories().remove(0)
    }, ModRepositoryEntry {
        repository_id: "fixture.custom".to_owned(), kind: ModRepositoryKind::JoinedServer,
        display_name: "Custom repository".to_owned(), enabled: true,
        workspace_id: Some("workspace.fixture".to_owned()),
    }];
    store.replace_repositories(&repositories).unwrap();
    let package = ModPackageManifest {
        schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
        package_id: "fixture.package".into(), package_kind: ModPackageKind::Component,
        display_name: "Package".into(), version_label: "1".into(),
        description: "Original V4 package".into(), zip_sha256: sha256_hex(PACKAGE_BYTES),
        zip_size_bytes: PACKAGE_BYTES.len() as u64,
        install_handbook_ref: "handbooks/component_install.md".into(),
    };
    store.upsert_repository_package("fixture.custom", &package, PACKAGE_BYTES, 1).unwrap();
    let pending = |pending_id: &str| ModPendingInstallRecord {
        pending_id: pending_id.into(), package: package.clone(), zip_reference_id: "zip.fixture".into(),
        status: ModPendingInstallStatus::NeedsLlmReview, imported_at_unix_ms: 2,
        llm_install_notes: Some("Legacy pending note".into()),
    };
    store.add_pending_install(&pending("fixture.pending")).unwrap();
    store.add_pending_install(&pending("fixture.predecessor-review")).unwrap();
    // V4's generic install flow required the reviewed state and a separate
    // confirmation. Model the already-reviewed predecessor without relaxing those guards.
    connection.execute("UPDATE yichen_mod_store.pending_installs SET status = 'awaiting_user_confirmation'
        WHERE pending_id = 'fixture.predecessor-review'", &[]).unwrap();
    store.mark_after_user_decision("fixture.predecessor-review", true).unwrap();
    store.complete_install(&ModInstallCompleteRequest { pending_id: "fixture.predecessor-review".into(),
        installed_id: "fixture.installed".into(), completed_at_unix_ms: 3 }).unwrap();
    store.ensure_default_handbooks().unwrap();
    package
}

#[test]
#[ignore = "requires a prepared Windows PostgreSQL runtime and a new explicit synthetic fixture root"]
fn modstore_v4_durable_backup_then_exact_two_steps_preserve_prior_rows() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PG runtime"))
            .canonicalize()
            .expect("canonical runtime");
    let requested = PathBuf::from(
        std::env::var_os("YICHEN_MODSTORE_V4_FIXTURE_ROOT").expect("new dedicated synthetic root"),
    );
    let parent = requested
        .parent()
        .expect("fixture parent")
        .canonicalize()
        .expect("canonical parent");
    let root = parent.join(requested.file_name().expect("fixture leaf"));
    assert_eq!(
        root, requested,
        "caller supplies a canonical absolute fixture path"
    );
    assert!(!root.starts_with(&runtime) && !runtime.starts_with(&root));
    fs::create_dir(&root).expect("create-only fixture");
    let cluster = root.join("cluster");
    let credential =
        BootstrapCredential::from_secret("a".repeat(64)).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .expect("initialize only the new synthetic cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().expect("start owned PostgreSQL fixture");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("d".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let all = mod_store_migration_set().unwrap();
        let v4 = MigrationSet::new(all.module().clone(), all.migrations()[..4].to_vec()).unwrap();
        catalog.apply_migrations(&target, &v4).unwrap();
        let mut connection = catalog.connect(&target).unwrap();
        let package = seed_v4(&mut connection, &PostgresModStore::new(catalog.connect(&target).unwrap()));
        let original = original_rows(&mut connection);
        let before = history(&mut connection);
        assert_eq!(before.len(), 4);
        assert_eq!(
            catalog
                .migration_status(&target, &all)
                .unwrap()
                .pending_versions,
            vec![5, 6]
        );

        let backup_owner =
            PostgresBackupService::new(&catalog, &root.join("backups"), "0.1.9").unwrap();
        let backup = backup_owner
            .create_backup(&target, BackupKind::MigrationPreflight)
            .unwrap();
        let restored = backup_owner.validate_restore(&backup).unwrap();
        assert_eq!(restored.backup_id, backup.manifest().backup_id);
        assert_eq!(
            restored.migration_history_sha256,
            backup.manifest().migration_history_sha256
        );
        assert!(restored.temporary_database_removed);

        // An unexpected owned-name collision prevents exactly V6. The V4 data
        // and successfully committed V5 must remain available for diagnosis.
        connection
            .batch_execute(
                "CREATE TABLE yichen_mod_store.owned_archive_reviews (fixture_collision text);",
            )
            .unwrap();
        assert!(catalog.apply_migrations(&target, &all).is_err());
        let partially_migrated = catalog.migration_status(&target, &all).unwrap();
        assert_eq!(partially_migrated.current_version, 5);
        assert_eq!(partially_migrated.pending_versions, vec![6]);
        let absent: bool = connection
            .query_one(
                "SELECT to_regclass('yichen_mod_store.owned_archive_imports') IS NULL",
                &[],
            )
            .unwrap()
            .get(0);
        assert!(
            absent,
            "earlier V6 DDL rolled back with its failed transaction"
        );
        assert_eq!(original_rows(&mut connection), original);
        assert_eq!(&history(&mut connection)[..4], before.as_slice());

        // Only undo the deliberate fixture fault before exercising forward repair.
        connection
            .batch_execute("DROP TABLE yichen_mod_store.owned_archive_reviews;")
            .unwrap();
        let completed = catalog.apply_migrations(&target, &all).unwrap();
        assert_eq!(completed.applied_versions, vec![6]);
        assert_eq!(completed.current_version, 6);
        let mut reopened = catalog.connect(&target).unwrap();
        assert_eq!(original_rows(&mut reopened), original);
        for _ in 0..2 {
            let store = PostgresModStore::new(catalog.connect(&target).unwrap());
            // These are the same two initialization operations as Desktop activation.
            store.ensure_default_repositories().unwrap();
            store.ensure_default_handbooks().unwrap();
            assert_eq!(original_rows(&mut reopened), original);
            let listed = store.list_repository_packages(&ModRepositoryPackageListRequest {
                repository_id: Some("fixture.custom".into()), package_kind: None, search_text: None, limit: 1,
            }).unwrap();
            assert_eq!(listed.packages[0].package, package);
            let pending = store.list_pending().unwrap();
            assert_eq!(pending.records.len(), 1);
            assert_eq!(pending.records[0].package, package);
            assert_eq!(pending.records[0].llm_install_notes.as_deref(), Some("Legacy pending note"));
            let plan = store.install_plan_draft(&ModInstallPlanDraftRequest { pending_id: "fixture.pending".into() }).unwrap();
            assert!(plan.requires_user_confirmation && plan.handbook_ref == package.install_handbook_ref);
            assert_eq!(store.mark_after_user_decision("fixture.pending", true).unwrap_err().kind(), ModStoreErrorKind::StateConflict);
            assert_eq!(store.complete_install(&ModInstallCompleteRequest { pending_id: "fixture.pending".into(),
                installed_id: "fixture.unreviewed".into(), completed_at_unix_ms: 4 }).unwrap_err().kind(), ModStoreErrorKind::StateConflict);
            assert_eq!(store.upsert_repository_package(MOD_OFFICIAL_REPOSITORY_ID, &package, PACKAGE_BYTES, 5)
                .unwrap_err().kind(), ModStoreErrorKind::NotFound);
        }
        let final_history = history(&mut reopened);
        assert_eq!(&final_history[..4], before.as_slice());
        assert_eq!(final_history.len(), all.migrations().len());
        for ((version, checksum), definition) in final_history.iter().zip(all.migrations()) {
            assert_eq!(*version as u32, definition.version());
            assert_eq!(checksum, definition.checksum());
        }
        assert!(
            catalog
                .apply_migrations(&target, &all)
                .unwrap()
                .applied_versions
                .is_empty()
        );
        assert_eq!(history(&mut reopened), final_history);

        let store = PostgresModStore::new(catalog.connect(&target).unwrap());
        let standard = default_repositories().remove(0);
        for (kind, workspace_id, label) in [
            (ModRepositoryKind::LocalImport, None, "wrong kind"),
            (ModRepositoryKind::Official, Some("workspace.fixture".into()), "wrong scope"),
        ] {
            store.replace_repositories(&[ModRepositoryEntry {
                kind, workspace_id, display_name: label.into(), ..standard.clone()
            }]).unwrap();
            let conflict = original_rows(&mut reopened);
            assert_eq!(store.ensure_default_repositories().unwrap_err().kind(), ModStoreErrorKind::CorruptRecord);
            assert_eq!(original_rows(&mut reopened), conflict);
        }
        // A separate fresh workspace gets the defaults, not fixture preferences.
        let fresh_key = WorkspaceDatabaseKey::new("e".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&fresh_key).unwrap();
        let fresh_target = DatabaseTarget::workspace(&fresh_key);
        catalog.apply_migrations(&fresh_target, &all).unwrap();
        let fresh_owner = PostgresModStore::new(catalog.connect(&fresh_target).unwrap());
        fresh_owner.ensure_default_repositories().unwrap();
        let mut fresh = catalog.connect(&fresh_target).unwrap();
        let fresh_row = fresh.query_one("SELECT repository_id, kind, display_name, enabled, workspace_id
            FROM yichen_mod_store.repositories", &[]).unwrap();
        assert_eq!(fresh_row.get::<_, String>(0), standard.repository_id);
        assert_eq!(fresh_row.get::<_, &str>(1), "official");
        assert_eq!(fresh_row.get::<_, String>(2), standard.display_name);
        assert!(fresh_row.get::<_, bool>(3));
        assert_eq!(fresh_row.get::<_, Option<String>>(4), None);

        let downloaded = store.download_repository_package(&ModRepositoryDownloadRequest {
            repository_id: "fixture.custom".into(), package_id: package.package_id.clone(),
            expected_zip_sha256: package.zip_sha256.clone(),
        }, "fixture.readback".into(), "zip.readback".into(), 6).unwrap();
        assert!(downloaded.integrity_verified);
        assert_eq!(downloaded.pending_record.package, package);
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("ordinary fixture shutdown");
    // Keep the owned fixture and its preflight backup as evidence; no recursive deletion.
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
