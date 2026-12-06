import { Archive, RefreshCw, RotateCcw, Save, X } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { PlanningFinanceEntity } from "../../../../../.tmp/yichen-contracts/index.js";
import { createPlanningMutationId, type PlanningReadonly, type PlanningRuntimePort } from "./api.js";
import { addPlanningDays } from "./calendar/dates.js";
import { planningErrorMessage } from "./errors.js";
import { PlanningConversionFields, PlanningCurrencyField, planningFinancePrecondition, planningManualConversion } from "./finance-fields.js";
import { PlanningCategoryField } from "./planning-category-field.js";
import type { PlanningResourceReceipt } from "./resource-operations.js";
import { usePlanningQuery } from "./use-planning-query.js";
import { PlanningResourceMutationFeedback, usePlanningResourceMutation } from "./use-resource-mutation.js";

export type PlanningFinanceEditorTarget = Readonly<{
  kind: "record" | "budget";
  entityId?: string;
  date?: string;
  amount?: string;
  currency?: string;
  direction?: "expense" | "income";
  title?: string;
  category?: string;
}>;
type FinanceDraft = Readonly<{
  title: string; notes: string; amount: string; currency: string;
  date: string; endDate: string; direction: "expense" | "income"; category: string;
  conversion: boolean; convertedCurrency: string; convertedAmount: string;
}>;
const LABELS = { record: "收支", budget: "预算" } as const;
function createFinanceDraft(date: string): FinanceDraft {
  return { title: "", notes: "", amount: "", currency: "", date, endDate: date,
    direction: "expense", category: "", conversion: false, convertedCurrency: "", convertedAmount: "" };
}
function draftFromEntity(entity: PlanningReadonly<PlanningFinanceEntity>, date: string): FinanceDraft {
  const draft = createFinanceDraft(date);
  if (entity.kind === "budget") {
    const value = entity.value.budget;
    return { ...draft, title: value.title, amount: value.limit.amount, currency: value.limit.currency,
      date: value.period_start_date, endDate: addPlanningDays(value.period_end_date, -1), category: value.category ?? "" };
  }
  const value = entity.value;
  return { ...draft, title: value.title, notes: value.notes, amount: value.money.amount, currency: value.money.currency,
    date: value.date, direction: value.direction, category: value.category ?? "", conversion: value.manual_conversion !== null,
    convertedCurrency: value.manual_conversion?.currency ?? "", convertedAmount: value.manual_conversion?.amount ?? "" };
}

export function PlanningFinanceEditor({ runtime, target, date, timeZone, onClose, onSaved,
  navigationRequested = false, onNavigationConfirmed, onNavigationCancelled,
}: Readonly<{
  runtime: PlanningRuntimePort; target: PlanningFinanceEditorTarget; date: string; timeZone: string;
  onClose: () => void; onSaved: (receipt: PlanningResourceReceipt) => void;
  navigationRequested?: boolean; onNavigationConfirmed?: () => void; onNavigationCancelled?: () => void;
}>) {
  const initialDraft = () => ({ ...createFinanceDraft(target.date ?? date), amount: target.amount ?? "",
    currency: target.currency ?? "", direction: target.direction ?? "expense", title: target.title ?? "", category: target.category ?? "" });
  const [draft, setDraft] = useState<FinanceDraft>(initialDraft);
  const [baseline, setBaseline] = useState<FinanceDraft | null>(null);
  const [original, setOriginal] = useState<PlanningReadonly<PlanningFinanceEntity> | null>(null);
  const [inputError, setInputError] = useState<unknown>(null);
  const [confirm, setConfirm] = useState<"discard" | "archive" | "navigate" | "reload" | null>(null);
  const [advancedOpen, setAdvancedOpen] = useState(target.entityId !== undefined || target.kind === "budget");
  const dialog = useRef<HTMLDialogElement>(null);
  const amountInput = useRef<HTMLInputElement>(null);
  const focusAmount = useRef(target.entityId === undefined);
  const initialized = useRef(false);
  const mutation = usePlanningResourceMutation(runtime);
  const entity = usePlanningQuery(runtime, `finance:${target.kind}:${target.entityId ?? "new"}`,
    () => runtime.financeGet({ kind: target.kind, entity_id: target.entityId ?? "" }), target.entityId !== undefined);
  const settings = usePlanningQuery(runtime, "finance:settings", () => runtime.financeSettingsGet({}), target.entityId === undefined);
  useLayoutEffect(() => {
    const node = dialog.current;
    node?.showModal();
    return () => node?.close();
  }, []);
  useEffect(() => {
    if (!focusAmount.current || baseline === null || !dialog.current?.open) return;
    focusAmount.current = false;
    amountInput.current?.focus();
  }, [baseline]);
  useEffect(() => {
    if (initialized.current) return;
    if (target.entityId !== undefined && entity.data !== null && !entity.pending && entity.error === null) {
      initialized.current = true;
      const loaded = draftFromEntity(entity.data.entity, date);
      setOriginal(entity.data.entity); setDraft(loaded); setBaseline(loaded);
    } else if (target.entityId === undefined && settings.data !== null && !settings.pending && settings.error === null) {
      initialized.current = true;
      const loaded = { ...initialDraft(), currency: target.currency ?? settings.data.settings.default_currency };
      setDraft(loaded); setBaseline(loaded);
    }
  }, [date, entity.data, entity.error, entity.pending, settings.data, settings.error, settings.pending, target]);
  const dirty = baseline !== null && JSON.stringify(baseline) !== JSON.stringify(draft);
  useEffect(() => {
    if (!navigationRequested || mutation.busy) return;
    if (dirty || mutation.uncertain) setConfirm("navigate");
    else onNavigationConfirmed?.();
  }, [dirty, mutation.busy, mutation.uncertain, navigationRequested, onNavigationConfirmed]);
  const originalValue = original?.kind === "budget" ? original.value.budget : original?.value;
  const archived = originalValue !== undefined && originalValue.archived_at_unix_ms !== null;
  const frozen = mutation.frozen || baseline === null;
  const change = <Key extends keyof FinanceDraft>(key: Key, value: FinanceDraft[Key]) => {
    setDraft((current) => ({ ...current, [key]: value })); setInputError(null); mutation.clearError();
  };
  const close = () => {
    if (mutation.busy) return;
    if (dirty || mutation.uncertain) setConfirm("discard"); else onClose();
  };
  const reload = () => {
    initialized.current = false; setBaseline(null); setInputError(null); mutation.clearError(); entity.refresh(); setConfirm(null);
  };
  const perform = async (action: "save" | "archive" | "restore") => {
    if (frozen) return;
    try {
      const mutationId = createPlanningMutationId();
      const precondition = originalValue === undefined ? null : planningFinancePrecondition(target.kind, target.entityId ?? "", originalValue.revision);
      const category = draft.category.trim() || null;
      const money = { currency: draft.currency, amount: draft.amount };
      const manual = target.kind === "record" ? planningManualConversion(draft.conversion, draft.convertedCurrency, draft.convertedAmount) : null;
      if (action !== "save" && precondition === null) return;
      const operation = action === "save" ? `${target.kind}_${precondition === null ? "create" : "update"}` : action;
      const send = () => {
        if (action === "archive") return runtime.financeArchive({ mutation_id: mutationId, kind: target.kind, precondition: precondition! });
        if (action === "restore") return runtime.financeRestore({ mutation_id: mutationId, kind: target.kind, precondition: precondition! });
        if (target.kind === "budget") {
          const fields = { mutation_id: mutationId, title: draft.title, period_start_date: draft.date,
            period_end_date: addPlanningDays(draft.endDate, 1), limit: money, category };
          return precondition === null ? runtime.financeBudgetCreate(fields) : runtime.financeBudgetUpdate({ ...fields, precondition });
        }
        const fields = { mutation_id: mutationId, date: draft.date, direction: draft.direction, title: draft.title, notes: draft.notes, category, manual_conversion: manual };
        return precondition === null
          ? runtime.financeRecordCreate({ ...fields, amount: draft.amount, currency: draft.currency, time_zone: timeZone })
          : runtime.financeRecordUpdate({ ...fields, precondition, money });
      };
      setConfirm(null);
      await mutation.execute({ mutationId, operation, label: `${LABELS[target.kind]}${action === "save" ? "保存" : action === "archive" ? "归档" : "恢复"}`,
        send, lookup: () => runtime.financeOperationGet({ mutation_id: mutationId }) }, onSaved);
    } catch (error) { setInputError(error); }
  };
  const loading = target.entityId === undefined ? settings : entity;
  return (
    <dialog ref={dialog} className="planning-editor" aria-label={`${target.entityId === undefined ? "新建" : "编辑"}${LABELS[target.kind]}`}
      onCancel={(event) => { event.preventDefault(); close(); }}>
      <form className="planning-editor-form" onSubmit={(event) => { event.preventDefault(); void perform("save"); }}>
        <header className="planning-editor-header"><h3>{target.entityId === undefined ? "新建" : "编辑"}{LABELS[target.kind]}</h3>
          <button type="button" className="planning-icon-button" title="关闭" aria-label="关闭编辑器" disabled={mutation.busy} onClick={close}><X size={18} /></button>
        </header>
        <div className="planning-editor-body">
          {loading.error !== null ? <div className="planning-error" role="alert">{planningErrorMessage(loading.error)} <button type="button" onClick={loading.refresh}>重试</button></div> : null}
          {baseline === null && loading.error === null ? <p className="planning-loading">正在读取…</p> : null}
          <fieldset className="planning-fields" disabled={frozen || archived}>
            <div className="planning-field-grid">
              <label className="planning-field">{target.kind === "budget" ? "预算额度" : "金额"}<input ref={amountInput} aria-label="金额" inputMode="decimal" required pattern="[0-9]+(\.[0-9]{1,4})?" value={draft.amount} onChange={(event) => change("amount", event.currentTarget.value)} /></label>
              <PlanningCurrencyField value={draft.currency} onChange={(value) => change("currency", value)} />
            </div>
            {target.kind === "record" ? <div className="planning-view-segment" aria-label="收支方向">{(["expense", "income"] as const).map((direction) => <button key={direction} type="button" aria-pressed={draft.direction === direction} onClick={() => change("direction", direction)}>{direction === "expense" ? "支出" : "收入"}</button>)}</div> : null}
            <div className="planning-field-grid">
              <label className="planning-field">{target.kind === "budget" ? "周期起始日期" : "日期"}<input type="date" aria-label={target.kind === "budget" ? "周期起始日期" : "日期"} required value={draft.date} onChange={(event) => change("date", event.currentTarget.value)} /></label>
              {target.kind === "budget" ? <label className="planning-field">周期结束日期<input type="date" aria-label="周期结束日期" required min={draft.date} value={draft.endDate} onChange={(event) => change("endDate", event.currentTarget.value)} /></label> : null}
            </div>
            <label className="planning-field">标题<input aria-label="标题" maxLength={1024} required={target.kind === "budget"} value={draft.title} onChange={(event) => change("title", event.currentTarget.value)} /></label>
            <PlanningCategoryField runtime={runtime} value={draft.category} onChange={(value) => change("category", value)} />
            {target.kind === "record" ? <details className="planning-advanced" open={advancedOpen} onToggle={(event) => setAdvancedOpen(event.currentTarget.open)}><summary>更多信息</summary>
              <div className="planning-fields">
                <label className="planning-field">备注<textarea aria-label="备注" rows={4} maxLength={16384} value={draft.notes} onChange={(event) => change("notes", event.currentTarget.value)} /></label>
                <PlanningConversionFields enabled={draft.conversion} currency={draft.convertedCurrency} amount={draft.convertedAmount} onEnabled={(value) => change("conversion", value)} onCurrency={(value) => change("convertedCurrency", value)} onAmount={(value) => change("convertedAmount", value)} />
              </div>
            </details> : null}
          </fieldset>
          {inputError !== null ? <p className="planning-error" role="alert">{planningErrorMessage(inputError)}</p> : null}
          <PlanningResourceMutationFeedback state={mutation} />
          {confirm !== null ? <div className="planning-confirm" role="alert"><p>{confirm === "archive" ? "归档这条记录？" : confirm === "reload" ? "放弃当前修改，读取最新记录？" : mutation.uncertain ? "操作结果尚未确认。离开后可在待确认操作中继续查询。" : "放弃未保存的修改？"}</p>
            <div className="planning-actions"><button type="button" className="planning-button" onClick={() => { const action = confirm; setConfirm(null); if (action === "archive") void perform("archive"); else if (action === "reload") reload(); else if (action === "navigate") onNavigationConfirmed?.(); else onClose(); }}>确认</button>
              <button type="button" className="planning-button" onClick={() => { if (confirm === "navigate") onNavigationCancelled?.(); setConfirm(null); }}>返回编辑</button></div>
          </div> : null}
        </div>
        <footer className="planning-editor-footer">
          {original !== null ? <button type="button" className="planning-button" disabled={mutation.frozen} onClick={() => dirty ? setConfirm("reload") : reload()}><RefreshCw size={15} />读取最新</button> : null}
          {original !== null ? <button type="button" className="planning-button" disabled={frozen} onClick={() => archived ? void perform("restore") : setConfirm("archive")}>{archived ? <RotateCcw size={15} /> : <Archive size={15} />}{archived ? "恢复" : "归档"}</button> : null}
          {!archived ? <button type="submit" className="planning-button planning-button--primary" disabled={frozen}><Save size={15} />保存</button> : null}
        </footer>
      </form>
    </dialog>
  );
}
