//! Fence the gap between external admission and local ticket persistence.
//! A missing receipt is not evidence that the model was never invoked.

use super::*;
use yichen_jobs::{
    effect_checkpoint_binding, effect_checkpoint_revision, has_pending_effect_dispatch,
};
use yichen_xingshi_runtime::FormalStepRecord;

fn hold(context: &mut JobExecutionContext, reason: &str) -> FormalExecutionFailure {
    formal_worker_diagnostic(context, "model_reconciliation_required", reason);
    // A lost lease cannot write. The queue still has its dispatch marker, or
    // for a legacy attempt the original formal_steps row has not been replaced.
    if context.hold_for_reconciliation().is_err() {
        formal_worker_diagnostic(
            context,
            "model_reconciliation_required",
            "lease_unavailable",
        );
    }
    FormalExecutionFailure::stopped()
}

fn has_output(checkpoint: &FormalRunCheckpoint, key: &str) -> bool {
    checkpoint.completed_model_steps.contains_key(key)
        || checkpoint.prepared_model_steps.contains_key(key)
}

fn has_ticket(checkpoint: &FormalRunCheckpoint, key: &str) -> bool {
    checkpoint.pending_model_steps.contains_key(key)
        || checkpoint
            .model_step_attempt_history
            .get(key)
            .is_some_and(|items| !items.is_empty())
}

fn covers_previous_attempt(
    checkpoint: &FormalRunCheckpoint,
    key: &str,
    prior: &FormalStepRecord,
    kind: FormalStepKind,
    attempt: u32,
) -> bool {
    if prior.run_id != checkpoint.run_id
        || prior.step_id != key
        || prior.step_kind != kind
        || prior.attempt == 0
        || prior.attempt > attempt
    {
        return false;
    }
    if matches!(
        prior.status,
        FormalStepStatus::Completed | FormalStepStatus::CompletedNoop
    ) || has_output(checkpoint, key)
    {
        return true;
    }
    // A legacy backup can still show a live ticket that was later archived
    // before a different submission. It cannot vouch for that later attempt.
    if let Some(ticket) = checkpoint.pending_model_steps.get(key) {
        return ticket.job_ref.attempt == prior.attempt;
    }
    checkpoint
        .model_step_attempt_history
        .get(key)
        .is_some_and(|items| {
            items
                .last()
                .is_some_and(|item| item.ticket.job_ref.attempt == prior.attempt)
        })
}

fn accounted_checkpoint(
    job: &JobRecord,
    step: &yichen_contracts::JobStep,
    store: &PostgresXingshiFormalStore,
    artifacts: &FormalHostArtifactStore,
    run: &FormalRunRecord,
    kind: FormalStepKind,
) -> Result<Option<FormalRunCheckpoint>, &'static str> {
    let key = &step.step_id;
    let binding = effect_checkpoint_binding(step);
    let minimum = effect_checkpoint_revision(step);
    // Paused -> resume can keep the original attempt number, including 1.
    // Only the durable formal step can tell us whether an old worker started.
    let prior = if binding.is_none() {
        store
            .get_formal_step(&run.run_id, key)
            .map_err(|_| "xingshi.formal_database_unavailable")?
    } else {
        None
    };
    if minimum.is_none() && prior.is_none() {
        return Ok(None);
    }
    // Do not repair a damaged main copy from its older backup before checking
    // that it actually includes the ticket known to PostgreSQL.
    let checkpoint = artifacts.read_checkpoint(&run.run_id, false)?;
    if minimum.is_some_and(|floor| {
        checkpoint.checkpoint_revision < floor
            || (!has_output(&checkpoint, key) && !has_ticket(&checkpoint, key))
    }) {
        return Err("model_checkpoint_regressed");
    }
    if prior
        .as_ref()
        .is_some_and(|row| !covers_previous_attempt(&checkpoint, key, row, kind, step.attempt))
    {
        return Err("legacy_submission_unconfirmed");
    }
    if has_ticket(&checkpoint, key) {
        recovery_model_tickets(&checkpoint, run, job)?;
        for ticket in checkpoint.pending_model_steps.get(key).into_iter().chain(
            checkpoint
                .model_step_attempt_history
                .get(key)
                .into_iter()
                .flatten()
                .map(|item| &item.ticket),
        ) {
            if ticket.job_ref.step_id != *key
                || ticket.job_ref.attempt > step.attempt
                || !formal_model_ticket_matches_scope(&ticket.job_ref, run, job)
                || binding.is_some_and(|digest| digest != ticket.request_binding_sha256)
            {
                return Err("model_ticket_scope_changed");
            }
        }
    }
    Ok(Some(checkpoint))
}

pub(super) fn recover(
    context: &mut JobExecutionContext,
    store: &PostgresXingshiFormalStore,
    artifacts: &FormalHostArtifactStore,
    run: &FormalRunRecord,
    kind: FormalStepKind,
) -> Result<FormalRunCheckpoint, FormalExecutionFailure> {
    match accounted_checkpoint(context.job(), context.step(), store, artifacts, run, kind) {
        Ok(Some(checkpoint)) => Ok(checkpoint),
        Ok(None) => artifacts
            .load_or_new_checkpoint(&run.run_id)
            .map_err(FormalExecutionFailure::failed),
        Err(code @ "xingshi.formal_database_unavailable") => {
            Err(FormalExecutionFailure::failed(code))
        }
        Err(code) => Err(hold(context, code)),
    }
}

fn unsettled_model_steps(job: &JobRecord) -> impl Iterator<Item = &yichen_contracts::JobStep> {
    job.steps.iter().filter(|step| {
        step.attempt > 0
            && step.state != yichen_contracts::JobStepState::Succeeded
            && FORMAL_MODEL_OPERATIONS.contains(&step.operation.as_str())
    })
}

pub(super) fn needs_accounting(job: &JobRecord) -> bool {
    unsettled_model_steps(job).next().is_some()
}

/// The general queue can be cancelled between cold recovery and handler
/// entry. Recheck evidence before the business period is released for rerun.
pub(super) fn require_accounted(
    job: &JobRecord,
    store: &PostgresXingshiFormalStore,
    artifacts: &FormalHostArtifactStore,
    run: &FormalRunRecord,
) -> Result<(), &'static str> {
    const UNCONFIRMED: &str = "xingshi.formal.model_cancellation_unconfirmed";
    if job.job_id != run.job_id
        || job.workspace_id != run.workspace_id
        || has_pending_effect_dispatch(job)
    {
        return Err(UNCONFIRMED);
    }
    for step in unsettled_model_steps(job) {
        // An offline owner may have stopped the worker and cleared
        // current_step_id. This does not settle a previously armed dispatch.
        if step.replay_policy == yichen_contracts::JobStepReplayPolicy::NonReplayable {
            return Err(UNCONFIRMED);
        }
        let config = business_node_config(run, &step.step_id).map_err(|_| UNCONFIRMED)?;
        accounted_checkpoint(job, step, store, artifacts, run, config.formal_step_kind)
            .map_err(|_| UNCONFIRMED)?;
    }
    Ok(())
}

pub(super) fn preserve_unverified_ticket(
    context: &mut JobExecutionContext,
    checkpoint: &FormalRunCheckpoint,
    error: FormalExecutionFailure,
) -> FormalExecutionFailure {
    let key = &context.step().step_id;
    if !error.stopped && !has_output(checkpoint, key) && has_ticket(checkpoint, key) {
        return hold(context, &error.code);
    }
    error
}

fn fence_rejected(context: &mut JobExecutionContext) -> FormalExecutionFailure {
    // A concurrent pause/cancel can arrive before the heartbeat notification.
    // No remote submit was made if the pre-dispatch gate refused it.
    if context.execution_cancelled() {
        return FormalExecutionFailure::stopped();
    }
    match context.safe_point(context.job().progress.clone(), None) {
        Ok(JobControl::Paused | JobControl::Cancelled) => FormalExecutionFailure::stopped(),
        Err(_) if context.execution_cancelled() => FormalExecutionFailure::stopped(),
        _ => FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed"),
    }
}

pub(super) fn bind(
    context: &mut JobExecutionContext,
    request: &SidecarFormalSubmitRequest,
    checkpoint: &FormalRunCheckpoint,
) -> Result<(), FormalExecutionFailure> {
    let key = &request.step_id;
    if has_output(checkpoint, key) {
        return Ok(());
    }
    let digest = validate_formal_target_retry_tickets(checkpoint, key, request)
        .map_err(|_| hold(context, "model_ticket_binding_invalid"))?;
    if let Some(bound) = effect_checkpoint_binding(context.step()) {
        if bound != digest {
            return Err(hold(context, "model_request_changed"));
        }
        return Ok(());
    }
    let result = if has_ticket(checkpoint, key) {
        context.bind_effect_checkpoint_at(&digest, checkpoint.checkpoint_revision)
    } else {
        context.bind_effect_checkpoint(&digest)
    };
    result.map_err(|_| fence_rejected(context))
}

pub(super) fn submit_and_persist<T>(
    context: &mut JobExecutionContext,
    submit: impl FnOnce(
        &mut dyn FnMut() -> bool,
    ) -> Result<SidecarFormalSubmitResult, FormalExecutionFailure>,
    persist: impl FnOnce(
        &JobExecutionContext,
        SidecarFormalSubmitResult,
    ) -> Result<(T, u64), FormalExecutionFailure>,
) -> Result<T, FormalExecutionFailure> {
    let mut requested = false;
    let result = submit(&mut || {
        requested = true;
        context.begin_effect_dispatch().is_ok()
    });
    if !has_pending_effect_dispatch(context.job()) {
        return match result {
            Err(failure) if !requested => Err(failure),
            Err(_) => Err(fence_rejected(context)),
            Ok(_) => Err(hold(context, "model_unfenced_receipt")),
        };
    }
    let submitted = result.map_err(|failure| hold(context, &failure.code))?;
    let (ticket, revision) =
        persist(context, submitted).map_err(|failure| hold(context, &failure.code))?;
    context
        .finish_effect_dispatch_at(revision)
        .map_err(|_| hold(context, "model_receipt_not_bound"))?;
    Ok(ticket)
}

#[cfg(test)]
#[path = "xingshi_model_dispatch_tests.rs"]
mod tests;
