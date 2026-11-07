import { Save } from "lucide-react";
import { type FormEvent, useEffect, useState } from "react";
import { createPlanningMutationId, type PlanningRuntimePort } from "./api.js";
import type { PlanningCalendarView } from "./calendar/dates.js";
import { planningErrorMessage } from "./errors.js";
import { PlanningCurrencyField } from "./finance-fields.js";
import { usePlanningQuery } from "./use-planning-query.js";
import {
  PlanningResourceMutationFeedback,
  usePlanningResourceMutation,
} from "./use-resource-mutation.js";
import type { PlanningViewPreferences } from "./view-preferences.js";

export function PlanningSettings({
  runtime,
  preferences,
  onPreferencesChange,
}: Readonly<{
  runtime: PlanningRuntimePort;
  preferences: PlanningViewPreferences;
  onPreferencesChange: (preferences: PlanningViewPreferences) => void;
}>) {
  const query = usePlanningQuery(runtime, "finance:settings", () =>
    runtime.financeSettingsGet({}),
  );
  const [currency, setCurrency] = useState("");
  const [revision, setRevision] = useState<number | null>(null);
  const mutation = usePlanningResourceMutation(runtime);
  useEffect(() => {
    if (revision === null && query.data !== null && !query.pending) {
      setCurrency(query.data.settings.default_currency);
      setRevision(query.data.settings.revision);
    }
  }, [query.data, query.pending, revision]);
  const save = async (event: FormEvent) => {
    event.preventDefault();
    if (revision === null || mutation.frozen) return;
    const request = {
      mutation_id: createPlanningMutationId(),
      expected_revision: revision,
      default_currency: currency,
    };
    await mutation.execute(
      {
        mutationId: request.mutation_id,
        operation: "settings_update",
        label: "修改默认币种",
        send: () => runtime.financeSettingsUpdate(request),
        lookup: () =>
          runtime.financeOperationGet({ mutation_id: request.mutation_id }),
      },
      () => {
        setRevision(null);
        query.refresh();
      },
    );
  };
  return (
    <section className="planning-settings" aria-label="计划设置" data-settings-dirty={revision !== null && currency !== query.data?.settings.default_currency}>
      <header className="planning-settings-heading"><h2>计划设置</h2></header>
      <section className="planning-settings-section">
        <h3>日历</h3>
        <label className="planning-field">
          常用视图
          <select
            value={preferences.view}
            onChange={(event) =>
              onPreferencesChange({
                ...preferences,
                view: event.currentTarget.value as PlanningCalendarView,
              })
            }
          >
            <option value="day">日</option>
            <option value="week">周</option>
            <option value="month">月</option>
          </select>
        </label>
        <label className="planning-check-field">
          <input
            type="checkbox"
            checked={preferences.showCompleted}
            onChange={(event) =>
              onPreferencesChange({
                ...preferences,
                showCompleted: event.currentTarget.checked,
              })
            }
          />
          显示已完成
        </label>
        <label className="planning-check-field">
          <input
            type="checkbox"
            checked={preferences.showUnscheduled}
            onChange={(event) =>
              onPreferencesChange({
                ...preferences,
                showUnscheduled: event.currentTarget.checked,
              })
            }
          />
          显示无日期任务
        </label>
      </section>
      <section className="planning-settings-section">
        <h3>记账</h3>
        {query.pending ? <p className="planning-settings-status" role="status">正在读取记账设置，已填写内容保留。</p> : null}
        <form onSubmit={(event) => void save(event)}>
          <PlanningCurrencyField
            label="默认币种"
            value={currency}
            disabled={revision === null || mutation.frozen}
            onChange={setCurrency}
          />
          <button
            type="submit"
            className="planning-button"
            disabled={
              revision === null ||
              mutation.frozen ||
              currency === query.data?.settings.default_currency
            }
          >
            <Save size={15} />
            保存
          </button>
        </form>
        {revision !== null ? <p className="planning-settings-status" role="status">{currency !== query.data?.settings.default_currency ? "默认币种尚未保存" : "默认币种已保存"}</p> : null}
        {query.error !== null ? (
          <p className="planning-error" role="alert">
            {planningErrorMessage(query.error)}{" "}
            <button
              type="button"
              className="planning-text-button"
              onClick={query.refresh}
            >
              重试
            </button>
          </p>
        ) : null}
        <PlanningResourceMutationFeedback state={mutation} />
      </section>
    </section>
  );
}
