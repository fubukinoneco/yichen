use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use postgres::Client;
use uuid::Uuid;
use yichen_contracts::*;
use yichen_planning::{
    PlanningErrorKind, PlanningScope, PostgresPlanningService, planning_migration_set,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
    MigrationSet,
};
use yichen_runtime::StopReason;

const NOW: u64 = 1_790_841_600_000;

struct TestRoot(PathBuf);
impl TestRoot {
    fn new() -> Self {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../var/test/planning-finance-postgres");
        fs::create_dir_all(&base).expect("isolated base");
        let base = base.canonicalize().expect("canonical base");
        let path = base.join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&path).expect("isolated root");
        let path = path.canonicalize().expect("canonical root");
        assert!(path.starts_with(base));
        Self(path)
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("isolated finance test cleanup failed: {error}");
        }
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL runtime; creates only an isolated test cluster"]
fn finance_real_storage_closes_exact_money_projection_and_recovery_contracts() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime env"))
        .canonicalize()
        .expect("runtime");
    let root = TestRoot::new();
    let cluster = root.0.join("cluster");
    let credential = BootstrapCredential::from_secret("b".repeat(64)).expect("test credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("b".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    let scope = PlanningScope::new("finance-a").expect("scope");
    let first_record;
    {
        let catalog = manager.database_catalog().expect("catalog");
        catalog.ensure_workspace_database(&key).expect("database");
        let migrations = planning_migration_set().expect("migrations");
        let legacy=MigrationSet::new(migrations.module().clone(),migrations.migrations()[..5].to_vec()).expect("legacy fixture migrations");
        assert_eq!(catalog.apply_migrations(&target,&legacy).expect("legacy schema").applied_versions,vec![1,2,3,4,5]);
        let mut migration_probe=catalog.connect(&target).expect("migration fixture");
        seed_retired_purchase_fixture(&mut migration_probe);
        assert!(catalog.apply_migrations(&target,&migrations).is_err(),"unexpected ordinary child must isolate retirement failure");
        assert_eq!(migration_probe.query_one("SELECT COUNT(*)::bigint FROM yichen_planning.finance_purchases",&[]).expect("rollback leaves plans").get::<_,i64>(0),2);
        migration_probe.execute("UPDATE yichen_planning.items SET parent_task_id=NULL WHERE scope_id='retirement-fixture' AND item_id='ordinary-child'",&[]).expect("explicit fixture correction");
        assert_eq!(
            catalog
                .apply_migrations(&target, &migrations)
                .expect("apply")
                .applied_versions,
            vec![6,7]
        );
        assert!(
            catalog
                .apply_migrations(&target, &migrations)
                .expect("repeat migrations")
                .applied_versions
                .is_empty()
        );
        let service = PostgresPlanningService::new(catalog.connect(&target).expect("connect"));
        let mut probe = catalog.connect(&target).expect("probe");
        assert_retired_purchase_fixture(&service,&mut probe);
        assert_empty_reads(&service, &scope, &mut probe);
        first_record = assert_money_defaults_conversion_and_budgets(&service, &scope);
        assert_filtered_projection(&service);
        assert_record_archive_preserves_unrelated_tasks(&service);
        assert_other_scope_and_cursor_fences(&service, &scope, &first_record);
        assert_two_connection_replay(
            catalog.connect(&target).expect("one"),
            catalog.connect(&target).expect("two"),
            &scope,
        );
    }
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    manager.start().expect("restart");
    {
        let catalog = manager.database_catalog().expect("restarted catalog");
        let service = PostgresPlanningService::new(catalog.connect(&target).expect("reconnect"));
        let receipt = service
            .finance_operation_get(
                &scope,
                PlanningOperationGetRequest {
                    mutation_id: "decimal-1".into(),
                },
            )
            .expect("operation survives restart")
            .receipt
            .expect("receipt");
        assert_eq!(receipt.record.as_ref(), Some(&first_record));
        let replay = service
            .finance_record_create(&scope, NOW + 1000, record_request("decimal-1", "0.1", None))
            .expect("replay after restart");
        assert!(replay.replayed);
        assert_eq!(replay.receipt, receipt);
    }
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("final stop");
}

fn range() -> PlanningDateRange {
    PlanningDateRange {
        start_date: "2026-10-01".into(),
        end_date: "2026-11-01".into(),
        time_zone: "Asia/Hong_Kong".into(),
    }
}
fn page(limit: u32) -> PageRequest {
    PageRequest {
        cursor: None,
        limit,
    }
}
fn money(currency: &str, amount: &str) -> PlanningMoney {
    PlanningMoney {
        currency: currency.into(),
        amount: amount.into(),
    }
}
fn record_request(
    id: &str,
    amount: &str,
    currency: Option<&str>,
) -> PlanningFinanceRecordCreateRequest {
    PlanningFinanceRecordCreateRequest {
        mutation_id: id.into(),
        amount: amount.into(),
        currency: currency.map(str::to_owned),
        date: Some("2026-10-01".into()),
        time_zone: "Asia/Hong_Kong".into(),
        direction: PlanningFinanceDirection::Expense,
        title: String::new(),
        notes: String::new(),
        category: None,
        manual_conversion: None,
    }
}
fn precondition(kind: &str, id: &str, revision: u64) -> RevisionedWritePrecondition {
    RevisionedWritePrecondition {
        target_type: kind.into(),
        target_id: id.into(),
        expected_revision: revision,
    }
}
fn stats(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
) -> PlanningFinanceStatisticsResult {
    service
        .finance_statistics(
            scope,
            PlanningFinanceStatisticsRequest {
        archive: PlanningArchiveFilter::Active,
        direction: None,
        effective_currency: None,
        search: None,
        min_amount: None,
        max_amount: None,
                range: range(),
                category: None,
            },
        )
        .expect("statistics")
}
fn expense(summary: &PlanningFinanceStatisticsResult, currency: &str) -> String {
    summary
        .totals
        .iter()
        .find(|value| value.currency == currency)
        .map(|value| value.expense.clone())
        .unwrap_or_else(|| "missing".into())
}
fn assert_empty_reads(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    probe: &mut Client,
) {
    assert_eq!(
        service
            .finance_settings_get(scope)
            .expect("default settings")
            .settings,
        PlanningFinanceSettings {
            default_currency: "CNY".into(),
            revision: 0,
            updated_at_unix_ms: None
        }
    );
    assert!(stats(service, scope).days.is_empty());
    assert!(
        service
            .finance_records_list(
                scope,
                PlanningFinanceRecordsListRequest {
        search: None,
        min_amount: None,
        max_amount: None,
                    range: range(),
                    page: page(20),
                    archive: PlanningArchiveFilter::Active,
                    direction: None,
                    effective_currency: None,
                    category: None
                }
            )
            .expect("empty records")
            .records
            .is_empty()
    );
    assert!(
        service
            .finance_budgets_list(
                scope,
                PlanningBudgetsListRequest {
        direction: None,
        effective_currency: None,
        category: None,
        search: None,
        min_amount: None,
        max_amount: None,
                    range: range(),
                    page: page(20),
                    archive: PlanningArchiveFilter::Active
                }
            )
            .expect("empty budgets")
            .budgets
            .is_empty()
    );
    assert_eq!(
        probe
            .query_one(
                "SELECT COUNT(*)::bigint AS count FROM yichen_planning.scope_state WHERE scope_id=$1",
                &[&scope.workspace_id()]
            )
            .expect("read probe")
            .get::<_, i64>("count"),
        0
    );
}
fn assert_money_defaults_conversion_and_budgets(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
) -> PlanningFinanceRecord {
    let first = service
        .finance_record_create(scope, NOW, record_request("decimal-1", "0.1", None))
        .expect("record 0.1")
        .receipt
        .record
        .expect("record");
    service
        .finance_record_create(scope, NOW, record_request("decimal-2", "0.2", None))
        .expect("record 0.2");
    service
        .finance_record_create(scope, NOW, record_request("usd-original", "2", Some("USD")))
        .expect("unconverted USD");
    service
        .finance_record_create(
            scope,
            NOW,
            record_request("jpy-original", "12", Some("JPY")),
        )
        .expect("JPY");
    service
        .finance_record_create(
            scope,
            NOW,
            record_request("bhd-original", "1.001", Some("BHD")),
        )
        .expect("three-decimal currency");
    let mut converted = record_request("usd-manual", "1", Some("USD"));
    converted.manual_conversion = Some(money("CNY", "7.12"));
    converted.category = Some("food".into());
    let converted = service
        .finance_record_create(scope, NOW, converted)
        .expect("manual conversion")
        .receipt
        .record
        .expect("converted record");
    assert_eq!(converted.money, money("USD", "1.00"));
    assert_eq!(expense(&stats(service, scope), "CNY"), "7.42");
    assert_eq!(expense(&stats(service, scope), "USD"), "2.00");
    assert_eq!(expense(&stats(service, scope), "JPY"), "12");
    assert_eq!(expense(&stats(service, scope), "BHD"), "1.001");
    assert_eq!(stats(service, scope).days.len(), 1);

    let budget = service
        .finance_budget_create(
            scope,
            NOW,
            PlanningBudgetCreateRequest {
                mutation_id: "budget-cny".into(),
                title: "Food".into(),
                period_start_date: "2026-10-01".into(),
                period_end_date: "2026-11-01".into(),
                limit: money("CNY", "7"),
                category: Some("food".into()),
            },
        )
        .expect("budget")
        .receipt
        .budget
        .expect("budget");
    let list = service
        .finance_budgets_list(
            scope,
            PlanningBudgetsListRequest {
        direction: None,
        effective_currency: None,
        category: None,
        search: None,
        min_amount: None,
        max_amount: None,
                range: range(),
                page: page(20),
                archive: PlanningArchiveFilter::Active,
            },
        )
        .expect("budget expense");
    assert_eq!(list.budgets[0].expense, "7.12");
    assert_eq!(list.budgets[0].remaining, "-0.12");
    assert!(list.budgets[0].exceeded);
    let budget_updated = service
        .finance_budget_update(
            scope,
            NOW,
            PlanningBudgetUpdateRequest {
                mutation_id: "budget-cny-edit".into(),
                precondition: precondition(
                    "planning.finance.budget",
                    &budget.budget_id,
                    budget.revision,
                ),
                title: "Food".into(),
                period_start_date: budget.period_start_date.clone(),
                period_end_date: budget.period_end_date.clone(),
                limit: money("CNY", "8"),
                category: Some("food".into()),
            },
        )
        .expect("budget edit")
        .receipt
        .budget
        .expect("updated budget");
    assert_eq!(budget_updated.revision, 2);

    let update = PlanningFinanceRecordUpdateRequest {
        mutation_id: "clear-manual".into(),
        precondition: precondition(
            "planning.finance.record",
            &converted.record_id,
            converted.revision,
        ),
        money: converted.money.clone(),
        manual_conversion: None,
        date: converted.date.clone(),
        direction: converted.direction,
        title: String::new(),
        notes: String::new(),
        category: converted.category.clone(),
    };
    service
        .finance_record_update(scope, NOW, update.clone())
        .expect("explicit clear manual conversion");
    assert_eq!(expense(&stats(service, scope), "CNY"), "0.30");
    assert_eq!(expense(&stats(service, scope), "USD"), "3.00");
    let mut stale = update;
    stale.mutation_id = "stale-record".into();
    assert_eq!(
        service
            .finance_record_update(scope, NOW, stale)
            .expect_err("stale CAS")
            .kind(),
        PlanningErrorKind::RevisionConflict
    );
    let mut changed = record_request("decimal-1", "9", None);
    assert_eq!(
        service
            .finance_record_create(scope, NOW, changed.clone())
            .expect_err("changed replay input")
            .kind(),
        PlanningErrorKind::MutationConflict
    );
    changed.mutation_id = "invalid-jpy".into();
    changed.currency = Some("JPY".into());
    changed.amount = "1.1".into();
    assert_eq!(
        service
            .finance_record_create(scope, NOW, changed)
            .expect_err("no silent rounding")
            .kind(),
        PlanningErrorKind::InvalidRequest
    );
    service
        .finance_settings_update(
            scope,
            NOW,
            PlanningFinanceSettingsUpdateRequest {
                mutation_id: "default-usd".into(),
                expected_revision: 0,
                default_currency: "USD".into(),
            },
        )
        .expect("new default");
    let mut quick = record_request("default-next", "1", None);
    quick.date = None;
    let next = service
        .finance_record_create(scope, NOW, quick)
        .expect("amount-only defaults")
        .receipt
        .record
        .expect("new default record");
    assert_eq!(next.money.currency, "USD");
    assert_eq!(next.date, "2026-10-01");
    assert_eq!(first.money.currency, "CNY");
    assert_eq!(
        service
            .finance_settings_update(
                scope,
                NOW,
                PlanningFinanceSettingsUpdateRequest {
                    mutation_id: "default-stale".into(),
                    expected_revision: 0,
                    default_currency: "CNY".into()
                }
            )
            .expect_err("settings CAS")
            .kind(),
        PlanningErrorKind::RevisionConflict
    );

    let mut large = record_request("above-js-safe", "9007199254740993.01", Some("CNY"));
    large.date = Some("2026-10-02".into());
    service
        .finance_record_create(scope, NOW, large)
        .expect("exact large decimal");
    let summary = stats(service, scope);
    assert_eq!(expense(&summary, "CNY"), "9007199254740993.31");
    let exact = summary
        .days
        .iter()
        .find(|value| value.date == "2026-10-02")
        .expect("large record date");
    assert_eq!(exact.totals[0].expense, "9007199254740993.01");
    first
}

fn record_archive(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    id: &str,
    record: &PlanningFinanceRecord,
) -> PlanningFinanceMutationResult {
    service
        .finance_archive(
            scope,
            NOW + 10,
            PlanningFinanceArchiveRequest {
                mutation_id: id.into(),
                kind: PlanningFinanceEntityKind::Record,
                precondition: precondition(
                    "planning.finance.record",
                    &record.record_id,
                    record.revision,
                ),
            },
        )
        .expect("archive actual record")
}
fn seed_retired_purchase_fixture(probe:&mut Client) {
    probe.execute("INSERT INTO yichen_planning.scope_state(scope_id,change_cursor) VALUES('retirement-fixture',1)",&[]).expect("legacy scope");
    for id in ["dedicated-task","ordinary-task","ordinary-child"] {
        let parent=if id=="ordinary-child" {Some("dedicated-task")} else {None};
        probe.execute("INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
            created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
            VALUES('retirement-fixture',$1,'task',$1,'ordinary facts','todo',$2,$3,$3,1,$4)",
            &[&id,&parent,&(NOW as i64),&i64::MAX]).expect("legacy tasks");
    }
    for (id,kind,task) in [("legacy-dedicated","dedicated","dedicated-task"),("legacy-linked","existing","ordinary-task")] {
        let data=serde_json::json!({"purchase":{"task_link":{"kind":kind,"task_id":task}}});
        probe.execute("INSERT INTO yichen_planning.finance_purchases(scope_id,purchase_id,data,effective_currency,effective_amount,archived,revision)
            VALUES('retirement-fixture',$1,$2,'CNY',5,false,1)",&[&id,&data]).expect("legacy plans");
    }
    let record=PlanningFinanceRecord {record_id:"settled-real-expense".into(),money:money("CNY","27.50"),manual_conversion:None,
        date:"2026-10-02".into(),direction:PlanningFinanceDirection::Expense,title:"Actual historical expense".into(),notes:"Keep this".into(),category:Some("food".into()),
        archived_at_unix_ms:None,created_at_unix_ms:NOW,updated_at_unix_ms:NOW,revision:1};
    let mut data=serde_json::to_value(&record).expect("record json");
    data["purchase_id"]=serde_json::json!("legacy-dedicated");
    probe.execute("INSERT INTO yichen_planning.finance_records(scope_id,record_id,data,entry_date,direction,category,effective_currency,effective_amount,purchase_id,archived,revision)
        VALUES('retirement-fixture','settled-real-expense',$1,'2026-10-02','expense','food','CNY',27.50,'legacy-dedicated',false,1)",&[&data]).expect("actual legacy settlement");
    probe.execute("UPDATE yichen_planning.finance_purchases SET settled_record_id='settled-real-expense' WHERE scope_id='retirement-fixture' AND purchase_id='legacy-dedicated'",&[]).expect("settlement FK");
    let hash=vec![0u8;32];
    let purchase_receipt=serde_json::json!({"action":"purchase_settle","purchase":{"purchase_id":"legacy-dedicated"},"record":data});
    probe.execute("INSERT INTO yichen_planning.operations(scope_id,mutation_id,request_hash,receipt) VALUES('retirement-fixture','retired-op',$1,$2)",&[&hash,&purchase_receipt]).expect("retired receipt");
    let receipt=serde_json::json!({"mutation_id":"retained-record-op","action":"record_update","record":data,"budget":null,"settings":null,
        "purchase":{"purchase_id":"legacy-dedicated"},"task_effect":{"kind":"completed"},"committed_at_unix_ms":NOW,"change_cursor":1});
    probe.execute("INSERT INTO yichen_planning.operations(scope_id,mutation_id,request_hash,receipt) VALUES('retirement-fixture','retained-record-op',$1,$2)",&[&hash,&receipt]).expect("retained receipt");
}

fn assert_retired_purchase_fixture(service:&PostgresPlanningService,probe:&mut Client) {
    assert!(probe.query_one("SELECT to_regclass('yichen_planning.finance_purchases')::text",&[]).expect("retired table").get::<_,Option<String>>(0).is_none());
    let items=probe.query("SELECT item_id FROM yichen_planning.items WHERE scope_id='retirement-fixture' ORDER BY item_id",&[]).expect("surviving ordinary tasks");
    assert_eq!(items.into_iter().map(|r|r.get::<_,String>(0)).collect::<Vec<_>>(),vec!["ordinary-child","ordinary-task"]);
    let scope=PlanningScope::new("retirement-fixture").expect("fixture scope");
    let record=service.finance_get(&scope,PlanningFinanceGetRequest {kind:PlanningFinanceEntityKind::Record,entity_id:"settled-real-expense".into()}).expect("actual expense survives");
    assert!(matches!(record.entity,PlanningFinanceEntity::Record(ref r) if r.money.amount=="27.50" && r.notes=="Keep this"));
    assert_eq!(probe.query_one("SELECT COUNT(*)::bigint FROM yichen_planning.operations WHERE scope_id='retirement-fixture' AND mutation_id='retired-op'",&[]).expect("retired operation").get::<_,i64>(0),0);
    let receipt=service.finance_operation_get(&scope,PlanningOperationGetRequest {mutation_id:"retained-record-op".into()}).expect("sanitized record receipt").receipt.expect("retained receipt");
    assert_eq!(receipt.record.expect("record").money.amount,"27.50");
    let value:serde_json::Value=probe.query_one("SELECT receipt FROM yichen_planning.operations WHERE scope_id='retirement-fixture' AND mutation_id='retained-record-op'",&[]).expect("sanitized raw receipt").get(0);
    assert!(value.get("purchase").is_none() && value.get("task_effect").is_none() && value["record"].get("purchase_id").is_none());
}

fn assert_filtered_projection(service:&PostgresPlanningService) {
    let scope=PlanningScope::new("filtered-projection").expect("projection scope");
    let create=|id:&str,date:&str,currency:&str,amount:&str,title:&str,category:&str,conversion:Option<PlanningMoney>,direction| {
        let mut request=record_request(id,amount,Some(currency));
        request.date=Some(date.into());request.title=title.into();request.category=Some(category.into());request.manual_conversion=conversion;request.direction=direction;
        service.finance_record_create(&scope,NOW,request).expect("projection fixture").receipt.record.expect("record")
    };
    let expense=PlanningFinanceDirection::Expense;
    create("outside-range","2026-09-30","CNY","100","Dining earlier","food",None,expense);
    create("match-a","2026-10-02","CNY","10.01","Dining Alpha","food",None,expense);
    create("match-b","2026-10-03","CNY","20.02","Dining Beta","food",None,expense);
    create("excluded-search","2026-10-04","CNY","20","Other","food",None,expense);
    create("excluded-category","2026-10-05","CNY","10","Dining Transit","transport",None,expense);
    create("excluded-small","2026-10-05","CNY","5","Dining small","food",None,expense);
    create("manual-conversion","2026-10-06","USD","2","Dining converted","food",Some(money("CNY","15")),expense);
    create("currency-separate","2026-10-06","JPY","100","Dining yen","food",None,expense);
    create("direction-separate","2026-10-06","CNY","80","Dining income","food",None,PlanningFinanceDirection::Income);
    create("exclusive-end","2026-10-07","CNY","11","Dining end","food",None,expense);
    let archived=create("archived-match","2026-10-06","CNY","30","Dining archived","food",None,expense);
    record_archive(service,&scope,"archive-projection-record",&archived);
    let budget=|id:&str,start:&str,currency:&str,amount:&str,title:&str,category:&str| {
        service.finance_budget_create(&scope,NOW,PlanningBudgetCreateRequest {mutation_id:id.into(),title:title.into(),period_start_date:start.into(),period_end_date:"2026-11-01".into(),limit:money(currency,amount),category:Some(category.into())}).expect("budget fixture").receipt.budget.expect("budget")
    };
    let monthly=budget("matching-budget","2026-10-01","CNY","100","Dining month","food");
    let overlap=budget("overlapping-budget","2026-09-01","CNY","300","Dining overlap","food");
    budget("budget-other-currency","2026-10-01","USD","50","Dining dollar","food");
    budget("budget-other-category","2026-10-01","CNY","100","Dining transit","transport");
    budget("budget-other-search","2026-10-01","CNY","200","Other","food");
    budget("budget-other-amount","2026-10-01","CNY","600","Dining high","food");
    let filter:PlanningFinanceFilter=serde_json::from_value(serde_json::json!({"range":{"start_date":"2026-10-02","end_date":"2026-10-07","time_zone":"Asia/Hong_Kong"},"archive":"active","direction":"expense","effective_currency":"CNY","category":"food","search":"Dining","min_amount":"10","max_amount":"500"})).expect("filter");
    let projection=|filter:PlanningFinanceFilter,records_page:PageRequest,budgets_page:PageRequest|service.finance_projection(&scope,PlanningFinanceProjectionRequest {filter,records_page,budgets_page}).expect("complete filtered projection");
    let first=projection(filter.clone(),page(1),page(1));
    assert_eq!(first.filter,filter);assert_eq!(first.record_count,3);assert_eq!(first.budget_count,2);
    assert_eq!(first.records.records.len(),1);assert!(first.records.next_cursor.is_some());assert_eq!(first.budgets.budgets.len(),1);assert!(first.budgets.next_cursor.is_some());
    assert_eq!(first.change_cursor,first.records.change_cursor);assert_eq!(first.change_cursor,first.budgets.change_cursor);
    assert_eq!(first.totals,vec![PlanningCurrencyTotals {currency:"CNY".into(),income:"0.00".into(),expense:"45.03".into(),net:"-45.03".into()}]);
    assert_eq!(first.days.len(),3);assert_eq!(first.categories.len(),1);assert_eq!(first.categories[0].record_count,3);
    assert_eq!(first.budget_totals[0].total_limits,"400.00");assert_eq!(first.budget_totals[0].budget_count,2);
    assert_eq!(first.budget_categories[0].total_limits,"400.00");assert_eq!(first.budget_periods.len(),2);
    let second=projection(filter.clone(),PageRequest {limit:1,cursor:first.records.next_cursor.clone()},PageRequest {limit:1,cursor:first.budgets.next_cursor.clone()});
    assert_eq!(second.totals,first.totals);assert_eq!(second.categories,first.categories);assert_eq!(second.budget_totals,first.budget_totals);assert_eq!(second.change_cursor,first.change_cursor);
    let statuses=[&first.budgets.budgets[0],&second.budgets.budgets[0]];
    let monthly_status=statuses.iter().find(|s|s.budget.budget_id==monthly.budget_id).expect("monthly status");
    let overlap_status=statuses.iter().find(|s|s.budget.budget_id==overlap.budget_id).expect("overlap status");
    // Complete-period figures include the exclusive-end record, but filtered figures do not.
    assert_eq!(monthly_status.expense,"81.03");assert_eq!(monthly_status.remaining,"18.97");assert_eq!(monthly_status.filtered_expense,"45.03");
    assert_eq!(overlap_status.expense,"181.03");assert_eq!(overlap_status.filtered_expense,"45.03");
    let mut all_currency=filter.clone();all_currency.effective_currency=None;
    let separated=projection(all_currency,page(1),page(1));assert_eq!(separated.record_count,4);assert_eq!(separated.totals.len(),2);assert!(separated.totals.iter().any(|t|t.currency=="JPY" && t.expense=="100"));
    let mut exact=filter.clone();exact.min_amount=Some("10.01".into());exact.max_amount=Some("10.0100".into());
    assert_eq!(projection(exact,page(1),page(1)).record_count,1,"inclusive exact decimal boundaries");
    let mut all_archive=filter.clone();all_archive.archive=PlanningArchiveFilter::All;
    assert_eq!(projection(all_archive,page(1),page(1)).totals[0].expense,"75.03");
    let mut income=filter.clone();income.direction=Some(PlanningFinanceDirection::Income);
    let income=projection(income,page(10),page(10));assert_eq!(income.totals[0].income,"80.00");assert!(income.budgets.budgets.iter().all(|s|s.filtered_expense=="0.00"));
    let metadata=service.finance_categories(&scope,PlanningFinanceCategoriesRequest {search:None,limit:1}).expect("category metadata");assert!(metadata.has_more);
    assert_eq!(service.finance_categories(&scope,PlanningFinanceCategoriesRequest {search:Some("foo".into()),limit:100}).expect("free-text completion").categories,vec!["food"]);
    let literal=create("literal-search","2026-10-06","CNY","12","Dining 100%","custom / user",None,expense);
    let mut literal_filter=filter;literal_filter.category=Some("custom / user".into());literal_filter.search=Some("%".into());
    let literal_projection=projection(literal_filter,page(10),page(10));assert_eq!(literal_projection.record_count,1);assert_eq!(literal_projection.records.records[0].record_id,literal.record_id);
}

fn assert_record_archive_preserves_unrelated_tasks(service:&PostgresPlanningService) {
    let scope=PlanningScope::new("record-task-independence").expect("scope");
    let task=service.create_task(&scope,NOW,PlanningTaskCreateRequest {mutation_id:"ordinary".into(),title:"Ordinary task".into(),body:"Independent body".into(),notes:"Independent notes".into(),parent_task_id:None,task_date:None}).expect("ordinary task").receipt.item;
    let record=service.finance_record_create(&scope,NOW,record_request("actual","4",Some("CNY"))).expect("record").receipt.record.expect("record");
    let archived=record_archive(service,&scope,"archive-actual",&record).receipt.record.expect("archived");
    service.finance_restore(&scope,NOW+11,PlanningFinanceRestoreRequest {mutation_id:"restore-actual".into(),kind:PlanningFinanceEntityKind::Record,precondition:precondition("planning.finance.record",&archived.record_id,archived.revision)}).expect("restore actual expense");
    assert_eq!(service.get(&scope,PlanningItemGetRequest {item_id:task.item_id.clone()}).expect("ordinary unchanged").item,task);
}

fn assert_other_scope_and_cursor_fences(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    record: &PlanningFinanceRecord,
) {
    let other = PlanningScope::new("finance-b").expect("other scope");
    assert_eq!(
        service
            .finance_get(
                &other,
                PlanningFinanceGetRequest {
                    kind: PlanningFinanceEntityKind::Record,
                    entity_id: record.record_id.clone()
                }
            )
            .expect_err("other scope cannot read")
            .kind(),
        PlanningErrorKind::NotFound
    );
    assert!(
        service
            .finance_operation_get(
                &other,
                PlanningOperationGetRequest {
                    mutation_id: "decimal-1".into()
                }
            )
            .expect("other receipt")
            .receipt
            .is_none()
    );
    assert!(
        service
            .finance_operation_get(
                scope,
                PlanningOperationGetRequest {
                    mutation_id: "manual-purchase-task".into()
                }
            )
            .expect("other kind receipt")
            .receipt
            .is_none()
    );
    assert!(
        service
            .operation(
                scope,
                PlanningOperationGetRequest {
                    mutation_id: "decimal-1".into()
                }
            )
            .expect("base operation does not misdecode finance receipt")
            .receipt
            .is_none()
    );
    let mut query = PlanningFinanceRecordsListRequest {
        search: None,
        min_amount: None,
        max_amount: None,
        range: range(),
        page: page(1),
        archive: PlanningArchiveFilter::Active,
        direction: None,
        effective_currency: None,
        category: None,
    };
    let first = service
        .finance_records_list(scope, query.clone())
        .expect("page one");
    query.page.cursor = first.next_cursor.clone();
    assert!(query.page.cursor.is_some());
    let next = service
        .finance_records_list(scope, query.clone())
        .expect("page two");
    assert_ne!(first.records[0].record_id, next.records[0].record_id);
    assert_eq!(
        service
            .finance_records_list(&other, query.clone())
            .expect_err("cursor query bound to scope")
            .kind(),
        PlanningErrorKind::InvalidRequest
    );
    service
        .finance_record_create(
            scope,
            NOW,
            record_request("expire-finance-cursor", "1", Some("JPY")),
        )
        .expect("changed cursor");
    assert_eq!(
        service
            .finance_records_list(scope, query)
            .expect_err("stale page cursor")
            .kind(),
        PlanningErrorKind::CursorExpired
    );
}

fn assert_two_connection_replay(one: Client, two: Client, scope: &PlanningScope) {
    let scope = scope.clone();
    let barrier = Arc::new(Barrier::new(2));
    let request = record_request("concurrent-record", "1.23", Some("CNY"));
    let results = std::thread::scope(|threads| {
        let scope_one = scope.clone();
        let request_one = request.clone();
        let barrier_one = Arc::clone(&barrier);
        let first = threads.spawn(move || {
            let service = PostgresPlanningService::new(one);
            barrier_one.wait();
            service
                .finance_record_create(&scope_one, NOW, request_one)
                .expect("first concurrent")
        });
        let second = threads.spawn(move || {
            let service = PostgresPlanningService::new(two);
            barrier.wait();
            service
                .finance_record_create(&scope, NOW, request)
                .expect("second concurrent")
        });
        (
            first.join().expect("first thread"),
            second.join().expect("second thread"),
        )
    });
    assert_ne!(results.0.replayed, results.1.replayed);
    assert_eq!(results.0.receipt, results.1.receipt);
}
