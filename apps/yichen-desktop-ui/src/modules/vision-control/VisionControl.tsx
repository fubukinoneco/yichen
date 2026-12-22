import {
  AppWindow,
  Camera,
  Monitor,
  Play,
  RefreshCw,
  Save,
  Settings2,
  Square,
  X,
} from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, useSyncExternalStore } from "react";
import { effectAttributes } from "../../design/effects.js";
import { publishNotification } from "../../notifications/notification-center.js";
import {
  beichenRuntime,
  type VisionControlCaptureTarget,
  type VisionControlTargetCatalog,
} from "../../platform/beichen-runtime.js";
import {
  clearVisionInputStatus,
  readInitialVisionInputStatus,
  readVisionInputStatus,
  subscribeVisionInputStatus,
  updateVisionInputAuthorization,
  visionInputScope,
} from "./input-authorization.js";
import {
  loadVisionControlSettings,
  saveVisionControlSettings,
  type VisionControlSettings,
  visionControlStorageKey,
} from "./settings.js";
import "./vision-control.css";

function useVisionSettings() {
  const [settings, setSettings] = useState<VisionControlSettings>(() =>
    loadVisionControlSettings(),
  );
  useEffect(() => {
    const refresh = () => setSettings(loadVisionControlSettings());
    const refreshFromStorage = (event: StorageEvent) => {
      if (event.key === visionControlStorageKey) refresh();
    };
    window.addEventListener("storage", refreshFromStorage);
    window.addEventListener("vision-control:changed", refresh);
    return () => {
      window.removeEventListener("storage", refreshFromStorage);
      window.removeEventListener("vision-control:changed", refresh);
    };
  }, []);
  return settings;
}

function emitChanged() {
  window.dispatchEvent(new Event("vision-control:changed"));
}

function selectedVisionTargetId(
  settings: Pick<
    VisionControlSettings,
    "captureObject" | "captureDisplayId" | "captureWindowId"
  >,
): string | null {
  return settings.captureObject === "window"
    ? settings.captureWindowId
    : settings.captureDisplayId;
}

async function applyVisionObservation(settings: VisionControlSettings, targetId: string) {
  await beichenRuntime.applyVisionSession(
    settings.captureObject,
    targetId,
    settings.conversationResolution,
  );
  clearVisionInputStatus();
}

async function stopVisionObservation() {
  await beichenRuntime.stopVisionSession();
  clearVisionInputStatus();
}

async function failClosedVisionActivation(
  settings: VisionControlSettings,
): Promise<void> {
  await stopVisionObservation().catch(() => {
    publishNotification({
      source: "视觉模块",
      message: "无法确认视觉会话已停止",
      level: "warning",
      durationMs: 5_000,
    });
  });
  try {
    saveVisionControlSettings({
      ...settings,
      enabled: false,
      sentinelEnabled: false,
      lastExitReason: "control_session_lost",
    });
    emitChanged();
  } catch {
    // A later read rejects persisted activation without the runtime marker.
  }
}

function visionControlExitMessage(
  reason: VisionControlSettings["lastExitReason"],
): string | null {
  if (reason === "target_unavailable") {
    return "捕捉目标已丢失，请重新开启视觉模块并选择目标。";
  }
  if (reason === "control_session_lost") {
    return "视觉会话已结束，请重新开启视觉模块。";
  }
  if (reason === "runtime_scope_changed") {
    return "视觉会话需要重新开启，请重新选择捕捉目标。";
  }
  return null;
}

function VisionComputerUsePermission({
  settings,
  transitioning,
}: Readonly<{ settings: VisionControlSettings; transitioning: boolean }>) {
  const labelId = useId();
  const descriptionId = useId();
  const input = useRef<HTMLInputElement>(null);
  const { session, pending, uncertain } = useSyncExternalStore(
    subscribeVisionInputStatus,
    readVisionInputStatus,
    readInitialVisionInputStatus,
  );
  const scope = settings.enabled && session?.target_kind === settings.captureObject &&
    session.target_id === selectedVisionTargetId(settings) &&
    session.resolution === settings.conversationResolution ? visionInputScope(session) : null;
  const authorized = scope !== null && session?.input_authorized === true;
  const grantSupported = scope !== null && session?.input_grant_supported === true;
  const inputReady = scope !== null && session?.input_supported === true;
  const statusUncertain = settings.enabled && uncertain;
  useEffect(() => {
    if (input.current) input.current.indeterminate = statusUncertain;
  }, [statusUncertain]);

  let description = "当前无法安全授权操作，仍可观察。";
  if (!settings.enabled) description = "尚未选择运行中的捕捉目标。";
  else if (pending && scope) description = "正在确认授权状态…";
  else if (statusUncertain) description = "未能确认当前授权状态。";
  else if (authorized && !inputReady) description = "此目标已批准，电脑操作尚未就绪。";
  else if (authorized && session?.input_active) description = "北辰中枢（AI）正在操作此目标。";
  else if (authorized) description = session?.input_stop_reason
    ? "北辰中枢（AI）已停止操作，但仍有操作权限。若要取消权限，请撤销授权。"
    : "已授权，尚未开始操作。";
  else if (grantSupported) description = inputReady ? "未授权。" : "未授权，电脑操作尚未就绪。";

  const update = async (value: boolean) => {
    if (!scope || transitioning) return;
    if (await updateVisionInputAuthorization(scope, value) === "unchanged") {
      publishNotification({
        source: "视觉模块",
        message: "Computer Use 授权状态未变更",
        level: "warning",
        durationMs: 5_000,
      });
    }
  };
  return (
    <label className="vision-control-permission">
      <span>
        <span id={labelId}>允许北辰中枢（AI）操作所选窗口或屏幕（Computer Use）</span>
        <small id={descriptionId} role="status">{description}</small>
      </span>
      <input
        type="checkbox"
        ref={input}
        checked={authorized}
        disabled={transitioning || pending || (!authorized && (!grantSupported || statusUncertain))}
        onChange={(event) => void update(event.currentTarget.checked)}
        aria-labelledby={labelId}
        aria-describedby={descriptionId}
      />
    </label>
  );
}

export function VisionControlSidebar({
  onOpenFullPage,
}: Readonly<{ onOpenFullPage: () => void }>) {
  const settings = useVisionSettings();
  const [dialogOpen, setDialogOpen] = useState(false);
  const [transitioning, setTransitioning] = useState(false);

  const confirmStart = async (
    patch: Partial<VisionControlSettings>,
  ): Promise<boolean> => {
    const next = {
      ...settings,
      ...patch,
      enabled: true,
      lastExitReason: null,
    };
    const targetId = selectedVisionTargetId(next);
    if (targetId === null) return false;
    setTransitioning(true);
    try {
      await applyVisionObservation(next, targetId);
      saveVisionControlSettings(next);
      emitChanged();
      return true;
    } catch {
      await failClosedVisionActivation(settings);
      publishNotification({
        source: "视觉模块",
        message: "视觉模块未能启动，请刷新目标后重试",
        level: "error",
        durationMs: 5_000,
      });
      return false;
    } finally {
      setTransitioning(false);
    }
  };

  const stop = async () => {
    setTransitioning(true);
    try {
      await stopVisionObservation();
      saveVisionControlSettings({
        ...settings,
        enabled: false,
        sentinelEnabled: false,
      });
      emitChanged();
    } catch {
      publishNotification({
        source: "视觉模块",
        message: "视觉会话尚未停止，请重试",
        level: "error",
        durationMs: 5_000,
      });
    } finally {
      setTransitioning(false);
    }
  };

  const updateInline = async (patch: Partial<VisionControlSettings>) => {
    const next = { ...loadVisionControlSettings(), ...patch };
    if (transitioning) return;
    setTransitioning(true);
    try {
      const targetId = selectedVisionTargetId(next);
      if (next.enabled && patch.conversationResolution !== undefined && targetId) {
        await applyVisionObservation(next, targetId);
      }
      saveVisionControlSettings(next);
      emitChanged();
    } catch {
      await failClosedVisionActivation(next);
      publishNotification({ source: "视觉模块", message: "视觉设置未能更新，请重新开启", level: "error", durationMs: 5_000 });
    } finally {
      setTransitioning(false);
    }
  };

  return (
    <section
      className="sidebar-surface vision-control-sidebar"
      aria-label="视觉模块"
    >
      <header className="sidebar-heading">
        <Camera size={20} aria-hidden={true} />
        <div>
          <h1>视觉模块</h1>
          <p>桌面画面</p>
        </div>
      </header>
      <dl className="vision-control-summary">
        <div>
          <dt>模块状态</dt>
          <dd data-on={settings.enabled}>
            {settings.enabled ? "已启用" : "未启用"}
          </dd>
        </div>
        {settings.enabled ? (
          <div>
            <dt>捕捉目标</dt>
            <dd>
              {settings.captureObject === "window"
                ? (settings.captureWindowTitle ?? "应用窗口")
                : (settings.captureDisplayTitle ?? "显示器")}
            </dd>
          </div>
        ) : null}
      </dl>
      {visionControlExitMessage(settings.lastExitReason) ? (
        <p className="vision-control-target-warning" role="status">
          {visionControlExitMessage(settings.lastExitReason)}
        </p>
      ) : null}
      <VisionComputerUsePermission settings={settings} transitioning={transitioning} />
      <div className="vision-control-sidebar-actions">
        <button
          className="sidebar-primary-command"
          type="button"
          onClick={() => setDialogOpen(true)}
          disabled={transitioning}
          {...effectAttributes("press_feedback")}
        >
          {settings.enabled ? (
            <Settings2 size={16} aria-hidden={true} />
          ) : (
            <Play size={16} aria-hidden={true} />
          )}
          {settings.enabled ? "重新配置" : "开启视觉模块"}
        </button>
        {settings.enabled ? (
          <button
            className="sidebar-secondary-command"
            type="button"
            onClick={() => void stop()}
            disabled={transitioning}
            {...effectAttributes("press_feedback")}
          >
            <Square size={16} aria-hidden={true} />
            停止视觉模块
          </button>
        ) : null}
      </div>
      {settings.enabled ? (
        <div className="vision-control-sidebar-controls">
          <label>
            <span>对话分辨率</span>
            <select
              value={settings.conversationResolution}
              onChange={(event) =>
                updateInline({
                  conversationResolution: event.currentTarget
                    .value as VisionControlSettings["conversationResolution"],
                })
              }
            >
              <option value="720p">720p</option>
              <option value="1080p">1080p</option>
              <option value="2k">2K</option>
              <option value="4k">4K</option>
            </select>
          </label>
          <label className="vision-control-sidebar-toggle">
            <span>在对话中显示视觉截图</span>
            <input
              type="checkbox"
              checked={settings.showCaptureInConversation}
              onChange={(event) =>
                updateInline({
                  showCaptureInConversation: event.currentTarget.checked,
                })
              }
            />
          </label>
          <label className="vision-control-sidebar-toggle">
            <span>主动轮询</span>
            <input
              type="checkbox"
              checked={settings.sentinelEnabled}
              onChange={(event) =>
                updateInline({ sentinelEnabled: event.currentTarget.checked })
              }
            />
          </label>
          {settings.sentinelEnabled ? (
            <>
              <label>
                <span>轮询间隔（秒）</span>
                <input
                  type="number"
                  min={5}
                  step={1}
                  value={settings.sentinelIntervalSeconds}
                  onChange={(event) =>
                    updateInline({
                      sentinelIntervalSeconds: Math.max(
                        5,
                        Number(event.currentTarget.value),
                      ),
                    })
                  }
                />
              </label>
              <label>
                <span>轮询分辨率</span>
                <select
                  value={settings.sentinelResolution}
                  onChange={(event) =>
                    updateInline({
                      sentinelResolution: event.currentTarget
                        .value as VisionControlSettings["sentinelResolution"],
                    })
                  }
                >
                  <option value="720p">720p</option>
                  <option value="1080p">1080p</option>
                  <option value="2k">2K</option>
                  <option value="4k">4K</option>
                </select>
              </label>
            </>
          ) : null}
        </div>
      ) : null}
      <button
        className="sidebar-primary-command"
        type="button"
        onClick={() => onOpenFullPage()}
        {...effectAttributes("press_feedback")}
      >
        <Settings2 size={16} aria-hidden={true} />
        打开完整设置
      </button>
      {dialogOpen ? (
        <VisionCaptureTargetDialog
          action={settings.enabled ? "reconfigure" : "start"}
          onCancel={() => setDialogOpen(false)}
          onConfirm={confirmStart}
        />
      ) : null}
    </section>
  );
}

export function VisionControlPage() {
  const settings = useVisionSettings();
  const [editing, setEditing] = useState<VisionControlSettings>(settings);
  const [configurationOpen, setConfigurationOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [transitioning, setTransitioning] = useState(false);
  useEffect(() => setEditing(settings), [settings]);
  const update = <K extends keyof VisionControlSettings>(
    key: K,
    value: VisionControlSettings[K],
  ) => setEditing((current) => ({ ...current, [key]: value }));

  const applyConfiguration = async (
    patch: Partial<VisionControlSettings>,
  ): Promise<boolean> => {
    const next = {
      ...editing,
      ...patch,
      enabled: true,
      lastExitReason: null,
    };
    const targetId = selectedVisionTargetId(next);
    if (targetId === null) return false;
    setTransitioning(true);
    try {
      await applyVisionObservation(next, targetId);
      saveVisionControlSettings(next);
      emitChanged();
      return true;
    } catch {
      await failClosedVisionActivation(settings);
      publishNotification({
        source: "视觉模块",
        message: "视觉模块未能启动，请刷新目标后重试",
        level: "error",
        durationMs: 5_000,
      });
      return false;
    } finally {
      setTransitioning(false);
    }
  };

  const save = async () => {
    setSaving(true);
    const next = {
      ...editing,
      enabled: settings.enabled,
      captureObject: settings.captureObject,
      captureDisplayId: settings.captureDisplayId,
      captureDisplayTitle: settings.captureDisplayTitle,
      captureWindowId: settings.captureWindowId,
      captureWindowTitle: settings.captureWindowTitle,
      lastExitReason: settings.lastExitReason,
    };
    try {
      const targetId = selectedVisionTargetId(next);
      if (next.enabled && targetId && next.conversationResolution !== settings.conversationResolution) {
        await applyVisionObservation(next, targetId);
      }
      saveVisionControlSettings(next);
      emitChanged();
    } catch {
      await failClosedVisionActivation(settings);
      publishNotification({ source: "视觉模块", message: "视觉设置未能保存，请重新开启", level: "error", durationMs: 5_000 });
    } finally {
      setSaving(false);
    }
  };

  const stop = async () => {
    setTransitioning(true);
    try {
      await stopVisionObservation();
      saveVisionControlSettings({
        ...settings,
        enabled: false,
        sentinelEnabled: false,
      });
      emitChanged();
    } catch {
      publishNotification({
        source: "视觉模块",
        message: "视觉会话尚未停止，请重试",
        level: "error",
        durationMs: 5_000,
      });
    } finally {
      setTransitioning(false);
    }
  };

  return (
    <section
      className="system-surface vision-control-page"
      aria-labelledby="vision-control-title"
    >
      <header className="component-catalog-heading">
        <div>
          <h1 id="vision-control-title">视觉模块</h1>
          <p>视觉捕捉与主动轮询</p>
        </div>
        <span
          data-state={settings.enabled ? "enabled" : "disabled"}
          className="vision-control-status-chip"
        >
          {settings.enabled ? "运行中" : "已停用"}
        </span>
      </header>
      <div className="vision-control-settings">
        <section className="vision-control-settings-section">
          <h2>运行状态</h2>
          <div className="system-setting-row">
            <span>
              <strong>捕捉目标</strong>
              <small>
                {settings.enabled
                  ? settings.captureObject === "window"
                    ? `应用窗口：${settings.captureWindowTitle ?? "目标不可用"}`
                    : `显示器：${settings.captureDisplayTitle ?? "目标不可用"}`
                  : "开启时选择当前显示器或应用窗口"}
              </small>
            </span>
          </div>
          <VisionComputerUsePermission settings={settings} transitioning={saving || transitioning} />
          {visionControlExitMessage(settings.lastExitReason) ? (
            <p className="vision-control-target-warning" role="status">
              {visionControlExitMessage(settings.lastExitReason)}
            </p>
          ) : null}
          <div className="vision-control-runtime-actions">
            <button
              className="surface-command"
              type="button"
              onClick={() => setConfigurationOpen(true)}
              disabled={transitioning}
              {...effectAttributes("press_feedback")}
            >
              {settings.enabled ? (
                <Settings2 size={16} aria-hidden={true} />
              ) : (
                <Play size={16} aria-hidden={true} />
              )}
              {settings.enabled ? "重新配置" : "开启视觉模块"}
            </button>
            {settings.enabled ? (
              <button
                className="vision-control-stop-command"
                type="button"
                onClick={() => void stop()}
                disabled={transitioning}
                {...effectAttributes("press_feedback")}
              >
                <Square size={16} aria-hidden={true} />
                停止视觉模块
              </button>
            ) : null}
          </div>
        </section>
        <section className="vision-control-settings-section">
          <h2>截图与轮询</h2>
          <label className="system-setting-row">
            <span>
              <strong>对话标准分辨率</strong>
              <small>用户对话触发的当前画面。</small>
            </span>
            <select
              value={editing.conversationResolution}
              onChange={(event) =>
                update(
                  "conversationResolution",
                  event.currentTarget
                    .value as VisionControlSettings["conversationResolution"],
                )
              }
            >
              <option value="720p">720p</option>
              <option value="1080p">1080p</option>
              <option value="2k">2K</option>
              <option value="4k">4K</option>
            </select>
          </label>
          <label className="system-setting-row">
            <span>
              <strong>在对话中显示视觉截图</strong>
              <small>关闭时画面仅作为模型上下文，不显示在对话历史中。</small>
            </span>
            <input
              type="checkbox"
              checked={editing.showCaptureInConversation}
              onChange={(event) =>
                update("showCaptureInConversation", event.currentTarget.checked)
              }
            />
          </label>
          <label className="system-setting-row">
            <span>
              <strong>主动轮询</strong>
              <small>按设置的间隔向北辰中枢（AI）发送单独的视觉请求。</small>
            </span>
            <input
              type="checkbox"
              checked={editing.sentinelEnabled}
              onChange={(event) =>
                update("sentinelEnabled", event.currentTarget.checked)
              }
            />
          </label>
          {editing.sentinelEnabled ? (
            <>
              <label className="system-setting-row">
                <span>
                  <strong>轮询间隔（秒）</strong>
                  <small>每次主动视觉请求之间的等待时间。</small>
                </span>
                <input
                  type="number"
                  min={5}
                  step={1}
                  value={editing.sentinelIntervalSeconds}
                  onChange={(event) =>
                    update(
                      "sentinelIntervalSeconds",
                      Math.max(5, Number(event.currentTarget.value)),
                    )
                  }
                />
              </label>
              <label className="system-setting-row">
                <span>
                  <strong>主动轮询分辨率</strong>
                  <small>主动请求附带画面的分辨率。</small>
                </span>
                <select
                  value={editing.sentinelResolution}
                  onChange={(event) =>
                    update(
                      "sentinelResolution",
                      event.currentTarget
                        .value as VisionControlSettings["sentinelResolution"],
                    )
                  }
                >
                  <option value="720p">720p</option>
                  <option value="1080p">1080p</option>
                  <option value="2k">2K</option>
                  <option value="4k">4K</option>
                </select>
              </label>
            </>
          ) : null}
        </section>
        <section className="vision-control-settings-section">
          <h2>截图缓存清理</h2>
          <label className="system-setting-row">
            <span>
              <strong>缓存上限（张）</strong>
              <small>超过上限时开始自动清理。</small>
            </span>
            <input
              type="number"
              min={1}
              max={10}
              step={1}
              value={editing.cacheMaxFiles}
              onChange={(event) =>
                update(
                  "cacheMaxFiles",
                  Math.min(10, Math.max(1, Number(event.currentTarget.value))),
                )
              }
            />
          </label>
          <label className="system-setting-row">
            <span>
              <strong>每次清理数量（张）</strong>
              <small>超过上限后一次性清理该数量，保留少量冗余。</small>
            </span>
            <input
              type="number"
              min={1}
              step={1}
              value={editing.cacheCleanupCount}
              onChange={(event) =>
                update(
                  "cacheCleanupCount",
                  Math.min(
                    editing.cacheMaxFiles,
                    Math.max(1, Number(event.currentTarget.value)),
                  ),
                )
              }
            />
          </label>
        </section>
        <section className="vision-control-settings-section">
          <h2>提示词</h2>
          <label className="system-setting-row vision-control-text-row">
            <span>
              <strong>被动提示词</strong>
              <small>用户主动对话时附带在用户输入上方。</small>
            </span>
            <textarea
              rows={3}
              value={editing.passivePrompt}
              onChange={(event) =>
                update("passivePrompt", event.currentTarget.value)
              }
            />
          </label>
          <label className="system-setting-row vision-control-text-row">
            <span>
              <strong>主动提示词</strong>
              <small>
                主动轮询时附带；请在提示词中说明截图是当前视觉内容。
              </small>
            </span>
            <textarea
              rows={3}
              value={editing.activePrompt}
              onChange={(event) =>
                update("activePrompt", event.currentTarget.value)
              }
            />
          </label>
        </section>
        <div className="vision-control-settings-actions">
          <button
            className="surface-command"
            type="button"
            onClick={() => void save()}
            disabled={saving}
            {...effectAttributes("press_feedback")}
          >
            <Save size={16} aria-hidden={true} />
            {saving ? "正在保存" : "保存设置"}
          </button>
        </div>
      </div>
      {configurationOpen ? (
        <VisionCaptureTargetDialog
          action={settings.enabled ? "reconfigure" : "start"}
          onCancel={() => setConfigurationOpen(false)}
          onConfirm={applyConfiguration}
        />
      ) : null}
    </section>
  );
}

function VisionCaptureTargetDialog({
  action,
  onConfirm,
  onCancel,
}: Readonly<{
  action: "start" | "reconfigure";
  onConfirm: (patch: Partial<VisionControlSettings>) => Promise<boolean>;
  onCancel: () => void;
}>) {
  const [captureObject, setCaptureObject] = useState<
    "display" | "window" | null
  >(null);
  const [captureDisplayId, setCaptureDisplayId] = useState<string | null>(null);
  const [captureWindowId, setCaptureWindowId] = useState<string | null>(null);
  const [catalog, setCatalog] = useState<VisionControlTargetCatalog | null>(
    null,
  );
  const [loading, setLoading] = useState(true);
  const [confirming, setConfirming] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const applyCatalog = useCallback((next: VisionControlTargetCatalog) => {
    setCatalog(next);
    setCaptureDisplayId((selected) =>
      next.displays.some((target) => target.target_id === selected)
        ? selected
        : null,
    );
    setCaptureWindowId((selected) =>
      next.windows.some((target) => target.target_id === selected)
        ? selected
        : null,
    );
  }, []);

  const refreshTargets = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      applyCatalog(await beichenRuntime.listVisionControlTargets());
    } catch {
      setError("无法读取当前显示器和应用窗口，请稍后重试。");
    } finally {
      setLoading(false);
    }
  }, [applyCatalog]);

  useEffect(() => {
    void refreshTargets();
  }, [refreshTargets]);

  const selectedTargetId =
    captureObject === "display" ? captureDisplayId : captureWindowId;
  const selectedWindow = catalog?.windows.find(
    (target) => target.target_id === captureWindowId,
  );
  const selectedDisplay = catalog?.displays.find(
    (target) => target.target_id === captureDisplayId,
  );

  const confirm = async () => {
    if (
      captureObject === null ||
      selectedTargetId === null ||
      confirming
    ) {
      return;
    }
    setConfirming(true);
    setError(null);
    let completed = false;
    try {
      await beichenRuntime.validateVisionControlTarget(
        captureObject,
        selectedTargetId,
      );
      const accepted = await onConfirm({
        captureObject,
        captureDisplayId: captureObject === "display" ? captureDisplayId : null,
        captureDisplayTitle:
          captureObject === "display" ? (selectedDisplay?.label ?? null) : null,
        captureWindowId: captureObject === "window" ? captureWindowId : null,
        captureWindowTitle:
          captureObject === "window" ? (selectedWindow?.label ?? null) : null,
        lastExitReason: null,
      });
      if (accepted) {
        completed = true;
        setConfirming(false);
        onCancel();
      } else {
        setError("设置未能生效，请检查所选目标后重试。");
      }
    } catch {
      await refreshTargets();
      setError("所选目标已经不可用，请重新选择。");
    } finally {
      if (!completed) setConfirming(false);
    }
  };

  return (
    <div className="vision-control-dialog-backdrop">
      <div
        className="vision-control-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="vision-control-dialog-title"
      >
        <header className="vision-control-dialog-header">
          <h2 id="vision-control-dialog-title">
            {action === "start" ? "开启视觉模块" : "重新配置视觉模块"}
          </h2>
          <button
            type="button"
            onClick={onCancel}
            aria-label="关闭"
            {...effectAttributes("press_feedback")}
          >
            <X size={16} aria-hidden={true} />
          </button>
        </header>
        <fieldset className="vision-control-dialog-step">
          <legend>
            <span>1</span>
            捕捉范围
          </legend>
          <div className="vision-control-choice-grid">
            <label data-selected={captureObject === "display"}>
              <input
                type="radio"
                name="capture-object"
                checked={captureObject === "display"}
                onChange={() => {
                  setCaptureObject("display");
                  setCaptureDisplayId(null);
                  setCaptureWindowId(null);
                }}
              />
              <Monitor size={18} aria-hidden={true} />
              <span>
                <strong>显示器</strong>
                <small>捕捉整块显示区域。</small>
              </span>
            </label>
            <label data-selected={captureObject === "window"}>
              <input
                type="radio"
                name="capture-object"
                checked={captureObject === "window"}
                onChange={() => {
                  setCaptureObject("window");
                  setCaptureDisplayId(null);
                  setCaptureWindowId(null);
                }}
              />
              <AppWindow size={18} aria-hidden={true} />
              <span>
                <strong>应用窗口</strong>
                <small>窗口关闭时自动退出。</small>
              </span>
            </label>
          </div>
        </fieldset>
        <fieldset
          className="vision-control-dialog-step"
          disabled={captureObject === null}
        >
          <legend>
            <span>2</span>
            捕捉目标
          </legend>
          <div className="vision-control-dialog-refresh-row">
            <span>{loading ? "正在读取当前目标…" : "当前系统可用目标"}</span>
            <button
              type="button"
              onClick={() => void refreshTargets()}
              aria-label="刷新捕捉目标"
              title="刷新捕捉目标"
              disabled={loading}
              {...effectAttributes("press_feedback")}
            >
              <RefreshCw size={16} aria-hidden={true} />
            </button>
          </div>
          {captureObject === "display" ? (
            <label className="vision-control-target-picker">
              <span>显示器</span>
              <select
                value={captureDisplayId ?? ""}
                onChange={(event) =>
                  setCaptureDisplayId(event.currentTarget.value || null)
                }
                disabled={loading || (catalog?.displays.length ?? 0) === 0}
              >
                <option value="">
                  {(catalog?.displays.length ?? 0) === 0
                    ? "没有可用显示器"
                    : "请选择显示器"}
                </option>
                {catalog?.displays.map((target) => (
                  <CaptureTargetOption key={target.target_id} target={target} />
                ))}
              </select>
            </label>
          ) : null}
          {captureObject === "window" ? (
            <label className="vision-control-target-picker">
              <span>应用窗口</span>
              <select
                value={captureWindowId ?? ""}
                onChange={(event) =>
                  setCaptureWindowId(event.currentTarget.value || null)
                }
                disabled={loading || (catalog?.windows.length ?? 0) === 0}
              >
                <option value="">
                  {(catalog?.windows.length ?? 0) === 0
                    ? "没有可用应用窗口"
                    : "请选择应用窗口"}
                </option>
                {catalog?.windows.map((target) => (
                  <CaptureTargetOption key={target.target_id} target={target} />
                ))}
              </select>
            </label>
          ) : null}
        </fieldset>
        {error ? (
          <p className="vision-control-dialog-error" role="alert">
            {error}
          </p>
        ) : null}
        <footer className="vision-control-dialog-actions">
          <button
            type="button"
            onClick={onCancel}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="button"
            className="surface-command"
            onClick={() => void confirm()}
            disabled={
              captureObject === null ||
              selectedTargetId === null ||
              loading ||
              confirming
            }
            {...effectAttributes("press_feedback")}
          >
            <Play size={16} aria-hidden={true} />
            {confirming
              ? "正在确认"
              : action === "start"
                ? "启动视觉模块"
                : "应用并重新启动"}
          </button>
        </footer>
      </div>
    </div>
  );
}

function CaptureTargetOption({
  target,
}: Readonly<{ target: VisionControlCaptureTarget }>) {
  const size = `${target.bounds.width}×${target.bounds.height}`;
  const process =
    target.kind === "window" && target.process_id !== undefined
      ? ` · PID ${target.process_id}`
      : "";
  return (
    <option value={target.target_id}>
      {target.label} · {size}
      {process}
    </option>
  );
}
