import { CircleDollarSign, Plus } from "lucide-react";
import { type FormEvent, useState } from "react";
import { createPlanningMutationId, type PlanningRuntimePort } from "./api.js";
import { planningErrorMessage } from "./errors.js";
import { PlanningCurrencyField } from "./finance-fields.js";
import { PlanningCategoryField } from "./planning-category-field.js";
import type { PlanningOpenTarget } from "./planning-page.js";
import { usePlanningQuery } from "./use-planning-query.js";
import {
  PlanningResourceMutationFeedback,
  usePlanningResourceMutation,
} from "./use-resource-mutation.js";

export function PlanningSidebarFinanceCapture({
  runtime,
  timeZone,
  onOpen,
}: Readonly<{
  runtime: PlanningRuntimePort;
  timeZone: string;
  onOpen: (target: PlanningOpenTarget) => void;
}>) {
  const [open, setOpen] = useState(false);
  const [amount, setAmount] = useState("");
  const [title, setTitle] = useState("");
  const [category, setCategory] = useState("");
  const [currencyOverride, setCurrencyOverride] = useState<string | null>(null);
  const [income, setIncome] = useState(false);
  const [more, setMore] = useState(false);
  const settings = usePlanningQuery(
    runtime,
    "finance:settings",
    () => runtime.financeSettingsGet({}),
    open,
  );
  const mutation = usePlanningResourceMutation(runtime);
  const currency =
    currencyOverride ?? settings.data?.settings.default_currency ?? "";
  const openDetails = () =>
    onOpen({
      finance: {
        kind: "record",
        amount,
        currency,
        direction: income ? "income" : "expense",
        title,
        category,
      },
    });
  const save = async (event: FormEvent) => {
    event.preventDefault();
    if (mutation.frozen || settings.data === null) return;
    const request = {
      mutation_id: createPlanningMutationId(),
      amount,
      currency,
      time_zone: timeZone,
      date: null,
      direction: income ? ("income" as const) : ("expense" as const),
      title: title.trim(),
      notes: "",
      category: category.trim() || null,
      manual_conversion: null,
    };
    await mutation.execute(
      {
        mutationId: request.mutation_id,
        operation: "record_create",
        label: "快速记账",
        send: () => runtime.financeRecordCreate(request),
        lookup: () =>
          runtime.financeOperationGet({ mutation_id: request.mutation_id }),
      },
      () => {
        setAmount("");
        setTitle("");
        setCategory("");
        setCurrencyOverride(null);
      },
    );
  };
  return (
    <details
      className="planning-sidebar-finance-capture"
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>
        <CircleDollarSign size={14} />
        记一笔
      </summary>
      <form onSubmit={(event) => void save(event)}>
        <div className="planning-quick-capture">
          <input
            aria-label="快速记账金额"
            inputMode="decimal"
            required
            pattern="[0-9]+(\.[0-9]{1,4})?"
            placeholder="金额"
            value={amount}
            disabled={mutation.frozen}
            onChange={(event) => setAmount(event.currentTarget.value)}
          />
          <span className="planning-quick-currency">{currency}</span>
          <button
            type="submit"
            className="planning-icon-button"
            aria-label="保存快速记账"
            title="保存快速记账"
            disabled={
              mutation.frozen || settings.data === null || amount === ""
            }
          >
            <Plus size={16} />
          </button>
        </div>
        <label className="planning-field">
          标题
          <input
            aria-label="快速记账标题"
            maxLength={1024}
            value={title}
            disabled={mutation.frozen}
            onChange={(event) => setTitle(event.currentTarget.value)}
          />
        </label>
        <PlanningCategoryField runtime={runtime} label="快速记账分类" value={category} disabled={mutation.frozen} onChange={setCategory} />
        <div className="planning-sidebar-capture-options">
          <label>
            <input
              type="checkbox"
              checked={income}
              disabled={mutation.frozen}
              onChange={(event) => setIncome(event.currentTarget.checked)}
            />
            收入
          </label>
          <button
            type="button"
            className="planning-text-button"
            disabled={mutation.frozen}
            onClick={() => setMore((value) => !value)}
          >
            币种
          </button>
          <button
            type="button"
            className="planning-text-button"
            disabled={mutation.frozen}
            onClick={openDetails}
          >
            详情
          </button>
        </div>
        {more ? (
          <PlanningCurrencyField
            value={currency}
            disabled={mutation.frozen}
            onChange={setCurrencyOverride}
          />
        ) : null}
      </form>
      {settings.error !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(settings.error)}
        </p>
      ) : null}
      <PlanningResourceMutationFeedback state={mutation} />
    </details>
  );
}
