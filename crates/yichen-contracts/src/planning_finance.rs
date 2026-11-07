use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, PageRequest, PlanningArchiveFilter, PlanningDateRange,
    RevisionedWritePrecondition,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningMoney {
    pub currency: String,
    pub amount: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningFinanceDirection {
    #[default]
    Expense,
    Income,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceSettings {
    pub default_currency: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub updated_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceSettingsUpdateRequest {
    pub mutation_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub default_currency: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceSettingsResult {
    pub settings: PlanningFinanceSettings,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceRecord {
    pub record_id: String,
    pub money: PlanningMoney,
    pub manual_conversion: Option<PlanningMoney>,
    pub date: String,
    pub direction: PlanningFinanceDirection,
    pub title: String,
    pub notes: String,
    pub category: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub archived_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceRecordCreateRequest {
    pub mutation_id: String,
    pub amount: String,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    pub time_zone: String,
    #[serde(default)]
    pub direction: PlanningFinanceDirection,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub manual_conversion: Option<PlanningMoney>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceRecordUpdateRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
    pub money: PlanningMoney,
    #[serde(deserialize_with = "required_option")]
    pub manual_conversion: Option<PlanningMoney>,
    pub date: String,
    pub direction: PlanningFinanceDirection,
    pub title: String,
    pub notes: String,
    #[serde(deserialize_with = "required_option")]
    pub category: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceRecordsListRequest {
    pub range: PlanningDateRange,
    pub page: PageRequest,
    #[serde(default)]
    pub archive: PlanningArchiveFilter,
    #[serde(default)]
    pub direction: Option<PlanningFinanceDirection>,
    #[serde(default)]
    pub effective_currency: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub min_amount: Option<String>,
    #[serde(default)]
    pub max_amount: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceRecordsListResult {
    pub records: Vec<PlanningFinanceRecord>,
    pub next_cursor: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningBudget {
    pub budget_id: String,
    pub title: String,
    pub period_start_date: String,
    pub period_end_date: String,
    pub limit: PlanningMoney,
    pub category: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub archived_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningBudgetCreateRequest {
    pub mutation_id: String,
    pub title: String,
    pub period_start_date: String,
    pub period_end_date: String,
    pub limit: PlanningMoney,
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningBudgetUpdateRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
    pub title: String,
    pub period_start_date: String,
    pub period_end_date: String,
    pub limit: PlanningMoney,
    #[serde(deserialize_with = "required_option")]
    pub category: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningBudgetStatus {
    pub budget: PlanningBudget,
    pub expense: String,
    pub remaining: String,
    pub exceeded: bool,
    pub filtered_expense: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningBudgetsListRequest {
    pub range: PlanningDateRange,
    pub page: PageRequest,
    #[serde(default)]
    pub archive: PlanningArchiveFilter,
    #[serde(default)]
    pub direction: Option<PlanningFinanceDirection>,
    #[serde(default)]
    pub effective_currency: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub min_amount: Option<String>,
    #[serde(default)]
    pub max_amount: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningBudgetsListResult {
    pub budgets: Vec<PlanningBudgetStatus>,
    pub next_cursor: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningFinanceEntityKind {
    Record,
    Budget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceGetRequest {
    pub kind: PlanningFinanceEntityKind,
    pub entity_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum PlanningFinanceEntity {
    Record(PlanningFinanceRecord),
    Budget(PlanningBudgetStatus),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceGetResult {
    pub entity: PlanningFinanceEntity,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceArchiveRequest {
    pub mutation_id: String,
    pub kind: PlanningFinanceEntityKind,
    pub precondition: RevisionedWritePrecondition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceRestoreRequest {
    pub mutation_id: String,
    pub kind: PlanningFinanceEntityKind,
    pub precondition: RevisionedWritePrecondition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceStatisticsRequest {
    pub range: PlanningDateRange,
    #[serde(default)]
    pub archive: PlanningArchiveFilter,
    #[serde(default)]
    pub direction: Option<PlanningFinanceDirection>,
    #[serde(default)]
    pub effective_currency: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub min_amount: Option<String>,
    #[serde(default)]
    pub max_amount: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningCurrencyTotals {
    pub currency: String,
    pub income: String,
    pub expense: String,
    pub net: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceDaySummary {
    pub date: String,
    pub totals: Vec<PlanningCurrencyTotals>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub record_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceStatisticsResult {
    pub range: PlanningDateRange,
    pub totals: Vec<PlanningCurrencyTotals>,
    pub days: Vec<PlanningFinanceDaySummary>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningFinanceAction {
    SettingsUpdate,
    RecordCreate,
    RecordUpdate,
    BudgetCreate,
    BudgetUpdate,
    Archive,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceOperationReceipt {
    pub mutation_id: String,
    pub action: PlanningFinanceAction,
    pub record: Option<PlanningFinanceRecord>,
    pub budget: Option<PlanningBudget>,
    pub settings: Option<PlanningFinanceSettings>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub committed_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceMutationResult {
    pub receipt: PlanningFinanceOperationReceipt,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceOperationGetResult {
    pub receipt: Option<PlanningFinanceOperationReceipt>,
}

impl PlanningMoney {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        currency(&self.currency)?;
        decimal(&self.amount)
    }
}

impl PlanningFinanceSettingsUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        currency(&self.default_currency)?;
        if self.expected_revision >= i64::MAX as u64 {
            return Err(invalid("expected_revision", "must be a supported revision"));
        }
        Ok(())
    }
}

impl PlanningFinanceRecordCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        decimal(&self.amount)?;
        if let Some(value) = &self.currency {
            currency(value)?;
        }
        if let Some(value) = &self.date {
            date("date", value)?;
        }
        zone(&self.time_zone)?;
        optional_text(&self.title, &self.notes)?;
        category(self.category.as_deref())?;
        conversion(&self.manual_conversion)
    }
}

impl PlanningFinanceRecordUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition, PlanningFinanceEntityKind::Record)?;
        self.money.validate()?;
        conversion(&self.manual_conversion)?;
        date("date", &self.date)?;
        optional_text(&self.title, &self.notes)?;
        category(self.category.as_deref())
    }
}

impl PlanningFinanceRecordsListRequest {
    pub fn filter(&self) -> PlanningFinanceFilter {
        PlanningFinanceFilter {
            range: self.range.clone(), archive: self.archive, direction: self.direction,
            effective_currency: self.effective_currency.clone(), category: self.category.clone(),
            search: self.search.clone(), min_amount: self.min_amount.clone(), max_amount: self.max_amount.clone(),
        }
    }
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.filter().validate()?;
        page(&self.page)
    }
}

impl PlanningBudgetCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        budget_fields(
            &self.title,
            &self.period_start_date,
            &self.period_end_date,
            &self.limit,
            self.category.as_deref(),
        )
    }
}

impl PlanningBudgetUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition, PlanningFinanceEntityKind::Budget)?;
        budget_fields(
            &self.title,
            &self.period_start_date,
            &self.period_end_date,
            &self.limit,
            self.category.as_deref(),
        )
    }
}

impl PlanningBudgetsListRequest {
    pub fn filter(&self) -> PlanningFinanceFilter {
        PlanningFinanceFilter {
            range: self.range.clone(), archive: self.archive, direction: self.direction,
            effective_currency: self.effective_currency.clone(), category: self.category.clone(),
            search: self.search.clone(), min_amount: self.min_amount.clone(), max_amount: self.max_amount.clone(),
        }
    }
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.filter().validate()?;
        page(&self.page)
    }
}

impl PlanningFinanceGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        identifier("entity_id", &self.entity_id)
    }
}

impl PlanningFinanceArchiveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition, self.kind)
    }
}

impl PlanningFinanceRestoreRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition, self.kind)
    }
}

impl PlanningFinanceStatisticsRequest {
    pub fn filter(&self) -> PlanningFinanceFilter {
        PlanningFinanceFilter {
            range: self.range.clone(), archive: self.archive, direction: self.direction,
            effective_currency: self.effective_currency.clone(), category: self.category.clone(),
            search: self.search.clone(), min_amount: self.min_amount.clone(), max_amount: self.max_amount.clone(),
        }
    }
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.filter().validate()
    }
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceFilter {
    pub range: PlanningDateRange,
    #[serde(default)]
    pub archive: PlanningArchiveFilter,
    #[serde(default)]
    pub direction: Option<PlanningFinanceDirection>,
    #[serde(default)]
    pub effective_currency: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub min_amount: Option<String>,
    #[serde(default)]
    pub max_amount: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceProjectionRequest {
    pub filter: PlanningFinanceFilter,
    pub records_page: PageRequest,
    pub budgets_page: PageRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceCategorySummary {
    pub category: Option<String>,
    pub totals: Vec<PlanningCurrencyTotals>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub record_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceBudgetTotals {
    pub currency: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub budget_count: u64,
    pub total_limits: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceBudgetCategorySummary {
    pub category: Option<String>,
    pub currency: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub budget_count: u64,
    pub total_limits: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceBudgetPeriodSummary {
    pub date: String,
    pub currency: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub budget_count: u64,
    pub total_limits: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceProjectionResult {
    pub filter: PlanningFinanceFilter,
    pub records: PlanningFinanceRecordsListResult,
    pub budgets: PlanningBudgetsListResult,
    pub totals: Vec<PlanningCurrencyTotals>,
    pub days: Vec<PlanningFinanceDaySummary>,
    pub categories: Vec<PlanningFinanceCategorySummary>,
    pub budget_totals: Vec<PlanningFinanceBudgetTotals>,
    pub budget_categories: Vec<PlanningFinanceBudgetCategorySummary>,
    pub budget_periods: Vec<PlanningFinanceBudgetPeriodSummary>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub record_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub budget_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningFinanceCategoriesRequest {
    #[serde(default)]
    pub search: Option<String>,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningFinanceCategoriesResult {
    pub categories: Vec<String>,
    pub has_more: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

impl PlanningFinanceFilter {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.range.validate()?;
        if let Some(value) = &self.effective_currency { currency(value)?; }
        category(self.category.as_deref())?;
        search(self.search.as_deref())?;
        let min = self.min_amount.as_deref().map(filter_amount).transpose()?;
        let max = self.max_amount.as_deref().map(filter_amount).transpose()?;
        if min.zip(max).is_some_and(|(min, max)| min > max) {
            return Err(invalid("amount_range", "minimum must not exceed maximum"));
        }
        Ok(())
    }
}

impl PlanningFinanceProjectionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.filter.validate()?;
        page(&self.records_page)?;
        page(&self.budgets_page)
    }
}
impl PlanningFinanceCategoriesRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        search(self.search.as_deref())?;
        if self.limit == 0 || self.limit > 100 {
            return Err(invalid("limit", "must be between one and one hundred"));
        }
        Ok(())
    }
}
fn search(value: Option<&str>) -> Result<(), ContractValidationError> {
    if value.is_some_and(|value| value.len() > 256 || value.chars().any(char::is_control)) {
        return Err(invalid("search", "must be bounded text without controls"));
    }
    Ok(())
}
fn filter_amount(value: &str) -> Result<u128, ContractValidationError> {
    let (whole, fraction) = value.split_once('.').map_or((value, ""), |value| value);
    if whole.is_empty() || whole.len() > 18 || !whole.bytes().all(|v| v.is_ascii_digit())
        || fraction.len() > 4 || !fraction.bytes().all(|v| v.is_ascii_digit())
        || value.contains('.') && fraction.is_empty() {
        return Err(invalid("amount_range", "requires nonnegative decimal strings with at most four decimals"));
    }
    let whole: u128 = whole.parse().map_err(|_| invalid("amount_range", "invalid decimal"))?;
    let fraction: u128 = if fraction.is_empty() { 0 } else { fraction.parse().map_err(|_| invalid("amount_range", "invalid decimal"))? };
    Ok(whole * 10_000 + fraction * 10_u128.pow(4 - value.split_once('.').map_or(0, |v| v.1.len() as u32)))
}

fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}
fn required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}
fn identifier(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;
    if value.chars().any(char::is_control) {
        return Err(invalid(field, "must not contain control characters"));
    }
    Ok(())
}
fn mutation(value: &str) -> Result<(), ContractValidationError> {
    identifier("mutation_id", value)
}
fn currency(value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 3 || !value.bytes().all(|value| value.is_ascii_uppercase()) {
        return Err(invalid(
            "currency",
            "must be an uppercase ISO currency code",
        ));
    }
    Ok(())
}
fn decimal(value: &str) -> Result<(), ContractValidationError> {
    let (whole, fraction) = value.split_once('.').map_or((value, ""), |value| value);
    if whole.is_empty()
        || whole.len() > 18
        || !whole.bytes().all(|value| value.is_ascii_digit())
        || fraction.len() > 4
        || !fraction.bytes().all(|value| value.is_ascii_digit())
        || (value.contains('.') && fraction.is_empty())
        || !value
            .bytes()
            .any(|value| value.is_ascii_digit() && value != b'0')
    {
        return Err(invalid(
            "amount",
            "must be a positive decimal string; precision is validated for its currency",
        ));
    }
    Ok(())
}
fn conversion(value: &Option<PlanningMoney>) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        value.validate()?;
    }
    Ok(())
}
fn date(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes
            .iter()
            .enumerate()
            .any(|(index, byte)| index != 4 && index != 7 && !byte.is_ascii_digit())
    {
        return Err(invalid(field, "must use YYYY-MM-DD"));
    }
    Ok(())
}
fn zone(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value
            .chars()
            .any(|value| value.is_whitespace() || value.is_control())
    {
        return Err(invalid("time_zone", "must name a bounded IANA time zone"));
    }
    Ok(())
}
fn optional_text(title: &str, notes: &str) -> Result<(), ContractValidationError> {
    if title.len() > 1024 || title.chars().any(char::is_control) {
        return Err(invalid("title", "must be bounded text without controls"));
    }
    if notes.len() > 16384 || notes.contains('\0') {
        return Err(invalid("notes", "must be bounded text without NUL"));
    }
    Ok(())
}
fn required_title(value: &str) -> Result<(), ContractValidationError> {
    optional_text(value, "")?;
    if value.trim().is_empty() {
        return Err(invalid("title", "must not be blank"));
    }
    Ok(())
}
fn category(value: Option<&str>) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        if value.trim().is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
            return Err(invalid(
                "category",
                "must be a bounded nonblank category or null for uncategorized",
            ));
        }
    }
    Ok(())
}
fn page(value: &PageRequest) -> Result<(), ContractValidationError> {
    value.validate()?;
    if value.limit > 100
        || value
            .cursor
            .as_ref()
            .is_some_and(|value| value.len() > 2048)
    {
        return Err(invalid("page", "must contain bounded pagination"));
    }
    Ok(())
}
fn precondition(
    value: &RevisionedWritePrecondition,
    kind: PlanningFinanceEntityKind,
) -> Result<(), ContractValidationError> {
    value.validate()?;
    identifier("precondition.target_id", &value.target_id)?;
    let expected = match kind {
        PlanningFinanceEntityKind::Record => "planning.finance.record",
        PlanningFinanceEntityKind::Budget => "planning.finance.budget",
    };
    if value.target_type != expected
        || value.expected_revision == 0
        || value.expected_revision >= i64::MAX as u64
    {
        return Err(invalid(
            "precondition",
            "must identify the corresponding finance entity revision",
        ));
    }
    Ok(())
}
fn budget_fields(
    title: &str,
    start: &str,
    end: &str,
    limit: &PlanningMoney,
    cat: Option<&str>,
) -> Result<(), ContractValidationError> {
    required_title(title)?;
    date("period_start_date", start)?;
    date("period_end_date", end)?;
    if end <= start {
        return Err(invalid(
            "period_end_date",
            "must be later than the exclusive start date",
        ));
    }
    limit.validate()?;
    category(cat)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_record_needs_only_amount_and_trusted_runtime_context() {
        let value: PlanningFinanceRecordCreateRequest = serde_json::from_value(serde_json::json!({"mutation_id":"quick", "amount":"12.30", "time_zone":"Asia/Hong_Kong"})).expect("quick request");
        assert!(value.validate().is_ok());
        assert_eq!(value.currency, None);
        assert_eq!(value.date, None);
        assert_eq!(value.manual_conversion, None);
        assert_eq!(value.direction, PlanningFinanceDirection::Expense);
    }

    #[test]
    fn amount_is_a_positive_decimal_fact_not_a_float_or_exponent() {
        for amount in [
            "-1", "0", "0.0000", "1e4", "NaN", "1.", ".3", "1.00001", "1,000",
        ] {
            assert!(
                PlanningMoney {
                    currency: "CNY".into(),
                    amount: amount.into()
                }
                .validate()
                .is_err(),
                "{amount}"
            );
        }
        assert!(
            PlanningMoney {
                currency: "BHD".into(),
                amount: "1.001".into()
            }
            .validate()
            .is_ok()
        );
        assert!(
            serde_json::from_value::<PlanningMoney>(
                serde_json::json!({"currency":"CNY","amount":1.2})
            )
            .is_err()
        );
    }

    #[test]
    fn updates_require_explicit_nullable_fields_and_forbid_model_owner() {
        let value = serde_json::json!({"mutation_id":"edit","precondition":{"target_type":"planning.finance.record","target_id":"r","expected_revision":1},"money":{"currency":"USD","amount":"1"},"date":"2026-10-01","direction":"expense","title":"","notes":"","category":null});
        assert!(serde_json::from_value::<PlanningFinanceRecordUpdateRequest>(value).is_err());
        #[cfg(not(feature = "typescript"))]
        assert!(serde_json::from_value::<PlanningFinanceRecordCreateRequest>(serde_json::json!({"mutation_id":"q","amount":"1","time_zone":"UTC","workspace_id":"someone_else"})).is_err());
    }

    #[test]
    fn projection_filters_use_exact_nonnegative_decimal_bounds_and_free_categories() {
        let mut filter: PlanningFinanceFilter = serde_json::from_value(serde_json::json!({
            "range":{"start_date":"2026-10-01","end_date":"2026-11-01","time_zone":"UTC"},
            "category":"custom / user", "min_amount":"0", "max_amount":"10.0100", "search":"100%"
        })).expect("common filter");
        assert!(filter.validate().is_ok());
        assert_eq!(filter.archive, PlanningArchiveFilter::Active);
        assert_eq!(filter_amount("10.01").unwrap(), filter_amount("10.0100").unwrap());
        filter.min_amount=Some("10.0101".into());
        assert!(filter.validate().is_err());
        filter.min_amount=Some("10.01".into());
        assert!(filter.validate().is_ok());
        for amount in ["-1", "NaN", "1e2", ".1", "1.", "1.00001", "1000000000000000000"] {
            assert!(filter_amount(amount).is_err(), "{amount}");
        }
        filter.search=Some("bad\nquery".into());
        assert!(filter.validate().is_err());
        assert!(PlanningFinanceCategoriesRequest {search:None,limit:101}.validate().is_err());
        assert!(PlanningFinanceCategoriesRequest {search:Some("custom".into()),limit:100}.validate().is_ok());
    }

    #[test]
    fn retired_purchase_entities_and_actions_are_not_contract_variants() {
        assert!(serde_json::from_value::<PlanningFinanceEntityKind>(serde_json::json!("purchase")).is_err());
        for action in ["purchase_create", "purchase_update", "purchase_settle"] {
            assert!(serde_json::from_value::<PlanningFinanceAction>(serde_json::json!(action)).is_err());
        }
    }
}
