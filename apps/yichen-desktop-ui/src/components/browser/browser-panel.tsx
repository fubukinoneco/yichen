import {
  ExternalLink,
  Globe2,
  LoaderCircle,
  Plus,
  RotateCw,
  X,
} from "lucide-react";
import { useEffect, useState } from "react";

import type {
  BrowserInstanceSnapshot,
  BrowserRuntimeSnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import { publishNotification } from "../../notifications/notification-center.js";
import {
  browserRuntime,
  normalizeBrowserAddress,
} from "../../platform/browser-runtime.js";

type BrowserPanelState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "ready"; snapshot: BrowserRuntimeSnapshot }>
  | Readonly<{ phase: "failed"; message: string }>;

export function BrowserPanel({
  enabled,
  onOpenBrowserWindow,
  onCloseBrowserWindow,
  compact = false,
}: Readonly<{
  enabled: boolean;
  onOpenBrowserWindow: (instance: BrowserInstanceSnapshot) => void;
  onCloseBrowserWindow?: ((browserInstanceId: string) => void) | undefined;
  compact?: boolean | undefined;
}>) {
  const [state, setState] = useState<BrowserPanelState>({ phase: "loading" });
  const [draftUrl, setDraftUrl] = useState("https://example.com");
  const [busy, setBusy] = useState(false);
  const [operationError, setOperationError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    if (!enabled) {
      setState({
        phase: "failed",
        message: "浏览器只在个人模式或混合模式的本机个人端可用",
      });
      return () => {
        active = false;
      };
    }
    setState({ phase: "loading" });
    void browserRuntime
      .snapshot()
      .then((snapshot) => {
        if (active) setState({ phase: "ready", snapshot });
      })
      .catch(() => {
        if (active) {
          setState({ phase: "failed", message: "浏览器模块暂时不可用" });
          publishNotification({
            source: "浏览器",
            message: "浏览器模块暂时不可用",
            level: "error",
          });
        }
      });
    return () => {
      active = false;
    };
  }, [enabled]);

  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let unsubscribe: (() => void) | null = null;
    void browserRuntime
      .subscribe((snapshot) => {
        if (active) setState({ phase: "ready", snapshot });
      })
      .then((stop) => {
        if (active) unsubscribe = stop;
        else stop();
      })
      .catch(() => undefined);
    return () => {
      active = false;
      unsubscribe?.();
    };
  }, [enabled]);

  async function run(action: () => Promise<BrowserRuntimeSnapshot>) {
    if (busy) return;
    setBusy(true);
    setOperationError(null);
    try {
      const snapshot = await action();
      setState({ phase: "ready", snapshot });
    } catch {
      reportOperationError("浏览器操作失败，请检查网址或稍后重试");
    } finally {
      setBusy(false);
    }
  }

  async function createInstance(initialUrl: string | null) {
    if (busy || state.phase !== "ready") return;
    setBusy(true);
    setOperationError(null);
    try {
      const normalizedUrl =
        initialUrl === null ? null : normalizeBrowserAddress(initialUrl);
      const before = new Set(
        state.snapshot.instances.map(
          (instance) => instance.browser_instance_id,
        ),
      );
      const snapshot = await browserRuntime.create(normalizedUrl);
      const created =
        snapshot.instances.find(
          (instance) => !before.has(instance.browser_instance_id),
        ) ?? snapshot.instances.at(-1);
      setState({ phase: "ready", snapshot });
      if (created !== undefined) onOpenBrowserWindow(created);
    } catch {
      reportOperationError("请输入有效的 HTTP 或 HTTPS 网址");
    } finally {
      setBusy(false);
    }
  }

  async function navigateInstance(browserInstanceId: string, value: string) {
    let url: string;
    try {
      url = normalizeBrowserAddress(value);
    } catch {
      reportOperationError("请输入有效的 HTTP 或 HTTPS 网址");
      return;
    }
    await run(() => browserRuntime.navigate(browserInstanceId, url));
  }

  async function closeInstance(browserInstanceId: string) {
    if (busy) return;
    setBusy(true);
    setOperationError(null);
    try {
      const snapshot = await browserRuntime.close(browserInstanceId);
      setState({ phase: "ready", snapshot });
      onCloseBrowserWindow?.(browserInstanceId);
    } catch {
      reportOperationError("浏览器实例未能关闭，请稍后重试");
    } finally {
      setBusy(false);
    }
  }

  function reportOperationError(message: string) {
    setOperationError(message);
    publishNotification({ source: "浏览器", message, level: "error" });
  }

  if (state.phase === "loading") {
    return (
      <section
        className={
          compact
            ? "sidebar-surface browser-sidebar"
            : "system-surface browser-panel"
        }
        aria-label="浏览器"
      >
        <div className="browser-status" role="status">
          <LoaderCircle size={18} className="spin" aria-hidden="true" />
          正在读取本机浏览器实例
        </div>
      </section>
    );
  }

  if (state.phase === "failed") {
    return (
      <section
        className={
          compact
            ? "sidebar-surface browser-sidebar"
            : "system-surface browser-panel"
        }
        aria-label="浏览器"
      >
        <div className="browser-status" role="alert">
          <Globe2 size={22} aria-hidden="true" />
          <span>{state.message}</span>
          {enabled ? (
            <button
              type="button"
              aria-label="重试读取浏览器"
              data-tooltip="重试"
              onClick={() => void run(() => browserRuntime.snapshot())}
              {...effectAttributes("press_feedback")}
            >
              <RotateCw size={16} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      </section>
    );
  }

  if (compact) {
    return (
      <section className="sidebar-surface browser-sidebar" aria-label="浏览器">
        <header className="sidebar-heading">
          <Globe2 size={20} aria-hidden="true" />
          <div>
            <h1>浏览器</h1>
            <p>本机固定网页实例</p>
          </div>
        </header>
        <button
          className="sidebar-primary-command"
          type="button"
          disabled={busy}
          onClick={() => void createInstance(null)}
          {...effectAttributes("press_feedback")}
        >
          <Plus size={16} aria-hidden="true" />
          新建实例
        </button>
        <div className="sidebar-list browser-sidebar-list">
          {state.snapshot.instances.map((instance) => (
            <div
              className="browser-sidebar-row"
              key={instance.browser_instance_id}
            >
              <button
                type="button"
                onClick={() => onOpenBrowserWindow(instance)}
                {...effectAttributes("press_feedback")}
              >
                <Globe2 size={16} aria-hidden="true" />
                <span>
                  <strong>{instance.title}</strong>
                  <small>{instance.current_url ?? "空白页"}</small>
                </span>
              </button>
              <button
                type="button"
                aria-label={`关闭 ${instance.title}`}
                title={`关闭 ${instance.title}`}
                disabled={busy}
                onClick={() => void closeInstance(instance.browser_instance_id)}
                {...effectAttributes("press_feedback")}
              >
                <X size={14} aria-hidden="true" />
              </button>
            </div>
          ))}
          {state.snapshot.instances.length === 0 ? (
            <p className="sidebar-empty-copy">当前没有浏览器实例</p>
          ) : null}
        </div>
        {operationError === null ? null : (
          <p className="sidebar-error" role="alert">
            {operationError}
          </p>
        )}
      </section>
    );
  }

  return (
    <section className="system-surface browser-panel" aria-label="浏览器">
      <header className="browser-panel-header">
        <div>
          <h1>浏览器</h1>
          <p>个人端本机页面 · 一实例一页面 · 远程工作区不可见</p>
        </div>
        <button
          type="button"
          disabled={busy}
          onClick={() => void createInstance(null)}
          {...effectAttributes("press_feedback")}
        >
          <Plus size={16} aria-hidden="true" />
          新建实例
        </button>
      </header>

      <form
        className="browser-address-bar"
        onSubmit={(event) => {
          event.preventDefault();
          const first = state.snapshot.instances[0];
          if (first === undefined) {
            void createInstance(draftUrl);
            return;
          }
          void run(() =>
            browserRuntime.navigate(
              first.browser_instance_id,
              normalizeBrowserAddress(draftUrl),
            ),
          );
        }}
      >
        <input
          aria-label="浏览器网址"
          value={draftUrl}
          onChange={(event) => setDraftUrl(event.target.value)}
          placeholder="https://example.com"
        />
        <button
          type="submit"
          disabled={busy}
          {...effectAttributes("press_feedback")}
        >
          <ExternalLink size={16} aria-hidden="true" />
          打开
        </button>
      </form>

      {state.snapshot.instances.length === 0 ? (
        <div className="browser-empty">
          <Globe2 size={28} aria-hidden="true" />
          <span>当前没有浏览器实例</span>
        </div>
      ) : (
        <div className="browser-instance-list">
          {state.snapshot.instances.map((instance) => (
            <BrowserInstanceRow
              key={instance.browser_instance_id}
              instance={instance}
              disabled={busy}
              onNavigate={(url) =>
                navigateInstance(instance.browser_instance_id, url)
              }
              onClose={() => closeInstance(instance.browser_instance_id)}
            />
          ))}
        </div>
      )}

      {operationError === null ? null : (
        <p className="surface-error" role="alert">
          {operationError}
        </p>
      )}

      {state.snapshot.blocked_popups.length === 0 ? null : (
        <div
          className="browser-popup-notices"
          role="status"
          aria-label="弹窗阻断"
        >
          {state.snapshot.blocked_popups.map((notice) => (
            <p
              key={`${notice.browser_instance_id}:${notice.blocked_at_unix_ms}`}
            >
              {notice.message}
            </p>
          ))}
        </div>
      )}
    </section>
  );
}

function BrowserInstanceRow({
  instance,
  disabled,
  onNavigate,
  onClose,
}: Readonly<{
  instance: BrowserInstanceSnapshot;
  disabled: boolean;
  onNavigate: (url: string) => Promise<void>;
  onClose: () => Promise<void>;
}>) {
  const [url, setUrl] = useState(instance.current_url ?? "");

  useEffect(() => {
    setUrl(instance.current_url ?? "");
  }, [instance.current_url]);

  return (
    <article className="browser-instance-row">
      <div className="browser-instance-meta">
        <strong>{instance.title}</strong>
        <small>{instance.current_url ?? "空白页"}</small>
        <span>{navigationLabel(instance.navigation_state)}</span>
      </div>
      <form
        className="browser-instance-actions"
        onSubmit={(event) => {
          event.preventDefault();
          void onNavigate(url);
        }}
      >
        <input
          aria-label={`${instance.title} 网址`}
          value={url}
          onChange={(event) => setUrl(event.target.value)}
          placeholder="https://example.com"
        />
        <button
          type="submit"
          aria-label={`打开 ${instance.title} 网址`}
          title="打开网址"
          disabled={disabled}
          {...effectAttributes("press_feedback")}
        >
          <ExternalLink size={15} aria-hidden="true" />
        </button>
        <button
          type="button"
          aria-label="关闭浏览器实例"
          title="关闭浏览器实例"
          disabled={disabled}
          onClick={() => void onClose()}
          {...effectAttributes("press_feedback")}
        >
          <X size={15} aria-hidden="true" />
        </button>
      </form>
      <div className="browser-safe-shell">
        网页运行在隔离的 WebView2 页面中，不会获得易辰
        IPC、文件读写或模组安装能力；弹窗和直接下载会被阻止。
      </div>
    </article>
  );
}

function navigationLabel(
  state: BrowserInstanceSnapshot["navigation_state"],
): string {
  switch (state) {
    case "ready":
      return "已记录网址";
    case "failed":
      return "加载失败";
    case "popup_blocked":
      return "弹窗已阻断";
    default:
      return "空白";
  }
}
