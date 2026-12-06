use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    BrowserServiceArtifactKind, BrowserServiceDisposition, BrowserServiceExtractRequest,
    BrowserServiceExtractResult, BrowserServiceReceiptRef, BrowserServiceRecipeCheckpoint,
    BrowserServiceRecipeCheckpointRef, BrowserServiceRecipeTermination,
};

use super::PersonRuntime;
use super::mapping::{artifact_provenance, empty_result, page_snapshot_from_meta, result_context};
use super::recipe_runner::RecipeState;
use crate::browser_service::admission::BrowserServiceAdmittedCaller;
use crate::browser_service::artifacts::BrowserArtifactCommit;
use crate::browser_service::recipes::ManagedRecipeDescriptor;
use crate::ipc;

const MAX_EXTRACTION_CONTENT_BYTES: usize = 24 * 1_024 * 1_024;

pub(super) fn finish_recipe(
    runtime: &PersonRuntime,
    caller: &BrowserServiceAdmittedCaller,
    request: &BrowserServiceExtractRequest,
    descriptor: &ManagedRecipeDescriptor,
    receipt: BrowserServiceReceiptRef,
    state: RecipeState,
    termination: BrowserServiceRecipeTermination,
) -> BrowserServiceExtractResult {
    let disposition = match termination {
        BrowserServiceRecipeTermination::Cancelled => BrowserServiceDisposition::Cancelled,
        BrowserServiceRecipeTermination::TimedOut => BrowserServiceDisposition::TimedOut,
        BrowserServiceRecipeTermination::Failed => BrowserServiceDisposition::Failed,
        BrowserServiceRecipeTermination::OutcomeUnknown => {
            BrowserServiceDisposition::OutcomeUnknown
        }
        _ => BrowserServiceDisposition::Succeeded,
    };
    let produced_at = match ipc::unix_time_ms() {
        Ok(now) => now,
        Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
    };
    let policies = match runtime.policies.snapshot() {
        Ok(policies) => policies,
        Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
    };
    let page = match page_snapshot_from_meta(
        &request.page,
        state.document_generation,
        &state.meta,
        &policies,
        produced_at,
    ) {
        Ok(page) => page,
        Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
    };
    let checkpoint_seed = format!(
        "{}:{}:{}:{}:{}",
        request.recipe_ref.as_str(),
        caller.claim().correlation_ref.as_str(),
        state.document_generation,
        state.records_emitted,
        state.completed_steps
    );
    let checkpoint_ref = match BrowserServiceRecipeCheckpointRef::new(format!(
        "browser-checkpoint-{:x}",
        Sha256::digest(checkpoint_seed.as_bytes())
    )) {
        Ok(checkpoint_ref) => checkpoint_ref,
        Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
    };
    let checkpoint = BrowserServiceRecipeCheckpoint {
        checkpoint_ref,
        recipe_ref: descriptor.recipe_ref(),
        page: request.page.clone(),
        document_generation: page.document_generation,
        pages_processed: state.pages_processed,
        records_emitted: state.records_emitted,
        completed_steps: state.completed_steps,
        termination,
    };
    let canonical = match serde_json::to_vec(&json!({
        "schema_version": 1,
        "recipe_ref": request.recipe_ref,
        "page": request.page,
        "document_generation": state.document_generation,
        "termination": termination,
        "records": state.records,
    })) {
        Ok(content) if content.len() <= MAX_EXTRACTION_CONTENT_BYTES => content,
        _ => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
    };
    let provenance = match artifact_provenance(
        caller.claim().correlation_ref.clone(),
        request.page.clone(),
        state.document_generation,
        &state.meta,
        produced_at,
    ) {
        Ok(provenance) => provenance,
        Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
    };
    let artifact = match runtime.artifacts.commit(BrowserArtifactCommit {
        kind: BrowserServiceArtifactKind::Extraction,
        media_type: "application/json",
        provenance,
        content: canonical,
    }) {
        Ok(artifact) => artifact,
        Err(_) => return empty_result(BrowserServiceDisposition::OutcomeUnknown, receipt),
    };
    BrowserServiceExtractResult {
        context: result_context(disposition, receipt, vec![artifact.artifact_ref.clone()]),
        page: Some(page),
        artifact: Some(artifact),
        checkpoint: Some(checkpoint),
    }
}
