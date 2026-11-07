import {
  ArrowUpRight,
  Laptop,
  RefreshCw,
  ServerCog,
  TriangleAlert,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import type {
  PersonalDeviceControlRuntimePort,
  PersonalDeviceControlSnapshot,
} from "../../platform/personal-device-control-runtime.js";
import type {
  ServerControlListener,
  ServerControlRuntimePort,
  ServerControlSnapshot,
} from "../../platform/server-control-runtime.js";
import { observeServerListenerRecovery } from "./server-listener-recovery-observer.js";
import { WorkspaceMemberList } from "./workspace-member-list.js";
import type { WorkspaceRosterRuntime } from "../../platform/workspace-roster-runtime.js";
import {
  mergeServerListenerCapacity,
  pendingApplicationCountLabel,
} from "./server-status-model.js";

export type InterconnectReadState<T> =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "failed" }>
  | Readonly<{
      phase: "ready";
      value: T;
      readAtUnixMs: number;
      refreshFailed: boolean;
    }>;

type SidebarRuntime = Pick<
  ServerControlRuntimePort,
  | "snapshot"
  | "subscribeSnapshot"
  | "subscribeListenerStatus"
  | "subscribeListenerRecoveryChanged"
>;
type PersonalSidebarRuntime = Pick<
  PersonalDeviceControlRuntimePort,
  "snapshot" | "subscribeSnapshot"
>;

type SidebarObserverCallbacks = Readonly<{
  onServerSnapshot: (value: ServerControlSnapshot) => void;
  onPersonalSnapshot: (value: PersonalDeviceControlSnapshot) => void;
  onListenerStatus: (value: ServerControlListener) => void;
  onServerError: () => void;
  onPersonalError: () => void;
  onSubscriptionError: () => void;
  onRefreshing: (refreshing: boolean) => void;
}>;

export function observeInterconnectSidebar(
  server: SidebarRuntime,
  personal: PersonalSidebarRuntime,
  callbacks: SidebarObserverCallbacks,
  readInitialServer = true,
  readInitialPersonal = true,
): Readonly<{ refresh: () => Promise<void>; dispose: () => void }> {
  let active = true;
  let refreshInFlight: Promise<void> | null = null;
  const stopServerSnapshot = server.subscribeSnapshot?.((value) => {
    if (active) callbacks.onServerSnapshot(value);
  });
  const stopPersonalSnapshot = personal.subscribeSnapshot?.((value) => {
    if (active) callbacks.onPersonalSnapshot(value);
  });
  const stopListenerStatus = server.subscribeListenerStatus?.((value) => {
    if (active) callbacks.onListenerStatus(value);
  });
  const stopRecovery = observeServerListenerRecovery(
    server,
    {
      onSnapshot(value) {
        if (active) callbacks.onServerSnapshot(value);
      },
      onSnapshotError() {
        if (active) callbacks.onServerError();
      },
      onSubscriptionError() {
        if (active) callbacks.onSubscriptionError();
      },
    },
    readInitialServer,
  );
  if (readInitialPersonal) {
    void personal.snapshot().then(
      (value) => {
        if (active) callbacks.onPersonalSnapshot(value);
      },
      () => {
        if (active) callbacks.onPersonalError();
      },
    );
  }
  return {
    refresh() {
      if (!active) return Promise.resolve();
      if (refreshInFlight !== null) return refreshInFlight;
      callbacks.onRefreshing(true);
      const request = Promise.allSettled([
        server.snapshot(),
        personal.snapshot(),
      ])
        .then(([serverResult, personalResult]) => {
          if (!active) return;
          if (serverResult.status === "fulfilled") {
            callbacks.onServerSnapshot(serverResult.value);
          } else {
            callbacks.onServerError();
          }
          if (personalResult.status === "fulfilled") {
            callbacks.onPersonalSnapshot(personalResult.value);
          } else {
            callbacks.onPersonalError();
          }
        })
        .finally(() => {
          if (refreshInFlight === request) refreshInFlight = null;
          if (active) callbacks.onRefreshing(false);
        });
      refreshInFlight = request;
      return request;
    },
    dispose() {
      if (!active) return;
      active = false;
      stopRecovery();
      stopServerSnapshot?.();
      stopPersonalSnapshot?.();
      stopListenerStatus?.();
    },
  };
}

export function markInterconnectReadFailed<T>(
  state: InterconnectReadState<T>,
): InterconnectReadState<T> {
  return state.phase === "ready"
    ? { ...state, refreshFailed: true }
    : { phase: "failed" };
}

const runtimeIds = new WeakMap<object, number>();
let nextRuntimeId = 0;
function runtimeId(runtime: object): number {
  const existing = runtimeIds.get(runtime);
  if (existing !== undefined) return existing;
  const value = ++nextRuntimeId;
  runtimeIds.set(runtime, value);
  return value;
}

type InterconnectStatusSidebarProps = Readonly<{
  rosterRuntime?: WorkspaceRosterRuntime | undefined;
  personalWorkspaceId?: string | undefined;
  serverRuntime: SidebarRuntime;
  personalRuntime: PersonalSidebarRuntime;
  initialSnapshot?: ServerControlSnapshot | null;
  initialWorkspaceSnapshot?: PersonalDeviceControlSnapshot | null;
  onOpenFullPage?: () => void;
}>;

export function InterconnectStatusSidebar(
  props: InterconnectStatusSidebarProps,
) {
  return (
    <InterconnectStatusSession
      key={`${runtimeId(props.serverRuntime)}:${runtimeId(props.personalRuntime)}`}
      {...props}
    />
  );
}

function InterconnectStatusSession({
  serverRuntime,
  personalRuntime,
  initialSnapshot = null,
  initialWorkspaceSnapshot = null,
  onOpenFullPage,
  rosterRuntime,
  personalWorkspaceId,
}: InterconnectStatusSidebarProps) {
  const [server, setServer] = useState<
    InterconnectReadState<ServerControlSnapshot>
  >(() =>
    initialSnapshot === null
      ? { phase: "loading" }
      : {
          phase: "ready",
          value: initialSnapshot,
          readAtUnixMs: initialSnapshot.refreshed_at_unix_ms,
          refreshFailed: false,
        },
  );
  const [personal, setPersonal] = useState<
    InterconnectReadState<PersonalDeviceControlSnapshot>
  >(() =>
    initialWorkspaceSnapshot === null
      ? { phase: "loading" }
      : {
          phase: "ready",
          value: initialWorkspaceSnapshot,
          readAtUnixMs: Date.now(),
          refreshFailed: false,
        },
  );
  const [refreshing, setRefreshing] = useState(false);
  const [subscriptionFailed, setSubscriptionFailed] = useState(false);
  const observer = useRef<ReturnType<typeof observeInterconnectSidebar> | null>(
    null,
  );

  useEffect(() => {
    const current = observeInterconnectSidebar(
      serverRuntime,
      personalRuntime,
      {
        onServerSnapshot(value) {
          setServer((previous) =>
            previous.phase === "ready" &&
            previous.value === value &&
            !previous.refreshFailed
              ? previous
              : {
                  phase: "ready",
                  value,
                  readAtUnixMs: value.refreshed_at_unix_ms,
                  refreshFailed: false,
                },
          );
        },
        onPersonalSnapshot(value) {
          setPersonal((previous) =>
            previous.phase === "ready" &&
            previous.value === value &&
            !previous.refreshFailed
              ? previous
              : {
                  phase: "ready",
                  value,
                  readAtUnixMs: Date.now(),
                  refreshFailed: false,
                },
          );
        },
        onListenerStatus(value) {
          setServer((previous) =>
            previous.phase === "ready"
              ? {
                  ...previous,
                  value: mergeServerListenerCapacity(previous.value, value),
                }
              : previous,
          );
        },
        onServerError() {
          setServer(markInterconnectReadFailed);
        },
        onPersonalError() {
          setPersonal(markInterconnectReadFailed);
        },
        onSubscriptionError() {
          setSubscriptionFailed(true);
        },
        onRefreshing: setRefreshing,
      },
      initialSnapshot === null,
      initialWorkspaceSnapshot === null,
    );
    observer.current = current;
    return () => {
      current.dispose();
      if (observer.current === current) observer.current = null;
    };
  }, [
    initialSnapshot,
    initialWorkspaceSnapshot,
    personalRuntime,
    serverRuntime,
  ]);

  return (
    <InterconnectStatusSummary
      rosterRuntime={rosterRuntime}
      personalWorkspaceId={personalWorkspaceId}
      server={server}
      personal={personal}
      refreshing={refreshing}
      subscriptionFailed={subscriptionFailed}
      onRefresh={() => void observer.current?.refresh()}
      {...(onOpenFullPage === undefined ? {} : { onOpenFullPage })}
    />
  );
}

export function InterconnectStatusSummary({
  rosterRuntime,
  personalWorkspaceId,
  server,
  personal,
  refreshing,
  subscriptionFailed = false,
  onRefresh,
  onOpenFullPage,
}: Readonly<{
  rosterRuntime?: WorkspaceRosterRuntime | undefined;
  personalWorkspaceId?: string | undefined;
  server: InterconnectReadState<ServerControlSnapshot>;
  personal: InterconnectReadState<PersonalDeviceControlSnapshot>;
  refreshing: boolean;
  subscriptionFailed?: boolean;
  onRefresh: () => void;
  onOpenFullPage?: () => void;
}>) {
  const value = server.phase === "ready" ? server.value : null;
  const personalStatus = personalHostingSummary(personal);
  const serverStatus = serverHostingSummary(server);
  const serverStale =
    server.phase === "ready" && (server.refreshFailed || server.value.stale);
  const pendingCount = value?.initialized
    ? value.pending_applications.length
    : 0;
  const anyListening = personalStatus.listening || serverStatus.listening;
  return (
    <section
      className="sidebar-surface server-control-sidebar"
      aria-labelledby="interconnect-status-title"
    >
      <header className="sidebar-heading">
        <ServerCog size={20} aria-hidden="true" />
        <div>
          <h1 id="interconnect-status-title">互联状态</h1>
          <p>本机工作区</p>
        </div>
        <button
          className="icon-command"
          type="button"
          aria-label="刷新互联状态"
          title="刷新互联状态"
          disabled={refreshing}
          onClick={onRefresh}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw
            className={refreshing ? "spin" : undefined}
            size={16}
            aria-hidden="true"
          />
        </button>
      </header>
      <section className="interconnect-host-status" aria-label="本机监听状态">
        <HostingStatusRow
          icon={Laptop}
          name="个人设备"
          status={personalStatus}
        />
        <HostingStatusRow
          icon={ServerCog}
          name="服务器"
          status={serverStatus}
        />
      </section>
      {anyListening ? (
        <p className="interconnect-reachability">外部可达性未检测</p>
      ) : null}
      {rosterRuntime === undefined ? null : <>
        {personalWorkspaceId === undefined ? null : <WorkspaceMemberList runtime={rosterRuntime}
          source={{ kind: "personal", workspaceId: personalWorkspaceId, localHost: true }} />}
        {value?.workspace_id == null ? null : <WorkspaceMemberList runtime={rosterRuntime}
          source={{ kind: "server", workspaceId: value.workspace_id, localHost: true }} />}
      </>}
      {pendingCount > 0 ? (
        <div className="interconnect-action-summary" role="status">
          <TriangleAlert size={16} aria-hidden="true" />
          <span>{serverStale ? "上次待审批" : "待审批申请"}</span>
          <strong>{pendingApplicationCountLabel(pendingCount)}</strong>
        </div>
      ) : null}
      {value?.initialized ? (
        <dl className="interconnect-secondary-facts">
          <div>
            <dt>成员账号</dt>
            <dd>{value.members.length}</dd>
          </div>
          <div>
            <dt>处理中连接</dt>
            <dd>
              {value.listener.active_connections} /{" "}
              {value.listener.connection_capacity}
            </dd>
          </div>
          {value.health == null ? null : (
            <div>
              <dt>上次自检</dt>
              <dd>{healthSummary(value.health.state)}</dd>
            </div>
          )}
        </dl>
      ) : null}
      {subscriptionFailed ? (
        <p className="interconnect-read-warning" role="status">
          监听自动更新不可用，可手动刷新
        </p>
      ) : null}
      {onOpenFullPage === undefined ? null : (
        <button
          className="sidebar-primary-command"
          type="button"
          onClick={onOpenFullPage}
          {...effectAttributes("press_feedback")}
        >
          <span>管理本机互联</span>
          <ArrowUpRight size={16} aria-hidden="true" />
        </button>
      )}
    </section>
  );
}

type HostingSummary = Readonly<{
  label: string;
  detail: string;
  tone: "open" | "closed" | "pending" | "error" | "unknown";
  listening: boolean;
}>;

function HostingStatusRow({
  icon: Icon,
  name,
  status,
}: Readonly<{
  icon: typeof Laptop;
  name: string;
  status: HostingSummary;
}>) {
  return (
    <div className="interconnect-host-row" data-status={status.tone}>
      <Icon size={18} aria-hidden="true" />
      <div>
        <div className="interconnect-host-row-heading">
          <strong>{name}</strong>
          <span>{status.label}</span>
        </div>
        <small>{status.detail}</small>
      </div>
    </div>
  );
}

function unknownSummary(phase: "loading" | "failed"): HostingSummary {
  return {
    label: phase === "loading" ? "正在读取" : "状态未知",
    detail: phase === "loading" ? "尚未确认监听状态" : "读取失败，请刷新",
    tone: "unknown",
    listening: false,
  };
}

function listenerSummary(
  state: ServerControlListener["state"],
): HostingSummary {
  if (state === "listening")
    return {
      label: "正在监听",
      detail: "本机监听已启动",
      tone: "open",
      listening: true,
    };
  if (state === "starting")
    return {
      label: "正在启动",
      detail: "等待监听启动结果",
      tone: "pending",
      listening: false,
    };
  if (state === "stopping")
    return {
      label: "正在停止",
      detail: "等待监听停止结果",
      tone: "pending",
      listening: false,
    };
  if (state === "failed")
    return {
      label: "监听失败",
      detail: "需要检查本机监听",
      tone: "error",
      listening: false,
    };
  return {
    label: "未开放",
    detail: "本机监听已停止",
    tone: "closed",
    listening: false,
  };
}

function withFreshness(
  status: HostingSummary,
  stale: boolean,
  readAt: number,
): HostingSummary {
  return {
    ...status,
    label: stale ? `上次：${status.label}` : status.label,
    tone: stale ? "unknown" : status.tone,
    detail: `${stale ? "数据待更新" : "读取于"} ${formatReadTime(readAt)}`,
    listening: !stale && status.listening,
  };
}

function personalHostingSummary(
  state: InterconnectReadState<PersonalDeviceControlSnapshot>,
): HostingSummary {
  if (state.phase !== "ready") return unknownSummary(state.phase);
  const hosting = state.value.personal_hosting;
  const status =
    !hosting.supported && hosting.listener_state === "stopped"
      ? {
          label: "当前模式未启用",
          detail: "",
          tone: "closed" as const,
          listening: false,
        }
      : listenerSummary(hosting.listener_state);
  return withFreshness(status, state.refreshFailed, state.readAtUnixMs);
}

function serverHostingSummary(
  state: InterconnectReadState<ServerControlSnapshot>,
): HostingSummary {
  if (state.phase !== "ready") return unknownSummary(state.phase);
  const value = state.value;
  let status: HostingSummary = !value.initialized
    ? { label: "尚未创建", detail: "", tone: "closed", listening: false }
    : listenerSummary(value.listener.state);
  if (value.initialized && value.listener.state === "stopped") {
    if (!value.server_supported) {
      status = {
        label: "当前模式未启用",
        detail: "",
        tone: "closed",
        listening: false,
      };
    } else if (value.listener.recovery_state === "failed") {
      status = {
        label: "恢复失败",
        detail: "",
        tone: "error",
        listening: false,
      };
    } else if (value.listener.desired_enabled) {
      status = {
        label: "等待恢复监听",
        detail: "",
        tone: "pending",
        listening: false,
      };
    }
  }
  return withFreshness(
    status,
    state.refreshFailed || value.stale,
    state.readAtUnixMs,
  );
}

function healthSummary(
  state: NonNullable<ServerControlSnapshot["health"]>["state"],
): string {
  if (state === "healthy") return "正常";
  if (state === "degraded") return "降级";
  if (state === "recovering") return "恢复中";
  if (state === "failed") return "失败";
  return "未检查";
}

const readTimeFormatter = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});
function formatReadTime(value: number): string {
  return Number.isFinite(value) && value > 0
    ? readTimeFormatter.format(value)
    : "时间未知";
}
