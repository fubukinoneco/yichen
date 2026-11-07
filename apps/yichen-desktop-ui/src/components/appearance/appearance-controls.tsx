import type { CSSProperties } from "react";

import { effectAttributes } from "../../design/effects.js";
import {
  backgroundColorValue,
  backgroundImageValue,
} from "../../design/visual-preference-style.js";
import type {
  VisualBackgroundAppearance,
  VisualBackgroundMode,
} from "../../design/visual-preferences.js";
import { visualImageAssetUrl } from "../../platform/visual-image-assets.js";

export const appearanceBackgroundPresets = [
  "#f5f7f8",
  "#dce6e9",
  "#f4efeb",
  "#e7efec",
  "#d8ece8",
  "#e9e3f1",
  "#25343b",
  "#111b20",
] as const;

export const appearanceTextPresets = [
  "#111b20",
  "#223038",
  "#43545c",
  "#28566a",
  "#20332c",
  "#f7fafb",
  "#fff4d8",
  "#ffffff",
] as const;

export function AppearanceColorField({
  label,
  value,
  presets,
  onChange,
  compact = false,
}: Readonly<{
  label: string;
  value: string;
  presets: readonly string[];
  onChange: (value: string) => void;
  compact?: boolean;
}>) {
  return (
    <div
      className={compact ? "instance-color-control" : "visual-color-control"}
    >
      <span>{label}</span>
      <div
        className={
          compact ? "instance-color-swatches" : "visual-color-swatches"
        }
      >
        {presets.map((color) => (
          <button
            key={color}
            type="button"
            title={color}
            aria-label={`${label} ${color}`}
            aria-pressed={value === color}
            style={{ backgroundColor: color }}
            onClick={() => onChange(color)}
            {...effectAttributes("press_feedback")}
          />
        ))}
      </div>
      <input
        type="color"
        value={value}
        aria-label={`自定义${label}`}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
      {compact ? null : <code>{value}</code>}
    </div>
  );
}

export function AppearanceOpacityField({
  label,
  value,
  onChange,
  minimum = 0,
}: Readonly<{
  label: string;
  value: number;
  onChange: (value: number) => void;
  minimum?: number;
}>) {
  return (
    <label className="visual-opacity-control">
      <span>{label}</span>
      <input
        type="range"
        min={minimum}
        max={1}
        step={0.05}
        value={value}
        onChange={(event) => onChange(Number(event.currentTarget.value))}
      />
      <output>{Math.round(value * 100)}%</output>
    </label>
  );
}

export function AppearanceModeSegments({
  label,
  appearance,
  onChange,
}: Readonly<{
  label: string;
  appearance: VisualBackgroundAppearance;
  onChange: (mode: VisualBackgroundMode) => void;
}>) {
  const modes: ReadonlyArray<
    Readonly<{ mode: VisualBackgroundMode; label: string }>
  > = [
    { mode: "color", label: "纯色" },
    { mode: "image", label: "单图" },
    { mode: "slideshow", label: "幻灯片" },
  ];
  return (
    <fieldset className="visual-mode-segments" aria-label={label}>
      {modes.map((item) => (
        <button
          key={item.mode}
          type="button"
          aria-pressed={appearance.mode === item.mode}
          onClick={() => onChange(item.mode)}
          {...effectAttributes("press_feedback")}
        >
          {item.label}
        </button>
      ))}
    </fieldset>
  );
}

export function AppearancePreview({
  appearance,
  fallbackColor,
  label,
}: Readonly<{
  appearance: VisualBackgroundAppearance;
  fallbackColor: string;
  label: string;
}>) {
  const assetId = appearance.slideshow.assetIds[0] ?? null;
  const image = backgroundImageValue(
    appearance,
    assetId === null ? null : visualImageAssetUrl(assetId),
  );
  return (
    <div
      className="visual-surface-preview"
      style={{
        backgroundColor: backgroundColorValue(appearance, fallbackColor),
        color: appearance.textColor,
      }}
    >
      <i
        aria-hidden="true"
        className="visual-surface-preview__image"
        style={
          {
            backgroundImage: image,
            opacity: image === "none" ? 0 : appearance.imageOpacity,
          } satisfies CSSProperties
        }
      />
      <span>{label}</span>
    </div>
  );
}
