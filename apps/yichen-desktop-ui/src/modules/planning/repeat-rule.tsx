import { Plus, X } from "lucide-react";
import { useState } from "react";
import type {
  PlanningRecurrenceRule,
  PlanningRepeatFrequency,
  PlanningWeekday,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly } from "./api.js";
import { addPlanningDays } from "./calendar/dates.js";
import { planningInputError } from "./errors.js";

export type PlanningRepeatDraft = Readonly<{
  mode: "interval" | "fixed_dates";
  frequency: PlanningRepeatFrequency;
  interval: string;
  weekdays: ReadonlyArray<PlanningWeekday>;
  monthDays: ReadonlyArray<number>;
  untilDate: string;
  count: string;
  dates: ReadonlyArray<string>;
}>;
export const PLANNING_WEEKDAYS: ReadonlyArray<
  readonly [PlanningWeekday, string]
> = [
  ["mon", "一"],
  ["tue", "二"],
  ["wed", "三"],
  ["thu", "四"],
  ["fri", "五"],
  ["sat", "六"],
  ["sun", "日"],
];
const MONTH_DAYS = Array.from({ length: 31 }, (_, index) => index + 1);

export function planningRecurrenceWarningLabel(warning: string): string {
  if (warning.includes("nonexistent") || warning.includes("gap"))
    return "跳过不存在的当地时间";
  if (warning.includes("ambiguous")) return "重叠时间采用较早一次";
  if (warning.includes("month") || warning.includes("date"))
    return "跳过不存在的日期";
  return warning;
}

export function createPlanningRepeatDraft(date: string): PlanningRepeatDraft {
  addPlanningDays(date, 0);
  const weekday = new Date(`${date}T12:00:00Z`).getUTCDay();
  return {
    mode: "interval",
    frequency: "weekly",
    interval: "1",
    weekdays: [PLANNING_WEEKDAYS[(weekday + 6) % 7]?.[0] ?? "mon"],
    monthDays: [Number(date.slice(8, 10))],
    untilDate: "",
    count: "",
    dates: [date],
  };
}
export function planningRepeatDraftFromRule(
  rule: PlanningReadonly<PlanningRecurrenceRule>,
  date: string,
): PlanningRepeatDraft {
  const base = createPlanningRepeatDraft(date);
  if (rule.kind === "fixed_dates")
    return { ...base, mode: "fixed_dates", dates: rule.dates };
  return {
    ...base,
    frequency: rule.frequency,
    interval: String(rule.interval),
    weekdays: rule.weekdays,
    monthDays: rule.month_days.length > 0 ? rule.month_days : base.monthDays,
    untilDate: rule.until_date ?? "",
    count: rule.count === null ? "" : String(rule.count),
  };
}
export function planningRuleFromRepeatDraft(
  draft: PlanningRepeatDraft,
): PlanningRecurrenceRule {
  if (draft.mode === "fixed_dates") {
    if (draft.dates.length === 0)
      throw planningInputError("planning.recurrence_dates_required");
    return { kind: "fixed_dates", dates: [...new Set(draft.dates)].sort() };
  }
  const interval = Number(draft.interval);
  const count = draft.count === "" ? null : Number(draft.count);
  if (
    !Number.isSafeInteger(interval) ||
    interval < 1 ||
    interval > 65535 ||
    (count !== null &&
      (!Number.isSafeInteger(count) || count < 1 || count > 4294967295))
  )
    throw planningInputError("planning.request_invalid");
  if (
    (draft.frequency === "monthly" && draft.monthDays.length === 0) ||
    (draft.frequency === "weekly" && draft.weekdays.length === 0)
  )
    throw planningInputError("planning.recurrence_dates_required");
  return {
    kind: "interval",
    frequency: draft.frequency,
    interval,
    weekdays: draft.frequency === "weekly" ? [...draft.weekdays] : [],
    month_days: draft.frequency === "monthly" ? [...draft.monthDays] : [],
    count,
    until_date: draft.untilDate === "" ? null : draft.untilDate,
  };
}

export function PlanningRepeatRuleFields({
  value,
  onChange,
  disabled = false,
}: Readonly<{
  value: PlanningRepeatDraft;
  onChange: (draft: PlanningRepeatDraft) => void;
  disabled?: boolean;
}>) {
  const [dateToAdd, setDateToAdd] = useState("");
  const [monthDay, setMonthDay] = useState("1");
  const change = <Key extends keyof PlanningRepeatDraft>(
    key: Key,
    next: PlanningRepeatDraft[Key],
  ) => onChange({ ...value, [key]: next });
  return (
    <fieldset
      className="planning-fields planning-repeat-rule"
      disabled={disabled}
    >
      <div className="planning-field-grid">
        <label className="planning-field">
          重复方式
          <select
            value={value.mode}
            onChange={(event) =>
              change(
                "mode",
                event.currentTarget.value as PlanningRepeatDraft["mode"],
              )
            }
          >
            <option value="interval">按间隔重复</option>
            <option value="fixed_dates">指定日期</option>
          </select>
        </label>
        {value.mode === "interval" ? (
          <>
            <label className="planning-field">
              单位
              <select
                value={value.frequency}
                onChange={(event) =>
                  change(
                    "frequency",
                    event.currentTarget.value as PlanningRepeatFrequency,
                  )
                }
              >
                <option value="daily">天</option>
                <option value="weekly">周</option>
                <option value="monthly">月</option>
                <option value="yearly">年</option>
                <option value="hourly">小时</option>
                <option value="minutely">分钟</option>
              </select>
            </label>
            <label className="planning-field">
              间隔
              <input
                type="number"
                min={1}
                max={65535}
                step={1}
                value={value.interval}
                onChange={(event) =>
                  change("interval", event.currentTarget.value)
                }
              />
            </label>
          </>
        ) : null}
      </div>
      {value.mode === "interval" && value.frequency === "weekly" ? (
        <fieldset className="planning-weekday-fields">
          <legend>每周</legend>
          {PLANNING_WEEKDAYS.map(([day, label]) => (
            <label key={day}>
              <input
                type="checkbox"
                checked={value.weekdays.includes(day)}
                onChange={(event) =>
                  change(
                    "weekdays",
                    event.currentTarget.checked
                      ? [...value.weekdays, day]
                      : value.weekdays.filter((current) => current !== day),
                  )
                }
              />
              {label}
            </label>
          ))}
        </fieldset>
      ) : null}
      {value.mode === "interval" && value.frequency === "monthly" ? (
        <div className="planning-repeat-date-list">
          <label className="planning-field">
            每月日期
            <select
              value={monthDay}
              onChange={(event) => setMonthDay(event.currentTarget.value)}
            >
              {MONTH_DAYS.map((day) => (
                <option key={day} value={day}>
                  {day} 日
                </option>
              ))}
              <option value="-1">最后一天</option>
            </select>
          </label>
          <button
            type="button"
            className="planning-icon-button"
            aria-label="添加每月日期"
            title="添加每月日期"
            disabled={value.monthDays.includes(Number(monthDay))}
            onClick={() =>
              change("monthDays", [...value.monthDays, Number(monthDay)])
            }
          >
            <Plus size={15} />
          </button>
          <ul>
            {value.monthDays.map((day) => (
              <li key={day}>
                <span>{day === -1 ? "最后一天" : `${day} 日`}</span>
                <button
                  type="button"
                  className="planning-icon-button"
                  title="移除"
                  aria-label={`移除每月${day === -1 ? "最后一天" : `${day}日`}`}
                  onClick={() =>
                    change(
                      "monthDays",
                      value.monthDays.filter((current) => current !== day),
                    )
                  }
                >
                  <X size={13} />
                </button>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {value.mode === "fixed_dates" ? (
        <div className="planning-repeat-date-list">
          <label className="planning-field">
            日期
            <input
              type="date"
              value={dateToAdd}
              onChange={(event) => setDateToAdd(event.currentTarget.value)}
            />
          </label>
          <button
            type="button"
            className="planning-icon-button"
            aria-label="添加重复日期"
            title="添加重复日期"
            disabled={dateToAdd === "" || value.dates.includes(dateToAdd)}
            onClick={() => {
              change("dates", [...value.dates, dateToAdd].sort());
              setDateToAdd("");
            }}
          >
            <Plus size={15} />
          </button>
          <ul>
            {value.dates.map((date) => (
              <li key={date}>
                <span>{date}</span>
                <button
                  type="button"
                  className="planning-icon-button"
                  title="移除"
                  aria-label={`移除${date}`}
                  onClick={() =>
                    change(
                      "dates",
                      value.dates.filter((current) => current !== date),
                    )
                  }
                >
                  <X size={13} />
                </button>
              </li>
            ))}
          </ul>
        </div>
      ) : (
        <div className="planning-field-grid">
          <label className="planning-field">
            结束日期
            <input
              type="date"
              value={value.untilDate}
              onChange={(event) =>
                change("untilDate", event.currentTarget.value)
              }
            />
          </label>
          <label className="planning-field">
            最多次数
            <input
              type="number"
              min={1}
              max={4294967295}
              step={1}
              value={value.count}
              onChange={(event) => change("count", event.currentTarget.value)}
            />
          </label>
        </div>
      )}
    </fieldset>
  );
}
