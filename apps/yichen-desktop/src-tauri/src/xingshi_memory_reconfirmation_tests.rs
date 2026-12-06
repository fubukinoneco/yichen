use super::*;
use std::sync::{Arc, Barrier};

fn fresh_state() -> DesktopRepairState {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.validation/r11-20261016")
        .join(format!(
            "memory-reconfirmation-sqlite-{}",
            ipc::random_hex(12).unwrap()
        ));
    std::fs::create_dir_all(&root).unwrap();
    DesktopRepairState::new(root.join("proposals.sqlite3"))
}

fn seed(
    state: &DesktopRepairState,
    phase: &str,
    epoch: &str,
    expires: u64,
    receipt: Option<&str>,
) -> MemoryAttemptSnapshot {
    state.with_store(|store| {
        store.execute("INSERT INTO repair_proposals(proposal_id,owner_id,workspace_id,native_epoch,kind,candidate_sha256,state,
            payload_json,metadata_json,receipt_json,attempt_id,created_at,expires_at)
            VALUES('old-proposal','owner','workspace',?1,'memory_restore',?2,?3,'{}',?4,?5,'stable-attempt',1,?6)",
            params![epoch,"a".repeat(64),phase,r#"{"reference_ids":["old-reference"],"native_confirmation":{"obsolete":true}}"#,receipt,expires]).unwrap();
        Ok(())
    }).unwrap();
    state.memory_attempt("stable-attempt").unwrap().unwrap()
}

fn rebind(
    state: &DesktopRepairState,
    before: &MemoryAttemptSnapshot,
    epoch: &str,
    id: &str,
    owner_receipt: bool,
) -> Result<(), &'static str> {
    state.rebind_memory_confirmation(before,"owner","workspace",epoch,&"a".repeat(64),id,
        &json!({"owner_request":{"repair_attempt_id":"stable-attempt"},"reference_id":"current-reference"}),
        &json!({"reference_ids":["current-reference"],"native_confirmation":{"must_be_removed":true}}),owner_receipt,200)
}

#[test]
fn memory_reconfirmation_renews_only_pre_effect_with_original_attempt_and_new_confirmation_id() {
    for (phase, old_epoch, new_epoch, expires) in [
        ("expired", "old-epoch", "current-epoch", 100),
        ("source_closed", "current-epoch", "current-epoch", 500),
        (
            "awaiting_confirmation",
            "current-epoch",
            "current-epoch",
            100,
        ),
        ("awaiting_confirmation", "old-epoch", "current-epoch", 500),
    ] {
        let state = fresh_state();
        let before = seed(&state, phase, old_epoch, expires, None);
        rebind(&state, &before, new_epoch, "new-confirmation-id", false).unwrap();
        let after = state.memory_attempt("stable-attempt").unwrap().unwrap();
        assert_eq!(after.proposal_id, "new-confirmation-id");
        assert_eq!(after.repair_attempt_id, "stable-attempt");
        assert_eq!(after.candidate_sha256, "a".repeat(64));
        assert_eq!(after.owner_id, "owner");
        assert_eq!(after.workspace_id, "workspace");
        assert_eq!(after.native_epoch, new_epoch);
        assert_eq!(after.state, "awaiting_confirmation");
        assert_eq!(after.expires_at, 200 + LIFETIME_MS);
        assert!(!after.receipt_present);
        state.with_store(|store| {
            let (count,metadata):(u64,String)=store.query_row("SELECT count(*),metadata_json FROM repair_proposals",[],|row|Ok((row.get(0)?,row.get(1)?))).unwrap();
            assert_eq!(count,1,"attempt uniqueness is retained");
            let metadata:Value=serde_json::from_str(&metadata).unwrap();
            assert_eq!(metadata["reference_ids"],json!(["current-reference"]));
            assert!(metadata.get("native_confirmation").is_none(),"a new explicit password is required");
            let stale=store.execute("UPDATE repair_proposals SET state='applying' WHERE proposal_id=?1 AND state='awaiting_confirmation'
                AND candidate_sha256=?2 AND native_epoch=?3 AND owner_id='owner' AND workspace_id='workspace' AND expires_at>200",
                params![before.proposal_id,before.candidate_sha256,before.native_epoch]).unwrap();
            assert_eq!(stale,0,"a slow password check from the old proposal cannot consume the new generation");
            Ok(())
        }).unwrap();
        assert_eq!(
            state
                .owner_effect_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }
}

#[test]
fn memory_reconfirmation_never_rebinds_unknown_applying_receipts_valid_pending_or_foreign_scope() {
    for phase in ["unknown", "applying", "completed", "rejected"] {
        let state = fresh_state();
        let before = seed(&state, phase, "old-epoch", 100, None);
        assert_eq!(
            rebind(&state, &before, "current-epoch", "new-id", false),
            Err("xingshi.repair.conflict")
        );
        assert_eq!(
            state
                .memory_attempt("stable-attempt")
                .unwrap()
                .unwrap()
                .proposal_id,
            "old-proposal"
        );
    }
    let state = fresh_state();
    let before = seed(&state, "awaiting_confirmation", "current-epoch", 500, None);
    assert_eq!(
        rebind(&state, &before, "current-epoch", "new-id", false),
        Err("xingshi.repair.conflict")
    );
    let state = fresh_state();
    let before = seed(
        &state,
        "expired",
        "old-epoch",
        100,
        Some(r#"{"owner_receipt":"durable"}"#),
    );
    assert_eq!(
        rebind(&state, &before, "current-epoch", "new-id", false),
        Err("xingshi.repair.conflict")
    );
    let state = fresh_state();
    let before = seed(&state, "source_closed", "old-epoch", 100, None);
    assert_eq!(
        rebind(&state, &before, "current-epoch", "new-id", true),
        Err("xingshi.repair.conflict"),
        "a real owner receipt blocks renewal even if SQLite receipt is absent"
    );
    for (owner, workspace, hash) in [
        ("foreign-owner", "workspace", "a".repeat(64)),
        ("owner", "foreign-workspace", "a".repeat(64)),
        ("owner", "workspace", "b".repeat(64)),
    ] {
        assert_eq!(
            state.rebind_memory_confirmation(
                &before,
                owner,
                workspace,
                "current-epoch",
                &hash,
                "new-id",
                &json!({}),
                &json!({}),
                false,
                200
            ),
            Err("xingshi.repair.conflict")
        );
    }
    assert_eq!(
        rebind(&state, &before, "current-epoch", "old-proposal", false),
        Err("xingshi.repair.conflict"),
        "same-ID ABA is forbidden"
    );
    assert_eq!(
        state
            .memory_attempt("stable-attempt")
            .unwrap()
            .unwrap()
            .proposal_id,
        "old-proposal"
    );
    assert_eq!(
        state
            .owner_effect_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[test]
fn memory_reconfirmation_competing_renewals_preserve_one_generation_and_one_attempt() {
    let state = Arc::new(fresh_state());
    let before = seed(&state, "source_closed", "same-epoch", 500, None);
    let barrier = Arc::new(Barrier::new(3));
    let mut threads = Vec::new();
    for id in ["confirmation-a", "confirmation-b"] {
        let state = state.clone();
        let before = before.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            rebind(&state, &before, "same-epoch", id, false)
        }));
    }
    barrier.wait();
    let results = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| **result == Err("xingshi.repair.conflict"))
            .count(),
        1
    );
    state
        .with_store(|store| {
            assert_eq!(
                store
                    .query_row(
                        "SELECT count(*) FROM repair_proposals WHERE attempt_id='stable-attempt'",
                        [],
                        |row| row.get::<_, u64>(0)
                    )
                    .unwrap(),
                1
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(
        state
            .owner_effect_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}
