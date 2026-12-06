use std::collections::BTreeMap;

use postgres::types::ToSql;
use postgres::{Row, Transaction};
use yichen_contracts::*;

use crate::calendar::{date, resolve_range};
use crate::finance::{currency_exponent, formatted_amount, scaled_amount};
use crate::finance_store::{archive_filter, budget_status_from_expense, currency_totals, finish_page,
    read_cursor, validate_budget, validate_record};
use crate::store::{change_cursor, field, hash_json, integrity, nonnegative, read_transaction, storage};
use crate::{PlanningError, PlanningScope, PostgresPlanningService};

// One predicate source supplies pages, chart aggregates, and the analysis snapshot projection.
const FILTERED_CTES: &str = "WITH filtered_records AS (
    SELECT r.* FROM yichen_planning.finance_records r
    WHERE r.scope_id=$1 AND r.entry_date >= $2 AND r.entry_date < $3
        AND ($4::boolean IS NULL OR r.archived=$4)
        AND ($5::text IS NULL OR r.direction=$5)
        AND ($6::text IS NULL OR r.effective_currency=$6)
        AND ($7::text IS NULL OR r.category=$7)
        AND ($8::text IS NULL OR strpos(lower(concat_ws(' ',r.data->>'title',r.data->>'notes',r.category)),lower($8))>0)
        AND ($9::text IS NULL OR r.effective_amount>=CAST($9::text AS numeric))
        AND ($10::text IS NULL OR r.effective_amount<=CAST($10::text AS numeric))
), filtered_budgets AS (
    SELECT b.* FROM yichen_planning.finance_budgets b
    WHERE b.scope_id=$1 AND b.period_start_date < $3 AND b.period_end_date > $2
        AND ($4::boolean IS NULL OR b.archived=$4)
        AND ($6::text IS NULL OR b.currency=$6)
        AND ($7::text IS NULL OR b.category=$7)
        AND ($8::text IS NULL OR strpos(lower(concat_ws(' ',b.data->>'title',b.category)),lower($8))>0)
        AND ($9::text IS NULL OR CAST(b.data->'limit'->>'amount' AS numeric)>=CAST($9::text AS numeric))
        AND ($10::text IS NULL OR CAST(b.data->'limit'->>'amount' AS numeric)<=CAST($10::text AS numeric))
)";
const MAX_AGGREGATE_GROUPS: usize = 10_000;

struct FilterQuery {
    scope_id: String,
    filter: PlanningFinanceFilter,
    archive: Option<bool>,
    direction: Option<&'static str>,
}
impl FilterQuery {
    fn new(scope:&PlanningScope,filter:PlanningFinanceFilter)->Result<Self,PlanningError> {
        filter.validate()?;
        resolve_range(&filter.range)?;
        let start=date(&filter.range.start_date,"range.start_date")?;
        let end=date(&filter.range.end_date,"range.end_date")?;
        if end.signed_duration_since(start).num_days()>3660 {
            return Err(PlanningError::invalid("range.maximum_days"));
        }
        if let Some(currency)=&filter.effective_currency { currency_exponent(currency)?; }
        Ok(Self { scope_id:scope.workspace_id().into(),archive:archive_filter(filter.archive),
            direction:filter.direction.map(|v|match v { PlanningFinanceDirection::Expense=>"expense",PlanningFinanceDirection::Income=>"income" }),filter })
    }
    fn query(&self,tx:&mut Transaction<'_>,suffix:&str,extra:&[&(dyn ToSql+Sync)])->Result<Vec<Row>,PlanningError> {
        let mut params:Vec<&(dyn ToSql+Sync)>=vec![&self.scope_id,&self.filter.range.start_date,&self.filter.range.end_date,
            &self.archive,&self.direction,&self.filter.effective_currency,&self.filter.category,&self.filter.search,
            &self.filter.min_amount,&self.filter.max_amount];
        params.extend_from_slice(extra);
        tx.query(&format!("{FILTERED_CTES} {suffix}"),&params).map_err(storage)
    }
}

impl PostgresPlanningService {
    pub fn finance_records_list(&self,scope:&PlanningScope,request:PlanningFinanceRecordsListRequest)
        ->Result<PlanningFinanceRecordsListResult,PlanningError> {
        request.validate()?;
        let query=FilterQuery::new(scope,request.filter())?;
        let mut client=self.client()?;
        let mut tx=read_transaction(&mut client)?;
        let cursor=change_cursor(&mut tx,scope)?;
        let result=records_page(&mut tx,&query,&request.page,cursor)?;
        tx.commit().map_err(storage)?;
        Ok(result)
    }
    pub fn finance_budgets_list(&self,scope:&PlanningScope,request:PlanningBudgetsListRequest)
        ->Result<PlanningBudgetsListResult,PlanningError> {
        request.validate()?;
        let query=FilterQuery::new(scope,request.filter())?;
        let mut client=self.client()?;
        let mut tx=read_transaction(&mut client)?;
        let cursor=change_cursor(&mut tx,scope)?;
        let result=budgets_page(&mut tx,&query,&request.page,cursor)?;
        tx.commit().map_err(storage)?;
        Ok(result)
    }
    pub fn finance_projection(&self,scope:&PlanningScope,request:PlanningFinanceProjectionRequest)
        ->Result<PlanningFinanceProjectionResult,PlanningError> {
        request.validate()?;
        let query=FilterQuery::new(scope,request.filter)?;
        let mut client=self.client()?;
        let mut tx=read_transaction(&mut client)?;
        let cursor=change_cursor(&mut tx,scope)?;
        let records=records_page(&mut tx,&query,&request.records_page,cursor)?;
        let budgets=budgets_page(&mut tx,&query,&request.budgets_page,cursor)?;
        let record_aggregates=record_aggregates(&mut tx,&query)?;
        let budget_aggregates=budget_aggregates(&mut tx,&query)?;
        tx.commit().map_err(storage)?;
        Ok(PlanningFinanceProjectionResult {
            filter:query.filter,records,budgets,totals:record_aggregates.totals,
            days:record_aggregates.days,categories:record_aggregates.categories,
            budget_totals:budget_aggregates.totals,budget_categories:budget_aggregates.categories,
            budget_periods:budget_aggregates.periods,record_count:record_aggregates.count,
            budget_count:budget_aggregates.count,change_cursor:cursor,
        })
    }
    pub fn finance_statistics(&self,scope:&PlanningScope,request:PlanningFinanceStatisticsRequest)
        ->Result<PlanningFinanceStatisticsResult,PlanningError> {
        request.validate()?;
        let query=FilterQuery::new(scope,request.filter())?;
        let mut client=self.client()?;
        let mut tx=read_transaction(&mut client)?;
        let cursor=change_cursor(&mut tx,scope)?;
        let aggregate=record_aggregates(&mut tx,&query)?;
        tx.commit().map_err(storage)?;
        Ok(PlanningFinanceStatisticsResult { range:query.filter.range,totals:aggregate.totals,days:aggregate.days,change_cursor:cursor })
    }
    pub fn finance_categories(&self,scope:&PlanningScope,request:PlanningFinanceCategoriesRequest)
        ->Result<PlanningFinanceCategoriesResult,PlanningError> {
        request.validate()?;
        let mut client=self.client()?;
        let mut tx=read_transaction(&mut client)?;
        let cursor=change_cursor(&mut tx,scope)?;
        let limit=i64::from(request.limit)+1;
        // Distinct metadata only. Completion never loads ledger or budget bodies.
        let rows=tx.query("SELECT category FROM (
            SELECT category FROM yichen_planning.finance_records WHERE scope_id=$1
            UNION SELECT category FROM yichen_planning.finance_budgets WHERE scope_id=$1
        ) c WHERE category IS NOT NULL AND ($2::text IS NULL OR strpos(lower(category),lower($2))>0)
            ORDER BY category LIMIT $3",&[&scope.workspace_id(),&request.search,&limit]).map_err(storage)?;
        let has_more=rows.len()>request.limit as usize;
        let categories=rows.iter().take(request.limit as usize).map(|row|field(row,"category")).collect::<Result<Vec<_>,_>>()?;
        tx.commit().map_err(storage)?;
        Ok(PlanningFinanceCategoriesResult {categories,has_more,change_cursor:cursor})
    }
}

fn records_page(tx:&mut Transaction<'_>,query:&FilterQuery,page:&PageRequest,cursor:u64)
    ->Result<PlanningFinanceRecordsListResult,PlanningError> {
    let hash=hash_json(&("finance.records",&query.scope_id,&query.filter,page.limit))?;
    let after=read_cursor(page,cursor,&hash)?;
    let after_date=after.as_ref().map(|v|&v.date);
    let after_id=after.as_ref().map(|v|&v.entity_id);
    let limit=i64::from(page.limit)+1;
    let mut rows=query.query(tx,"SELECT data,entry_date,record_id FROM filtered_records
        WHERE ($11::text IS NULL OR (entry_date,record_id)>($11,$12::text))
        ORDER BY entry_date,record_id LIMIT $13",&[&after_date,&after_id,&limit])?;
    let next_cursor=finish_page(&mut rows,page.limit,cursor,hash,"entry_date","record_id")?;
    let records=rows.iter().map(|row| {
        let record:PlanningFinanceRecord=serde_json::from_value(field(row,"data")?).map_err(|_|integrity())?;
        validate_record(&record)?;Ok(record)
    }).collect::<Result<Vec<_>,PlanningError>>()?;
    Ok(PlanningFinanceRecordsListResult { records,next_cursor,change_cursor:cursor })
}

fn budgets_page(tx:&mut Transaction<'_>,query:&FilterQuery,page:&PageRequest,cursor:u64)
    ->Result<PlanningBudgetsListResult,PlanningError> {
    let hash=hash_json(&("finance.budgets",&query.scope_id,&query.filter,page.limit))?;
    let after=read_cursor(page,cursor,&hash)?;
    let after_date=after.as_ref().map(|v|&v.date);
    let after_id=after.as_ref().map(|v|&v.entity_id);
    let limit=i64::from(page.limit)+1;
    let mut rows=query.query(tx,"SELECT b.data,b.period_start_date,b.budget_id,
        (SELECT COALESCE(SUM(r.effective_amount),0)::text FROM yichen_planning.finance_records r
            WHERE r.scope_id=b.scope_id AND NOT r.archived AND r.direction='expense'
            AND r.entry_date>=b.period_start_date AND r.entry_date<b.period_end_date
            AND r.effective_currency=b.currency AND (b.category IS NULL OR r.category=b.category)) AS expense,
        (SELECT COALESCE(SUM(r.effective_amount),0)::text FROM filtered_records r WHERE r.direction='expense'
            AND r.entry_date>=b.period_start_date AND r.entry_date<b.period_end_date
            AND r.effective_currency=b.currency AND (b.category IS NULL OR r.category=b.category)) AS filtered_expense
        FROM filtered_budgets b WHERE ($11::text IS NULL OR (b.period_start_date,b.budget_id)>($11,$12::text))
        ORDER BY b.period_start_date,b.budget_id LIMIT $13",&[&after_date,&after_id,&limit])?;
    let next_cursor=finish_page(&mut rows,page.limit,cursor,hash,"period_start_date","budget_id")?;
    let budgets=rows.iter().map(|row| {
        let budget:PlanningBudget=serde_json::from_value(field(row,"data")?).map_err(|_|integrity())?;
        validate_budget(&budget)?;
        let exponent=currency_exponent(&budget.limit.currency).map_err(|_|integrity())?;
        let filtered=scaled_amount(&field::<String>(row,"filtered_expense")?,exponent,false).map_err(|_|integrity())?;
        let mut status=budget_status_from_expense(budget,&field::<String>(row,"expense")?)?;
        status.filtered_expense=formatted_amount(filtered,exponent);Ok(status)
    }).collect::<Result<Vec<_>,PlanningError>>()?;
    Ok(PlanningBudgetsListResult { budgets,next_cursor,change_cursor:cursor })
}

#[derive(Default)]
struct Amounts { income:i128,expense:i128 }
impl Amounts {
    fn add(&mut self,income:i128,expense:i128)->Result<(),PlanningError> {
        self.income=self.income.checked_add(income).ok_or_else(integrity)?;
        self.expense=self.expense.checked_add(expense).ok_or_else(integrity)?;Ok(())
    }
}
struct RecordAggregates {
    totals:Vec<PlanningCurrencyTotals>,days:Vec<PlanningFinanceDaySummary>,
    categories:Vec<PlanningFinanceCategorySummary>,count:u64,
}
fn record_aggregates(tx:&mut Transaction<'_>,query:&FilterQuery)->Result<RecordAggregates,PlanningError> {
    let rows=query.query(tx,"SELECT entry_date,effective_currency,category,
        COALESCE(SUM(effective_amount) FILTER(WHERE direction='income'),0)::text AS income,
        COALESCE(SUM(effective_amount) FILTER(WHERE direction='expense'),0)::text AS expense,COUNT(*)::bigint AS count
        FROM filtered_records GROUP BY entry_date,effective_currency,category
        ORDER BY entry_date,effective_currency,category LIMIT 10001",&[])?;
    if rows.len()>MAX_AGGREGATE_GROUPS { return Err(PlanningError::invalid("projection.maximum_record_groups")); }
    let mut totals=BTreeMap::<String,Amounts>::new();
    let mut days=BTreeMap::<String,(u64,BTreeMap<String,Amounts>)>::new();
    let mut categories=BTreeMap::<Option<String>,(u64,BTreeMap<String,Amounts>)>::new();
    let mut count=0u64;
    for row in rows {
        let currency:String=field(&row,"effective_currency")?;
        let exponent=currency_exponent(&currency).map_err(|_|integrity())?;
        let income=scaled_amount(&field::<String>(&row,"income")?,exponent,false).map_err(|_|integrity())?;
        let expense=scaled_amount(&field::<String>(&row,"expense")?,exponent,false).map_err(|_|integrity())?;
        let n=nonnegative(field(&row,"count")?)?;
        count=count.checked_add(n).ok_or_else(integrity)?;
        totals.entry(currency.clone()).or_default().add(income,expense)?;
        let day=days.entry(field(&row,"entry_date")?).or_default();
        day.0=day.0.checked_add(n).ok_or_else(integrity)?;
        day.1.entry(currency.clone()).or_default().add(income,expense)?;
        let category=categories.entry(field(&row,"category")?).or_default();
        category.0=category.0.checked_add(n).ok_or_else(integrity)?;
        category.1.entry(currency).or_default().add(income,expense)?;
    }
    let totals=format_totals(totals)?;
    let days=days.into_iter().map(|(date,(record_count,totals))|Ok(PlanningFinanceDaySummary {date,record_count,totals:format_totals(totals)?}))
        .collect::<Result<Vec<_>,PlanningError>>()?;
    let categories=categories.into_iter().map(|(category,(record_count,totals))|Ok(PlanningFinanceCategorySummary {category,record_count,totals:format_totals(totals)?}))
        .collect::<Result<Vec<_>,PlanningError>>()?;
    Ok(RecordAggregates {totals,days,categories,count})
}
fn format_totals(values:BTreeMap<String,Amounts>)->Result<Vec<PlanningCurrencyTotals>,PlanningError> {
    values.into_iter().map(|(currency,value)|currency_totals(&currency,value.income,value.expense)).collect()
}

struct BudgetAggregates {
    totals:Vec<PlanningFinanceBudgetTotals>,categories:Vec<PlanningFinanceBudgetCategorySummary>,
    periods:Vec<PlanningFinanceBudgetPeriodSummary>,count:u64,
}
fn budget_aggregates(tx:&mut Transaction<'_>,query:&FilterQuery)->Result<BudgetAggregates,PlanningError> {
    let rows=query.query(tx,"SELECT currency,category,period_start_date,
        SUM(CAST(data->'limit'->>'amount' AS numeric))::text AS amount,COUNT(*)::bigint AS count
        FROM filtered_budgets GROUP BY currency,category,period_start_date
        ORDER BY currency,category,period_start_date LIMIT 10001",&[])?;
    if rows.len()>MAX_AGGREGATE_GROUPS { return Err(PlanningError::invalid("projection.maximum_budget_groups")); }
    let mut totals=BTreeMap::<String,(u64,i128)>::new();
    let mut categories=BTreeMap::<(Option<String>,String),(u64,i128)>::new();
    let mut periods=BTreeMap::<(String,String),(u64,i128)>::new();
    let mut count=0u64;
    for row in rows {
        let currency:String=field(&row,"currency")?;
        let exponent=currency_exponent(&currency).map_err(|_|integrity())?;
        let amount=scaled_amount(&field::<String>(&row,"amount")?,exponent,false).map_err(|_|integrity())?;
        let n=nonnegative(field(&row,"count")?)?;
        count=count.checked_add(n).ok_or_else(integrity)?;
        for value in [totals.entry(currency.clone()).or_default(),
            categories.entry((field(&row,"category")?,currency.clone())).or_default(),
            periods.entry((field(&row,"period_start_date")?,currency)).or_default()] {
            value.0=value.0.checked_add(n).ok_or_else(integrity)?;
            value.1=value.1.checked_add(amount).ok_or_else(integrity)?;
        }
    }
    let amount=|currency:&str,value:i128|->Result<String,PlanningError> { Ok(formatted_amount(value,currency_exponent(currency).map_err(|_|integrity())?)) };
    let totals=totals.into_iter().map(|(currency,(budget_count,value))|Ok(PlanningFinanceBudgetTotals {total_limits:amount(&currency,value)?,currency,budget_count}))
        .collect::<Result<Vec<_>,PlanningError>>()?;
    let categories=categories.into_iter().map(|((category,currency),(budget_count,value))|Ok(PlanningFinanceBudgetCategorySummary {total_limits:amount(&currency,value)?,category,currency,budget_count}))
        .collect::<Result<Vec<_>,PlanningError>>()?;
    let periods=periods.into_iter().map(|((date,currency),(budget_count,value))|Ok(PlanningFinanceBudgetPeriodSummary {total_limits:amount(&currency,value)?,date,currency,budget_count}))
        .collect::<Result<Vec<_>,PlanningError>>()?;
    Ok(BudgetAggregates {totals,categories,periods,count})
}
