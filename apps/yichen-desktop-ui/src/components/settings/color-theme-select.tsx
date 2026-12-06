import { Plus } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";

import {
  applyColorPalette,
  applyColorTheme,
  COLOR_THEMES,
  colorPalettesEqual,
  resolveColorTheme,
  snapshotColorPalette,
} from "../../design/color-themes.js";
import {
  COLOR_PALETTE_NAME_LIMIT,
  ColorPaletteNameError,
  type CustomColorPalette,
  createCustomColorPalette,
  customColorPaletteOption,
  loadCustomColorPalettes,
  UNSAVED_PALETTE_LABEL,
} from "../../design/custom-color-palettes.js";
import { effectAttributes } from "../../design/effects.js";
import type { VisualPreferences } from "../../design/visual-preferences.js";

export function ColorThemeSelect({
  personId,
  preferences,
  disabled = false,
  onChange,
}: Readonly<{
  personId: string;
  preferences: VisualPreferences;
  disabled?: boolean;
  onChange: (preferences: VisualPreferences) => void;
}>) {
  const selectId = useId();
  const addButton = useRef<HTMLButtonElement>(null);
  const [catalogue, setCatalogue] = useState(() => readCatalogue(personId));
  const [preferredId, setPreferredId] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const value = useMemo(() => {
    const active = snapshotColorPalette(preferences);
    const matches = catalogue.palettes.filter((palette) =>
      colorPalettesEqual(active, palette),
    );
    if (
      preferredId !== null &&
      matches.some(
        (palette) => customColorPaletteOption(palette) === preferredId,
      )
    ) {
      return preferredId;
    }
    const builtin = resolveColorTheme(preferences);
    if (builtin !== "custom") return builtin;
    return matches[0] === undefined
      ? "custom"
      : customColorPaletteOption(matches[0]);
  }, [preferences, catalogue.palettes, preferredId]);

  function choose(id: string) {
    if (disabled) return;
    const builtin = COLOR_THEMES.find((theme) => theme.id === id);
    const saved = catalogue.palettes.find(
      (palette) => customColorPaletteOption(palette) === id,
    );
    if (builtin !== undefined) {
      setPreferredId(null);
      onChange(applyColorTheme(preferences, builtin.id));
    } else if (saved !== undefined) {
      setPreferredId(id);
      onChange(applyColorPalette(preferences, saved));
    }
  }

  function savePalette(name: string) {
    const { palette, palettes } = createCustomColorPalette(
      personId,
      name,
      preferences,
    );
    setCatalogue({ palettes, failed: false });
    setPreferredId(customColorPaletteOption(palette));
  }

  return (
    <div className="color-theme-select">
      <label htmlFor={selectId}>界面主题</label>
      <div className="color-theme-controls">
        <select
          id={selectId}
          value={value}
          disabled={disabled}
          onChange={(event) => choose(event.currentTarget.value)}
        >
          {COLOR_THEMES.map((theme, index) => (
            <option key={theme.id} value={theme.id}>
              {theme.name}
              {index === 0 ? "（默认）" : ""}
            </option>
          ))}
          {catalogue.palettes.map((palette) => {
            const id = customColorPaletteOption(palette);
            return (
              <option key={id} value={id}>
                {palette.name}
              </option>
            );
          })}
          <option value="custom" disabled>
            {UNSAVED_PALETTE_LABEL}
          </option>
        </select>
        <button
          ref={addButton}
          className="settings-icon-button color-theme-add"
          type="button"
          title="新建配色方案"
          aria-label="新建配色方案"
          aria-haspopup="dialog"
          disabled={disabled}
          onClick={() => setCreating(true)}
          {...effectAttributes("press_feedback")}
        >
          <Plus size={16} aria-hidden="true" />
        </button>
      </div>
      {catalogue.failed ? (
        <span className="color-palette-error" role="status">
          无法读取已保存的配色方案。
        </span>
      ) : null}
      {creating ? (
        <PaletteNameDialog
          disabled={disabled}
          onSave={savePalette}
          onDismiss={() => {
            setCreating(false);
            addButton.current?.focus({ preventScroll: true });
          }}
        />
      ) : null}
    </div>
  );
}

function PaletteNameDialog({
  disabled,
  onSave,
  onDismiss,
}: Readonly<{
  disabled: boolean;
  onSave: (name: string) => void;
  onDismiss: () => void;
}>) {
  const titleId = useId();
  const errorId = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (!element.open) element.showModal();
    nameInput.current?.focus();
    return () => {
      if (element.open) element.close();
    };
  }, []);

  function dismiss() {
    dialog.current?.close();
    onDismiss();
  }

  return (
    <dialog
      ref={dialog}
      className="settings-dialog color-palette-dialog"
      aria-labelledby={titleId}
      data-settings-pending="true"
      onCancel={(event) => {
        event.preventDefault();
        dismiss();
      }}
    >
      <h2 id={titleId}>新建配色方案</h2>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (disabled) return;
          try {
            onSave(name);
          } catch (cause) {
            setError(
              cause instanceof ColorPaletteNameError
                ? cause.message
                : "配色方案未保存，原有方案未更改。",
            );
            nameInput.current?.focus();
            return;
          }
          dismiss();
        }}
      >
        <label className="settings-field">
          <span>方案名称</span>
          <input
            ref={nameInput}
            value={name}
            maxLength={COLOR_PALETTE_NAME_LIMIT}
            autoComplete="off"
            aria-invalid={error === null ? undefined : true}
            aria-describedby={error === null ? undefined : errorId}
            onChange={(event) => {
              setName(event.currentTarget.value);
              setError(null);
            }}
          />
        </label>
        {error === null ? null : (
          <p id={errorId} className="color-palette-error" role="alert">
            {error}
          </p>
        )}
        <footer>
          <button
            type="button"
            className="settings-button"
            onClick={dismiss}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="submit"
            className="settings-button"
            disabled={disabled}
            {...effectAttributes("press_feedback")}
          >
            保存方案
          </button>
        </footer>
      </form>
    </dialog>
  );
}

function readCatalogue(personId: string): Readonly<{
  palettes: readonly CustomColorPalette[];
  failed: boolean;
}> {
  if (typeof document === "undefined") return { palettes: [], failed: false };
  try {
    return { palettes: loadCustomColorPalettes(personId), failed: false };
  } catch {
    return { palettes: [], failed: true };
  }
}
