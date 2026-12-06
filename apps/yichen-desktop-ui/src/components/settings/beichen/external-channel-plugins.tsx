import { X } from "lucide-react";
import { Component, type ReactNode, type RefObject, useEffect, useRef, useState } from "react";
import { InteractivePluginPage } from "../../../modules/conversation/interactive-plugin-page.js";
import type {
  InteractivePlugin, InteractivePluginPageContribution, InteractivePluginRuntime,
} from "../../../platform/interactive-plugin-runtime.js";
import { xingshiFormalBridgeOrigin } from "../../../platform/xingshi-formal-runtime.js";
import "./external-channel-plugins.css";

const REQUEST = "yichen.beichen.channel_plugin_presentation";
const RESPONSE = "yichen.desktop.channel_plugin_presentation";
const SLOT = "external_channel_control";
type PageRef = Readonly<{ plugin_id: string; package_digest: string; page_id: string }>;
type Page = Readonly<{ plugin: InteractivePlugin; page: InteractivePluginPageContribution }>;
type Selection = Readonly<{ ref: PageRef; page: Page | null }>;
const reference = ({ plugin, page }: Page): PageRef => ({
  plugin_id: plugin.plugin_id, package_digest: plugin.package_digest, page_id: page.page_id,
});
const same = (left: PageRef, right: PageRef) => left.plugin_id === right.plugin_id &&
  left.package_digest === right.package_digest && left.page_id === right.page_id;

function channelPages(plugins: readonly InteractivePlugin[]): readonly Page[] {
  return plugins.flatMap((plugin) => !plugin.enabled ||
    (plugin.effective_state !== undefined && plugin.effective_state !== "available") ? []
    : (plugin.pages ?? []).filter((page) => page.slot === SLOT && page.presentation_kind === "declarative" &&
      page.effective_state === "available").map((page) => ({ plugin, page })));
}

type Message = { kind: "hello" } | { kind: "catalog" } | { kind: "open"; ref: PageRef };
export function decodeChannelPluginPresentation(value: unknown, nonce: string): Message | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const message = value as Record<string, unknown>;
  if (message.source !== REQUEST || message.version !== 1) return null;
  if (message.kind === "hello" && Object.keys(message).length === 3) return { kind: "hello" };
  if (message.nonce !== nonce) return null;
  if (message.kind === "catalog" && Object.keys(message).length === 4) return { kind: "catalog" };
  if (message.kind !== "open" || Object.keys(message).length !== 7) return null;
  const { plugin_id, package_digest, page_id } = message;
  const id = (text: unknown): text is string => typeof text === "string" && /^[a-z][a-z0-9_.-]{0,127}$/u.test(text);
  if (!id(plugin_id) || !id(page_id) || typeof package_digest !== "string" || !/^[a-f0-9]{64}$/u.test(package_digest)) return null;
  return { kind: "open", ref: { plugin_id, package_digest, page_id } };
}

// The embedded channel directory receives navigation labels only. Opening a
// page and every business operation stay in the local Workbench runtime.
export function useExternalChannelPluginPresentation(
  iframe: RefObject<HTMLIFrameElement | null>, url: string | null,
  scope: string | null, runtime: InteractivePluginRuntime | undefined,
) {
  const [selection, setSelection] = useState<Selection | null>(null);
  const [presentation, setPresentation] = useState<Readonly<{
    scope: string; url: string; runtime: InteractivePluginRuntime;
  }> | null>(null);
  const refreshSelection = useRef<(() => void) | null>(null);
  const openRef = useRef<PageRef | null>(null);
  const selectionVisible = presentation !== null && presentation.scope === scope &&
    presentation.url === url && presentation.runtime === runtime && runtime?.interactive !== undefined;
  function close() {
    openRef.current = null;
    setSelection(null);
  }
  useEffect(() => {
    openRef.current = null;
    setSelection(null);
    const frame = iframe.current;
    if (frame === null || url === null || scope === null || runtime?.interactive === undefined) return;
    const pluginRuntime = runtime;
    const origin = xingshiFormalBridgeOrigin(url);
    let live = true, requested = false, nonce = "", read = 0, readInProgress = false, lastReadFailed = false;
    let listed: readonly Page[] = [];
    const publish = (payload: Record<string, unknown>) => frame.contentWindow?.postMessage(
      { source: RESPONSE, version: 1, nonce, ...payload }, origin,
    );
    const ready = () => {
      nonce = crypto.randomUUID();
      ++read;
      readInProgress = false;
      lastReadFailed = false;
      requested = false;
      listed = [];
      openRef.current = null;
      setSelection(null);
      setPresentation({ scope, url, runtime: pluginRuntime });
      publish({ kind: "ready" });
    };
    async function refresh(open?: PageRef) {
      const current = ++read;
      readInProgress = true;
      let failed = false;
      let pages: readonly Page[] = [];
      try {
        const catalog = await pluginRuntime.catalog();
        if (catalog.can_manage) pages = channelPages(catalog.plugins);
      } catch {
        failed = true;
      }
      if (!live || iframe.current !== frame || current !== read) return;
      readInProgress = false;
      lastReadFailed = failed;
      listed = pages;
      if (requested) publish({ kind: "catalog", unavailable: failed, pages: pages.map((item) => ({
        ...reference(item), label: `${item.plugin.display_name} · ${item.page.name}`,
      })) });
      const ref = open ?? openRef.current;
      if (ref === null || (open !== undefined && openRef.current === null)) return;
      const checked = pages.find((page) => same(reference(page), ref)) ?? null;
      openRef.current = ref;
      setSelection({ ref, page: checked });
    }
    const update = () => { if (requested || openRef.current !== null) void refresh(); };
    const onMessage = (event: MessageEvent<unknown>) => {
      if (!live || !nonce || event.source !== frame.contentWindow || event.origin !== origin || iframe.current !== frame) return;
      const message = decodeChannelPluginPresentation(event.data, nonce);
      if (message === null) return;
      if (message.kind === "hello") {
        publish({ kind: "ready" });
        return;
      }
      if (message.kind === "catalog") {
        if (!requested || (listed.length === 0 && openRef.current === null && lastReadFailed)) {
          requested = true;
          if (readInProgress) return;
          void refresh();
        }
        return;
      }
      if (openRef.current === null && listed.some((page) => same(reference(page), message.ref))) {
        openRef.current = message.ref;
        void refresh(message.ref);
      }
    };
    refreshSelection.current = update;
    const unsubscribe = runtime.subscribeCatalog?.(update);
    frame.addEventListener("load", ready);
    window.addEventListener("message", onMessage);
    window.addEventListener("focus", update);
    ready();
    return () => {
      live = false;
      refreshSelection.current = null;
      openRef.current = null;
      unsubscribe?.();
      frame.removeEventListener("load", ready);
      window.removeEventListener("message", onMessage);
      window.removeEventListener("focus", update);
    };
  }, [iframe, runtime, scope, url]);
  return {
    close,
    dialog: !selectionVisible || selection === null || runtime?.interactive === undefined ? null :
      <ChannelPluginDialog key={JSON.stringify(selection.ref)} selection={selection} runtime={runtime}
        scope={scope ?? ""} onClose={close} onRefresh={() => refreshSelection.current?.()} />,
  };
}

class PluginPresentationBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  override state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  override render() {
    return this.state.failed ? <p className="settings-status" role="alert">插件页面不可用。</p> : this.props.children;
  }
}

function ChannelPluginDialog({ selection, runtime, scope, onClose, onRefresh }: Readonly<{
  selection: Selection; runtime: InteractivePluginRuntime; scope: string; onClose: () => void; onRefresh: () => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [notice, setNotice] = useState<"pending" | "dirty" | null>(null);
  useEffect(() => {
    const element = dialog.current;
    if (element && !element.open) element.showModal();
    return () => { if (element?.open) element.close(); };
  }, []);
  function leave(discard = false) {
    if (dialog.current?.querySelector('[data-settings-pending="true"]')) { setNotice("pending"); return; }
    if (!discard && dialog.current?.querySelector('[data-settings-dirty="true"]')) { setNotice("dirty"); return; }
    onClose();
  }
  const slot = selection.page;
  return <dialog ref={dialog} className="settings-standard channel-plugin-dialog" aria-label={slot?.page.name ?? "渠道插件"}
    onCancel={(event) => { event.preventDefault(); leave(); }}>
    <header className="interactive-plugins__toolbar channel-plugin-dialog__toolbar">
      <strong>{slot?.plugin.display_name ?? "渠道插件"}</strong>
      <button type="button" className="settings-icon-button" title="关闭" aria-label="关闭" onClick={() => leave()}>
        <X size={18} aria-hidden="true" />
      </button>
    </header>
    {notice === "pending" ? <p className="settings-status" role="status">正在提交，请等待结果。</p> : null}
    {notice === "dirty" ? <div role="alert">有未保存的修改。
      <button type="button" className="settings-button" onClick={() => setNotice(null)}>留下</button>
      <button type="button" className="settings-button" onClick={() => leave(true)}>放弃并关闭</button>
    </div> : null}
    {slot === null || runtime.interactive === undefined ? <section className="interactive-plugins__body">
      <p role="status">该页面已停用或渠道依赖不可用。</p>
      <button type="button" className="settings-button" onClick={onRefresh}>重新读取</button>
    </section> : <PluginPresentationBoundary>
      <InteractivePluginPage slot={SLOT} pageId={slot.page.page_id} plugin={slot.plugin}
        runtime={runtime.interactive} readSelection={runtime.selection} scope={null} scopeIdentity={scope} />
    </PluginPresentationBoundary>}
  </dialog>;
}
