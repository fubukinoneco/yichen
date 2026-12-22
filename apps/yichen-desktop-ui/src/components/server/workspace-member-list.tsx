import { Bot, Laptop, RefreshCw, UserRound, Users } from "lucide-react";
import { useCallback, useSyncExternalStore } from "react";
import type {
  WorkspaceRosterRuntime,
  WorkspaceRosterSource,
} from "../../platform/workspace-roster-runtime.js";
import "./workspace-member-list.css";

const statusLabels = {
  connected: "在线",
  disconnected: "不在线",
  unknown: "状态未知",
  revoked: "已撤权",
  suspended: "已暂停",
  removed: "已移除",
} as const;

export function useWorkspaceRoster(
  runtime: WorkspaceRosterRuntime | undefined,
  source: WorkspaceRosterSource,
  active: boolean,
) {
  const { kind, workspaceId, localHost } = source;
  const subscribe = useCallback(
    (listener: () => void) =>
      active && runtime
        ? runtime.subscribe({ kind, workspaceId, localHost }, listener)
        : () => {},
    [runtime, kind, workspaceId, localHost, active],
  );
  const snapshot = useCallback(
    () => runtime?.snapshot({ kind, workspaceId, localHost }),
    [runtime, kind, workspaceId, localHost],
  );
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

export function WorkspaceMemberList({
  runtime,
  source,
  active = true,
}: Readonly<{
  runtime: WorkspaceRosterRuntime;
  source: WorkspaceRosterSource;
  active?: boolean;
}>) {
  const { kind } = source;
  const state = useWorkspaceRoster(runtime, source, active);
  if (!state) return null;
  return (
    <section
      className="workspace-member-list"
      aria-label={kind === "personal" ? "个人设备成员" : "服务器成员"}
    >
      <header>
        <Users size={16} aria-hidden="true" />
        <strong>{kind === "personal" ? "个人设备" : "服务器"}</strong>
        <button
          type="button"
          title="刷新成员名单"
          aria-label="刷新成员名单"
          disabled={state.loading}
          onClick={() => void runtime.refresh(source)}
        >
          <RefreshCw size={15} />
        </button>
      </header>
      {state.error !== null ? (
        <p role="status">{state.error}</p>
      ) : state.loading ? (
        <p role="status">正在读取成员</p>
      ) : state.rows.length === 0 ? (
        <p>暂无已知成员</p>
      ) : (
        <ul>
          {state.rows.map((row) => (
            <li key={row.key} data-state={row.state}>
              <span
                className="workspace-member-list__avatar"
                aria-hidden="true"
              >
                {row.software ? (
                  <Bot size={19} />
                ) : kind === "personal" ? (
                  <Laptop size={19} />
                ) : (
                  <UserRound size={19} />
                )}
              </span>
              <span className="workspace-member-list__names">
                <strong title={row.label}>{row.label}</strong>
                {row.software ? (
                  <small>北辰中枢</small>
                ) : row.assistants.length === 0 ? (
                  <small>未登记北辰中枢（AI）</small>
                ) : (
                  row.assistants.map((ai, index) => (
                    <small key={`${index}:${ai.name}`} title={ai.name}>
                      {ai.name}
                      {ai.accepting ? "" : " · 未接收"}
                    </small>
                  ))
                )}
              </span>
              <span className="workspace-member-list__state">
                <i aria-hidden="true" />
                {statusLabels[row.state]}
              </span>
            </li>
          ))}
        </ul>
      )}
      {state.coverage === "known_history" &&
      !state.loading &&
      state.error === null ? (
        <small className="workspace-member-list__coverage">已知接入记录</small>
      ) : null}
    </section>
  );
}
