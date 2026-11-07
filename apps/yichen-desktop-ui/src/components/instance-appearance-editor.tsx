import { FolderPlus, ImagePlus, Save, Trash2 } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import type { SystemFilePickerRequest } from "../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../design/effects.js";
import {
  defaultInstanceVisualPreferences,
  type InstanceVisualPreferences,
  type InstanceVisualSlot,
  instanceAssetOwnerId,
  instanceVisualPreferencesStorage,
} from "../design/instance-visual-preferences.js";
import {
  transitionVisualBackgroundMode,
  VISUAL_SLIDESHOW_MAX_ASSETS,
  type VisualBackgroundAppearance,
} from "../design/visual-preferences.js";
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
} from "../platform/visual-image-assets.js";
import { selectSystemFiles } from "../tools/system-file-picker.js";
import {
  AppearanceColorField,
  AppearanceModeSegments,
  AppearanceOpacityField,
  AppearancePreview,
  appearanceBackgroundPresets,
  appearanceTextPresets,
} from "./appearance/appearance-controls.js";

export function InstanceAppearanceEditor({
  personId,
  ownerRef,
  disabled,
  subjectLabel = "组件",
}: Readonly<{
  personId: string;
  ownerRef: string;
  disabled: boolean;
  subjectLabel?: string;
}>) {
  const stored = useMemo(
    () => instanceVisualPreferencesStorage.load(personId, ownerRef),
    [ownerRef, personId],
  );
  const [baseline, setBaseline] = useState(stored);
  const [draft, setDraft] = useState(stored);
  const [pendingAssetIds, setPendingAssetIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const pendingRef = useRef(pendingAssetIds);
  pendingRef.current = pendingAssetIds;
  const [importingSlot, setImportingSlot] = useState<InstanceVisualSlot | null>(
    null,
  );
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const assetOwner = useMemo<VisualImageAssetOwner>(
    () => ({
      kind: "instance",
      id: instanceAssetOwnerId(personId, ownerRef),
    }),
    [ownerRef, personId],
  );

  useEffect(() => {
    setBaseline(stored);
    setDraft(stored);
    pendingRef.current = new Set();
    setPendingAssetIds(pendingRef.current);
    setImportingSlot(null);
    setMessage(null);
    setError(null);
  }, [stored]);
  useEffect(
    () => () => {
      for (const assetId of pendingRef.current) {
        void deleteVisualImageAsset(assetId, assetOwner).catch(() => undefined);
      }
    },
    [assetOwner],
  );

  const dirty =
    JSON.stringify(draft) !== JSON.stringify(baseline) ||
    pendingAssetIds.size > 0;
  const busy = disabled || saving || importingSlot !== null;

  function updateWindowOpacity(windowOpacity: number) {
    setDraft((current) => ({ ...current, windowOpacity }));
    clearStatus();
  }

  function updateSlot(
    slot: InstanceVisualSlot,
    patch: Partial<VisualBackgroundAppearance>,
  ) {
    setDraft((current) => ({
      ...current,
      [slot]: { ...current[slot], ...patch },
    }));
    clearStatus();
  }

  async function chooseImages(
    slot: InstanceVisualSlot,
    source: "files" | "folder",
  ) {
    if (busy) return;
    const appearance = draft[slot];
    const remaining =
      appearance.mode === "slideshow"
        ? VISUAL_SLIDESHOW_MAX_ASSETS - appearance.slideshow.assetIds.length
        : source === "files"
          ? 1
          : VISUAL_SLIDESHOW_MAX_ASSETS;
    if (remaining <= 0) {
      setError(`每个区域最多保存 ${VISUAL_SLIDESHOW_MAX_ASSETS} 张图片。`);
      return;
    }
    setImportingSlot(slot);
    clearStatus();
    const imported: string[] = [];
    try {
      const selection = await selectSystemFiles(
        source === "files"
          ? instanceImagePickerRequest(slot, appearance.mode === "slideshow")
          : instanceFolderPickerRequest(slot),
      );
      if (selection.status === "cancelled") return;
      if (source === "files") {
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
      } else {
        const item = selection.items[0];
        if (item === undefined || selection.items.length !== 1) {
          throw new Error("visual.image_directory_selection_invalid");
        }
        const descriptors = await importVisualImageDirectory(
          assetOwner,
          item.item_ref,
          remaining,
        );
        imported.push(...descriptors.map((descriptor) => descriptor.asset_id));
      }
      replacePendingAssetIds(new Set([...pendingRef.current, ...imported]));
      updateSlot(slot, {
        mode: appearance.mode === "slideshow" ? "slideshow" : "image",
        slideshow: {
          ...appearance.slideshow,
          assetIds: mergeVisualImageAssetIdsForImport(
            appearance.mode,
            appearance.slideshow.assetIds,
            imported,
          ),
        },
      });
    } catch (caught) {
      await Promise.allSettled(
        imported.map((assetId) => deleteVisualImageAsset(assetId, assetOwner)),
      );
      setError(
        source === "folder"
          ? instanceFolderImportError(caught)
          : "图片未导入。请选择 16 MB 以内且内容有效的 PNG、JPEG、WebP 或 GIF。",
      );
    } finally {
      setImportingSlot(null);
    }
  }

  function removeImage(slot: InstanceVisualSlot, assetId: string) {
    const appearance = draft[slot];
    const assetIds = appearance.slideshow.assetIds.filter(
      (candidate) => candidate !== assetId,
    );
    updateSlot(slot, {
      mode: assetIds.length === 0 ? "color" : appearance.mode,
      slideshow: { ...appearance.slideshow, assetIds },
    });
  }

  async function saveAppearance() {
    if (!dirty || busy) return;
    setSaving(true);
    clearStatus();
    const obsolete = unreferencedVisualImageAssetIds(
      allAssetIds(baseline),
      allAssetIds(draft),
      pendingRef.current,
    );
    try {
      instanceVisualPreferencesStorage.save(personId, ownerRef, draft);
      replacePendingAssetIds(new Set(obsolete));
      const results = await Promise.allSettled(
        obsolete.map((assetId) => deleteVisualImageAsset(assetId, assetOwner)),
      );
      const failed = failedVisualImageCleanupIds(obsolete, results);
      replacePendingAssetIds(new Set(failed));
      const saved = instanceVisualPreferencesStorage.load(personId, ownerRef);
      setBaseline(saved);
      setDraft(saved);
      setMessage(
        failed.length === 0
          ? `${subjectLabel}外观已保存。`
          : "外观已保存，但缓存清理未完成，请再次保存重试。",
      );
    } catch {
      setError("外观未保存。已导入的图片仍保留在草稿中，可再次保存。");
    } finally {
      setSaving(false);
    }
  }

  return (
    <fieldset className="instance-appearance-editor" disabled={disabled}>
      <legend>{subjectLabel}外观</legend>
      <p>
        当前设置只属于当前{subjectLabel}
        。视窗与完整子页面共用标准底板，但可以分别选择纯色、单图或幻灯片；图片均使用软件缓存副本。
      </p>
      <AppearanceOpacityField
        label="视窗整体透明度"
        value={draft.windowOpacity}
        minimum={0.2}
        onChange={updateWindowOpacity}
      />
      <div>
        <BackgroundSlotEditor
          label={`${subjectLabel}视窗`}
          slot="viewport"
          appearance={draft.viewport}
          fallbackColor={defaultInstanceVisualPreferences.viewport.color}
          busy={busy}
          importing={importingSlot === "viewport"}
          onChange={(patch) => updateSlot("viewport", patch)}
          onChoose={(source) => void chooseImages("viewport", source)}
          onRemove={(assetId) => removeImage("viewport", assetId)}
        />
        <BackgroundSlotEditor
          label={`${subjectLabel}完整子页面`}
          slot="subpage"
          appearance={draft.subpage}
          fallbackColor={defaultInstanceVisualPreferences.subpage.color}
          busy={busy}
          importing={importingSlot === "subpage"}
          onChange={(patch) => updateSlot("subpage", patch)}
          onChoose={(source) => void chooseImages("subpage", source)}
          onRemove={(assetId) => removeImage("subpage", assetId)}
        />
      </div>
      {error === null ? null : <p role="alert">{error}</p>}
      <footer>
        <span>
          {message ?? (dirty ? "外观尚未保存" : `${subjectLabel}外观已保存`)}
        </span>
        <button
          type="button"
          disabled={!dirty || busy}
          onClick={() => void saveAppearance()}
          {...effectAttributes("press_feedback")}
        >
          <Save size={14} aria-hidden="true" />
          {saving ? "正在保存" : `保存${subjectLabel}外观`}
        </button>
      </footer>
    </fieldset>
  );

  function clearStatus() {
    setMessage(null);
    setError(null);
  }

  function replacePendingAssetIds(next: ReadonlySet<string>) {
    pendingRef.current = next;
    setPendingAssetIds(next);
  }
}

function BackgroundSlotEditor({
  label,
  slot,
  appearance,
  fallbackColor,
  busy,
  importing,
  onChange,
  onChoose,
  onRemove,
}: Readonly<{
  label: string;
  slot: InstanceVisualSlot;
  appearance: VisualBackgroundAppearance;
  fallbackColor: string;
  busy: boolean;
  importing: boolean;
  onChange: (patch: Partial<VisualBackgroundAppearance>) => void;
  onChoose: (source: "files" | "folder") => void;
  onRemove: (assetId: string) => void;
}>) {
  return (
    <section className="instance-appearance-slot" data-visual-slot={slot}>
      <AppearancePreview
        appearance={appearance}
        fallbackColor={fallbackColor}
        label={label}
      />
      <AppearanceModeSegments
        label={`${label}背景类型`}
        appearance={appearance}
        onChange={(mode) => {
          const next = transitionVisualBackgroundMode(appearance, mode);
          onChange({ mode: next.mode, slideshow: next.slideshow });
        }}
      />
      <AppearanceColorField
        compact
        label="底色"
        value={appearance.color}
        presets={appearanceBackgroundPresets}
        onChange={(color) => onChange({ color })}
      />
      <AppearanceColorField
        compact
        label="文字"
        value={appearance.textColor}
        presets={appearanceTextPresets}
        onChange={(textColor) => onChange({ textColor })}
      />
      <AppearanceOpacityField
        label="图片透明度"
        value={appearance.imageOpacity}
        onChange={(imageOpacity) => onChange({ imageOpacity })}
      />
      <div className="instance-image-actions">
        <button
          type="button"
          disabled={busy}
          onClick={() => onChoose("files")}
          {...effectAttributes("press_feedback")}
        >
          <ImagePlus size={14} aria-hidden="true" />
          {importing ? "正在导入" : "添加图片"}
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => onChoose("folder")}
          {...effectAttributes("press_feedback")}
        >
          <FolderPlus size={14} aria-hidden="true" />
          导入图片文件夹
        </button>
        <small>
          {appearance.slideshow.assetIds.length}/{VISUAL_SLIDESHOW_MAX_ASSETS}{" "}
          张
        </small>
      </div>
      <small>文件夹只读取直接子级中的合格图片，不递归读取子文件夹。</small>
      {appearance.slideshow.assetIds.length === 0 ? null : (
        <div className="instance-slideshow-assets">
          {appearance.slideshow.assetIds.map((assetId, index) => (
            <div key={assetId}>
              <img
                src={visualImageAssetUrl(assetId)}
                alt={`${label}图片 ${index + 1}`}
              />
              <button
                type="button"
                title="移除图片"
                aria-label={`移除${label}图片 ${index + 1}`}
                onClick={() => onRemove(assetId)}
                {...effectAttributes("press_feedback")}
              >
                <Trash2 size={12} aria-hidden="true" />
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
    </section>
  );
}

function allAssetIds(
  preferences: InstanceVisualPreferences,
): readonly string[] {
  return [
    ...preferences.viewport.slideshow.assetIds,
    ...preferences.subpage.slideshow.assetIds,
  ];
}

function instanceImagePickerRequest(
  slot: InstanceVisualSlot,
  multiple: boolean,
): SystemFilePickerRequest {
  return {
    request_id: `visual-instance-${slot}-${Date.now().toString(36)}`,
    mode: "files",
    multiple,
    recursive: false,
    title:
      slot === "viewport"
        ? multiple
          ? "添加组件视窗幻灯片图片"
          : "选择组件视窗单图"
        : multiple
          ? "添加组件子页面幻灯片图片"
          : "选择组件子页面单图",
    filters: [{ name: "图片", extensions: visualImageExtensions }],
    purpose: `visual.instance_${slot}_background.select`,
  };
}

function instanceFolderPickerRequest(
  slot: InstanceVisualSlot,
): SystemFilePickerRequest {
  return {
    request_id: `visual-instance-folder-${slot}-${Date.now().toString(36)}`,
    mode: "directories",
    multiple: false,
    recursive: false,
    title:
      slot === "viewport"
        ? "选择组件视窗图片文件夹（仅直接子级）"
        : "选择组件子页面图片文件夹（仅直接子级）",
    filters: [],
    purpose: `visual.instance_${slot}_background.select_directory`,
  };
}

function instanceFolderImportError(caught: unknown): string {
  const code =
    typeof caught === "object" && caught !== null && "code" in caught
      ? (caught as { code?: unknown }).code
      : null;
  if (code === "visual_asset.directory_empty") {
    return "所选文件夹的直接子级中没有合格图片。支持 16 MB 以内的 PNG、JPEG、WebP 和 GIF。";
  }
  if (code === "visual_asset.directory_capacity_exceeded") {
    return `文件夹内合格图片超过剩余容量；每个区域最多保存 ${VISUAL_SLIDESHOW_MAX_ASSETS} 张。`;
  }
  return "图片文件夹未导入。只读取直接子级，并仅复制 16 MB 以内且内容有效的 PNG、JPEG、WebP 或 GIF。";
}
