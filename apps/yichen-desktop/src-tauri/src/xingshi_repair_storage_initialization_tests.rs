use super::*;

fn owned_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "yichen-repair-storage-initialization-{}",
        ipc::random_hex(16).unwrap()
    ));
    std::fs::create_dir(&root).unwrap();
    root
}

#[test]
fn first_cleanup_creates_missing_parent_and_preserves_recovery_semantics() {
    let root = owned_root();
    let parent = root.join("Data").join("runtime_state");
    let database = parent.join("xingshi-repair-proposals.sqlite3");
    assert!(!parent.try_exists().unwrap());
    let receipt = json!({"disposition":"restored","repair_attempt_id":"complete-attempt"});
    let payload = serde_json::to_string(&json!({"summary":"synthetic frozen body"})).unwrap();

    {
        let state = DesktopRepairState::new(database.clone());
        state.clear_pending().unwrap();
        state.clear_pending().unwrap();
        assert!(parent.is_dir());
        assert!(database.is_file());
        state
            .with_store(|store| {
                let count: u64 = store
                    .query_row("SELECT count(*) FROM repair_proposals", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(count, 0);
                for (id, status, attempt) in [
                    ("pending", "awaiting_confirmation", "pending-attempt"),
                    ("uncertain", "applying", "uncertain-attempt"),
                    ("complete", "applying", "complete-attempt"),
                ] {
                    store
                        .execute(
                            "INSERT INTO repair_proposals(proposal_id,owner_id,workspace_id,native_epoch,
                                kind,candidate_sha256,state,payload_json,metadata_json,attempt_id,created_at,expires_at)
                             VALUES(?1,'owner','workspace','epoch','restore','hash',?2,?3,
                                '{\"reference_ids\":[]}',?4,1,2)",
                            params![id, status, payload, attempt],
                        )
                        .unwrap();
                }
                Ok(())
            })
            .unwrap();
        state
            .finish("complete", "completed", Some(&receipt), None)
            .unwrap();
        state.clear_pending().unwrap();
        state
            .with_store(|store| {
                let uncertain: String = store
                    .query_row(
                        "SELECT state FROM repair_proposals WHERE proposal_id='uncertain'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(uncertain, "applying");
                Ok(())
            })
            .unwrap();
    }

    {
        let reopened = DesktopRepairState::new(database);
        reopened.clear_pending().unwrap();
        reopened
            .with_store(|store| {
                for (id, expected_state, expected_error, expected_attempt) in [
                    ("pending", "expired", Some("xingshi.repair.session_ended"), "pending-attempt"),
                    ("uncertain", "unknown", Some("xingshi.repair.response_unknown"), "uncertain-attempt"),
                    ("complete", "completed", None, "complete-attempt"),
                ] {
                    let row: (String, Option<String>, String, Option<String>, Option<String>, String) = store
                        .query_row(
                            "SELECT state,payload_json,metadata_json,receipt_json,error_code,attempt_id
                             FROM repair_proposals WHERE proposal_id=?1",
                            [id],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
                        )
                        .unwrap();
                    assert_eq!(row.0, expected_state);
                    assert_eq!(row.1, None);
                    assert_eq!(row.2, "{\"reference_ids\":[]}");
                    assert_eq!(row.3.map(|value| serde_json::from_str::<Value>(&value).unwrap()),
                        (id == "complete").then(|| receipt.clone()));
                    assert_eq!(row.4.as_deref(), expected_error);
                    assert_eq!(row.5, expected_attempt);
                }
                Ok(())
            })
            .unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn parent_file_is_not_replaced_or_treated_as_successful_cleanup() {
    let root = owned_root();
    let parent = root.join("runtime_state");
    let original = b"existing synthetic file occupying the parent";
    std::fs::write(&parent, original).unwrap();
    {
        let state = DesktopRepairState::new(parent.join("xingshi-repair-proposals.sqlite3"));
        for _ in 0..2 {
            assert_eq!(
                state.clear_pending(),
                Err("xingshi.repair.storage_unavailable")
            );
            assert!(state.store.lock().unwrap().is_none());
            assert_eq!(std::fs::read(&parent).unwrap(), original);
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn corrupt_database_is_retained_and_failed_initialization_is_not_cached() {
    let root = owned_root();
    let parent = root.join("runtime_state");
    std::fs::create_dir(&parent).unwrap();
    let database = parent.join("xingshi-repair-proposals.sqlite3");
    let original = b"synthetic corrupt database, not a SQLite header";
    std::fs::write(&database, original).unwrap();
    {
        let state = DesktopRepairState::new(database.clone());
        for _ in 0..2 {
            assert_eq!(
                state.clear_pending(),
                Err("xingshi.repair.storage_unavailable")
            );
            assert!(state.store.lock().unwrap().is_none());
            assert_eq!(std::fs::read(&database).unwrap(), original);
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}
