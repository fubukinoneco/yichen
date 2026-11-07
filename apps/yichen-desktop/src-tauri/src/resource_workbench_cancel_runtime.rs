use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use yichen_contracts::LlmWorkbenchRunReference;
use yichen_resource::PostgresResourceIdentityStore;
use yichen_resource::workbench_cancel_outbox::{
    WORKBENCH_CANCEL_COMPLETED_RETENTION_MS, WorkbenchCancelClaim, WorkbenchCancelOutboxErrorKind,
    WorkbenchCancelTargetKind,
};

use crate::ipc;
use crate::llm_workbench::DesktopLlmWorkbenchRuntimeBridge;

const CANCEL_CLAIM_LIMIT: u16 = 4;
const CANCEL_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
const CANCEL_FAILED_CODE: &str = "llm.workbench.cancel_failed";
const RUN_NOT_FOUND_CODE: &str = "llm.workbench.run_not_found";

pub(crate) fn process_resource_workbench_cancel_outbox_once(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    owner_id: &str,
    worker_id: &str,
) -> Result<u16, &'static str> {
    crate::resource_stage1_direct_runtime::drain_structure_task_reports(
        store, workbench, owner_id,
    )?;
    let now_unix_ms = ipc::unix_time_ms()?.max(1);
    if let Some(completed_before_unix_ms) =
        now_unix_ms.checked_sub(WORKBENCH_CANCEL_COMPLETED_RETENTION_MS)
    {
        let _ = store.compact_completed_workbench_cancels(
            owner_id,
            completed_before_unix_ms.max(1),
            CANCEL_CLAIM_LIMIT,
        );
    }
    let suffix = ipc::random_hex(12)?;
    let lease_token = format!("resource-cancel-{worker_id}-{suffix}");
    let claims = store
        .claim_due_workbench_cancels(owner_id, &lease_token, now_unix_ms, CANCEL_CLAIM_LIMIT)
        .map_err(|_| "resource.workbench_cancel.storage_unavailable")?;
    let claimed =
        u16::try_from(claims.len()).map_err(|_| "resource.workbench_cancel.claim_invalid")?;
    let settlement_failed = process_claim_batch(&claims, |claim| {
        process_claim(store, workbench, claim, now_unix_ms)
    });
    if settlement_failed {
        return Err("resource.workbench_cancel.settlement_failed");
    }
    Ok(claimed)
}

fn process_claim_batch(
    claims: &[WorkbenchCancelClaim],
    mut process: impl FnMut(&WorkbenchCancelClaim) -> Result<(), &'static str>,
) -> bool {
    let mut settlement_failed = false;
    for claim in claims {
        if process(claim).is_err() {
            settlement_failed = true;
        }
    }
    settlement_failed
}

fn process_claim(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    claim: &WorkbenchCancelClaim,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    let run_ids = cancellation_run_ids(claim);
    let mut first_error = None::<String>;
    let mut saw_not_found = false;
    for run_id in run_ids {
        // The durable domain reference identifies its protocol. Never send a
        // structure Task to the retired Run cancellation API.
        if let Some(mut task) = store
            .load_resource_structure_task(&claim.owner_id, &run_id)
            .map_err(|_| "resource.workbench_cancel.storage_unavailable")?
        {
            let execution_ref = match task.execution_ref.clone() {
                Some(execution_ref) => execution_ref,
                None if !task.submit_started => continue,
                None => {
                    match crate::resource_stage1_direct_runtime::submit_structure_task_execution(
                        store,
                        workbench,
                        &task,
                        now_unix_ms,
                    ) {
                        Ok(Some(execution_ref)) => {
                            task.execution_ref = Some(execution_ref.clone());
                            execution_ref
                        }
                        Ok(None) | Err(_) => {
                            first_error.get_or_insert_with(|| CANCEL_FAILED_CODE.to_owned());
                            continue;
                        }
                    }
                }
            };
            let trace = ipc::fresh_trace()?;
            let caller_idempotency_key = format!("structure-cancel-{}", task.external_task_ref);
            match workbench.resource_structure_task_request(&claim.owner_id, &task.workspace_id, &trace,
                "llm.task.cancel", serde_json::json!({"schema_version":"2.0","operation":"llm.task.cancel",
                    "caller_idempotency_key":&caller_idempotency_key,
                    "execution_ref":&execution_ref,"reason":"The resource domain cancelled this task."}),
                Instant::now()+CANCEL_ATTEMPT_TIMEOUT) {
                Ok(result) => {
                    let valid=result.get("schema_version").and_then(serde_json::Value::as_str)==Some("2.0")
                        && result.get("operation").and_then(serde_json::Value::as_str)==Some("llm.task.cancel.result")
                        && result.get("caller_idempotency_key").and_then(serde_json::Value::as_str)==Some(caller_idempotency_key.as_str())
                        && result.get("execution_ref").and_then(serde_json::Value::as_str)==Some(execution_ref.as_str());
                    match (valid,result.get("disposition").and_then(serde_json::Value::as_str)) {
                        (true,Some("cancelling"|"already_cancelling"|"already_terminal"))=>{},
                        (true,Some("not_found"))=>saw_not_found=true,
                        _=>{first_error.get_or_insert_with(||CANCEL_FAILED_CODE.to_owned());},
                    }
                },
                Err(_)=>{first_error.get_or_insert_with(||CANCEL_FAILED_CODE.to_owned());},
            }
            continue;
        }
        // A submit/get exchange can hold the Workbench runtime lock while the
        // provider is still running. Interrupt that exact run before issuing
        // the bounded remote cancel so local cancellation is never forced to
        // wait for the ordinary sidecar request timeout.
        workbench.interrupt_run_exchanges(&run_id);
        let trace = match ipc::fresh_trace() {
            Ok(trace) => trace,
            Err(_) => {
                first_error.get_or_insert_with(|| CANCEL_FAILED_CODE.to_owned());
                continue;
            }
        };
        if let Err(error) = workbench.cancel_run_for_actor_until(
            &claim.owner_id,
            &trace,
            &LlmWorkbenchRunReference { run_id },
            Instant::now() + CANCEL_ATTEMPT_TIMEOUT,
        ) {
            if error.code == RUN_NOT_FOUND_CODE {
                saw_not_found = true;
            } else {
                first_error.get_or_insert_with(|| stable_cancel_error_code(&error.code));
            }
        }
    }

    if let Some(error_code) = first_error {
        return settle_retry(store, claim, &error_code, now_unix_ms);
    }
    if saw_not_found && now_unix_ms < claim.not_found_grace_until_unix_ms {
        return settle_retry(store, claim, RUN_NOT_FOUND_CODE, now_unix_ms);
    }
    settle_complete(store, claim, now_unix_ms)
}

fn settle_complete(
    store: &PostgresResourceIdentityStore,
    claim: &WorkbenchCancelClaim,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    match store.complete_workbench_cancel(claim, now_unix_ms) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == WorkbenchCancelOutboxErrorKind::Conflict => Ok(()),
        Err(_) => Err("resource.workbench_cancel.storage_unavailable"),
    }
}

fn settle_retry(
    store: &PostgresResourceIdentityStore,
    claim: &WorkbenchCancelClaim,
    error_code: &str,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    match store.retry_workbench_cancel(claim, error_code, now_unix_ms) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == WorkbenchCancelOutboxErrorKind::Conflict => Ok(()),
        Err(_) => Err("resource.workbench_cancel.storage_unavailable"),
    }
}

fn cancellation_run_ids(claim: &WorkbenchCancelClaim) -> Vec<String> {
    match claim.target_kind {
        WorkbenchCancelTargetKind::Run => vec![claim.target_id.clone()],
        WorkbenchCancelTargetKind::Stage3Session => {
            let digest = format!("{:x}", Sha256::digest(claim.target_id.as_bytes()));
            let digest = &digest[..32];
            vec![
                format!("stage3-semantic-run-{digest}"),
                format!("stage3-verification-run-{digest}"),
            ]
        }
    }
}

fn stable_cancel_error_code(code: &str) -> String {
    if code.len() <= 128
        && code.contains('.')
        && code.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
    {
        code.to_owned()
    } else {
        CANCEL_FAILED_CODE.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(kind: WorkbenchCancelTargetKind, target_id: &str) -> WorkbenchCancelClaim {
        WorkbenchCancelClaim {
            owner_id: "owner-1".to_owned(),
            target_kind: kind,
            target_id: target_id.to_owned(),
            reason_code: "resource.test.cancel".to_owned(),
            enqueue_generation: 1,
            attempt_count: 0,
            not_found_grace_until_unix_ms: 241_000,
            lease_token: "lease-1".to_owned(),
        }
    }

    #[test]
    fn run_target_is_exact_and_stage3_session_expands_to_both_lanes() {
        assert_eq!(
            cancellation_run_ids(&claim(WorkbenchCancelTargetKind::Run, "run-1")),
            vec!["run-1"]
        );
        let session = claim(WorkbenchCancelTargetKind::Stage3Session, "session-1");
        let run_ids = cancellation_run_ids(&session);
        assert_eq!(run_ids.len(), 2);
        assert!(run_ids[0].starts_with("stage3-semantic-run-"));
        assert!(run_ids[1].starts_with("stage3-verification-run-"));
    }

    #[test]
    fn unstable_external_error_text_never_enters_the_outbox() {
        assert_eq!(stable_cancel_error_code("bad\nsecret"), CANCEL_FAILED_CODE);
        assert_eq!(
            stable_cancel_error_code("llm.workbench.sidecar_unavailable"),
            "llm.workbench.sidecar_unavailable"
        );
    }

    #[test]
    fn not_found_grace_covers_the_hard_submit_dispatch_window() {
        let dispatch_ms =
            u64::try_from(yichen_managed_sidecar::MANAGED_SIDECAR_REQUEST_TIMEOUT.as_millis())
                .expect("dispatch timeout fits u64");
        assert!(
            yichen_resource::workbench_cancel_outbox::WORKBENCH_CANCEL_NOT_FOUND_GRACE_MS
                >= dispatch_ms.saturating_add(60_000)
        );
    }

    #[test]
    fn one_broken_claim_does_not_starve_later_claims_in_the_same_batch() {
        let claims = vec![
            claim(WorkbenchCancelTargetKind::Run, "run-broken"),
            claim(WorkbenchCancelTargetKind::Run, "run-healthy"),
        ];
        let mut processed = Vec::new();
        let failed = process_claim_batch(&claims, |claim| {
            processed.push(claim.target_id.clone());
            if claim.target_id == "run-broken" {
                Err("broken")
            } else {
                Ok(())
            }
        });
        assert!(failed);
        assert_eq!(processed, vec!["run-broken", "run-healthy"]);
    }

    #[test]
    fn cancellation_cleanup_has_a_bounded_rpc_budget_and_batch_size() {
        const { assert!(CANCEL_CLAIM_LIMIT <= 4) };
        assert!(CANCEL_ATTEMPT_TIMEOUT <= Duration::from_secs(2));
        let source = include_str!("resource_workbench_cancel_runtime.rs");
        assert!(source.contains("cancel_run_for_actor_until"));
        assert!(!source.contains("workbench.cancel_run_for_actor(\n"));
    }
}
