import { BarChart3, ChartLine, ChartPie } from "lucide-react";
import { lazy, Suspense, useMemo, useState } from "react";
import type { PlanningFinanceProjectionResult } from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly } from "./api.js";
import { planningFinanceChartData, type PlanningFinanceChartKind } from "./finance-projection-model.js";

const FinanceChart = lazy(() => import("./planning-finance-chart.js"));
export function PlanningFinanceCharts({ projection, domain }: Readonly<{
  projection: PlanningReadonly<PlanningFinanceProjectionResult>; domain: "records" | "budgets";
}>) {
  const [kind, setKind] = useState<PlanningFinanceChartKind>("pie");
  const [selectedCurrency, setCurrency] = useState("");
  const currencies = (domain === "records" ? projection.totals : projection.budget_totals).map((value) => value.currency);
  const currency = currencies.includes(selectedCurrency) ? selectedCurrency : currencies[0] ?? "";
  const data = useMemo(() => planningFinanceChartData(projection, domain, kind, currency), [projection, domain, kind, currency]);
  const hasGeometry = data.series.some((series) => series.amounts.some((amount) => /[1-9]/.test(amount)));
  const title = domain === "records" ? "消费与收入" : "预算额度";
  return <section className="planning-finance-chart-region" aria-label={`${title}图表`}>
    <header className="planning-section-header"><h3>{title}</h3>
      <div className="planning-chart-controls"><select aria-label={`${title}图表币种`} value={currency} disabled={currencies.length === 0} onChange={(event) => setCurrency(event.currentTarget.value)}>
        {currencies.map((value) => <option key={value} value={value}>{value}</option>)}
      </select><fieldset className="planning-view-segment" aria-label={`${title}图表类型`}>
        {([ ["pie", "饼图", ChartPie], ["bar", "柱状图", BarChart3], ["line", "折线图", ChartLine] ] as const).map(([value, label, Icon]) => <button key={value} type="button" title={label} aria-label={label} aria-pressed={kind === value} onClick={() => setKind(value)}><Icon size={16} /></button>)}
      </fieldset></div>
    </header>
    {currency === "" || data.labels.length === 0 || !hasGeometry ? <p className="planning-muted">当前筛选暂无图表数据</p> : <Suspense fallback={<p className="planning-loading">正在读取图表…</p>}><FinanceChart kind={kind} currency={currency} data={data} title={title} /></Suspense>}
    {domain === "budgets" ? <p className="planning-chart-basis">额度按预算分组，周期可能重叠，不代表可用余额。</p> : null}
    {kind === "pie" && data.labels.length > 0 ? <ul className="planning-chart-legend">{data.labels.slice(0, 12).map((label, index) => <li key={`${label}:${index}`}><span style={{ backgroundColor: ["#287f79", "#b86843", "#467fb2", "#9962a2", "#94913e", "#b44f6c", "#648267", "#757780"][index % 8] }} /><span>{label}</span><b>{data.series[0]?.amounts[index]}</b></li>)}{data.labels.length > 12 ? <li className="planning-muted">另有 {data.labels.length - 12} 个分组</li> : null}</ul> : null}
  </section>;
}
