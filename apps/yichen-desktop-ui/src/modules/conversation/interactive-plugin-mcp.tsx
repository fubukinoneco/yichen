import { Plug, RefreshCw, ShieldCheck, Unplug } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type {
  InteractiveMcpCatalog, InteractiveMcpRoute, InteractivePlugin, InteractivePluginMcpRuntime,
} from "../../platform/interactive-plugin-runtime.js";
import { LocalConfirmationForm } from "../../ui/confirmation-layer.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

type Unconfirmed = Readonly<{ route: InteractiveMcpRoute; expected: "approved" | "revoked" }>;

export function InteractivePluginMcpPanel({ plugin, runtime, onPending, embedded = false }: Readonly<{
  plugin: InteractivePlugin;
  runtime: InteractivePluginMcpRuntime;
  onPending: (pending: boolean) => void;
  embedded?: boolean;
}>) {
  const [catalog, setCatalog] = useState<InteractiveMcpCatalog | null>(null);
  const [preview, setPreview] = useState<InteractiveMcpRoute | null>(null);
  const [revoke, setRevoke] = useState<InteractiveMcpRoute | null>(null);
  const [uncertain, setUncertain] = useState<Unconfirmed | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const live = useRef(false);
  const writing = useRef(false);
  const readId = useRef(0);
  useLayoutEffect(() => {
    onPending(busy || uncertain !== null);
    return () => onPending(false);
  }, [busy, uncertain, onPending]);

  const refresh = useCallback(async () => {
    const read = ++readId.current;
    setLoading(true);
    try {
      const result = await runtime.list(plugin);
      if (!live.current || read !== readId.current) return null;
      setCatalog(result);
      return result;
    } catch (cause) {
      if (live.current && read === readId.current) setError(`无法读取 MCP 登记（${interactiveErrorCode(cause)}）。`);
      return null;
    } finally {
      if (live.current && read === readId.current) setLoading(false);
    }
  }, [plugin, runtime]);

  useEffect(() => {
    live.current = true;
    void refresh();
    return () => { live.current = false; ++readId.current; };
  }, [refresh]);

  async function perform(work: () => Promise<void>, unknown: Unconfirmed | null = null) {
    if (writing.current || uncertain !== null) return;
    writing.current = true;
    setBusy(true);
    setError(null);
    try {
      await work();
    } catch (cause) {
      if (live.current) {
        if (unknown !== null) {
          setPreview(null);
          setRevoke(null);
          setUncertain(unknown);
          setError("登记状态未确认。请先核对当前登记，不要重复提交。");
        } else setError(`未取得 MCP 工具清单（${interactiveErrorCode(cause)}）。`);
      }
    } finally {
      writing.current = false;
      if (live.current) setBusy(false);
    }
  }

  async function checkStatus() {
    setError(null);
    const result = await refresh();
    if (!live.current || uncertain === null || result === null) return;
    const match = result.routes.some((route) => route.route_id === uncertain.route.route_id &&
      route.configuration_sha256 === uncertain.route.configuration_sha256);
    setUncertain(null);
    setError(match === (uncertain.expected === "approved") ? null : "当前登记未发生预期变化。没有重发原操作。");
  }

  const locked = busy || loading || uncertain !== null;
  const historical = plugin.mcp_state === "unavailable";
  return <div className="interactive-plugins__body">
    <header className="interactive-plugins__toolbar">
      <h2>{plugin.display_name} · {historical ? "旧 MCP 登记" : "MCP 服务"}</h2>
      <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"} title="重读登记状态" aria-label="重读登记状态"
        disabled={busy || loading} onClick={() => void checkStatus()}><RefreshCw size={16} aria-hidden="true" /></button>
    </header>
    {error !== null ? <p role="alert">{error}</p> : null}
    {loading && catalog === null ? <p role="status">正在读取 MCP 登记</p> : null}
    <ul className="interactive-plugins__list">
      {catalog?.declarations.map((declaration) => {
        const route = catalog.routes.find((item) => item.declaration === declaration.path);
        return <li key={declaration.path}>
          <div>
            <strong>{declaration.path}</strong>
            <p>{declaration.transport === "invalid" ? "声明格式不受支持" : historical
              ? route === undefined ? "未登记 · 已停用" : "历史登记 · 已停用"
              : route === undefined ? "未批准" : "已登记"}</p>
            {route !== undefined ? <p className="interactive-plugins__metadata">{route.target} · {route.tools.map((tool) => tool.name).join("、")}</p> : null}
          </div>
          {historical ? null : route !== undefined ? <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"} title="撤销登记" aria-label={`撤销 ${declaration.path}`}
            disabled={locked} onClick={() => setRevoke(route)}><Unplug size={16} aria-hidden="true" /></button>
            : declaration.transport !== "invalid" ? <button type="button" className={embedded ? "settings-button" : undefined} disabled={locked} onClick={() => void perform(async () => {
              const found = await runtime.probe(plugin, declaration.path, conversationSessionMutationId());
              if (live.current) setPreview(found);
            })}><Plug size={16} aria-hidden="true" />发现工具</button> : null}
        </li>;
      })}
    </ul>
    {preview !== null ? <LocalConfirmationForm title="核对 MCP 服务与工具" icon={ShieldCheck} busy={busy}
      disabled={locked} error={null} onCancel={() => setPreview(null)} onConfirm={() => void perform(async () => {
        const saved = await runtime.commit(preview);
        if (live.current) {
          setPreview(null);
          if (saved) await refresh();
        }
      }, { route: preview, expected: "approved" })}>
      <p className="interactive-plugins__mcp-target">{preview.target}</p>
      {preview.executable_sha256 === null ? <p>网络服务</p> : <>
        <p>以当前 Windows 用户权限运行。</p>
        <code className="interactive-plugins__mcp-target">{preview.executable_sha256}</code>
        {preview.arguments.length > 0 ? <pre className="interactive-plugins__mcp-schema">{JSON.stringify(preview.arguments)}</pre> : null}
      </>}
      {preview.tools.map((tool) => <details key={tool.name}>
        <summary>{tool.name} · {preview.conversation_policy_tools.includes(tool.name) ? "按对话权限模式" : "每次由本人批准"}</summary>
        {tool.description ? <p>{tool.description}</p> : null}
        <pre className="interactive-plugins__mcp-schema">{JSON.stringify({ input: tool.input_schema, output: tool.output_schema }, null, 2)}</pre>
      </details>)}
      <p>登记不等于批准后续工具调用。</p>
    </LocalConfirmationForm> : null}
    {revoke !== null ? <LocalConfirmationForm title="撤销 MCP 登记" icon={Unplug} busy={busy}
      disabled={locked} error={null} onCancel={() => setRevoke(null)} onConfirm={() => void perform(async () => {
        await runtime.revoke(plugin, revoke);
        if (live.current) { setRevoke(null); await refresh(); }
      }, { route: revoke, expected: "revoked" })}>
      <p className="interactive-plugins__mcp-target">{revoke.target}</p>
      <p>停止新的调用。已发出的请求不保证撤销。</p>
    </LocalConfirmationForm> : null}
  </div>;
}
