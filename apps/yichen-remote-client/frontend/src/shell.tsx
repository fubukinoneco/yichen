import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { AppWindow, ArrowDownUp, Download, Folder, House, LockKeyhole, MessageSquare, MessagesSquare, RotateCcw, Users } from "lucide-react";
import { IdentityView } from "./identity-view.js";
import { SourcesView } from "./sources-view.js";
import { ForumView } from "./forum-view.js";
import { ConversationView } from "./conversation-view.js";
import { PixelRoomView } from "./pixel-room-view.js";
import { AuthorizationView } from "./authorization-view.js";
import { ComponentView } from "./component-view.js";
import { FilesView } from "./files-view.js";
import { TransfersView } from "./transfers-view.js";
import { createFileBytesPort } from "./file-bytes-port.js";
import type { CanonicalMediaLaunch } from "./files-canonical-media.js";
import { ComponentViewRetirements } from "./component-view-session.js";
import { SessionPixelRoomViews } from "./pixel-view-sessions.js";
import { SessionMutationIntents, selectionKey } from "./session-mutations.js";
import { native, selection, errorText, type Snapshot } from "./native.js";

export function ClientApp() {
  const [snapshot, setSnapshot] = useState<Snapshot>();
  const [workspace, setWorkspace] = useState<string>();
  const [module, setModule] = useState<"conversation" | "forum" | "pixel" | "authorization" | "components" | "files" | "transfers">("conversation");
  const [authorizationKey, setAuthorizationKey] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [fileTransferAvailable, setFileTransferAvailable] = useState(false);
  const [canonicalLaunch, setCanonicalLaunch] = useState<CanonicalMediaLaunch & { scope: string }>();
  const pendingSnapshot = useRef(0);
  const alive = useRef(true);
  const [intents] = useState(() => new SessionMutationIntents());
  const [pixelViews] = useState(() => new SessionPixelRoomViews());
  const [componentRetirements] = useState(() => new ComponentViewRetirements());
  const [componentCleanupCount, setComponentCleanupCount] = useState(0);
  const refresh = useCallback(async () => {
    const request = ++pendingSnapshot.current;
    const result = await native.snapshot();
    if (!alive.current || request !== pendingSnapshot.current) return;
    setSnapshot(result);
    setWorkspace((workspace) => result.sources.some((source) => source.workspace_id === workspace) ? workspace : result.sources[0]?.workspace_id);
  }, []);
  useEffect(() => {
    alive.current = true;
    void native.fileTransferAvailable().then((available) => { if (alive.current) setFileTransferAvailable(available); }).catch((error) => { if (alive.current) setError(errorText(error)); });
    void refresh().catch((error) => setError(errorText(error)));
    const timer = setInterval(() => { void refresh().catch(() => {}); }, 2000);
    const unlisten = listen("client-shutdown-pending", () => setError("仍有请求正在结束，请稍后再次关闭。"));
    return () => { alive.current = false; pendingSnapshot.current += 1; clearInterval(timer); pixelViews.dispose(); void unlisten.then((stop) => stop()); };
  }, [refresh, pixelViews]);
  // Install the new selection before a newly mounted view's passive open effect.
  useLayoutEffect(() => {
    const selections = snapshot?.identity ? snapshot.sources.map((source) => selection(snapshot, source)) : [];
    intents.select(selections); pixelViews.select(selections);
  }, [snapshot, intents, pixelViews]);
  const run = useCallback(async (call: () => Promise<unknown>) => {
    setBusy(true); setError(undefined);
    try { await call(); }
    catch (error) { if (alive.current) setError(errorText(error)); }
    finally { if (alive.current) { await refresh().catch(() => {}); setBusy(false); } }
  }, [refresh]);
  const componentCleanupFailed = useCallback((portId: string, error: unknown) => {
    componentRetirements.retain(portId);
    if (alive.current) { setComponentCleanupCount(componentRetirements.count()); setError(errorText(error)); }
  }, [componentRetirements]);
  const retryComponentCleanup = async () => {
    await componentRetirements.retry(native.componentDetach, (error) => {
      if (alive.current) setError(errorText(error));
    });
    if (alive.current) setComponentCleanupCount(componentRetirements.count());
  };
  const source = snapshot?.sources.find((source) => source.workspace_id === workspace);
  const selected = snapshot && source ? selection(snapshot, source) : undefined;
  const selectedKey = selected ? selectionKey(selected) : undefined;
  const fileBytes = useMemo(() => fileTransferAvailable && selected ? createFileBytesPort(selected, native) : undefined, [fileTransferAvailable, selectedKey]);
  const activeModule = (module === "files" || module === "transfers") && source ? module
    : module === "authorization" && source?.status === "connected" ? "authorization"
    : module === "components" && source?.status === "connected" && source.components.length > 0 ? "components"
    : module === "pixel" && source?.pixel_room_available ? "pixel"
    : module === "conversation" && source?.conversation_available ? "conversation"
    : module === "forum" && source?.forum_available ? "forum"
    : source?.conversation_available ? "conversation" : source?.forum_available ? "forum" : source?.pixel_room_available ? "pixel"
    : source?.status === "connected" ? "authorization" : undefined;
  return <div className="client-shell">
    <header className="app-header"><strong>易辰远程客户端</strong><span>{snapshot?.identity?.display_name}</span>
      <div className="command-row"><button type="button" aria-label="导出反馈包" title="导出反馈包" disabled={busy || !snapshot} onClick={() => void run(native.feedback)}><Download size={17} /></button>
        {componentCleanupCount > 0 && <button type="button" aria-label="重试关闭原组件视图" title="重试关闭原组件视图" disabled={busy}
          onClick={() => void retryComponentCleanup()}><RotateCcw size={17} /></button>}
        {snapshot?.identity && <button type="button" aria-label="锁定身份" title="锁定身份" disabled={busy} onClick={() => void run(() => native.lock(snapshot.scope_epoch))}><LockKeyhole size={17} /></button>}</div>
    </header>
    {error && <div className="app-error" role="alert">{error}</div>}
    {!snapshot ? <main className="loading" role="status">正在读取客户端状态</main> : !snapshot.identity
      ? <IdentityView key={snapshot.scope_epoch} snapshot={snapshot} busy={busy} run={(call) => void run(call)} />
      : <div className="workspace">
        <SourcesView key={snapshot.scope_epoch} snapshot={snapshot} source={source} busy={busy} choose={setWorkspace} run={(call) => void run(call)} />
        {source && activeModule ? <section className="module-workspace">
          <nav className="module-tabs" aria-label="来源模块">{source.conversation_available && <button type="button" aria-current={activeModule === "conversation" ? "true" : undefined} onClick={() => setModule("conversation")}><MessageSquare size={16} />对话</button>}
            {source.forum_available && <button type="button" aria-current={activeModule === "forum" ? "true" : undefined} onClick={() => setModule("forum")}><MessagesSquare size={16} />论坛</button>}
            {source.pixel_room_available && <button type="button" aria-current={activeModule === "pixel" ? "true" : undefined} onClick={() => setModule("pixel")}><House size={16} />像素房间</button>}
            {source.components.length > 0 && <button type="button" aria-current={activeModule === "components" ? "true" : undefined} onClick={() => setModule("components")}><AppWindow size={16} />组件</button>}
            <button type="button" aria-current={activeModule === "files" ? "true" : undefined} onClick={() => setModule("files")}><Folder size={16} />文件</button>
            <button type="button" aria-current={activeModule === "transfers" ? "true" : undefined} onClick={() => setModule("transfers")}><ArrowDownUp size={16} />传输</button>
            {source.status === "connected" && <button type="button" aria-current={activeModule === "authorization" ? "true" : undefined} onClick={() => { setAuthorizationKey(selectedKey); setModule("authorization"); }}><Users size={16} />成员与权限</button>}</nav>
          {busy ? <main className="loading" role="status">正在处理</main> : activeModule === "conversation" ? <ConversationView key={selectionKey(selection(snapshot, source))} selection={selection(snapshot, source)} owner={intents} />
            : activeModule === "forum" ? <ForumView key={selectionKey(selection(snapshot, source))} selection={selection(snapshot, source)} owner={intents} />
            : activeModule === "pixel" ? <PixelRoomView key={selectionKey(selection(snapshot, source))} selection={selection(snapshot, source)} owner={pixelViews} />
            : activeModule === "files" ? <FilesView key={selectionKey(selection(snapshot, source))} selection={selection(snapshot, source)} connected={source.status === "connected"} owner={intents} bytes={fileBytes}
              components={source.components} openCanonicalMedia={componentCleanupCount > 0 ? undefined : (launch) => { setCanonicalLaunch({ ...launch, scope: selectedKey! }); setModule("components"); }} />
            : activeModule === "transfers" ? <TransfersView key={selectionKey(selection(snapshot, source))} selection={selection(snapshot, source)} connected={source.status === "connected"} /> : null}
          {selected && !busy && (activeModule === "authorization" || authorizationKey === selectedKey) &&
            <div key={selectedKey} hidden={activeModule !== "authorization"}><AuthorizationView selection={selected} /></div>}
          {selected && source.components.length > 0 && <ComponentView key={selectedKey} selection={selected}
            components={source.components} visible={!busy && activeModule === "components"}
            canonicalLaunch={canonicalLaunch?.scope === selectedKey ? canonicalLaunch : undefined}
            cleanupPending={componentCleanupCount > 0} cleanupFailed={componentCleanupFailed} />}
        </section> : busy ? <main className="loading" role="status">正在处理</main> : <main className="loading"><h1>{source?.name ?? "连接来源"}</h1><p>{!source ? "尚未添加服务器来源。" : source.status === "connected" ? "此来源尚未开放可用模块。" : source.status === "effect_unknown" ? "退出结果尚未确认，暂不重复提交。" : "请连接此来源或登录服务器账号。"}</p></main>}
      </div>}
  </div>;
}
