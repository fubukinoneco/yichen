use postgres::Transaction;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yichen_contracts::*;

use crate::finance::{
    currency_exponent, effective_money, formatted_amount, manual_conversion, money, record_date,
    scaled_amount, valid_date,
};
use crate::store::{
    change_cursor, field, hash_json, integrity, positive, read_transaction,
    signed, storage,
};
use crate::{PlanningError, PlanningErrorKind, PlanningScope, PostgresPlanningService};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FinanceCursor {
    version: u8,
    change_cursor: u64,
    query_hash: Vec<u8>,
    pub date: String,
    pub entity_id: String,
}

impl PostgresPlanningService {
    pub fn finance_settings_get(
        &self,
        scope: &PlanningScope,
    ) -> Result<PlanningFinanceSettingsResult, PlanningError> {
        let mut client = self.client()?;
        let mut tx = read_transaction(&mut client)?;
        let cursor = change_cursor(&mut tx, scope)?;
        let settings = settings(&mut tx, scope)?;
        tx.commit().map_err(storage)?;
        Ok(PlanningFinanceSettingsResult {
            settings,
            change_cursor: cursor,
        })
    }

    pub fn finance_settings_update(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningFinanceSettingsUpdateRequest,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        request.validate()?;
        currency_exponent(&request.default_currency)?;
        self.finance_mutate(scope, now, &request.mutation_id, PlanningFinanceAction::SettingsUpdate, &request, |tx, now| {
            let current = settings(tx, scope)?;
            if current.revision != request.expected_revision { return Err(PlanningError::conflict(current.revision)); }
            let updated = PlanningFinanceSettings { default_currency: request.default_currency.clone(), revision: next_revision(current.revision)?, updated_at_unix_ms: Some(now.max(current.updated_at_unix_ms.unwrap_or(now))) };
            let data = json(&updated)?;
            let revision = signed(updated.revision)?;
            tx.execute("INSERT INTO yichen_planning.finance_settings (scope_id,data,revision) VALUES ($1,$2,$3) ON CONFLICT(scope_id) DO UPDATE SET data=$2,revision=$3", &[&scope.workspace_id(),&data,&revision]).map_err(storage)?;
            let mut receipt = blank_receipt(&request.mutation_id, PlanningFinanceAction::SettingsUpdate, now);
            receipt.settings = Some(updated);
            Ok(receipt)
        })
    }

    pub fn finance_record_create(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningFinanceRecordCreateRequest,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        request.validate()?;
        self.finance_mutate(
            scope,
            now,
            &request.mutation_id,
            PlanningFinanceAction::RecordCreate,
            &request,
            |tx, now| {
                let currency = match &request.currency {
                    Some(currency) => currency.clone(),
                    None => settings(tx, scope)?.default_currency,
                };
                let record = PlanningFinanceRecord {
                    record_id: id("pfr"),
                    money: money(&PlanningMoney {
                        currency,
                        amount: request.amount.clone(),
                    })?,
                    manual_conversion: manual_conversion(&request.manual_conversion)?,
                    date: record_date(now, request.date.as_deref(), &request.time_zone)?,
                    direction: request.direction,
                    title: request.title.trim().into(),
                    notes: request.notes.clone(),
                    category: trimmed_category(&request.category),
                    archived_at_unix_ms: None,
                    created_at_unix_ms: now,
                    updated_at_unix_ms: now,
                    revision: 1,
                };
                save_record(tx, scope, &record, None)?;
                let mut receipt = blank_receipt(
                    &request.mutation_id,
                    PlanningFinanceAction::RecordCreate,
                    now,
                );
                receipt.record = Some(record);
                Ok(receipt)
            },
        )
    }

    pub fn finance_record_update(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningFinanceRecordUpdateRequest,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        request.validate()?;
        self.finance_mutate(
            scope,
            now,
            &request.mutation_id,
            PlanningFinanceAction::RecordUpdate,
            &request,
            |tx, now| {
                let mut record = load_record(tx, scope, &request.precondition.target_id)?;
                check_revision(record.revision, &request.precondition)?;
                active(record.archived_at_unix_ms)?;
                let previous = record.revision;
                record.money = money(&request.money)?;
                record.manual_conversion = manual_conversion(&request.manual_conversion)?;
                record.date = valid_date("date", &request.date)?;
                record.direction = request.direction;
                record.title = request.title.trim().into();
                record.notes.clone_from(&request.notes);
                record.category = trimmed_category(&request.category);
                record.revision = next_revision(previous)?;
                record.updated_at_unix_ms = now.max(record.updated_at_unix_ms);
                let mut receipt = blank_receipt(
                    &request.mutation_id,
                    PlanningFinanceAction::RecordUpdate,
                    now,
                );
                save_record(tx, scope, &record, Some(previous))?;
                receipt.record = Some(record);
                Ok(receipt)
            },
        )
    }

    pub fn finance_budget_create(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningBudgetCreateRequest,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        request.validate()?;
        self.finance_mutate(
            scope,
            now,
            &request.mutation_id,
            PlanningFinanceAction::BudgetCreate,
            &request,
            |tx, now| {
                let budget = PlanningBudget {
                    budget_id: id("pfb"),
                    title: request.title.trim().into(),
                    period_start_date: valid_date("period_start_date", &request.period_start_date)?,
                    period_end_date: valid_date("period_end_date", &request.period_end_date)?,
                    limit: money(&request.limit)?,
                    category: trimmed_category(&request.category),
                    archived_at_unix_ms: None,
                    created_at_unix_ms: now,
                    updated_at_unix_ms: now,
                    revision: 1,
                };
                save_budget(tx, scope, &budget, None)?;
                let mut receipt = blank_receipt(
                    &request.mutation_id,
                    PlanningFinanceAction::BudgetCreate,
                    now,
                );
                receipt.budget = Some(budget);
                Ok(receipt)
            },
        )
    }

    pub fn finance_budget_update(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningBudgetUpdateRequest,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        request.validate()?;
        self.finance_mutate(
            scope,
            now,
            &request.mutation_id,
            PlanningFinanceAction::BudgetUpdate,
            &request,
            |tx, now| {
                let mut budget = load_budget(tx, scope, &request.precondition.target_id)?;
                check_revision(budget.revision, &request.precondition)?;
                active(budget.archived_at_unix_ms)?;
                let previous = budget.revision;
                budget.title = request.title.trim().into();
                budget.period_start_date =
                    valid_date("period_start_date", &request.period_start_date)?;
                budget.period_end_date = valid_date("period_end_date", &request.period_end_date)?;
                budget.limit = money(&request.limit)?;
                budget.category = trimmed_category(&request.category);
                budget.revision = next_revision(previous)?;
                budget.updated_at_unix_ms = now.max(budget.updated_at_unix_ms);
                save_budget(tx, scope, &budget, Some(previous))?;
                let mut receipt = blank_receipt(
                    &request.mutation_id,
                    PlanningFinanceAction::BudgetUpdate,
                    now,
                );
                receipt.budget = Some(budget);
                Ok(receipt)
            },
        )
    }

    pub fn finance_archive(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningFinanceArchiveRequest,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        request.validate()?;
        self.finance_mutate(
            scope,
            now,
            &request.mutation_id,
            PlanningFinanceAction::Archive,
            &request,
            |tx, now| {
                archive_or_restore(
                    tx,
                    scope,
                    now,
                    &request.mutation_id,
                    request.kind,
                    &request.precondition,
                    false,
                )
            },
        )
    }

    pub fn finance_restore(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningFinanceRestoreRequest,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        request.validate()?;
        self.finance_mutate(
            scope,
            now,
            &request.mutation_id,
            PlanningFinanceAction::Restore,
            &request,
            |tx, now| {
                archive_or_restore(
                    tx,
                    scope,
                    now,
                    &request.mutation_id,
                    request.kind,
                    &request.precondition,
                    true,
                )
            },
        )
    }

    pub fn finance_operation_get(
        &self,
        scope: &PlanningScope,
        request: PlanningOperationGetRequest,
    ) -> Result<PlanningFinanceOperationGetResult, PlanningError> {
        request.validate()?;
        let mut client = self.client()?;
        let mut tx = read_transaction(&mut client)?;
        let row=tx.query_opt("SELECT receipt FROM yichen_planning.operations WHERE scope_id=$1 AND mutation_id=$2",&[&scope.workspace_id(),&request.mutation_id]).map_err(storage)?;
        let receipt = row
            .as_ref()
            .map(
                |row| -> Result<Option<PlanningFinanceOperationReceipt>, PlanningError> {
                    let value: serde_json::Value = field(row, "receipt")?;
                    if value.get("record").is_none() {
                        return Ok(None);
                    }
                    let receipt: PlanningFinanceOperationReceipt =
                        serde_json::from_value(value).map_err(|_| integrity())?;
                    if receipt.mutation_id != request.mutation_id {
                        return Err(integrity());
                    }
                    validate_receipt(&receipt)?;
                    Ok(Some(receipt))
                },
            )
            .transpose()?
            .flatten();
        tx.commit().map_err(storage)?;
        Ok(PlanningFinanceOperationGetResult { receipt })
    }

    pub fn finance_get(
        &self,
        scope: &PlanningScope,
        request: PlanningFinanceGetRequest,
    ) -> Result<PlanningFinanceGetResult, PlanningError> {
        request.validate()?;
        let mut client = self.client()?;
        let mut tx = read_transaction(&mut client)?;
        let cursor = change_cursor(&mut tx, scope)?;
        let entity = match request.kind {
            PlanningFinanceEntityKind::Record => {
                PlanningFinanceEntity::Record(load_record(&mut tx, scope, &request.entity_id)?)
            }
            PlanningFinanceEntityKind::Budget => {
                let budget = load_budget(&mut tx, scope, &request.entity_id)?;
                PlanningFinanceEntity::Budget(budget_status(&mut tx, scope, budget)?)
            }
        };
        tx.commit().map_err(storage)?;
        Ok(PlanningFinanceGetResult {
            entity,
            change_cursor: cursor,
        })
    }

    fn finance_mutate<R: Serialize>(
        &self,
        scope: &PlanningScope,
        now: u64,
        mutation_id: &str,
        action: PlanningFinanceAction,
        request: &R,
        apply: impl FnOnce(
            &mut Transaction<'_>,
            u64,
        ) -> Result<PlanningFinanceOperationReceipt, PlanningError>,
    ) -> Result<PlanningFinanceMutationResult, PlanningError> {
        if now == 0 || now > i64::MAX as u64 {
            return Err(PlanningError::invalid("now_unix_ms"));
        }
        let request_hash = hash_json(&("planning.finance", action, request))?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(storage)?;
        tx.execute("INSERT INTO yichen_planning.scope_state(scope_id,change_cursor) VALUES($1,0) ON CONFLICT DO NOTHING",&[&scope.workspace_id()]).map_err(storage)?;
        let row=tx.query_one("SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id=$1 FOR UPDATE",&[&scope.workspace_id()]).map_err(storage)?;
        let cursor: i64 = field(&row, "change_cursor")?;
        if let Some(row)=tx.query_opt("SELECT request_hash,receipt FROM yichen_planning.operations WHERE scope_id=$1 AND mutation_id=$2",&[&scope.workspace_id(),&mutation_id]).map_err(storage)? {
            if field::<Vec<u8>>(&row,"request_hash")? != request_hash { return Err(PlanningError::new(PlanningErrorKind::MutationConflict)); }
            let receipt:PlanningFinanceOperationReceipt=serde_json::from_value(field(&row,"receipt")?).map_err(|_|integrity())?;
            if receipt.mutation_id != mutation_id || receipt.action != action { return Err(integrity()); }
            validate_receipt(&receipt)?;
            tx.commit().map_err(storage)?;
            return Ok(PlanningFinanceMutationResult {receipt,replayed:true});
        }
        let mut receipt = apply(&mut tx, now)?;
        let next = cursor
            .checked_add(1)
            .filter(|value| *value > 0)
            .ok_or_else(integrity)?;
        receipt.change_cursor = positive(next)?;
        validate_receipt(&receipt)?;
        tx.execute(
            "UPDATE yichen_planning.scope_state SET change_cursor=$2 WHERE scope_id=$1",
            &[&scope.workspace_id(), &next],
        )
        .map_err(storage)?;
        tx.execute("INSERT INTO yichen_planning.operations(scope_id,mutation_id,request_hash,receipt) VALUES($1,$2,$3,$4)",&[&scope.workspace_id(),&mutation_id,&request_hash,&json(&receipt)?]).map_err(storage)?;
        tx.commit()
            .map_err(|_| PlanningError::new(PlanningErrorKind::EffectUncertain))?;
        Ok(PlanningFinanceMutationResult {
            receipt,
            replayed: false,
        })
    }
}

fn blank_receipt(
    mutation_id: &str,
    action: PlanningFinanceAction,
    now: u64,
) -> PlanningFinanceOperationReceipt {
    PlanningFinanceOperationReceipt {
        mutation_id: mutation_id.into(),
        action,
        record: None,
        budget: None,
        settings: None,
        committed_at_unix_ms: now,
        change_cursor: 0,
    }
}
fn id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}
fn json(value: &impl Serialize) -> Result<serde_json::Value, PlanningError> {
    serde_json::to_value(value).map_err(|_| integrity())
}
fn next_revision(value: u64) -> Result<u64, PlanningError> {
    value
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or_else(integrity)
}
fn check_revision(
    current: u64,
    precondition: &RevisionedWritePrecondition,
) -> Result<(), PlanningError> {
    if current != precondition.expected_revision {
        Err(PlanningError::conflict(current))
    } else {
        Ok(())
    }
}
fn active(archived: Option<u64>) -> Result<(), PlanningError> {
    if archived.is_some() {
        Err(PlanningError::new(PlanningErrorKind::ItemArchived))
    } else {
        Ok(())
    }
}
fn trimmed_category(value: &Option<String>) -> Option<String> {
    value.as_ref().map(|value| value.trim().to_string())
}
fn settings(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
) -> Result<PlanningFinanceSettings, PlanningError> {
    tx.query_opt(
        "SELECT data FROM yichen_planning.finance_settings WHERE scope_id=$1",
        &[&scope.workspace_id()],
    )
    .map_err(storage)?
    .as_ref()
    .map(|row| serde_json::from_value(field(row, "data")?).map_err(|_| integrity()))
    .transpose()
    .map(|value| {
        value.unwrap_or(PlanningFinanceSettings {
            default_currency: "CNY".into(),
            revision: 0,
            updated_at_unix_ms: None,
        })
    })
}
fn load_record(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    record_id: &str,
) -> Result<PlanningFinanceRecord, PlanningError> {
    let row = tx
        .query_opt(
            "SELECT data FROM yichen_planning.finance_records WHERE scope_id=$1 AND record_id=$2",
            &[&scope.workspace_id(), &record_id],
        )
        .map_err(storage)?
        .ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?;
    let value: PlanningFinanceRecord =
        serde_json::from_value(field(&row, "data")?).map_err(|_| integrity())?;
    validate_record(&value)?;
    if value.record_id != record_id {
        return Err(integrity());
    }
    Ok(value)
}
fn load_budget(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    budget_id: &str,
) -> Result<PlanningBudget, PlanningError> {
    let row = tx
        .query_opt(
            "SELECT data FROM yichen_planning.finance_budgets WHERE scope_id=$1 AND budget_id=$2",
            &[&scope.workspace_id(), &budget_id],
        )
        .map_err(storage)?
        .ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?;
    let value: PlanningBudget =
        serde_json::from_value(field(&row, "data")?).map_err(|_| integrity())?;
    validate_budget(&value)?;
    if value.budget_id != budget_id {
        return Err(integrity());
    }
    Ok(value)
}
fn save_record(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    record: &PlanningFinanceRecord,
    previous: Option<u64>,
) -> Result<(), PlanningError> {
    validate_record(record)?;
    let data = json(record)?;
    let effective = effective_money(&record.money, &record.manual_conversion);
    let direction = match record.direction {
        PlanningFinanceDirection::Expense => "expense",
        PlanningFinanceDirection::Income => "income",
    };
    let archived = record.archived_at_unix_ms.is_some();
    let revision = signed(record.revision)?;
    let previous = previous.map(signed).transpose()?;
    let count=if let Some(previous)=previous {
        tx.execute("UPDATE yichen_planning.finance_records SET data=$3,entry_date=$4,direction=$5,category=$6,effective_currency=$7,effective_amount=CAST($8::text AS numeric),archived=$9,revision=$10 WHERE scope_id=$1 AND record_id=$2 AND revision=$11",&[&scope.workspace_id(),&record.record_id,&data,&record.date,&direction,&record.category,&effective.currency,&effective.amount,&archived,&revision,&previous])
    }else{
        tx.execute("INSERT INTO yichen_planning.finance_records(scope_id,record_id,data,entry_date,direction,category,effective_currency,effective_amount,archived,revision) VALUES($1,$2,$3,$4,$5,$6,$7,CAST($8::text AS numeric),$9,$10)",&[&scope.workspace_id(),&record.record_id,&data,&record.date,&direction,&record.category,&effective.currency,&effective.amount,&archived,&revision])
    }.map_err(storage)?;
    if count != 1 {
        return Err(integrity());
    }
    Ok(())
}
fn save_budget(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    budget: &PlanningBudget,
    previous: Option<u64>,
) -> Result<(), PlanningError> {
    validate_budget(budget)?;
    let data = json(budget)?;
    let archived = budget.archived_at_unix_ms.is_some();
    let revision = signed(budget.revision)?;
    let count=if let Some(previous)=previous {
        tx.execute("UPDATE yichen_planning.finance_budgets SET data=$3,period_start_date=$4,period_end_date=$5,category=$6,currency=$7,archived=$8,revision=$9 WHERE scope_id=$1 AND budget_id=$2 AND revision=$10",&[&scope.workspace_id(),&budget.budget_id,&data,&budget.period_start_date,&budget.period_end_date,&budget.category,&budget.limit.currency,&archived,&revision,&signed(previous)?])
    }else{
        tx.execute("INSERT INTO yichen_planning.finance_budgets(scope_id,budget_id,data,period_start_date,period_end_date,category,currency,archived,revision) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",&[&scope.workspace_id(),&budget.budget_id,&data,&budget.period_start_date,&budget.period_end_date,&budget.category,&budget.limit.currency,&archived,&revision])
    }.map_err(storage)?;
    if count != 1 {
        return Err(integrity());
    }
    Ok(())
}
fn archive_state(current: Option<u64>, restore: bool) -> Result<(), PlanningError> {
    if restore && current.is_none() {
        return Err(PlanningError::new(PlanningErrorKind::ItemNotArchived));
    }
    if !restore && current.is_some() {
        return Err(PlanningError::new(PlanningErrorKind::ItemArchived));
    }
    Ok(())
}
fn archive_or_restore(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    now: u64,
    mutation_id: &str,
    kind: PlanningFinanceEntityKind,
    precondition: &RevisionedWritePrecondition,
    restore: bool,
) -> Result<PlanningFinanceOperationReceipt, PlanningError> {
    let mut receipt = blank_receipt(mutation_id,
        if restore { PlanningFinanceAction::Restore } else { PlanningFinanceAction::Archive }, now);
    match kind {
        PlanningFinanceEntityKind::Record => {
            let mut record=load_record(tx,scope,&precondition.target_id)?;
            check_revision(record.revision,precondition)?;
            archive_state(record.archived_at_unix_ms,restore)?;
            let previous=record.revision;
            record.revision=next_revision(previous)?;
            record.updated_at_unix_ms=now.max(record.updated_at_unix_ms);
            record.archived_at_unix_ms=if restore {None} else {Some(record.updated_at_unix_ms)};
            save_record(tx,scope,&record,Some(previous))?;
            receipt.record=Some(record);
        }
        PlanningFinanceEntityKind::Budget => {
            let mut budget=load_budget(tx,scope,&precondition.target_id)?;
            check_revision(budget.revision,precondition)?;
            archive_state(budget.archived_at_unix_ms,restore)?;
            let previous=budget.revision;
            budget.revision=next_revision(previous)?;
            budget.updated_at_unix_ms=now.max(budget.updated_at_unix_ms);
            budget.archived_at_unix_ms=if restore {None} else {Some(budget.updated_at_unix_ms)};
            save_budget(tx,scope,&budget,Some(previous))?;
            receipt.budget=Some(budget);
        }
    }
    Ok(receipt)
}
fn validate_times(
    created: u64,
    updated: u64,
    revision: u64,
    archived: Option<u64>,
) -> Result<(), PlanningError> {
    if created == 0
        || updated < created
        || updated > i64::MAX as u64
        || revision == 0
        || revision > i64::MAX as u64
        || archived.is_some_and(|value| value < created || value > updated)
    {
        return Err(integrity());
    }
    Ok(())
}
pub(crate) fn validate_record(value: &PlanningFinanceRecord) -> Result<(), PlanningError> {
    let request = PlanningFinanceRecordCreateRequest {
        mutation_id: "validate".into(),
        amount: value.money.amount.clone(),
        currency: Some(value.money.currency.clone()),
        date: Some(value.date.clone()),
        time_zone: "UTC".into(),
        direction: value.direction,
        title: value.title.clone(),
        notes: value.notes.clone(),
        category: value.category.clone(),
        manual_conversion: value.manual_conversion.clone(),
    };
    request.validate().map_err(|_| integrity())?;
    valid_date("date", &value.date).map_err(|_| integrity())?;
    if money(&value.money).map_err(|_| integrity())? != value.money
        || manual_conversion(&value.manual_conversion).map_err(|_| integrity())?
            != value.manual_conversion
    {
        return Err(integrity());
    }
    validate_times(
        value.created_at_unix_ms,
        value.updated_at_unix_ms,
        value.revision,
        value.archived_at_unix_ms,
    )
}
pub(crate) fn validate_budget(value: &PlanningBudget) -> Result<(), PlanningError> {
    PlanningBudgetCreateRequest {
        mutation_id: "validate".into(),
        title: value.title.clone(),
        period_start_date: value.period_start_date.clone(),
        period_end_date: value.period_end_date.clone(),
        limit: value.limit.clone(),
        category: value.category.clone(),
    }
    .validate()
    .map_err(|_| integrity())?;
    valid_date("period_start_date", &value.period_start_date).map_err(|_| integrity())?;
    valid_date("period_end_date", &value.period_end_date).map_err(|_| integrity())?;
    if money(&value.limit).map_err(|_| integrity())? != value.limit {
        return Err(integrity());
    }
    validate_times(
        value.created_at_unix_ms,
        value.updated_at_unix_ms,
        value.revision,
        value.archived_at_unix_ms,
    )
}
fn validate_receipt(value: &PlanningFinanceOperationReceipt) -> Result<(), PlanningError> {
    PlanningOperationGetRequest {
        mutation_id: value.mutation_id.clone(),
    }
    .validate()
    .map_err(|_| integrity())?;
    if value.change_cursor == 0
        || value.change_cursor > i64::MAX as u64
        || value.committed_at_unix_ms == 0
        || value.committed_at_unix_ms > i64::MAX as u64
        || (value.record.is_none()
            && value.budget.is_none()
            && value.settings.is_none())
    {
        return Err(integrity());
    }
    if let Some(value) = &value.record {
        validate_record(value)?;
    }
    if let Some(value) = &value.budget {
        validate_budget(value)?;
    }
    if let Some(value) = &value.settings {
        currency_exponent(&value.default_currency).map_err(|_| integrity())?;
        if value.revision == 0 || value.updated_at_unix_ms.is_none() {
            return Err(integrity());
        }
    }
    Ok(())
}

fn budget_status(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    budget: PlanningBudget,
) -> Result<PlanningBudgetStatus, PlanningError> {
    let row=tx.query_one("SELECT COALESCE(SUM(effective_amount),0)::text AS expense FROM yichen_planning.finance_records WHERE scope_id=$1 AND NOT archived AND direction='expense' AND entry_date >= $2 AND entry_date < $3 AND effective_currency=$4 AND ($5::text IS NULL OR category=$5)",&[&scope.workspace_id(),&budget.period_start_date,&budget.period_end_date,&budget.limit.currency,&budget.category]).map_err(storage)?;
    budget_status_from_expense(budget, &field::<String>(&row, "expense")?)
}
pub(crate) fn budget_status_from_expense(
    budget: PlanningBudget,
    expense: &str,
) -> Result<PlanningBudgetStatus, PlanningError> {
    let exponent = currency_exponent(&budget.limit.currency).map_err(|_| integrity())?;
    let expense = scaled_amount(expense, exponent, false).map_err(|_| integrity())?;
    let limit = scaled_amount(&budget.limit.amount, exponent, true).map_err(|_| integrity())?;
    Ok(PlanningBudgetStatus {
        budget,
        expense: formatted_amount(expense, exponent),
        remaining: formatted_amount(limit.checked_sub(expense).ok_or_else(integrity)?, exponent),
        exceeded: expense > limit,
        filtered_expense: formatted_amount(expense, exponent),
    })
}
pub(crate) fn archive_filter(value: PlanningArchiveFilter) -> Option<bool> {
    match value {
        PlanningArchiveFilter::Active => Some(false),
        PlanningArchiveFilter::Archived => Some(true),
        PlanningArchiveFilter::All => None,
    }
}
pub(crate) fn read_cursor(
    page: &PageRequest,
    change_cursor: u64,
    query_hash: &[u8],
) -> Result<Option<FinanceCursor>, PlanningError> {
    let cursor = page
        .cursor
        .as_deref()
        .map(|value| {
            serde_json::from_str::<FinanceCursor>(value)
                .map_err(|_| PlanningError::invalid("page.cursor"))
        })
        .transpose()?;
    if let Some(cursor) = &cursor {
        if cursor.version != 1
            || cursor.query_hash != query_hash
            || cursor.entity_id.is_empty()
            || cursor.entity_id.len() > 128
            || valid_date("page.cursor", &cursor.date).is_err()
        {
            return Err(PlanningError::invalid("page.cursor"));
        }
        if cursor.change_cursor != change_cursor {
            return Err(PlanningError::new(PlanningErrorKind::CursorExpired));
        }
    }
    Ok(cursor)
}
pub(crate) fn finish_page(
    rows: &mut Vec<postgres::Row>,
    limit: u32,
    change_cursor: u64,
    query_hash: Vec<u8>,
    date_column: &str,
    id_column: &str,
) -> Result<Option<String>, PlanningError> {
    if rows.len() <= limit as usize {
        return Ok(None);
    }
    rows.pop();
    let row = rows.last().ok_or_else(integrity)?;
    Ok(Some(
        serde_json::to_string(&FinanceCursor {
            version: 1,
            change_cursor,
            query_hash,
            date: field(row, date_column)?,
            entity_id: field(row, id_column)?,
        })
        .map_err(|_| integrity())?,
    ))
}
pub(crate) fn currency_totals(
    currency: &str,
    income: i128,
    expense: i128,
) -> Result<PlanningCurrencyTotals, PlanningError> {
    let exponent = currency_exponent(currency).map_err(|_| integrity())?;
    Ok(PlanningCurrencyTotals {
        currency: currency.into(),
        income: formatted_amount(income, exponent),
        expense: formatted_amount(expense, exponent),
        net: formatted_amount(income.checked_sub(expense).ok_or_else(integrity)?, exponent),
    })
}
