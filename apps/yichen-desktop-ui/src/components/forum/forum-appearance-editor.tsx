import { FolderPlus, ImagePlus, Save, Trash2 } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import type { SystemFilePickerRequest } from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  transitionVisualBackgroundMode,
  VISUAL_SLIDESHOW_MAX_ASSETS,
} from "../../design/visual-preferences.js";
import {
  deleteVisualImageAsset,
  failedVisualImageCleanupIds,
  importVisualImageAsset,
  importVisualImageDirectory,
  mergeVisualImageAssetIdsForImport,
  unreferencedVisualImageAssetIds,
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
import {
  defaultForumAppearance,
  type ForumAppearance,
  forumAppearanceAssetOwner,
  forumAppearanceStorage,
} from "./forum-appearance.js";

export function ForumAppearanceEditor({
  personId,
  workspaceId,
}: Readonly<{
  personId: string;
  workspaceId: string;
}>) {
  const stored = useMemo(
    () => forumAppearanceStorage.load(personId, workspaceId),
    [personId, workspaceId],
  );
  const owner = useMemo(
    () => forumAppearanceAssetOwner(personId, workspaceId),
    [personId, workspaceId],
  );
  const [baseline, setBaseline] = useState(stored);
  const [draft, setDraft] = useState(stored);
  const [pending, setPending] = useState<ReadonlySet<string>>(() => new Set());
  const pendingRef = useRef(pending);
  pendingRef.current = pending;
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setBaseline(stored);
    setDraft(stored);
    pendingRef.current = new Set();
    setPending(pendingRef.current);
    setMessage(null);
    setError(null);
  }, [stored]);
  useEffect(
    () => () => {
      for (const assetId of pendingRef.current) {
        void deleteVisualImageAsset(assetId, owner).catch(() => undefined);
      }
    },
    [owner],
  );

  const dirty =
    JSON.stringify(draft) !== JSON.stringify(baseline) || pending.size > 0;

  function updateBackground(
    patch: Partial<ForumAppearance["background"]>,
  ): void {
    setDraft((current) => ({
      ...current,
      background: { ...current.background, ...patch },
    }));
    setMessage(null);
    setError(null);
  }

  async function chooseImages(source: "files" | "folder"): Promise<void> {
    if (busy) return;
    const remaining =
      draft.background.mode === "slideshow"
        ? VISUAL_SLIDESHOW_MAX_ASSETS -
          draft.background.slideshow.assetIds.length
        : 1;
    if (remaining <= 0) {
      setError(`论坛背景最多保存 ${VISUAL_SLIDESHOW_MAX_ASSETS} 张图片。`);
      return;
    }
    setBusy(true);
    setMessage(null);
    setError(null);
    const imported: string[] = [];
    try {
      const selection = await selectSystemFiles(
        source === "files"
          ? imagePickerRequest(draft.background.mode === "slideshow")
          : folderPickerRequest(),
      );
      if (selection.status === "cancelled") return;
      if (source === "files") {
        if (selection.items.length > remaining) {
          throw new Error("visual.slideshow_capacity_exceeded");
        }
        for (const item of selection.items) {
          const descriptor = await importVisualImageAsset(owner, item.item_ref);
          imported.push(descriptor.asset_id);
        }
      } else {
        const directory = selection.items[0];
        if (directory === undefined || selection.items.length !== 1) {
          throw new Error("visual.image_directory_selection_invalid");
        }
        const descriptors = await importVisualImageDirectory(
          owner,
          directory.item_ref,
          remaining,
        );
        imported.push(...descriptors.map((item) => item.asset_id));
      }
      replacePending(new Set([...pendingRef.current, ...imported]));
      updateBackground({
        mode: draft.background.mode === "slideshow" ? "slideshow" : "image",
        slideshow: {
          ...draft.background.slideshow,
          assetIds: mergeVisualImageAssetIdsForImport(
            draft.background.mode,
            draft.background.slideshow.assetIds,
            imported,
          ),
        },
      });
    } catch (caught) {
      await Promise.allSettled(
        imported.map((assetId) => deleteVisualImageAsset(assetId, owner)),
      );
      setError(importErrorMessage(source, caught));
    } finally {
      setBusy(false);
    }
  }

  function removeImage(assetId: string): void {
    const assetIds = draft.background.slideshow.assetIds.filter(
      (candidate) => candidate !== assetId,
    );
    updateBackground({
      mode: assetIds.length === 0 ? "color" : draft.background.mode,
      slideshow: { ...draft.background.slideshow, assetIds },
    });
  }

  async function save(): Promise<void> {
    if (!dirty || busy) return;
    setBusy(true);
    setMessage(null);
    setError(null);
    const obsolete = unreferencedVisualImageAssetIds(
      baseline.background.slideshow.assetIds,
      draft.background.slideshow.assetIds,
      pendingRef.current,
    );
    try {
      forumAppearanceStorage.save(personId, workspaceId, draft);
      replacePending(new Set(obsolete));
      const results = await Promise.allSettled(
        obsolete.map((assetId) => deleteVisualImageAsset(assetId, owner)),
      );
      const failed = failedVisualImageCleanupIds(obsolete, results);
      replacePending(new Set(failed));
      const saved = forumAppearanceStorage.load(personId, workspaceId);
      setBaseline(saved);
      setDraft(saved);
      setMessage(
        failed.length === 0
          ? "论坛外观已保存。"
          : "外观已保存，但缓存清理未完成，请再次保存重试。",
      );
    } catch {
      setError("论坛外观未保存，已导入图片仍保留在当前草稿中。");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="forum-appearance-editor" aria-label="论坛外观">
      <AppearancePreview
        appearance={draft.background}
        fallbackColor={defaultForumAppearance.background.color}
        label="论坛背景"
      />
      <AppearanceModeSegments
        label="论坛背景类型"
        appearance={draft.background}
        onChange={(mode) => {
          const next = transitionVisualBackgroundMode(draft.background, mode);
          updateBackground({ mode: next.mode, slideshow: next.slideshow });
        }}
      />
      <AppearanceColorField
        compact
        label="底色"
        value={draft.background.color}
        presets={appearanceBackgroundPresets}
        onChange={(color) => updateBackground({ color })}
      />
      <AppearanceColorField
        compact
        label="文字"
        value={draft.background.textColor}
        presets={appearanceTextPresets}
        onChange={(textColor) => updateBackground({ textColor })}
      />
      <AppearanceOpacityField
        label="图片透明度"
        value={draft.background.imageOpacity}
        onChange={(imageOpacity) => updateBackground({ imageOpacity })}
      />
      <div className="forum-appearance-editor__commands">
        <button
          type="button"
          disabled={busy}
          onClick={() => void chooseImages("files")}
          {...effectAttributes("press_feedback")}
        >
          <ImagePlus size={14} aria-hidden="true" />
          添加图片
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void chooseImages("folder")}
          {...effectAttributes("press_feedback")}
        >
          <FolderPlus size={14} aria-hidden="true" />
          导入图片文件夹
        </button>
      </div>
      {draft.background.slideshow.assetIds.length === 0 ? null : (
        <div className="forum-appearance-editor__assets">
          {draft.background.slideshow.assetIds.map((assetId, index) => (
            <div key={assetId}>
              <img
                src={visualImageAssetUrl(assetId)}
                alt={`论坛背景图片 ${index + 1}`}
              />
              <button
                type="button"
                aria-label={`移除论坛背景图片 ${index + 1}`}
                title="移除图片"
                onClick={() => removeImage(assetId)}
                {...effectAttributes("press_feedback")}
              >
                <Trash2 size={12} aria-hidden="true" />
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="forum-appearance-editor__slideshow">
        <label>
          <span>播放顺序</span>
          <select
            disabled={draft.background.mode !== "slideshow"}
            value={draft.background.slideshow.order}
            onChange={(event) =>
              updateBackground({
                slideshow: {
                  ...draft.background.slideshow,
                  order: event.currentTarget.value as "sequential" | "random",
                },
              })
            }
          >
            <option value="sequential">按列表顺序</option>
            <option value="random">随机顺序</option>
          </select>
        </label>
        <label>
          <span>切换间隔</span>
          <select
            disabled={draft.background.mode !== "slideshow"}
            value={draft.background.slideshow.intervalSeconds}
            onChange={(event) =>
              updateBackground({
                slideshow: {
                  ...draft.background.slideshow,
                  intervalSeconds: Number(event.currentTarget.value),
                },
              })
            }
          >
            <option value={30}>30 秒</option>
            <option value={60}>1 分钟</option>
            <option value={300}>5 分钟</option>
            <option value={900}>15 分钟</option>
            <option value={3600}>1 小时</option>
          </select>
        </label>
      </div>
      {error === null ? null : <p role="alert">{error}</p>}
      <footer>
        <span>{message ?? (dirty ? "外观尚未保存" : "论坛外观已保存")}</span>
        <button
          type="button"
          disabled={!dirty || busy}
          onClick={() => void save()}
          {...effectAttributes("press_feedback")}
        >
          <Save size={14} aria-hidden="true" />
          保存论坛外观
        </button>
      </footer>
    </section>
  );

  function replacePending(next: ReadonlySet<string>): void {
    pendingRef.current = next;
    setPending(next);
  }
}

function imagePickerRequest(multiple: boolean): SystemFilePickerRequest {
  return {
    request_id: `forum-background-${Date.now().toString(36)}`,
    mode: "files",
    multiple,
    recursive: false,
    title: multiple ? "添加论坛幻灯片图片" : "选择论坛背景图片",
    filters: [{ name: "图片", extensions: visualImageExtensions }],
    purpose: "forum.background.select",
  };
}

function folderPickerRequest(): SystemFilePickerRequest {
  return {
    request_id: `forum-background-folder-${Date.now().toString(36)}`,
    mode: "directories",
    multiple: false,
    recursive: false,
    title: "选择论坛背景图片文件夹（仅直接子级）",
    filters: [],
    purpose: "forum.background.select_directory",
  };
}

function importErrorMessage(
  source: "files" | "folder",
  caught: unknown,
): string {
  const code =
    typeof caught === "object" && caught !== null && "code" in caught
      ? (caught as { code?: unknown }).code
      : null;
  if (code === "visual_asset.directory_empty") {
    return "所选文件夹中没有合格图片。只读取直接子级中的 PNG、JPEG、WebP 或 GIF。";
  }
  if (code === "visual_asset.directory_capacity_exceeded") {
    return `合格图片超过剩余容量；最多保存 ${VISUAL_SLIDESHOW_MAX_ASSETS} 张。`;
  }
  return source === "folder"
    ? "图片文件夹未导入。只会复制直接子级中 16 MB 以内且内容有效的图片。"
    : "图片未导入。请选择 16 MB 以内且内容有效的 PNG、JPEG、WebP 或 GIF。";
}
