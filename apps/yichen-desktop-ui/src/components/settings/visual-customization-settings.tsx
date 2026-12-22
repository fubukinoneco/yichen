import { FolderPlus, ImagePlus, RotateCcw, Save, Trash2 } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import type { SystemFilePickerRequest } from "../../../../../.tmp/yichen-contracts/index.js";
import { COLOR_THEMES, conversationBubbleTextColor, resolveConversationBubbleColors } from "../../design/color-themes.js";
import { effectAttributes } from "../../design/effects.js";
import {
  type ConversationBubbleRole,
  defaultGlobalVisualSurfaces,
  type GlobalVisualSurfaces,
  normalizeVisualPreferences,
  resolveGlobalVisualSurfaces,
  type SolidVisualSurfaceId,
  solidVisualSurfaceIds,
  transitionVisualBackgroundMode,
  VISUAL_SLIDESHOW_MAX_ASSETS,
  type VisualBackgroundAppearance,
  type VisualPreferences,
} from "../../design/visual-preferences.js";
import {
  deleteVisualImageAsset,
  failedVisualImageCleanupIds,
  importVisualImageAsset,
  importVisualImageDirectory,
  mergeVisualImageAssetIdsForImport,
  unreferencedVisualImageAssetIds,
  type VisualImageAssetOwner,
  visualImageAssetUrl,
  visualImageExtensions,
} from "../../platform/visual-image-assets.js";
import { selectSystemFiles } from "../../tools/system-file-picker.js";
import {
  AppearanceColorField,
  AppearanceModeSegments,
  AppearanceOpacityField,
  AppearancePreview,
  appearanceBackgroundPresets,
  appearanceTextPresets,
} from "../appearance/appearance-controls.js";
import { ColorThemeSelect } from "./color-theme-select.js";
import { SettingsGroup, SettingsSaveStatus } from "./shared/settings-primitives.js";

const solidSurfaceLabels: Record<SolidVisualSurfaceId, string> = {
  taskbar: "任务栏",
  identity: "个人信息区",
  workspace: "工作区栏",
  systemSubpage: "系统子页面（统一）",
};

const bubbleRoles = ["assistant", "user"] as const;
const bubbleLabels: Record<ConversationBubbleRole, string> = {
  assistant: "AI 气泡",
  user: "用户气泡",
};
const bubbleSwatches = {
  assistant: COLOR_THEMES.map((theme) => theme.conversationBubbleColors.assistant),
  user: COLOR_THEMES.map((theme) => theme.conversationBubbleColors.user),
};

function normalizeCustomizationDraft(value: VisualPreferences) {
  const preferences = normalizeVisualPreferences(value);
  const { systemSubpage } = resolveGlobalVisualSurfaces(preferences);
  return {
    ...preferences,
    conversationBubbleColors: resolveConversationBubbleColors(preferences, systemSubpage),
  };
}

export function VisualCustomizationSettings({
  personId,
  preferences,
  onChange,
}: Readonly<{
  personId: string;
  preferences: VisualPreferences;
  onChange: (preferences: VisualPreferences) => void;
}>) {
  const normalized = useMemo(
    () => normalizeCustomizationDraft(preferences),
    [preferences],
  );
  const [draft, setDraft] = useState(normalized);
  const [pendingAssetIds, setPendingAssetIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const pendingRef = useRef(pendingAssetIds);
  pendingRef.current = pendingAssetIds;
  const [importing, setImporting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [resetting, setResetting] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const baseline = useRef(normalized);
  const currentDraft = useRef(draft);
  currentDraft.current = draft;
  const [sourceChanged, setSourceChanged] = useState(false);

  const currentSurfaces = resolveGlobalVisualSurfaces(baseline.current);
  const draftSurfaces = useMemo(
    () => resolveGlobalVisualSurfaces(draft),
    [draft],
  );
  const assetOwner = useMemo<VisualImageAssetOwner>(
    () => ({ kind: "global", id: `${personId}.desktop` }),
    [personId],
  );

  useEffect(() => {
    if (JSON.stringify(normalized) === JSON.stringify(baseline.current)) return;
    if (pendingRef.current.size || JSON.stringify(currentDraft.current) !== JSON.stringify(baseline.current)) {
      setSourceChanged(true);
      return;
    }
    baseline.current = normalized;
    setDraft(normalized);
    setSourceChanged(false);
  }, [normalized]);
  useEffect(
    () => () => {
      for (const assetId of pendingRef.current) {
        void deleteVisualImageAsset(assetId, assetOwner).catch(() => undefined);
      }
    },
    [assetOwner],
  );

  const dirty =
    (baseline.current.theme ?? "default") !== (draft.theme ?? "default") ||
    JSON.stringify(currentSurfaces) !== JSON.stringify(draftSurfaces) ||
    bubbleRoles.some((role) => baseline.current.conversationBubbleColors[role] !== draft.conversationBubbleColors[role]) ||
    pendingAssetIds.size > 0;

  function updateDesktop(patch: Partial<VisualBackgroundAppearance>) {
    setDraft((current) => {
      const surfaces = resolveGlobalVisualSurfaces(current);
      return {
        ...current,
        surfaces: {
          ...surfaces,
          desktop: { ...surfaces.desktop, ...patch },
        },
      };
    });
    clearStatus();
  }

  function updateSolid(
    surfaceId: SolidVisualSurfaceId,
    patch: Partial<GlobalVisualSurfaces[SolidVisualSurfaceId]>,
  ) {
    setDraft((current) => {
      const surfaces = resolveGlobalVisualSurfaces(current);
      return {
        ...current,
        surfaces: {
          ...surfaces,
          [surfaceId]: { ...surfaces[surfaceId], ...patch },
        },
      };
    });
    clearStatus();
  }

  function updateBubbleColor(role: ConversationBubbleRole, color: string) {
    setDraft((current) => ({
      ...current,
      conversationBubbleColors: { ...current.conversationBubbleColors, [role]: color },
    }));
    clearStatus();
  }

  async function chooseDesktopImages() {
    if (importing || saving) return;
    const importMode = draftSurfaces.desktop.mode;
    const remaining =
      importMode === "slideshow"
        ? VISUAL_SLIDESHOW_MAX_ASSETS -
          draftSurfaces.desktop.slideshow.assetIds.length
        : 1;
    if (remaining <= 0) {
      setError(`桌面幻灯片最多可保存 ${VISUAL_SLIDESHOW_MAX_ASSETS} 张图片。`);
      return;
    }
    setImporting(true);
    clearStatus();
    const imported: string[] = [];
    try {
      const selection = await selectSystemFiles(
        imagePickerRequest(importMode === "slideshow"),
      );
      if (selection.status === "cancelled") return;
      if (selection.items.length > remaining) {
        throw new Error("visual.slideshow_capacity_exceeded");
      }
      for (const item of selection.items) {
        const descriptor = await importVisualImageAsset(
          assetOwner,
          item.item_ref,
        );
        imported.push(descriptor.asset_id);
      }
      replacePendingAssetIds(new Set([...pendingRef.current, ...imported]));
      const assetIds = mergeVisualImageAssetIdsForImport(
        importMode,
        draftSurfaces.desktop.slideshow.assetIds,
        imported,
      );
      updateDesktop({
        mode: importMode === "slideshow" ? "slideshow" : "image",
        slideshow: {
          ...draftSurfaces.desktop.slideshow,
          assetIds,
        },
      });
    } catch {
      await Promise.allSettled(
        imported.map((assetId) => deleteVisualImageAsset(assetId, assetOwner)),
      );
      setError(
        "图片未导入。请选择 16 MB 以内、内容有效的 PNG、JPEG、WebP 或 GIF。",
      );
    } finally {
      setImporting(false);
    }
  }

  async function chooseDesktopImageFolder() {
    if (importing || saving) return;
    const importMode = draftSurfaces.desktop.mode;
    const remaining =
      importMode === "slideshow"
        ? VISUAL_SLIDESHOW_MAX_ASSETS -
          draftSurfaces.desktop.slideshow.assetIds.length
        : VISUAL_SLIDESHOW_MAX_ASSETS;
    if (remaining <= 0) {
      setError(`桌面图片最多可保存 ${VISUAL_SLIDESHOW_MAX_ASSETS} 张。`);
      return;
    }
    setImporting(true);
    clearStatus();
    try {
      const selection = await selectSystemFiles(folderPickerRequest());
      if (selection.status === "cancelled") return;
      const item = selection.items[0];
      if (item === undefined || selection.items.length !== 1) {
        throw new Error("visual.image_directory_selection_invalid");
      }
      const descriptors = await importVisualImageDirectory(
        assetOwner,
        item.item_ref,
        remaining,
      );
      const imported = descriptors.map((descriptor) => descriptor.asset_id);
      replacePendingAssetIds(new Set([...pendingRef.current, ...imported]));
      const assetIds = mergeVisualImageAssetIdsForImport(
        importMode,
        draftSurfaces.desktop.slideshow.assetIds,
        imported,
      );
      updateDesktop({
        mode: importMode === "slideshow" ? "slideshow" : "image",
        slideshow: {
          ...draftSurfaces.desktop.slideshow,
          assetIds,
        },
      });
    } catch (caught) {
      setError(desktopFolderImportError(caught));
    } finally {
      setImporting(false);
    }
  }

  function removeDesktopImage(assetId: string) {
    const assetIds = draftSurfaces.desktop.slideshow.assetIds.filter(
      (candidate) => candidate !== assetId,
    );
    updateDesktop({
      mode: assetIds.length === 0 ? "color" : draftSurfaces.desktop.mode,
      slideshow: { ...draftSurfaces.desktop.slideshow, assetIds },
    });
  }

  async function resetDraft() {
    if (resetting) return;
    setResetting(true);
    const retained = resolveGlobalVisualSurfaces(normalized).desktop.slideshow.assetIds;
    const pending = [...pendingRef.current].filter((assetId) => !retained.includes(assetId));
    baseline.current = normalized;
    setDraft(normalized);
    setSourceChanged(false);
    setError(null);
    const results = await Promise.allSettled(
      pending.map((assetId) => deleteVisualImageAsset(assetId, assetOwner)),
    );
    const failed = failedVisualImageCleanupIds(pending, results);
    replacePendingAssetIds(new Set(failed));
    setNotice(
      failed.length === 0
        ? "已撤销尚未保存的外观修改"
        : "修改已撤销，但缓存清理未完成；请再次撤销或保存重试。",
    );
    setResetting(false);
  }

  async function saveDraft() {
    if (!dirty || saving || importing || sourceChanged) return;
    setSaving(true);
    clearStatus();
    const next = normalizeCustomizationDraft(draft);
    const nextSurfaces = resolveGlobalVisualSurfaces(next);
    const obsolete = unreferencedVisualImageAssetIds(
      currentSurfaces.desktop.slideshow.assetIds,
      nextSurfaces.desktop.slideshow.assetIds,
      pendingRef.current,
    );
    try {
      onChange(next);
      baseline.current = next;
      setSourceChanged(false);
      replacePendingAssetIds(new Set(obsolete));
      const results = await Promise.allSettled(
        obsolete.map((assetId) => deleteVisualImageAsset(assetId, assetOwner)),
      );
      const failed = failedVisualImageCleanupIds(obsolete, results);
      replacePendingAssetIds(new Set(failed));
      setDraft(next);
      setNotice(
        failed.length === 0
          ? "外观设置已保存"
          : "外观设置已保存，但缓存清理未完成；请再次保存重试。",
      );
    } catch {
      setError("外观设置未保存。已导入的图片仍保留在草稿中，可再次保存。 ");
    } finally {
      setSaving(false);
    }
  }

  return (
    <section
      className="visual-customization-settings"
      aria-label="颜色与背景"
      data-settings-dirty={dirty}
      data-settings-pending={saving || importing || resetting}
    >
      {sourceChanged ? <p className="visual-customization-warning" role="status">外观设置已在其他位置发生变化，当前草稿没有被覆盖。请重新读取后再修改，避免覆盖较新的设置。</p> : null}
      <SettingsGroup title="界面主题与配色">
        <ColorThemeSelect
          key={personId}
          personId={personId}
          preferences={draft}
          disabled={saving || importing || resetting || sourceChanged}
          onChange={(next) => { setDraft(normalizeCustomizationDraft(next)); clearStatus(); }}
        />
        <fieldset
          className="visual-customization-fields visual-bubble-fields"
          disabled={saving || importing || resetting || sourceChanged}
        >
          <legend>对话气泡</legend>
          <div className="visual-surface-editor">
            <div className="visual-surface-controls">
              {bubbleRoles.map((role) => (
                <AppearanceColorField
                  key={role}
                  label={bubbleLabels[role]}
                  value={draft.conversationBubbleColors[role]}
                  presets={bubbleSwatches[role]}
                  onChange={(color) => updateBubbleColor(role, color)}
                />
              ))}
            </div>
            <div className="visual-bubble-preview" role="group" aria-label="气泡预览">
              {bubbleRoles.map((role) => {
                const backgroundColor = draft.conversationBubbleColors[role];
                return (
                  <span
                    key={role}
                    data-bubble-role={role}
                    style={{ backgroundColor, color: conversationBubbleTextColor(backgroundColor) }}
                  >
                    {role === "assistant" ? "AI 回复" : "我的消息"}
                  </span>
                );
              })}
            </div>
          </div>
        </fieldset>
      </SettingsGroup>

      <fieldset className="visual-customization-fields" disabled={saving || importing || resetting || sourceChanged}>
        <SettingsGroup title="桌面">
          <div className="visual-surface-editor visual-surface-editor--desktop">
              <div className="visual-surface-controls">
                <AppearanceModeSegments
                  label="桌面背景类型"
                  appearance={draftSurfaces.desktop}
                  onChange={(mode) => {
                    const next = transitionVisualBackgroundMode(
                      draftSurfaces.desktop,
                      mode,
                    );
                    updateDesktop({ mode: next.mode, slideshow: next.slideshow });
                  }}
                />
                <AppearanceColorField
                  label="底色"
                  value={draftSurfaces.desktop.color}
                  presets={appearanceBackgroundPresets}
                  onChange={(color) => updateDesktop({ color })}
                />
                <AppearanceColorField
                  label="文字"
                  value={draftSurfaces.desktop.textColor}
                  presets={appearanceTextPresets}
                  onChange={(textColor) => updateDesktop({ textColor })}
                />
                <AppearanceOpacityField
                  label="图片透明度"
                  value={draftSurfaces.desktop.imageOpacity}
                  onChange={(imageOpacity) => updateDesktop({ imageOpacity })}
                />
                <SlideshowFields
                  appearance={draftSurfaces.desktop}
                  importing={importing}
                  saving={saving}
                  onChoose={() => void chooseDesktopImages()}
                  onChooseFolder={() => void chooseDesktopImageFolder()}
                  onRemove={removeDesktopImage}
                  onChange={updateDesktop}
                />
              </div>
            <AppearancePreview
              appearance={draftSurfaces.desktop}
              fallbackColor={defaultGlobalVisualSurfaces.desktop.color}
              label="预览"
            />
          </div>
        </SettingsGroup>

        {solidVisualSurfaceIds.map((surfaceId) => {
          const surface = draftSurfaces[surfaceId];
          return (
            <SettingsGroup title={solidSurfaceLabels[surfaceId]} key={surfaceId}>
              <div className="visual-surface-editor">
                <div className="visual-surface-controls">
                  <AppearanceColorField
                    label="底色"
                    value={surface.color}
                    presets={appearanceBackgroundPresets}
                    onChange={(color) => updateSolid(surfaceId, { color })}
                  />
                  <AppearanceColorField
                    label="文字"
                    value={surface.textColor}
                    presets={appearanceTextPresets}
                    onChange={(textColor) => updateSolid(surfaceId, { textColor })}
                  />
                </div>
                <div className="visual-surface-preview" style={{ backgroundColor: surface.color, color: surface.textColor }}>
                  <span>预览</span>
                </div>
              </div>
            </SettingsGroup>
          );
        })}
      </fieldset>

      {error === null ? null : (
        <p className="settings-status" data-tone="error" role="alert">
          {error}
        </p>
      )}
      <SettingsSaveStatus message={resetting ? "正在清理未保存的图片" : notice ?? (dirty ? "有未保存的外观修改" : "无未保存的修改")}>
        <button
          type="button"
          className="settings-button"
          disabled={(!dirty && !sourceChanged) || saving || importing || resetting}
          onClick={() => void resetDraft()}
          {...effectAttributes("press_feedback")}
        >
          <RotateCcw size={15} aria-hidden="true" />
          {sourceChanged ? "重新读取外观" : "撤销"}
        </button>
        <button
          type="button"
          className="settings-button settings-button--primary"
          disabled={!dirty || saving || importing || resetting || sourceChanged}
          onClick={() => void saveDraft()}
          {...effectAttributes("press_feedback")}
        >
          <Save size={15} aria-hidden="true" />
          {saving ? "正在保存" : "保存外观"}
        </button>
      </SettingsSaveStatus>
    </section>
  );

  function clearStatus() {
    setNotice(null);
    setError(null);
  }

  function replacePendingAssetIds(next: ReadonlySet<string>) {
    pendingRef.current = next;
    setPendingAssetIds(next);
  }
}

function SlideshowFields({
  appearance,
  importing,
  saving,
  onChoose,
  onChooseFolder,
  onRemove,
  onChange,
}: Readonly<{
  appearance: VisualBackgroundAppearance;
  importing: boolean;
  saving: boolean;
  onChoose: () => void;
  onChooseFolder: () => void;
  onRemove: (assetId: string) => void;
  onChange: (patch: Partial<VisualBackgroundAppearance>) => void;
}>) {
  return (
    <div className="visual-slideshow-controls">
      <div className="visual-image-actions settings-actions">
        <button
          type="button"
          className="settings-button"
          disabled={saving || importing}
          onClick={onChoose}
          {...effectAttributes("press_feedback")}
        >
          <ImagePlus size={15} aria-hidden="true" />
          {importing ? "正在导入" : "添加图片"}
        </button>
        <button
          type="button"
          className="settings-button"
          disabled={saving || importing}
          onClick={onChooseFolder}
          {...effectAttributes("press_feedback")}
        >
          <FolderPlus size={15} aria-hidden="true" />
          导入图片文件夹
        </button>
        <small>
          {appearance.slideshow.assetIds.length}/{VISUAL_SLIDESHOW_MAX_ASSETS}{" "}
          张
        </small>
      </div>
      <small>只导入这个文件夹里的图片，不包含子文件夹中的图片。</small>
      {appearance.slideshow.assetIds.length === 0 ? (
        <small>尚未添加图片，当前使用纯色。</small>
      ) : (
        <div className="visual-slideshow-assets">
          {appearance.slideshow.assetIds.map((assetId, index) => (
            <div key={assetId}>
              <img
                src={visualImageAssetUrl(assetId)}
                alt={`幻灯片图片 ${index + 1}`}
              />
              <button
                type="button"
                title="移除图片"
                aria-label={`移除幻灯片图片 ${index + 1}`}
                onClick={() => onRemove(assetId)}
                {...effectAttributes("press_feedback")}
              >
                <Trash2 size={13} aria-hidden="true" />
              </button>
            </div>
          ))}
        </div>
      )}
      <label className="visual-select-control">
        <span>顺序</span>
        <select
          disabled={appearance.mode !== "slideshow"}
          value={appearance.slideshow.order}
          onChange={(event) =>
            onChange({
              slideshow: {
                ...appearance.slideshow,
                order: event.currentTarget.value as "sequential" | "random",
              },
            })
          }
        >
          <option value="sequential">按列表顺序</option>
          <option value="random">随机顺序</option>
        </select>
      </label>
      <label className="visual-select-control">
        <span>间隔</span>
        <select
          disabled={appearance.mode !== "slideshow"}
          value={appearance.slideshow.intervalSeconds}
          onChange={(event) =>
            onChange({
              slideshow: {
                ...appearance.slideshow,
                intervalSeconds: Number(event.currentTarget.value),
              },
            })
          }
        >
          <option value={10}>10 秒</option>
          <option value={30}>30 秒</option>
          <option value={60}>1 分钟</option>
          <option value={300}>5 分钟</option>
          <option value={900}>15 分钟</option>
          <option value={3600}>1 小时</option>
        </select>
      </label>
    </div>
  );
}

function imagePickerRequest(multiple: boolean): SystemFilePickerRequest {
  return {
    request_id: `visual-desktop-${Date.now().toString(36)}`,
    mode: "files",
    multiple,
    recursive: false,
    title: multiple ? "添加桌面幻灯片图片" : "选择桌面单图",
    filters: [{ name: "图片", extensions: visualImageExtensions }],
    purpose: "visual.background.select",
  };
}

function folderPickerRequest(): SystemFilePickerRequest {
  return {
    request_id: `visual-desktop-folder-${Date.now().toString(36)}`,
    mode: "directories",
    multiple: false,
    recursive: false,
    title: "选择桌面背景文件夹",
    filters: [],
    purpose: "visual.background.select_directory",
  };
}

function desktopFolderImportError(caught: unknown): string {
  const code =
    typeof caught === "object" && caught !== null && "code" in caught
      ? (caught as { code?: unknown }).code
      : null;
  if (code === "visual_asset.directory_empty") {
    return "所选文件夹里没有符合要求的图片，不检查子文件夹。支持 16 MB 以内的 PNG、JPEG、WebP 和 GIF。";
  }
  if (code === "visual_asset.directory_capacity_exceeded") {
    return `文件夹内合格图片超过剩余容量；桌面最多保存 ${VISUAL_SLIDESHOW_MAX_ASSETS} 张。`;
  }
  return "图片未导入。只导入这个文件夹里 16 MB 以内、内容有效的 PNG、JPEG、WebP 和 GIF，不包含子文件夹中的图片。";
}
