import type { ReactNode } from "react";
import { useEffect, useId } from "react";

import { effectAttributes } from "../design/effects.js";

export type InstanceManagementAction = Readonly<{
  label: string;
  icon: ReactNode;
  disabled?: boolean;
  tone?: "default" | "danger";
  run: () => void;
}>;

export type InstanceManagementRow = Readonly<{
  instanceId: string;
  label: string;
  detail: string;
  icon: ReactNode;
  disabled?: boolean;
  open: () => void;
  actions: ReadonlyArray<InstanceManagementAction>;
}>;

export type InstanceManagementLayoutMode = "locked" | "editing";

export const INSTANCE_EDIT_REQUIRES_LAYOUT_MESSAGE =
  "请先进入桌面布局编辑模式，再编辑实例名称或视窗样式。";

export function requestInstanceEdit(
  layoutMode: InstanceManagementLayoutMode,
  onEdit: () => void,
  onUnavailable: () => void,
): boolean {
  if (layoutMode !== "editing") {
    onUnavailable();
    return false;
  }
  onEdit();
  return true;
}

export function InstanceManagementMenu({
  x,
  y,
  label,
  createLabel,
  createIcon,
  createDisabled = false,
  createDisabledReason = null,
  rows,
  emptyLabel,
  loading = false,
  failedLabel = null,
  onCreate,
  onClose,
}: Readonly<{
  x: number;
  y: number;
  label: string;
  createLabel: string;
  createIcon: ReactNode;
  createDisabled?: boolean;
  createDisabledReason?: string | null;
  rows: ReadonlyArray<InstanceManagementRow>;
  emptyLabel: string;
  loading?: boolean;
  failedLabel?: string | null;
  onCreate: () => void;
  onClose: () => void;
}>) {
  const createDisabledReasonId = useId();
  useEffect(() => {
    const close = () => onClose();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("blur", close);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [onClose]);

  return (
    <div
      className="instance-management-menu"
      role="dialog"
      aria-modal="false"
      aria-label={label}
      style={{ left: x, top: y }}
      onPointerDown={(event) => event.stopPropagation()}
      onContextMenu={(event) => event.preventDefault()}
    >
      <button
        type="button"
        className="instance-management-create"
        disabled={createDisabled}
        title={createDisabledReason ?? undefined}
        aria-describedby={
          createDisabledReason === null ? undefined : createDisabledReasonId
        }
        onClick={onCreate}
        {...effectAttributes("press_feedback")}
      >
        {createIcon}
        <span>{createLabel}</span>
      </button>
      <div className="instance-management-rows">
        {createDisabledReason === null ? null : (
          <p id={createDisabledReasonId} role="status">
            {createDisabledReason}
          </p>
        )}
        {rows.map((row) => (
          <div
            className="instance-management-row"
            data-action-count={row.actions.length}
            key={row.instanceId}
          >
            <button
              type="button"
              title={row.detail}
              disabled={row.disabled}
              onClick={row.open}
              {...effectAttributes("press_feedback")}
            >
              {row.icon}
              <span>
                <strong>{row.label}</strong>
                <small>{row.detail}</small>
              </span>
            </button>
            {row.actions.map((action) => (
              <button
                type="button"
                key={action.label}
                aria-label={`${action.label} ${row.label}`}
                title={`${action.label} ${row.label}`}
                data-tone={action.tone ?? "default"}
                disabled={action.disabled}
                onClick={action.run}
                {...effectAttributes("press_feedback")}
              >
                {action.icon}
              </button>
            ))}
          </div>
        ))}
        {loading ? <p role="status">正在读取实例</p> : null}
        {failedLabel === null ? null : <p role="alert">{failedLabel}</p>}
        {!loading &&
        failedLabel === null &&
        createDisabledReason === null &&
        rows.length === 0 ? (
          <p>{emptyLabel}</p>
        ) : null}
      </div>
    </div>
  );
}
