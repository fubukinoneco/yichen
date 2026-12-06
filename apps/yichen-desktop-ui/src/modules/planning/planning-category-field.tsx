import { useId } from "react";
import type { PlanningRuntimePort } from "./api.js";
import { usePlanningQuery } from "./use-planning-query.js";

export function PlanningCategoryField({
  runtime,
  value,
  onChange,
  label = "分类",
  disabled = false,
}: Readonly<{
  runtime: PlanningRuntimePort;
  value: string;
  onChange: (value: string) => void;
  label?: string;
  disabled?: boolean;
}>) {
  const listId = useId();
  const categories = usePlanningQuery(
    runtime,
    "finance:category-options",
    () => runtime.financeCategories({ search: null, limit: 100 }),
  );
  return (
    <label className="planning-field">
      {label}
      <input
        aria-label={label}
        list={listId}
        value={value}
        maxLength={128}
        autoComplete="off"
        disabled={disabled}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
      <datalist id={listId}>
        {categories.data?.categories.map((category) => (
          <option key={category} value={category} />
        ))}
      </datalist>
    </label>
  );
}
