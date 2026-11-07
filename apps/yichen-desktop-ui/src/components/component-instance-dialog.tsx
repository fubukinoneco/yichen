import { Check, LoaderCircle, X } from "lucide-react";
import { type CSSProperties, useEffect, useRef, useState } from "react";

import type {
  ComponentInstanceRecord,
  ComponentViewportStyleSummary,
} from "../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../design/effects.js";
import { instanceVisualOwnerRef } from "../design/instance-visual-preferences.js";
import { InstanceAppearanceEditor } from "./instance-appearance-editor.js";

export type ComponentInstanceDialogDraft = Readonly<{
  instanceLabel: string | null;
  viewportStyleId: string;
}>;

export function ComponentInstanceDialog({
  mode,
  componentName,
  instance,
  personId = null,
  styles,
  initialStyleId,
  busy,
  error,
  onCancel,
  onConfirm,
}: Readonly<{
  mode: "create" | "edit";
  componentName: string;
  instance: ComponentInstanceRecord | null;
  personId?: string | null;
  styles: ReadonlyArray<ComponentViewportStyleSummary>;
  initialStyleId: string;
  busy: boolean;
  error: string | null;
  onCancel: () => void;
  onConfirm: (draft: ComponentInstanceDialogDraft) => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [instanceLabel, setInstanceLabel] = useState(
    instance?.instance_label ?? "",
  );
  const [styleId, setStyleId] = useState(initialStyleId);

  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (!element.open) element.showModal();
    return () => {
      if (element.open) element.close();
    };
  }, []);

  const selectedStyle = styles.find(
    (style) => style.viewport_style_id === styleId,
  );
  const selected = selectedStyle !== undefined;
  const normalizedLabel = normalizeComponentInstanceLabel(instanceLabel);

  return (
    <dialog
      ref={dialog}
      className="component-instance-dialog"
      aria-labelledby="component-instance-dialog-title"
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onCancel();
      }}
    >
      <header>
        <div>
          <h2 id="component-instance-dialog-title">
            {mode === "create" ? `新建${componentName}实例` : "编辑组件实例"}
          </h2>
        </div>
        <button
          type="button"
          aria-label="关闭"
          title="关闭"
          disabled={busy}
          onClick={onCancel}
          {...effectAttributes("press_feedback")}
        >
          <X size={16} aria-hidden="true" />
        </button>
      </header>
      {mode === "edit" ? (
        <label className="component-instance-label-field">
          <span>实例名称</span>
          <input
            value={instanceLabel}
            placeholder={componentName}
            onChange={(event) =>
              setInstanceLabel(
                takeUnicodeCodePoints(event.currentTarget.value, 96),
              )
            }
          />
        </label>
      ) : null}
      <fieldset className="component-style-picker">
        <legend>选择视窗样式</legend>
        <div>
          {styles.map((style) => {
            const checked = style.viewport_style_id === styleId;
            const ratio = Math.max(
              0.65,
              Math.min(
                1.8,
                style.geometry.default_width / style.geometry.default_height,
              ),
            );
            const previewStyle = {
              "--component-style-preview-ratio": String(ratio),
            } as CSSProperties;
            return (
              <label
                key={style.viewport_style_id}
                data-selected={checked}
                data-density={densityForStyle(style)}
              >
                <input
                  type="radio"
                  name="component-viewport-style"
                  value={style.viewport_style_id}
                  checked={checked}
                  onChange={() => setStyleId(style.viewport_style_id)}
                />
                <span className="component-style-preview" style={previewStyle}>
                  <span />
                  <span />
                  <span />
                </span>
                <strong>{style.display_name}</strong>
                <small>{style.purpose}</small>
                <span>
                  {style.geometry.default_width} ×{" "}
                  {style.geometry.default_height}
                </span>
              </label>
            );
          })}
        </div>
      </fieldset>
      {mode === "edit" && instance !== null && personId !== null ? (
        <InstanceAppearanceEditor
          personId={personId}
          ownerRef={instanceVisualOwnerRef("component", instance.instance_id)}
          disabled={busy}
        />
      ) : null}
      {error === null ? null : (
        <p className="component-instance-dialog-error" role="alert">
          {error}
        </p>
      )}
      <footer>
        <button
          type="button"
          disabled={busy}
          onClick={onCancel}
          {...effectAttributes("press_feedback")}
        >
          取消
        </button>
        <button
          type="button"
          disabled={busy || !selected}
          onClick={() =>
            onConfirm({
              instanceLabel: normalizedLabel,
              viewportStyleId: styleId,
            })
          }
          {...effectAttributes("press_feedback")}
        >
          {busy ? (
            <LoaderCircle className="spin" size={15} aria-hidden="true" />
          ) : (
            <Check size={15} aria-hidden="true" />
          )}
          {mode === "create" ? "创建并打开" : "应用"}
        </button>
      </footer>
    </dialog>
  );
}

export function normalizeComponentInstanceLabel(value: string): string | null {
  const normalized = value.trim();
  return normalized.length === 0 ? null : takeUnicodeCodePoints(normalized, 96);
}

function takeUnicodeCodePoints(value: string, maximum: number): string {
  return [...value].slice(0, maximum).join("");
}

function densityForStyle(
  style: ComponentViewportStyleSummary,
): "compact" | "comfortable" | "full" {
  const area = style.geometry.default_width * style.geometry.default_height;
  if (area < 260_000) return "compact";
  if (area > 600_000) return "full";
  return "comfortable";
}
