use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_xingshi_runtime::{FormalRunReceipt, FormalRunRecord, FormalRunStatus, XingshiFormalErrorKind};

use crate::xingshi_notice::{XingshiNotice, XingshiNoticeOutbox};

pub(crate) const USER_CANCEL_REASON: &str = "xingshi.formal.cancel.user";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskBoundaryObservationFailure {
    RunProof(&'static str),
    SharedStorage(&'static str),
}

impl TaskBoundaryObservationFailure {
    pub(crate) fn from_run_read(kind: XingshiFormalErrorKind, code: &'static str) -> Self {
        match kind {
            XingshiFormalErrorKind::InvalidRequest | XingshiFormalErrorKind::NotFound
            | XingshiFormalErrorKind::StorageIntegrity => Self::RunProof(code),
            _ => Self::SharedStorage(code),
        }
    }
}

fn source_selection_projection(run: &FormalRunRecord) -> Result<Value, &'static str> {
    let Some(selection) = run.source_selection.as_ref() else { return Ok(Value::Null); };
    let full = serde_json::to_value(selection).map_err(|_| "xingshi.notice_boundary_invalid")?;
    // Selection has only optional time strings and a flat ID list. Sorting the
    // actual stored keys also stays canonical under serde's preserve_order.
    let canonical = full.as_object().ok_or("xingshi.notice_boundary_invalid")?.iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    let canonical = serde_json::to_vec(&canonical).map_err(|_| "xingshi.notice_boundary_invalid")?;
    let count = selection.source_ids.len();
    let has_bounds = selection.start_at.is_some() || selection.end_before.is_some();
    let mode = match (count > 0, has_bounds) {
        (true, true) => "source_ids_and_time_window",
        (true, false) => "source_ids",
        _ => "time_window",
    };
    Ok(json!({
        "schema_version": 1, "selection_mode": mode,
        "start_at": selection.start_at, "end_before": selection.end_before,
        "source_id_count": count, "selection_sha256": format!("{:x}", Sha256::digest(&canonical)),
        "full_selection_run_id": run.run_id,
        "selection_read_operation": "xingshi.formal.get", "selection_read_path": "run.source_selection",
        "source_ids": (count <= 16).then_some(&selection.source_ids),
        "source_ids_omitted": count > 16, "identifiers_are_not_read_evidence": true,
    }))
}

fn task_data(run: &FormalRunRecord, phase: &str) -> Result<Value, &'static str> {
    Ok(json!({
        "schema_version": 1,
        "database_workspace_id": run.workspace_id,
        "formal_run_id": run.run_id,
        "queue_job_id": run.job_id,
        "generation": run.generation,
        "phase": phase,
        "phase_version": 1,
        "task_kind": run.task_kind,
        "period_key": run.period_key,
        "trigger_kind": run.trigger_kind,
        "timezone_name": run.timezone_name,
        "window_start_unix_ms": run.window_start_unix_ms,
        "window_end_exclusive_unix_ms": run.window_end_exclusive_unix_ms,
        "graph_id": run.graph_id,
        "graph_hash": run.graph_hash,
        "prompt_bundle_hash": run.prompt_bundle_hash,
        "source_selection": source_selection_projection(run)?,
    }))
}

fn receipt_summary(receipt: &FormalRunReceipt) -> Value {
    let barriers = receipt.barrier_summary.as_object();
    let barrier_projection = barriers.into_iter().flat_map(|barriers| barriers.iter()).take(16)
        .filter(|(id, _)| id.len() <= 160)
        .map(|(id, barrier)| {
            let mut projected = serde_json::Map::new();
            projected.insert("barrier_id".to_owned(), json!(id));
            for key in ["kind", "status", "evidence_sha256"] {
                if let Some(value) = barrier.get(key).filter(|value| value.as_str().is_some_and(|text| text.len() <= 160)) {
                    projected.insert(key.to_owned(), value.clone());
                }
            }
            Value::Object(projected)
        }).collect::<Vec<_>>();
    let mut result_projection = serde_json::Map::new();
    for key in ["schema_version", "run_id", "task_kind", "period_key", "status",
        "source_manifest_sha256", "commit_sha256", "backup_manifest_sha256",
        "backup_notebook_receipt_sha256", "backup_notebook_chain_sha256", "backup_notebook_segment_count"]
    {
        if let Some(value) = receipt.result.get(key).filter(|value| value.is_null() || value.is_boolean() || value.is_number()
            || value.as_str().is_some_and(|text| text.len() <= 160))
        {
            result_projection.insert(key.to_owned(), value.clone());
        }
    }
    json!({
        "completed_at_unix_ms": receipt.completed_at_unix_ms,
        "commit_count": receipt.commit_ids.len(),
        "barrier_count": barriers.map_or(0, |barriers| barriers.len()),
        "barriers_truncated": barriers.is_some_and(|barriers| barriers.len() > 16),
        "barriers": barrier_projection,
        "result_projection": result_projection,
        "full_receipt_run_id": receipt.run_id,
    })
}

pub(crate) fn task_boundary_start(
    run: &FormalRunRecord,
    owner: &str,
    personal_workspace: &str,
) -> Result<XingshiNotice, &'static str> {
    if run.generation == 0 || run.window_end_exclusive_unix_ms <= run.window_start_unix_ms {
        return Err("xingshi.notice_boundary_invalid");
    }
    // Python renders the authoritative task-kind rules and optional ledger guidance
    // before durable admission. This envelope never copies source materials.
    XingshiNotice::new(
        "task_boundary_start",
        format!("{}:{}:start:1", run.run_id, run.generation),
        owner.to_owned(),
        personal_workspace.to_owned(),
        run.created_at_unix_ms,
        task_data(run, "start")?,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn task_boundary_end(
    run: &FormalRunRecord,
    owner: &str,
    personal_workspace: &str,
    receipt: Option<&FormalRunReceipt>,
    terminal_queue_revision: Option<u64>,
    summary: &str,
    failure_stage: Option<&str>,
    error_code: Option<&str>,
    watermark: &Value,
) -> Result<XingshiNotice, &'static str> {
    if run.revision == 0 || run.generation == 0 || summary.is_empty() || summary.len() > 4096 {
        return Err("xingshi.notice_boundary_invalid");
    }
    match watermark.get("state").and_then(Value::as_str) {
        Some("available") => {}
        Some("unavailable") if watermark.get("reason_code").and_then(Value::as_str).is_some_and(|value| !value.is_empty()) => {}
        _ => return Err("xingshi.notice_boundary_watermark_missing"),
    }
    let successful = matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop);
    let recorded_at = if successful {
        let receipt = receipt.ok_or("xingshi.notice_boundary_receipt_missing")?;
        if receipt.run_id != run.run_id || receipt.status != run.status || receipt.receipt_id.is_empty()
            || receipt.result_sha256.len() != 64 || !receipt.result_sha256.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || error_code.is_some() || failure_stage.is_some()
        {
            return Err("xingshi.notice_boundary_receipt_mismatch");
        }
        receipt.completed_at_unix_ms
    } else {
        if !matches!(run.status, FormalRunStatus::Failed | FormalRunStatus::Cancelled) || receipt.is_some() {
            return Err("xingshi.notice_boundary_not_terminal");
        }
        if terminal_queue_revision.is_none_or(|revision| revision == 0)
            || (run.status == FormalRunStatus::Failed && (failure_stage.is_none() || error_code.is_none()))
        {
            return Err("xingshi.notice_boundary_error_missing");
        }
        run.updated_at_unix_ms
    };
    let mut data = task_data(run, "end")?;
    let outcome_identity = if let Some(receipt) = receipt {
        format!("receipt\0{}\0{}", receipt.receipt_id, receipt.result_sha256)
    } else {
        let state = serde_json::to_value(run.status).map_err(|_| "xingshi.notice_boundary_invalid")?;
        format!("terminal\0{}\0{}\0{}\0{}", run.job_id,
            terminal_queue_revision.ok_or("xingshi.notice_boundary_error_missing")?,
            state.as_str().ok_or("xingshi.notice_boundary_invalid")?, error_code.unwrap_or(""))
    };
    let outcome_id = format!("{:x}", Sha256::digest(outcome_identity.as_bytes()));
    data["terminal_revision"] = json!(run.revision);
    data["terminal_queue_revision"] = json!(terminal_queue_revision);
    data["outcome_id"] = json!(outcome_id);
    data["state"] = json!(run.status);
    data["summary"] = json!(summary);
    data["failure_stage"] = json!(failure_stage);
    data["error_code"] = json!(error_code);
    data["watermark"] = watermark.clone();
    data["receipt_id"] = json!(receipt.map(|receipt| &receipt.receipt_id));
    data["result_sha256"] = json!(receipt.map(|receipt| &receipt.result_sha256));
    data["commit_ids"] = receipt.map(|receipt| json!(receipt.commit_ids)).unwrap_or_else(|| json!([]));
    data["commit_observation"] = json!(if successful { "completion_receipt" } else { "unknown_without_completion_receipt" });
    data["receipt_summary"] = receipt.map(receipt_summary).unwrap_or(Value::Null);
    XingshiNotice::new(
        "task_boundary_end",
        format!("{}:{}:end:{outcome_id}", run.run_id, run.generation),
        owner.to_owned(),
        personal_workspace.to_owned(),
        recorded_at,
        data,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn task_boundary_user_closed_failed_attempt(
    run: &FormalRunRecord,
    owner: &str,
    personal_workspace: &str,
    terminal_queue_revision: u64,
    summary: &str,
    failure_stage: &str,
    error_code: &str,
    watermark: &Value,
) -> Result<XingshiNotice, &'static str> {
    if run.status != FormalRunStatus::Cancelled || run.error_code.as_deref() != Some(USER_CANCEL_REASON)
        || run.revision == 0 || failure_stage.is_empty() || error_code.is_empty()
    {
        return Err("xingshi.notice_boundary_cancellation_unproved");
    }
    let end = task_boundary_end(run, owner, personal_workspace, None, Some(terminal_queue_revision),
        summary, Some(failure_stage), Some(error_code), watermark)?;
    let cancellation_identity = format!("formal_cancel\0{}\0{}\0{}\0{USER_CANCEL_REASON}",
        run.run_id, run.generation, run.revision);
    let cancellation_sha256 = format!("{:x}", Sha256::digest(cancellation_identity.as_bytes()));
    let outcome_identity = format!("failed_queue_formal_cancel\0{}\0{}\0{}\0{}",
        run.job_id, terminal_queue_revision, error_code, cancellation_sha256);
    let outcome_id = format!("{:x}", Sha256::digest(outcome_identity.as_bytes()));
    let mut data = end.data;
    data["outcome_id"] = json!(outcome_id);
    data["formal_state"] = json!("cancelled");
    data["queue_state"] = json!("failed");
    data["formal_cancellation_reason"] = json!(USER_CANCEL_REASON);
    data["formal_cancellation_revision"] = json!(run.revision);
    data["formal_cancellation_sha256"] = json!(cancellation_sha256);
    XingshiNotice::new("task_boundary_end", format!("{}:{}:end:{outcome_id}", run.run_id, run.generation),
        owner.to_owned(), personal_workspace.to_owned(), end.recorded_at_unix_ms, data)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn task_boundary_committed_task_tail(
    run: &FormalRunRecord, owner: &str, personal_workspace: &str,
    receipt: &FormalRunReceipt, job: &yichen_contracts::JobRecord,
    summary: &str, watermark: &Value,
) -> Result<XingshiNotice, &'static str> {
    use yichen_contracts::{JobState, JobStepState};
    if run.task_kind == yichen_xingshi_runtime::FormalTaskKind::MonthlyBackup
        || (job.state == JobState::Failed
            && run.task_kind != yichen_xingshi_runtime::FormalTaskKind::DailyCognitionAndTemporaryKnowledge)
        || !matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop)
        || job.job_id != run.job_id || job.workspace_id != run.workspace_id || job.created_by != owner
        || job.revision == 0 || job.updated_at_unix_ms < receipt.completed_at_unix_ms
        || !matches!(job.state, JobState::Failed | JobState::Cancelled)
    {
        return Err("xingshi.notice_boundary_tail_unproved");
    }
    let expected = yichen_xingshi_runtime::build_formal_job(run, job.trace.clone(), owner)
        .map_err(|_| "xingshi.notice_boundary_tail_unproved")?;
    if job.job_type != expected.job_type || job.steps.len() != expected.steps.len()
        || job.steps.iter().zip(&expected.steps).any(|(actual, expected)|
            actual.step_id != expected.step_id || actual.operation != expected.operation)
        || job.steps[..job.steps.len()-1].iter().any(|step| step.state != JobStepState::Succeeded)
    {
        return Err("xingshi.notice_boundary_tail_unproved");
    }
    job.validate().map_err(|_| "xingshi.notice_boundary_tail_unproved")?;
    let queue_state = if job.state == JobState::Failed { "failed" } else { "cancelled" };
    let tail_error = if job.state == JobState::Failed {
        Some(job.error.as_ref().map(|error| error.code.as_str())
            .filter(|code| !code.is_empty() && code.len() <= 160
                && code.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte)))
            .ok_or("xingshi.notice_boundary_error_missing")?)
    } else { None };
    let end = task_boundary_end(run, owner, personal_workspace, Some(receipt),
        Some(job.revision), summary, None, None, watermark)?;
    let outcome_id = format!("{:x}", Sha256::digest(format!(
        "committed_tail\0{}\0{}\0{}\0{}\0{}", receipt.receipt_id, receipt.result_sha256,
        job.job_id, job.revision, queue_state,
    ).as_bytes()));
    let mut data = end.data;
    data["task_outcome"] = json!(queue_state);
    data["queue_state"] = json!(queue_state);
    data["tail_failure_stage"] = json!(tail_error.map(|_| "05-finalize"));
    data["tail_error_code"] = json!(tail_error);
    data["outcome_id"] = json!(outcome_id);
    XingshiNotice::new("task_boundary_end", format!("{}:{}:end:{outcome_id}", run.run_id, run.generation),
        owner.to_owned(), personal_workspace.to_owned(), job.updated_at_unix_ms, data)
}

pub(crate) fn enqueue_task_boundaries(
    outbox: &XingshiNoticeOutbox,
    start: XingshiNotice,
    end: Option<XingshiNotice>,
) -> Result<(), &'static str> {
    if start.kind != "task_boundary_start" || end.as_ref().is_some_and(|end| {
        end.kind != "task_boundary_end" || end.actor_id != start.actor_id
            || end.workspace_id != start.workspace_id
            || end.data.get("formal_run_id") != start.data.get("formal_run_id")
            || end.data.get("generation") != start.data.get("generation")
    }) {
        return Err("xingshi.notice_boundary_invalid");
    }
    outbox.enqueue(start)?;
    if let Some(end) = end {
        outbox.enqueue(end)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_xingshi_runtime::FormalTaskKind;

    fn fixture_run(status: FormalRunStatus) -> FormalRunRecord {
        FormalRunRecord {
            run_id: "xrun_boundary".to_owned(), job_id: "xjob_boundary".to_owned(),
            workspace_id: "database-workspace".to_owned(), task_kind: FormalTaskKind::WeeklyJournal,
            period_key: "2026-W40".to_owned(), generation: 1,
            supersedes_run_id: None, supersession_kind: None, trigger_kind: "manual".to_owned(),
            status, timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: 1, window_end_exclusive_unix_ms: 2,
            graph_id: "graph".to_owned(), graph_hash: "a".repeat(64), binding_version: 1,
            prompt_bundle_hash: "b".repeat(64), output_contract_version: 1,
            route: json!({}), source_selection: None, source_manifest_sha256: None,
            source_fingerprint_sha256: None, error_code: None, revision: 9,
            created_at_unix_ms: 1, updated_at_unix_ms: 2,
        }
    }

    #[test]
    fn success_requires_its_real_receipt_and_identity_does_not_follow_unrelated_run_revision() {
        let mut run = fixture_run(FormalRunStatus::Completed);
        let watermark = json!({"state":"available", "m01_sequence":42});
        assert!(matches!(task_boundary_end(&run, "owner", "workspace", None, None,
            "complete", None, None, &watermark), Err("xingshi.notice_boundary_receipt_missing")));
        let receipt = FormalRunReceipt {
            receipt_id: "receipt-one".to_owned(), run_id: run.run_id.clone(), status: run.status,
            barrier_summary: json!({}), commit_ids: vec!["commit-one".to_owned()],
            result: json!({"status":"completed"}), result_sha256: "c".repeat(64),
            completed_at_unix_ms: 2,
        };
        let first = task_boundary_end(&run, "owner", "workspace", Some(&receipt), None,
            "complete", None, None, &watermark).expect("real receipt");
        run.revision += 1;
        let replay = task_boundary_end(&run, "owner", "workspace", Some(&receipt), None,
            "complete", None, None, &watermark).expect("same terminal receipt");
        assert_eq!(first.notice_id, replay.notice_id);
        assert_eq!(first.data["commit_ids"], json!(["commit-one"]));
        assert_eq!(first.recorded_at_unix_ms, receipt.completed_at_unix_ms);
        assert!(matches!(task_boundary_end(&run, "owner", "workspace", Some(&receipt), None,
            "complete", None, None, &Value::Null), Err("xingshi.notice_boundary_watermark_missing")));
    }

    #[test]
    fn failure_needs_queue_terminal_evidence_and_retries_have_separate_outcomes() {
        let run = fixture_run(FormalRunStatus::Failed);
        let watermark = json!({"state":"unavailable", "reason_code":"xingshi.formal_database_unavailable"});
        let failed = task_boundary_end(&run, "owner", "workspace", None, Some(9),
            "failed", Some("model"), Some("xingshi.formal.model_failed"), &watermark).expect("failure witness");
        let retry = task_boundary_end(&run, "owner", "workspace", None, Some(13),
            "failed", Some("model"), Some("xingshi.formal.model_failed"), &watermark).expect("new failure witness");
        assert_ne!(failed.notice_id, retry.notice_id);
        assert!(matches!(task_boundary_end(&run, "owner", "workspace", None, None,
            "failed", Some("model"), Some("xingshi.formal.model_failed"), &watermark), Err("xingshi.notice_boundary_error_missing")));
        let running = fixture_run(FormalRunStatus::Running);
        assert!(matches!(task_boundary_end(&running, "owner", "workspace", None, Some(9),
            "not complete", None, None, &watermark), Err("xingshi.notice_boundary_not_terminal")));
    }

    #[test]
    fn user_closed_failed_attempt_keeps_both_states_and_requires_exact_cancellation_evidence() {
        let mut run = fixture_run(FormalRunStatus::Cancelled);
        let watermark = json!({"state":"unavailable", "reason_code":"xingshi.formal.storage_busy"});
        assert!(matches!(task_boundary_user_closed_failed_attempt(&run, "owner", "workspace", 9,
            "period closed; failed history preserved", "model", "model.failed", &watermark),
            Err("xingshi.notice_boundary_cancellation_unproved")));
        run.error_code = Some(USER_CANCEL_REASON.to_owned());
        let closed = task_boundary_user_closed_failed_attempt(&run, "owner", "workspace", 9,
            "period closed; failed history preserved", "model", "model.failed", &watermark).unwrap();
        assert_eq!(closed.data["formal_state"], "cancelled");
        assert_eq!(closed.data["queue_state"], "failed");
        assert_eq!(closed.data["error_code"], "model.failed");
        assert_eq!(closed.data["commit_observation"], "unknown_without_completion_receipt");
        assert_eq!(closed.data["formal_cancellation_revision"], run.revision);
        let pure = task_boundary_end(&run, "owner", "workspace", None, Some(9),
            "cancelled", None, None, &watermark).unwrap();
        assert_ne!(closed.notice_id, pure.notice_id);
        run.revision += 1;
        assert_ne!(closed.notice_id, task_boundary_user_closed_failed_attempt(&run, "owner", "workspace", 9,
            "period closed; failed history preserved", "model", "model.failed", &watermark).unwrap().notice_id);
        run.error_code = Some("xingshi.formal.cancel.other".to_owned());
        assert!(task_boundary_user_closed_failed_attempt(&run, "owner", "workspace", 9,
            "period closed", "model", "model.failed", &watermark).is_err());
    }

    #[test]
    fn observation_failure_classification_uses_the_actual_read_kind_not_diagnostic_text() {
        for kind in [XingshiFormalErrorKind::InvalidRequest, XingshiFormalErrorKind::NotFound,
            XingshiFormalErrorKind::StorageIntegrity]
        {
            assert_eq!(TaskBoundaryObservationFailure::from_run_read(kind, "xingshi.formal.storage_busy"),
                TaskBoundaryObservationFailure::RunProof("xingshi.formal.storage_busy"));
        }
        assert_eq!(TaskBoundaryObservationFailure::from_run_read(XingshiFormalErrorKind::StorageUnavailable,
            "xingshi.formal.storage_integrity"), TaskBoundaryObservationFailure::SharedStorage("xingshi.formal.storage_integrity"));
    }

    #[test]
    fn large_legal_source_selections_are_bounded_pointers_not_copied_material_or_read_evidence() {
        let mut run = fixture_run(FormalRunStatus::Pending);
        run.source_selection = Some(yichen_xingshi_runtime::FormalSourceSelection {
            source_ids: vec!["source-small".to_owned()], ..Default::default()
        });
        let small = task_boundary_start(&run, "owner", "workspace").unwrap();
        assert_eq!(small.data["source_selection"]["selection_sha256"],
            format!("{:x}", Sha256::digest(br#"{"source_ids":["source-small"]}"#)));
        assert_eq!(small.data["source_selection"]["source_ids"], json!(["source-small"]));
        run.source_selection.as_mut().unwrap().source_ids = (0..100_000).map(|id| format!("source-{id}")).collect();
        let large = task_boundary_start(&run, "owner", "workspace").unwrap();
        let selection = &large.data["source_selection"];
        assert_eq!(selection["source_id_count"], 100_000);
        assert_eq!(selection["source_ids_omitted"], true);
        assert_eq!(selection["identifiers_are_not_read_evidence"], true);
        assert!(selection["source_ids"].is_null());
        assert_eq!(selection["full_selection_run_id"], run.run_id);
        assert_eq!(selection["selection_read_operation"], "xingshi.formal.get");
        assert!(serde_json::to_vec(&large.data).unwrap().len() < 2_048);
    }
}
