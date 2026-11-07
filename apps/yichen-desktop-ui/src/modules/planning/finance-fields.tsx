import { useId } from "react";
import type {
  PlanningMoney,
  RevisionedWritePrecondition,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly } from "./api.js";
import { planningInputError } from "./errors.js";

export const PLANNING_CURRENCIES = [
  "CNY",
  "USD",
  "HKD",
  "EUR",
  "JPY",
  "GBP",
  "TWD",
  "KRW",
  "AUD",
  "CAD",
  "SGD",
  "BHD",
  "KWD",
] as const;
export function PlanningCurrencyField({
  value,
  onChange,
  label = "币种",
  disabled = false,
}: Readonly<{
  value: string;
  onChange: (value: string) => void;
  label?: string;
  disabled?: boolean;
}>) {
  const list = useId();
  return (
    <label className="planning-field">
      {label}
      <input
        aria-label={label}
        list={list}
        value={value}
        required
        maxLength={3}
        autoComplete="off"
        disabled={disabled}
        onChange={(event) => onChange(event.currentTarget.value.toUpperCase())}
      />
      <datalist id={list}>
        {PLANNING_CURRENCIES.map((currency) => (
          <option key={currency} value={currency} />
        ))}
      </datalist>
    </label>
  );
}
export function planningMoneyLabel(
  money: PlanningReadonly<PlanningMoney>,
): string {
  return `${money.currency} ${money.amount}`;
}
export function planningFinancePrecondition(
  kind: "record" | "budget",
  id: string,
  revision: number,
): RevisionedWritePrecondition {
  return {
    target_type: `planning.finance.${kind}`,
    target_id: id,
    expected_revision: revision,
  };
}
export function planningManualConversion(
  enabled: boolean,
  currency: string,
  amount: string,
): PlanningMoney | null {
  if (!enabled) return null;
  if (
    !/^[A-Z]{3}$/.test(currency) ||
    !/^\d+(?:\.\d{1,4})?$/.test(amount) ||
    !/[1-9]/.test(amount)
  )
    throw planningInputError("planning.finance_conversion_invalid");
  return { currency, amount };
}
export function PlanningConversionFields({
  enabled,
  currency,
  amount,
  onEnabled,
  onCurrency,
  onAmount,
  disabled = false,
}: Readonly<{
  enabled: boolean;
  currency: string;
  amount: string;
  onEnabled: (value: boolean) => void;
  onCurrency: (value: string) => void;
  onAmount: (value: string) => void;
  disabled?: boolean;
}>) {
  return (
    <fieldset
      className="planning-fields planning-conversion"
      disabled={disabled}
    >
      <label className="planning-check-field">
        <input
          type="checkbox"
          checked={enabled}
          onChange={(event) => onEnabled(event.currentTarget.checked)}
        />
        手动换算
      </label>
      {enabled ? (
        <div className="planning-field-grid">
          <PlanningCurrencyField
            label="换算后币种"
            value={currency}
            onChange={onCurrency}
          />
          <label className="planning-field">
            换算后金额
            <input
              aria-label="换算后金额"
              inputMode="decimal"
              required
              pattern="[0-9]+(\.[0-9]{1,4})?"
              value={amount}
              onChange={(event) => onAmount(event.currentTarget.value)}
            />
          </label>
        </div>
      ) : null}
    </fieldset>
  );
}
