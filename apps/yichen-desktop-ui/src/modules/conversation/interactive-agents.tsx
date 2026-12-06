import { Bot, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { WorkbenchActivityRow } from "../../components/terminal/workbench-activity-row.js";
import type { InteractiveAgent, InteractiveAgentPage, InteractiveConversationRef, InteractiveConversationRuntime } from "../../platform/interactive-conversation-runtime.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

const roleLabel = { general: "通用", research: "研究", execution: "执行", vision: "视觉" } as const;
const stateLabel = {
  idle: "空闲", queued: "排队中", running: "运行中", waiting: "等待中", cancelling: "正在停止",
  completed: "已完成", failed: "失败", interrupted: "已停止", unknown: "结果未确认",
} as const;
const running = new Set<InteractiveAgent["state"]>(["queued", "running", "waiting", "cancelling"]);
const finished = new Set<InteractiveAgent["state"]>(["completed", "failed", "interrupted"]);

export const interactiveAgentToolRef = "workbench.common.conversation-agent.v1";
export const interactiveAgentName = (agent: InteractiveAgent) => agent.display_name ?? roleLabel[agent.role] + "智能体";
export const interactiveAgentStatus = (agent: InteractiveAgent) => stateLabel[agent.state];

const noChildren: readonly InteractiveAgent[] = [];

export function InteractiveAgentLine({ agent, onOpen }: Readonly<{ agent: InteractiveAgent; onOpen?: () => void }>) {
  const content = <><Bot size={15} aria-hidden="true" /><strong>{interactiveAgentName(agent)}</strong>
    <span>{interactiveAgentStatus(agent)}</span></>;
  return onOpen === undefined ? <div className="interactive-agent-line">{content}</div>
    : <button className="interactive-agent-line" type="button" onClick={onOpen}>{content}</button>;
}

export function useInteractiveAgentActivity({ runtime, scope, revision, enabled }: Readonly<{
  runtime: InteractiveConversationRuntime | undefined; scope: InteractiveConversationRef | null; revision: number; enabled: boolean;
}>) {
  const scopeKey = scope === null ? "" : scope.project_id + "/" + scope.conversation_id;
  const [result, setResult] = useState<Readonly<{ key: string; page: InteractiveAgentPage }> | null>(null);
  const page = enabled && result?.key === scopeKey ? result.page : null;
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const readEpoch = useRef(0);
  const snapshot = useRef(page);
  snapshot.current = page;

  async function read(cursor: string | null = null) {
    if (runtime === undefined || scope === null || !enabled) return;
    const epoch = ++readEpoch.current;
    const before = snapshot.current;
    setLoading(true);
    setError(null);
    try {
      const next = await runtime.readAgents(scope, cursor);
      if (epoch !== readEpoch.current) return;
      if (cursor !== null && before !== null && (before.self.agent_uid !== next.self.agent_uid || before.managerUid !== next.managerUid)) {
        throw new Error("llm.interactive.agent_scope_mismatch");
      }
      const page = cursor === null || before === null ? next : {
        ...next, children: [...new Map([...before.children, ...next.children].map((agent) => [agent.agent_uid, agent])).values()],
      };
      setResult({ key: scopeKey, page });
    } catch (cause) {
      if (epoch === readEpoch.current) { setResult(null); setError(interactiveErrorCode(cause)); }
    } finally {
      if (epoch === readEpoch.current) setLoading(false);
    }
  }
  useEffect(() => {
    if (!enabled) return;
    // Follow confirmed turn/tool transitions, not transcript chunks or a background poll.
    const timeout = window.setTimeout(() => void read(), revision === 0 ? 0 : 180);
    return () => { window.clearTimeout(timeout); readEpoch.current += 1; };
  }, [enabled, revision, runtime, scope]);

  const children = page?.children ?? noChildren;
  const hasActiveChild = children.some((agent) => running.has(agent.state));
  useEffect(() => {
    if (!enabled || !hasActiveChild || loading || error !== null) return;
    const refresh = () => { if (document.visibilityState === "visible") void read(); };
    const timeout = window.setTimeout(refresh, 1_500);
    document.addEventListener("visibilitychange", refresh);
    return () => { window.clearTimeout(timeout); document.removeEventListener("visibilitychange", refresh); };
  }, [children, enabled, error, hasActiveChild, loading, revision, runtime, scope]);
  return { page, children, loading, error, read };
}

export function InteractiveAgentActivity({ activity }: Readonly<{ activity: ReturnType<typeof useInteractiveAgentActivity> }>) {
  const { page, loading, error, read } = activity;
  const children = activity.children.filter((agent) => agent.agent_uid !== page?.self.agent_uid);
  const active = children.filter((agent) => running.has(agent.state));
  const done = children.filter((agent) => finished.has(agent.state));
  const unknown = children.filter((agent) => agent.state === "unknown");
  const row = (agent: InteractiveAgent) => <WorkbenchActivityRow key={agent.agent_uid}
    title={interactiveAgentName(agent)}
    {...(agent.display_name === undefined ? {} : { detail: roleLabel[agent.role] + "智能体" })}
    status={<span className="interactive-agents__status">{stateLabel[agent.state]}</span>} />;
  return <section className="workbench-agents-compact interactive-agent-activity" aria-label="本会话智能体活动">
    <header><strong>智能体活动</strong>{page === null ? null : <span className="interactive-agents__status" role="status">
      会话：{stateLabel[page.self.state]}</span>}<button type="button" className="interactive-session__control" aria-label="刷新智能体活动" title="刷新智能体活动"
      disabled={loading} onClick={() => void read()}><RefreshCw size={15} aria-hidden="true" /></button></header>
    {error !== null ? <p role="alert">无法读取本会话智能体活动（{error}）。</p> : null}
    {page === null ? loading ? <p role="status">正在读取智能体活动</p> : null : <>
      <section aria-label="活跃智能体"><h3>活跃</h3>{active.length > 0 ? active.map(row) : <p>没有活跃的子智能体</p>}</section>
      <section aria-label="已完成智能体"><h3>已完成</h3>{done.length > 0 ? done.map(row) : <p>没有已结束的子智能体</p>}</section>
      {unknown.length === 0 ? null : <section aria-label="结果未确认的智能体"><h3>结果未确认</h3>{unknown.map(row)}</section>}
      {page.nextCursor === null ? null : <button type="button" className="interactive-session__control" disabled={loading}
        onClick={() => void read(page.nextCursor)}>加载更多智能体</button>}
    </>}
  </section>;
}
