import { ArrowDownLeft, ArrowUpRight, Wallet } from "lucide-react";
import type { PlanningRuntimePort } from "./api.js";
import { addPlanningDays, navigatePlanningDate } from "./calendar/dates.js";
import { planningErrorMessage } from "./errors.js";
import { PLANNING_FINANCE_UNFILTERED } from "./finance-projection-model.js";
import type { PlanningOpenTarget } from "./planning-page.js";
import { PlanningSidebarFinanceCapture } from "./planning-sidebar-extras.js";
import { usePlanningQuery } from "./use-planning-query.js";

function amountUnits(amount: string): bigint {
  if (!/^\d+(?:\.\d{1,4})?$/.test(amount)) return 0n;
  const [integer, fraction = ""] = amount.split(".");
  return BigInt(integer ?? "0") * 10_000n + BigInt(fraction.padEnd(4, "0"));
}

export function planningAmountRatio(value: string, limit: string): number {
  const numerator = amountUnits(value);
  const denominator = amountUnits(limit);
  if (denominator === 0n) return numerator > 0n ? 100 : 0;
  const ratio = (numerator * 10_000n) / denominator;
  return Number(ratio > 10_000n ? 10_000n : ratio) / 100;
}

export function PlanningSidebarFinance({
  runtime,
  today,
  timeZone,
  refreshIndex,
  onOpen,
}: Readonly<{
  runtime: PlanningRuntimePort;
  today: string;
  timeZone: string;
  refreshIndex: number;
  onOpen: (target: PlanningOpenTarget) => void;
}>) {
  const month = `${today.slice(0, 7)}-01`;
  const stats = usePlanningQuery(
    runtime,
    `sidebar:finance:${month}:${refreshIndex}`,
    () =>
      runtime.financeStatistics({
        ...PLANNING_FINANCE_UNFILTERED,
        range: {
          start_date: month,
          end_date: navigatePlanningDate(month, "month", 1),
          time_zone: timeZone,
        },
        category: null,
      }),
  );
  const budgets = usePlanningQuery(
    runtime,
    `sidebar:budgets:${today}:${refreshIndex}`,
    () =>
      runtime.financeBudgetsList({
        ...PLANNING_FINANCE_UNFILTERED,
        range: {
          start_date: today,
          end_date: addPlanningDays(today, 1),
          time_zone: timeZone,
        },
        page: { cursor: null, limit: 6 },
        archive: "active",
      }),
  );
  return (
    <section className="planning-sidebar-section" aria-label="预算">
      <header className="planning-sidebar-section-heading">
        <h3>
          <Wallet size={15} aria-hidden="true" />
          预算
        </h3>
        <button
          type="button"
          className="planning-icon-button"
          title="打开收支与预算"
          aria-label="打开收支与预算"
          onClick={() => onOpen({ view: "finance", financeSection: "budgets" })}
        >
          <ArrowUpRight size={15} />
        </button>
      </header>
      <div className="planning-sidebar-money-heading">
        {today.slice(0, 7)} 收支
      </div>
      {stats.data?.totals.map((total) => {
        const maximum =
          amountUnits(total.income) >= amountUnits(total.expense)
            ? total.income
            : total.expense;
        return (
          <button
            type="button"
            key={total.currency}
            className="planning-sidebar-tile planning-sidebar-money"
            onClick={() =>
              onOpen({ view: "finance", financeSection: "records" })
            }
          >
            <span className="planning-sidebar-tile-heading">
              <strong>{total.currency}</strong>
              <small>净收支 {total.net}</small>
            </span>
            <span className="planning-sidebar-money-row is-income">
              <span>
                <ArrowDownLeft size={12} />
                收入
              </span>
              <b>{total.income}</b>
            </span>
            <span
              className="planning-sidebar-money-bar is-income"
              aria-hidden="true"
            >
              <i
                style={{
                  width: `${planningAmountRatio(total.income, maximum)}%`,
                }}
              />
            </span>
            <span className="planning-sidebar-money-row is-expense">
              <span>
                <ArrowUpRight size={12} />
                支出
              </span>
              <b>{total.expense}</b>
            </span>
            <span
              className="planning-sidebar-money-bar is-expense"
              aria-hidden="true"
            >
              <i
                style={{
                  width: `${planningAmountRatio(total.expense, maximum)}%`,
                }}
              />
            </span>
          </button>
        );
      })}
      {stats.data !== null && stats.data.totals.length === 0 ? (
        <p className="planning-muted">本月暂无收支</p>
      ) : null}
      {budgets.data?.budgets.map(({ budget, expense, remaining, exceeded }) => (
        <button
          type="button"
          key={budget.budget_id}
          className={`planning-sidebar-tile planning-sidebar-budget${exceeded ? " is-exceeded" : ""}`}
          onClick={() =>
            onOpen({ finance: { kind: "budget", entityId: budget.budget_id } })
          }
        >
          <span className="planning-sidebar-tile-heading">
            <strong>{budget.title}</strong>
            <small>{budget.category ?? "全部分类"}</small>
          </span>
          <span className="planning-sidebar-budget-period">
            {budget.period_start_date} 至{" "}
            {addPlanningDays(budget.period_end_date, -1)}
          </span>
          <span
            className="planning-sidebar-progress"
            role="progressbar"
            aria-label={`${budget.title} 已用预算`}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={planningAmountRatio(expense, budget.limit.amount)}
          >
            <i
              style={{
                width: `${planningAmountRatio(expense, budget.limit.amount)}%`,
              }}
            />
          </span>
          <span className="planning-sidebar-money-row">
            <span>已用 {expense}</span>
            <b>
              {budget.limit.currency}{" "}
              {exceeded
                ? `超出 ${remaining.replace(/^-/, "")}`
                : `剩余 ${remaining}`}
            </b>
          </span>
        </button>
      ))}
      {budgets.data !== null && budgets.data.budgets.length === 0 ? (
        <p className="planning-muted">暂无进行中的预算</p>
      ) : null}
      {budgets.data?.next_cursor != null ? (
        <button
          type="button"
          className="planning-text-button"
          onClick={() => onOpen({ view: "finance", financeSection: "budgets" })}
        >
          查看全部预算
        </button>
      ) : null}
      {(stats.pending && stats.data === null) ||
      (budgets.pending && budgets.data === null) ? (
        <p className="planning-muted" role="status">
          正在读取收支与预算
        </p>
      ) : null}
      {stats.error !== null || budgets.error !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(stats.error ?? budgets.error)}
        </p>
      ) : null}
      <PlanningSidebarFinanceCapture
        runtime={runtime}
        timeZone={timeZone}
        onOpen={onOpen}
      />
    </section>
  );
}
