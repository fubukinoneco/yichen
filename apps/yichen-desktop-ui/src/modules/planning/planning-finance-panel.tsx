import { ChevronLeft, ChevronRight, MessageSquare, Plus, RefreshCw } from "lucide-react";
import { useEffect, useState } from "react";
import type { PlanningFinanceFilter } from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningRuntimePort } from "./api.js";
import { addPlanningDays } from "./calendar/dates.js";
import { planningErrorMessage } from "./errors.js";
import { planningFinanceAmountRangeValid, planningFinanceAnalysisText, planningFinanceRange, planningFinanceRangeDraft } from "./finance-projection-model.js";
import { planningMoneyLabel } from "./finance-fields.js";
import { PlanningFinanceCharts } from "./planning-finance-charts.js";
import type { PlanningFinanceEditorTarget } from "./planning-finance-editor.js";
import { EMPTY_FINANCE_FILTER, PlanningFinanceFilters, type PlanningFinanceFilterDraft } from "./planning-finance-filters.js";
import { usePlanningQuery } from "./use-planning-query.js";

export type PlanningFinanceSection = "records" | "budgets" | "overview";
export function PlanningFinancePanel({ runtime, today, timeZone, initialDateRange, initialSection = "records", onEdit, onSectionChange, onSendAnalysis }: Readonly<{
  runtime: PlanningRuntimePort; today: string; timeZone: string;
  initialDateRange?: Readonly<{ startDate: string; endDate: string }>;
  initialSection?: PlanningFinanceSection; onEdit: (target: PlanningFinanceEditorTarget) => void;
  onSectionChange?: (section: PlanningFinanceSection) => void; onSendAnalysis?: (text: string) => Promise<boolean>;
}>) {
  const [rangeDraft, setRange] = useState(() => planningFinanceRangeDraft(today, initialDateRange));
  const [filterDraft, setFilter] = useState<PlanningFinanceFilterDraft>(EMPTY_FINANCE_FILTER);
  const [section, setSection] = useState(initialSection);
  const [recordPages, setRecordPages] = useState<ReadonlyArray<string | null>>([null]);
  const [budgetPages, setBudgetPages] = useState<ReadonlyArray<string | null>>([null]);
  const [analysisBusy, setAnalysisBusy] = useState(false);
  const [analysisFeedback, setAnalysisFeedback] = useState("");
  useEffect(() => setSection(initialSection), [initialSection]);
  const range = planningFinanceRange(rangeDraft, today, timeZone);
  const valid = range !== null && planningFinanceAmountRangeValid(filterDraft.minAmount, filterDraft.maxAmount) && (filterDraft.currency === "" || /^[A-Z]{3}$/.test(filterDraft.currency));
  const filter: PlanningFinanceFilter = {
    range: range ?? { start_date: "", end_date: "", time_zone: timeZone }, archive: filterDraft.archive,
    direction: filterDraft.direction || null, effective_currency: filterDraft.currency || null,
    category: filterDraft.category.trim() || null, search: filterDraft.search.trim() || null,
    min_amount: filterDraft.minAmount || null, max_amount: filterDraft.maxAmount || null,
  };
  const request = { filter, records_page: { cursor: recordPages.at(-1) ?? null, limit: 50 }, budgets_page: { cursor: budgetPages.at(-1) ?? null, limit: 50 } };
  const projection = usePlanningQuery(runtime, `finance:projection:${JSON.stringify(request)}`, () => runtime.financeProjection(request), valid);
  const current = !projection.pending && projection.error === null ? projection.data : null;
  const analysisText = current === null ? null : planningFinanceAnalysisText(current, filter);
  const resetPages = () => { setRecordPages([null]); setBudgetPages([null]); setAnalysisFeedback(""); };
  const chooseSection = (value: PlanningFinanceSection) => { setSection(value); onSectionChange?.(value); };
  const sendAnalysis = async () => {
    if (analysisBusy || analysisText === null) return;
    setAnalysisFeedback(""); setAnalysisBusy(true);
    try {
      const accepted = await onSendAnalysis?.(analysisText) ?? false;
      setAnalysisFeedback(accepted ? "已发送到个人助手对话" : "个人助手当前忙碌、等待交互或不可用，请处理后重试。");
    } catch { setAnalysisFeedback("未能受理分析消息，请稍后重试。"); }
    finally { setAnalysisBusy(false); }
  };
  const showRecords = section !== "budgets";
  const pages = section === "budgets" ? budgetPages : recordPages;
  const nextCursor = section === "budgets" ? current?.budgets.next_cursor : current?.records.next_cursor;
  const count = section === "budgets" ? current?.budget_count : current?.record_count;
  return <section className="planning-finance-panel" aria-label="收支与预算">
    <header className="planning-section-header planning-finance-section-heading">
      <fieldset className="planning-view-segment" aria-label="财务视图">{([ ["records", "明细"], ["budgets", "预算"], ["overview", "总览分析"] ] as const).map(([value, label]) => <button type="button" key={value} aria-pressed={section === value} onClick={() => chooseSection(value)}>{label}</button>)}</fieldset>
      <div className="planning-actions">
        <button type="button" className="planning-icon-button" title="刷新" aria-label="刷新财务" disabled={projection.pending} onClick={projection.refresh}><RefreshCw size={16} /></button>
        {section !== "overview" ? <button type="button" className="planning-button" onClick={() => onEdit({ kind: section === "budgets" ? "budget" : "record", date: today })}><Plus size={15} />{section === "budgets" ? "新建预算" : "记一笔"}</button> : null}
      </div>
    </header>
    <PlanningFinanceFilters runtime={runtime} range={rangeDraft} filter={filterDraft} onRange={(value) => { resetPages(); setRange(value); }} onFilter={(value) => { resetPages(); setFilter(value); }} />
    {range !== null ? <p className="planning-finance-range-label">{range.start_date} 至 {addPlanningDays(range.end_date, -1)}</p> : null}
    {!valid ? <p className="planning-error" role="alert">请填写有效日期、三位币种代码和金额范围；最高金额不能小于最低金额。</p> : null}
    {projection.error !== null ? <div className="planning-error" role="alert">{planningErrorMessage(projection.error)} <button type="button" className="planning-text-button" onClick={projection.refresh}>重试读取</button></div> : null}
    {projection.pending ? <p className="planning-loading" role="status">正在读取筛选结果…</p> : null}
    {current !== null ? <>
      <section className="planning-finance-totals" aria-label="筛选财务汇总">
        {current.totals.map((total) => <div className="planning-currency-summary" key={total.currency}><strong>{total.currency}</strong><span>收入 <b>{total.income}</b></span><span>支出 <b>{total.expense}</b></span><span>结余 <b>{total.net}</b></span></div>)}
        {current.totals.length === 0 ? <p className="planning-muted">当前筛选暂无收支</p> : null}
      </section>
      {section === "overview" ? <>
        <div className="planning-finance-overview-summary"><span>收支 {current.record_count} 条</span><span>预算 {current.budget_count} 项</span>{current.budget_totals.map((value) => <span key={value.currency}>预算额度 {value.currency} <b>{value.total_limits}</b></span>)}</div>
        <div className="planning-finance-overview-charts"><PlanningFinanceCharts projection={current} domain="records" /><PlanningFinanceCharts projection={current} domain="budgets" /></div>
      </> : <div className="planning-finance-split">
        <section className="planning-finance-rows" aria-label={showRecords ? "收支列表" : "预算列表"}>
          <div className="planning-section-header"><h3>{showRecords ? "收支" : "预算"}</h3><span className="planning-muted">共 {count} {showRecords ? "条" : "项"}</span></div>
          <ul className="planning-record-list">
            {showRecords ? current.records.records.map((record) => <li key={record.record_id}><button type="button" className="planning-record" onClick={() => onEdit({ kind: "record", entityId: record.record_id })}>
              <span className="planning-record-main"><strong>{record.title || (record.direction === "expense" ? "支出" : "收入")}</strong><span>{record.date} · {record.category ?? "未分类"}</span></span>
              <span className={`planning-money${record.direction === "income" ? " is-income" : ""}`}><strong>{record.direction === "expense" ? "-" : "+"}{planningMoneyLabel(record.manual_conversion ?? record.money)}</strong>{record.manual_conversion !== null ? <small>原币 {planningMoneyLabel(record.money)}</small> : null}</span>
            </button></li>) : current.budgets.budgets.map((status) => <li key={status.budget.budget_id}><button type="button" className={`planning-record${status.exceeded ? " is-budget-exceeded" : ""}`} onClick={() => onEdit({ kind: "budget", entityId: status.budget.budget_id })}>
              <span className="planning-record-main"><strong>{status.budget.title}</strong><span>{status.budget.period_start_date} 至 {addPlanningDays(status.budget.period_end_date, -1)} · {status.budget.category ?? "全部分类"}</span></span>
              <span className="planning-money"><strong>{status.exceeded ? "完整周期超额" : "完整周期剩余"} {status.budget.limit.currency} {status.remaining}</strong><small>完整周期支出 {status.expense} / 额度 {status.budget.limit.amount}</small><small>当前筛选支出 {status.filtered_expense}</small></span>
            </button></li>)}
          </ul>
          {(showRecords ? current.records.records : current.budgets.budgets).length === 0 ? <p className="planning-muted">当前筛选暂无记录</p> : null}
          <nav className="planning-finance-pagination" aria-label="财务列表分页"><button type="button" className="planning-icon-button" title="上一页" aria-label="上一页" disabled={pages.length <= 1} onClick={() => section === "budgets" ? setBudgetPages(pages.slice(0, -1)) : setRecordPages(pages.slice(0, -1))}><ChevronLeft size={16} /></button><span>第 {pages.length} 页</span><button type="button" className="planning-icon-button" title="下一页" aria-label="下一页" disabled={nextCursor == null} onClick={() => { if (nextCursor == null) return; if (section === "budgets") setBudgetPages([...pages, nextCursor]); else setRecordPages([...pages, nextCursor]); }}><ChevronRight size={16} /></button></nav>
        </section>
        <PlanningFinanceCharts projection={current} domain={showRecords ? "records" : "budgets"} />
      </div>}
      <div className="planning-analysis-actions"><button type="button" className="planning-button" disabled={analysisBusy || analysisText === null} onClick={() => void sendAnalysis()}><MessageSquare size={15} />{analysisBusy ? "正在发送…" : "研究消费计划情况"}</button>
        {analysisText === null ? <p className="planning-muted">筛选概况过大或版本不一致，请缩小范围或刷新后再分析。</p> : null}
        {analysisFeedback !== "" ? <p role="status" className="planning-muted">{analysisFeedback}</p> : null}
      </div>
    </> : null}
  </section>;
}
