import { AlertTriangle, type LucideIcon } from "lucide-react";
import { type ReactNode, useEffect, useRef } from "react";

import type { ConfirmationBinding } from "../../../../.tmp/yichen-contracts/index.js";
import type { ConfirmationViewModel } from "../core/confirmation-view.js";
import { effectAttributes } from "../design/effects.js";

type ConfirmationDisplayProps = Readonly<{
  model: Omit<ConfirmationViewModel, "binding">;
  busy: boolean;
  error: string | null;
  onCancel: () => void;
  onConfirm: () => void | Promise<void>;
}>;

export function ConfirmationLayer({
  model,
  busy,
  error,
  onCancel,
  onConfirm,
}: Readonly<{
  model: ConfirmationViewModel;
  busy: boolean;
  error: string | null;
  onCancel: () => void;
  onConfirm: (binding: ConfirmationBinding) => Promise<void>;
}>) {
  return (
    <ConfirmationDialog
      model={model}
      binding={model.binding}
      busy={busy}
      error={error}
      onCancel={onCancel}
      onConfirm={() => onConfirm(model.binding)}
    />
  );
}

/** Local UI decisions carry no native approval plan or authorization binding. */
export function LocalConfirmationLayer(props: ConfirmationDisplayProps) {
  return <ConfirmationDialog {...props} />;
}

export function LocalConfirmationForm({ title, icon: Icon, children, busy, disabled, error, onCancel, onConfirm, confirmLabel = "确认" }: Readonly<{
  title: string; icon: LucideIcon; children: ReactNode; busy: boolean; disabled: boolean; error: string | null;
  onCancel: () => void; onConfirm: () => void; confirmLabel?: string;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const element = dialog.current;
    if (element && !element.open) element.showModal();
    return () => { if (element?.open) element.close(); };
  }, []);
  return <dialog ref={dialog} className="confirmation-layer" aria-label={title}
    onCancel={(event) => { event.preventDefault(); if (!busy) onCancel(); }} {...effectAttributes("fade_in")}>
    <form onSubmit={(event) => { event.preventDefault(); if (!busy && !disabled) onConfirm(); }}>
      <header className="confirmation-header" data-form-heading="true"><Icon size={19} aria-hidden="true" /><h2>{title}</h2></header>
      <div className="confirmation-form-body">
        {children}
        {error === null ? null : <p className="confirmation-error" role="alert">{error}</p>}
      </div>
      <footer className="confirmation-actions">
        <button type="button" disabled={busy} onClick={onCancel} {...effectAttributes("press_feedback")}>取消</button>
        <button type="submit" data-confirm="true" disabled={busy || disabled} aria-busy={busy} {...effectAttributes("press_feedback")}>
          {busy ? "提交中" : confirmLabel}
        </button>
      </footer>
    </form>
  </dialog>;
}

function ConfirmationDialog({
  model,
  binding,
  busy,
  error,
  onCancel,
  onConfirm,
}: ConfirmationDisplayProps & Readonly<{ binding?: ConfirmationBinding }>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const cancelButton = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (!element.open) element.showModal();
    cancelButton.current?.focus();
    return () => {
      if (element.open) element.close();
    };
  }, []);

  return (
    <dialog
      ref={dialog}
      className="confirmation-layer"
      data-risk={model.risk}
      data-plan-id={binding?.plan_id}
      data-plan-version={binding?.plan_version}
      data-target-type={binding?.target_type}
      data-target-id={binding?.target_id}
      data-expected-revision={
        binding === undefined
          ? undefined
          : (binding.expected_revision ?? "none")
      }
      {...effectAttributes("fade_in")}
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onCancel();
      }}
    >
      <header className="confirmation-header">
        <AlertTriangle size={20} aria-hidden="true" />
        <h2>{model.title}</h2>
      </header>
      <p>{model.summary}</p>
      {model.details.length === 0 ? null : (
        <ul>
          {model.details.map((detail) => (
            <li key={detail}>{detail}</li>
          ))}
        </ul>
      )}
      {error === null ? null : (
        <p className="confirmation-error" role="alert">
          {error}
        </p>
      )}
      <footer className="confirmation-actions">
        <button
          ref={cancelButton}
          type="button"
          disabled={busy}
          onClick={onCancel}
          {...effectAttributes("press_feedback")}
        >
          {model.cancelLabel}
        </button>
        <button
          type="button"
          data-confirm="true"
          disabled={busy}
          onClick={() => void onConfirm()}
          {...effectAttributes("press_feedback")}
        >
          {model.confirmLabel}
        </button>
      </footer>
    </dialog>
  );
}
