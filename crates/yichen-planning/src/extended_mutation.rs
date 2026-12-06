use postgres::Transaction;
use serde::Serialize;
use serde_json::Value;
use yichen_contracts::{
    PlanningOperationGetRequest, PlanningScheduleMutationResult,
    PlanningScheduleOperationGetResult, PlanningScheduleOperationReceipt,
    PlanningScheduleOperationValue,
};

use crate::store::{field, hash_json, integrity, positive, signed, storage};
use crate::{PlanningError, PlanningErrorKind, PlanningScope, PostgresPlanningService};

impl PostgresPlanningService {
    pub fn schedule_operation(
        &self,
        scope: &PlanningScope,
        request: PlanningOperationGetRequest,
    ) -> Result<PlanningScheduleOperationGetResult, PlanningError> {
        request.validate()?;
        let mut client = self.client()?;
        let row = client.query_opt(
            "SELECT receipt FROM yichen_planning.operations WHERE scope_id=$1 AND mutation_id=$2",
            &[&scope.workspace_id(), &request.mutation_id],
        ).map_err(storage)?;
        let receipt = row.map(|row| field::<Value>(&row, "receipt")).transpose()?;
        let receipt = receipt
            .filter(|value| {
                value
                    .get("operation")
                    .and_then(Value::as_str)
                    .is_some_and(|operation| {
                        operation.starts_with("planning.recurrence.")
                            || operation.starts_with("planning.occurrence.")
                    })
            })
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| integrity())?;
        Ok(PlanningScheduleOperationGetResult { receipt })
    }

    pub(crate) fn schedule_mutation<T: Serialize>(
        &self,
        scope: &PlanningScope,
        now: u64,
        mutation_id: &str,
        operation: &str,
        request: &T,
        apply: impl FnOnce(
            &mut Transaction<'_>,
        ) -> Result<PlanningScheduleOperationValue, PlanningError>,
    ) -> Result<PlanningScheduleMutationResult, PlanningError> {
        if now == 0 || now > i64::MAX as u64 {
            return Err(PlanningError::invalid("now_unix_ms"));
        }
        PlanningOperationGetRequest {
            mutation_id: mutation_id.into(),
        }
        .validate()?;
        let request_hash = hash_json(&(operation, request))?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(storage)?;
        let cursor = lock_scope(&mut tx, scope)?;
        if let Some(row) = tx.query_opt(
            "SELECT request_hash,receipt FROM yichen_planning.operations WHERE scope_id=$1 AND mutation_id=$2",
            &[&scope.workspace_id(), &mutation_id],
        ).map_err(storage)? {
            if field::<Vec<u8>>(&row, "request_hash")? != request_hash {
                return Err(PlanningError::new(PlanningErrorKind::MutationConflict));
            }
            let receipt: PlanningScheduleOperationReceipt = serde_json::from_value(field(&row, "receipt")?).map_err(|_| integrity())?;
            if receipt.mutation_id != mutation_id || receipt.operation != operation { return Err(integrity()); }
            tx.commit().map_err(storage)?;
            return Ok(PlanningScheduleMutationResult { receipt, replayed: true });
        }
        let result = apply(&mut tx)?;
        let cursor = advance_cursor(&mut tx, scope, cursor)?;
        let receipt = PlanningScheduleOperationReceipt {
            mutation_id: mutation_id.into(),
            operation: operation.into(),
            result,
            change_cursor: cursor,
            committed_at_unix_ms: now,
        };
        let payload = serde_json::to_value(&receipt).map_err(|_| integrity())?;
        tx.execute(
            "INSERT INTO yichen_planning.operations(scope_id,mutation_id,request_hash,receipt) VALUES($1,$2,$3,$4)",
            &[&scope.workspace_id(), &mutation_id, &request_hash, &payload],
        ).map_err(storage)?;
        tx.commit()
            .map_err(|_| PlanningError::new(PlanningErrorKind::EffectUncertain))?;
        Ok(PlanningScheduleMutationResult {
            receipt,
            replayed: false,
        })
    }
}

pub(crate) fn lock_scope(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
) -> Result<u64, PlanningError> {
    tx.execute("INSERT INTO yichen_planning.scope_state(scope_id,change_cursor) VALUES($1,0) ON CONFLICT DO NOTHING", &[&scope.workspace_id()]).map_err(storage)?;
    let row = tx
        .query_one(
            "SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id=$1 FOR UPDATE",
            &[&scope.workspace_id()],
        )
        .map_err(storage)?;
    crate::store::nonnegative(field(&row, "change_cursor")?)
}

pub(crate) fn advance_cursor(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    current: u64,
) -> Result<u64, PlanningError> {
    let next = current.checked_add(1).ok_or_else(integrity)?;
    let next = signed(next)?;
    tx.execute(
        "UPDATE yichen_planning.scope_state SET change_cursor=$2 WHERE scope_id=$1",
        &[&scope.workspace_id(), &next],
    )
    .map_err(storage)?;
    positive(next)
}
