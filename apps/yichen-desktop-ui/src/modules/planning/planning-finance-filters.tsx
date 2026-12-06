import { useId } from "react";
import type { PlanningArchiveFilter } from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningRuntimePort } from "./api.js";
import type { PlanningFinanceRangeDraft, PlanningFinanceRangeMode } from "./finance-projection-model.js";
import { PLANNING_CURRENCIES } from "./finance-fields.js";
import { PlanningCategoryField } from "./planning-category-field.js";

export type PlanningFinanceFilterDraft = Readonly<{
  archive: PlanningArchiveFilter; direction: "" | "expense" | "income";
  currency: string; category: string; search: string; minAmount: string; maxAmount: string;
}>;
export const EMPTY_FINANCE_FILTER: PlanningFinanceFilterDraft = { archive: "active", direction: "", currency: "", category: "", search: "", minAmount: "", maxAmount: "" };
export function PlanningFinanceFilters({ runtime, range, filter, onRange, onFilter }: Readonly<{
  runtime: PlanningRuntimePort; range: PlanningFinanceRangeDraft; filter: PlanningFinanceFilterDraft;
  onRange: (range: PlanningFinanceRangeDraft) => void; onFilter: (filter: PlanningFinanceFilterDraft) => void;
}>) {
  const currencyList = useId();
  const set = <Key extends keyof PlanningFinanceFilterDraft>(key: Key, value: PlanningFinanceFilterDraft[Key]) => onFilter({ ...filter, [key]: value });
  const setRange = <Key extends keyof PlanningFinanceRangeDraft>(key: Key, value: PlanningFinanceRangeDraft[Key]) => onRange({ ...range, [key]: value });
  return <div className="planning-finance-filters">
    <div className="planning-filter-bar planning-finance-range-bar">
      <label>日期范围<select aria-label="财务日期范围" value={range.mode} onChange={(event) => setRange("mode", event.currentTarget.value as PlanningFinanceRangeMode)}>
        <option value="month">本月</option><option value="months">多月</option><option value="year">年</option><option value="custom">自定义</option>
      </select></label>
      {range.mode === "months" ? <><label>开始月份<input type="month" aria-label="开始月份" value={range.startMonth} onChange={(event) => setRange("startMonth", event.currentTarget.value)} /></label><label>结束月份<input type="month" aria-label="结束月份" min={range.startMonth} value={range.endMonth} onChange={(event) => setRange("endMonth", event.currentTarget.value)} /></label></> : null}
      {range.mode === "year" ? <label>年份<input type="number" aria-label="年份" min="1000" max="9998" step="1" value={range.year} onChange={(event) => setRange("year", event.currentTarget.value)} /></label> : null}
      {range.mode === "custom" ? <><label>开始日期<input type="date" aria-label="财务开始日期" value={range.startDate} onChange={(event) => setRange("startDate", event.currentTarget.value)} /></label><label>结束日期<input type="date" aria-label="财务结束日期" min={range.startDate} value={range.endDate} onChange={(event) => setRange("endDate", event.currentTarget.value)} /></label></> : null}
      <label>记录范围<select aria-label="财务归档范围" value={filter.archive} onChange={(event) => set("archive", event.currentTarget.value as PlanningArchiveFilter)}><option value="active">当前记录</option><option value="archived">已归档</option><option value="all">全部</option></select></label>
      <label>方向<select aria-label="收支方向筛选" value={filter.direction} onChange={(event) => set("direction", event.currentTarget.value as PlanningFinanceFilterDraft["direction"])}><option value="">收入与支出</option><option value="expense">支出</option><option value="income">收入</option></select></label>
    </div>
    <div className="planning-filter-bar planning-finance-detail-filters">
      <PlanningCategoryField runtime={runtime} value={filter.category} label="分类筛选" onChange={(value) => set("category", value)} />
      <label>搜索<input type="search" aria-label="搜索财务" maxLength={256} value={filter.search} onChange={(event) => set("search", event.currentTarget.value)} /></label>
      <label>有效币种<input aria-label="有效币种筛选" list={currencyList} maxLength={3} value={filter.currency} placeholder="全部" onChange={(event) => set("currency", event.currentTarget.value.toUpperCase())} /><datalist id={currencyList}>{PLANNING_CURRENCIES.map((value) => <option key={value} value={value} />)}</datalist></label>
      <label>最低金额<input aria-label="最低金额" inputMode="decimal" value={filter.minAmount} onChange={(event) => set("minAmount", event.currentTarget.value)} /></label>
      <label>最高金额<input aria-label="最高金额" inputMode="decimal" value={filter.maxAmount} onChange={(event) => set("maxAmount", event.currentTarget.value)} /></label>
    </div>
  </div>;
}
