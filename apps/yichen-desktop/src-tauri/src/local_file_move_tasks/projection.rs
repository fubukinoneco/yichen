use super::*;
use yichen_contracts::{
    StandardTaskReceiptProjection, TaskProgress, TransferDirection, UnifiedTransferState,
};

pub(super) fn project(
    scope: &LocalTaskOwnerScope,
    view: &WorkspaceTransferTaskView,
) -> Result<StandardTaskProjection, StandardTaskProviderError> {
    let task = &view.task;
    task.identity
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    if view.workspace_id != task.identity.source_id
        || task.direction != TransferDirection::LocalCopy
        || task.category != yichen_contracts::TransferTaskCategory::File
        || task.accepted_sequence == 0
        || task.revision == 0
        || task.owner.is_some()
        || task.can_cancel
        || task.verified_bytes > task.total_bytes
        || task.sent_bytes > task.total_bytes
    {
        return Err(StandardTaskProviderError::InvalidProjection);
    }
    let state = serde_json::to_value(task.state)
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    let state = state
        .as_str()
        .ok_or(StandardTaskProviderError::InvalidProjection)?
        .to_owned();
    let terminal = matches!(
        task.state,
        UnifiedTransferState::Completed
            | UnifiedTransferState::Failed
            | UnifiedTransferState::Cancelled
            | UnifiedTransferState::Revoked
    );
    if task.state == UnifiedTransferState::Completed && view.receipt.is_none() {
        return Err(StandardTaskProviderError::InvalidProjection);
    }
    if let Some(receipt) = &view.receipt {
        receipt
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    }
    let result = StandardTaskProjection {
        schema_version: 1,
        provider_id: MOVE_TASK_PROVIDER.into(),
        type_id: MOVE_TASK_TYPE.into(),
        type_version: 1,
        task_ref: task.identity.transfer_id.clone(),
        owner_locator: Some(super::locator::encode(&task.identity)?),
        revision: task.revision.to_string(),
        workspace_id: scope.workspace_id.clone(),
        title: task
            .display_name
            .as_ref()
            .filter(|name| {
                !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
            })
            .cloned()
            .unwrap_or_else(|| "Move".into()),
        state: state.clone(),
        phase: Some(state.clone()),
        terminal: Some(terminal),
        progress: Some(
            TaskProgress::new(task.verified_bytes, Some(task.total_bytes), None)
                .map_err(|_| StandardTaskProviderError::InvalidProjection)?,
        ),
        available_actions: Vec::new(),
        receipt: view
            .receipt
            .as_ref()
            .map(|_| StandardTaskReceiptProjection {
                receipt_ref: task.identity.transfer_id.clone(),
                state,
            }),
        owner_detail: None,
        presentation_provenance: None,
        created_at_unix_ms: None,
        updated_at_unix_ms: None,
    };
    result
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    Ok(result)
}

pub(super) fn merge_page(
    scope: &LocalTaskOwnerScope,
    pages: Vec<Vec<WorkspaceTransferTaskView>>,
    budget: u32,
) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
    let has_more = pages.iter().any(|page| page.len() > budget as usize);
    let mut views: Vec<_> = pages.into_iter().flatten().collect();
    views.sort_by(|left, right| {
        right
            .task
            .accepted_sequence
            .cmp(&left.task.accepted_sequence)
    });
    let has_more = has_more || views.len() > budget as usize;
    views.truncate(budget as usize);
    Ok(StandardTaskProviderPage {
        tasks: views
            .iter()
            .map(|view| project(scope, view))
            .collect::<Result<_, _>>()?,
        has_more,
    })
}

#[cfg(test)]
mod tests;
