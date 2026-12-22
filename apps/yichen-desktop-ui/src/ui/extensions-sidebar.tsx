import { Camera, Puzzle, RotateCcw, Save, ScanFace } from "lucide-react";
import {
  type FormEvent,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useState,
  useSyncExternalStore,
} from "react";

import { effectAttributes } from "../design/effects.js";
import type { AiAvatarMode, AiAvatarSettings } from "../modules/ai-avatar/contracts.js";
import { commitAiAvatarAndLive2dSettings } from "../modules/ai-avatar/live2d-compatibility.js";
import {
  aiAvatarRuntimeControlRevision,
  readAiAvatarRuntimeActivation,
  subscribeAiAvatarRuntimeActivation,
} from "../modules/ai-avatar/runtime-activation.js";
import {
  AI_AVATAR_SETTINGS_EVENT,
  type AiAvatarSettingsEventDetail,
  aiAvatarSettingsStorageKey,
  loadAiAvatarSettings,
} from "../modules/ai-avatar/settings.js";
import { loadLive2dSettings } from "../modules/live2d/settings.js";
import { VisionControlSidebar } from "../modules/vision-control/index.js";

const extensionTabs = [
  { page: "vision", label: "视觉模块", icon: Camera },
  { page: "avatar", label: "AI 形象", icon: ScanFace },
] as const;

type ExtensionPage = (typeof extensionTabs)[number]["page"];

export function ExtensionsSidebar({
  personId,
  avatarAvailable,
  onOpenFullPage,
}: Readonly<{
  personId: string | null;
  avatarAvailable: boolean;
  onOpenFullPage: () => void;
}>) {
  const id = useId();
  const [page, setPage] = useState<ExtensionPage>("vision");
  const [avatarVisited, setAvatarVisited] = useState(false);

  function selectPage(next: ExtensionPage) {
    setPage(next);
    if (next === "avatar") setAvatarVisited(true);
  }

  return (
    <section className="sidebar-surface native-extensions-sidebar" aria-labelledby={`${id}-title`}>
      <header className="sidebar-heading">
        <Puzzle size={18} aria-hidden="true" />
        <h1 id={`${id}-title`}>北辰中枢：屏幕视觉与形象</h1>
      </header>
      <div
        className="native-extensions-tabs"
        role="tablist"
        aria-labelledby={`${id}-title`}
        onKeyDown={(event) => {
          const next = event.key === "Home" ? "vision"
            : event.key === "End" ? "avatar"
              : event.key === "ArrowLeft" || event.key === "ArrowRight"
                ? (page === "vision" ? "avatar" : "vision")
                : null;
          if (next === null) return;
          event.preventDefault();
          selectPage(next);
          event.currentTarget.querySelector<HTMLButtonElement>(`[data-page="${next}"]`)?.focus();
        }}
      >
        {extensionTabs.map(({ page: target, label, icon: Icon }) => (
          <button
            key={target}
            id={`${id}-${target}-tab`}
            data-page={target}
            type="button"
            role="tab"
            aria-selected={page === target}
            aria-controls={`${id}-${target}-panel`}
            tabIndex={page === target ? 0 : -1}
            onClick={() => selectPage(target)}
            {...effectAttributes("press_feedback")}
          >
            <Icon size={15} aria-hidden="true" />
            <span>{label}</span>
          </button>
        ))}
      </div>
      <div
        className="native-extensions-panel"
        id={`${id}-vision-panel`}
        role="tabpanel"
        aria-labelledby={`${id}-vision-tab`}
        hidden={page !== "vision"}
      >
        {page === "vision" ? <VisionControlSidebar onOpenFullPage={onOpenFullPage} /> : null}
      </div>
      <div
        className="native-extensions-panel"
        id={`${id}-avatar-panel`}
        role="tabpanel"
        aria-labelledby={`${id}-avatar-tab`}
        hidden={page !== "avatar"}
      >
        {!avatarVisited ? null : !avatarAvailable ? (
          <p className="native-extensions-status" role="status">当前模式未启用 AI 形象。</p>
        ) : personId === null ? (
          <p className="sidebar-error" role="alert">当前无法确认登录身份，暂时不能更改 AI 形象。</p>
        ) : (
          <AiAvatarQuickSettings key={personId} personId={personId} />
        )}
      </div>
    </section>
  );
}

type QuickAvatarFields = Pick<AiAvatarSettings, "enabled" | "selectedMode" | "alwaysOnTop">;
type QuickAvatarPatch = Partial<QuickAvatarFields>;

function quickAvatarChanges(base: QuickAvatarFields, next: QuickAvatarFields): QuickAvatarPatch {
  return {
    ...(next.enabled !== base.enabled ? { enabled: next.enabled } : {}),
    ...(next.selectedMode !== base.selectedMode ? { selectedMode: next.selectedMode } : {}),
    ...(next.alwaysOnTop !== base.alwaysOnTop ? { alwaysOnTop: next.alwaysOnTop } : {}),
  };
}

function AiAvatarQuickSettings({ personId }: Readonly<{ personId: string }>) {
  const [committed, setCommitted] = useState(() => loadAiAvatarSettings(personId));
  const [draft, setDraft] = useState<QuickAvatarPatch>({});
  const [saveError, setSaveError] = useState<string | null>(null);
  const value = { ...committed, ...draft };
  const dirty = Object.keys(draft).length > 0;

  useEffect(() => {
    const receive = (settings: AiAvatarSettings) => {
      setCommitted(settings);
      setDraft((current) => quickAvatarChanges(settings, { ...settings, ...current }));
    };
    const onSettings = (event: Event) => {
      const change = (event as CustomEvent<AiAvatarSettingsEventDetail>).detail;
      if (change?.personId === personId) receive(change.settings);
    };
    const storageKey = aiAvatarSettingsStorageKey(personId);
    const onStorage = (event: StorageEvent) => {
      if (event.key === storageKey || event.key === null) receive(loadAiAvatarSettings(personId));
    };
    window.addEventListener(AI_AVATAR_SETTINGS_EVENT, onSettings);
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener(AI_AVATAR_SETTINGS_EVENT, onSettings);
      window.removeEventListener("storage", onStorage);
    };
  }, [personId]);

  const subscribe = useCallback((notify: () => void) =>
    subscribeAiAvatarRuntimeActivation((owner) => {
      if (owner === personId) notify();
    }), [personId]);
  const activation = useSyncExternalStore(subscribe, () => readAiAvatarRuntimeActivation(personId), () => null);
  const controlRevision = useMemo(() => aiAvatarRuntimeControlRevision(committed), [committed]);
  const runtimeStatus = activation?.phase === "transitioning" ? "正在应用形象设置"
    : activation?.phase === "cleanup_failed" ? "形象关闭未完成"
      : committed.enabled && (activation?.phase !== "active" || activation.controlRevision !== controlRevision)
        ? "AI 形象尚未就绪"
        : null;

  function update(patch: QuickAvatarPatch) {
    setDraft((current) => quickAvatarChanges(committed, { ...committed, ...current, ...patch }));
    setSaveError(null);
  }

  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!dirty) return;
    try {
      const latest = loadAiAvatarSettings(personId);
      const next = { ...latest, ...draft };
      // Merge only the quick controls, preserving the detailed avatar settings.
      const saved = Object.keys(quickAvatarChanges(latest, next)).length === 0 ? latest
        : commitAiAvatarAndLive2dSettings(personId, next, loadLive2dSettings(personId), undefined, "avatar").payload.settings;
      setCommitted(saved);
      setDraft({});
      setSaveError(null);
    } catch (error) {
      const message = error instanceof Error ? error.message : "";
      setSaveError(message.startsWith("ai_avatar.runtime_not_ready")
        ? "所选形象模式不可用，设置未保存。"
        : "无法保存 AI 形象设置。");
    }
  }

  return (
    <form className="native-extensions-avatar" onSubmit={save}>
      <label className="native-extensions-row">
        <span>启用 AI 形象</span>
        <input type="checkbox" role="switch" checked={value.enabled}
          onChange={(event) => update({ enabled: event.currentTarget.checked })} />
      </label>
      <label className="native-extensions-row">
        <span>形象模式</span>
        <select value={value.selectedMode}
          onChange={(event) => update({ selectedMode: event.currentTarget.value as AiAvatarMode })}>
          <option value="live2d">Live2D</option>
          <option value="vrm3d">3D 模型</option>
          <option value="desktopPet">桌宠</option>
        </select>
      </label>
      <label className="native-extensions-row">
        <span>始终置顶</span>
        <input type="checkbox" role="switch" checked={value.alwaysOnTop}
          onChange={(event) => update({ alwaysOnTop: event.currentTarget.checked })} />
      </label>
      {runtimeStatus ? <p className="native-extensions-status" role="status">{runtimeStatus}</p> : null}
      {saveError ? <p className="sidebar-error" role="alert">{saveError}</p> : null}
      {dirty ? (
        <div className="native-extensions-save-actions">
          <button type="button" onClick={() => { setDraft({}); setSaveError(null); }}
            {...effectAttributes("press_feedback")}>
            <RotateCcw size={15} aria-hidden="true" /> 取消
          </button>
          <button type="submit" className="native-extensions-save" {...effectAttributes("press_feedback")}>
            <Save size={15} aria-hidden="true" /> 保存设置
          </button>
        </div>
      ) : null}
    </form>
  );
}
