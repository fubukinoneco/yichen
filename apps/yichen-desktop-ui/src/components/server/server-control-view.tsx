import {
  Check,
  Clipboard,
  Clock3,
  KeyRound,
  Laptop,
  LoaderCircle,
  Network,
  Pencil,
  RefreshCw,
  Save,
  ServerCog,
  ShieldCheck,
  ShieldX,
  UserCheck,
  UserRoundCog,
  X,
} from "lucide-react";
import type { FormEvent, ReactNode } from "react";
import { Component, useCallback, useEffect, useRef, useState } from "react";

import type {
  ServerInitializationReadiness,
  ServerMemberProfileSetRequest,
  ServerRegistrationFieldDefinition,
  ServerRegistrationPolicy,
  ServerRoleDefinition,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { serverAuthorizationManagementErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import {
  type InterconnectNetworkRuntimePort,
  type InterconnectNetworkSettingsSnapshot,
  interconnectNetworkRuntime,
} from "../../platform/interconnect-network-runtime.js";
import {
  type PersonalDeviceControlRuntimePort,
  type PersonalDeviceControlSnapshot,
  personalDeviceControlRuntime,
} from "../../platform/personal-device-control-runtime.js";
import {
  localServerAuthorizationRuntime,
  type ServerAuthorizationRuntimePort,
} from "../../platform/server-authorization-runtime.js";
import {
  type ServerControlListener,
  type ServerControlMember,
  type ServerControlRuntimePort,
  type ServerControlSnapshot,
  serverControlRuntime,
} from "../../platform/server-control-runtime.js";
import {
  type ServerInitializationRuntimePort,
  serverInitializationRuntime,
} from "../../platform/server-init-runtime.js";
import { ServerMemberPublicCard } from "../profile/index.js";
import { InterconnectStatusSidebar } from "./interconnect-status-sidebar.js";
import { WorkspaceMemberList } from "./workspace-member-list.js";
import type { WorkspaceRosterRuntime } from "../../platform/workspace-roster-runtime.js";
import { PersonalDeviceTrustPanel } from "./personal-device-trust-panel.js";
import { ServerAuthorizationPanel } from "./server-authorization-panel.js";
import { observeServerListenerRecovery } from "./server-listener-recovery-observer.js";
import { ServerMemberProfileEditor } from "./server-member-profile-editor.js";
import { ServerNetworkView } from "./server-network-view.js";
import {
  createRegistrationDraft,
  reconcileRegistrationDraft,
  registrationDraftDrifted,
  registrationFieldsEqual,
  synchronizeSavedRegistrationDraft,
} from "./server-registration-draft.js";
import {
  mergeServerListenerCapacity,
  pendingApplicationCountLabel,
} from "./server-status-model.js";

export { mergeServerListenerCapacity } from "./server-status-model.js";

type ServerControlTab =
  | "overview"
  | "applications"
  | "members"
  | "roles"
  | "authentication"
  | "content";
export type ServerManagementPage = "personal_device" | "server";
type PersonalControlTab = "overview" | "devices" | "network";
type ServerHealth = NonNullable<ServerControlSnapshot["health"]>;
type ServerControlLoadState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "ready"; value: ServerControlSnapshot }>
  | Readonly<{ phase: "failed"; code: string }>;
type ServerPortLoadState =
  | Readonly<{ phase: "loading"; value: number }>
  | Readonly<{ phase: "ready"; value: number }>
  | Readonly<{ phase: "failed"; value: number }>;
export type ServerInitializationNetworkState = Readonly<{
  serverAddress: string;
  serverPortState: ServerPortLoadState;
  listenScope?: InterconnectNetworkSettingsSnapshot["listen_scope"];
}>;
type PersonalHostingLoadState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{
      phase: "ready";
      value: PersonalDeviceControlSnapshot;
      stale?: boolean;
    }>
  | Readonly<{ phase: "failed" }>;
type ServerReadinessLoadState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "ready"; value: ServerInitializationReadiness }>
  | Readonly<{ phase: "failed" }>;

function clearServerListenPublication(snapshot: ServerControlSnapshot): ServerControlSnapshot {
  return {
    ...snapshot,
    invitation_code: null,
    listener: { ...snapshot.listener, listen_addresses: [] },
  };
}

function clearPersonalListenPublication(state: PersonalHostingLoadState): PersonalHostingLoadState {
  if (state.phase !== "ready") return state;
  return {
    ...state,
    value: {
      ...state.value,
      personal_hosting: {
        ...state.value.personal_hosting,
        invitation_code: null,
        listen_addresses: [],
      },
    },
  };
}

const interactionFormatter = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric",
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

type ServerControlViewProps = Readonly<{
  rosterRuntime?: WorkspaceRosterRuntime | undefined;
  personalWorkspaceId?: string | undefined;
  presentation: "sidebar" | "full";
  onOpenFullPage?: () => void;
  serverRuntime?: ServerControlRuntimePort;
  authorizationRuntime?: ServerAuthorizationRuntimePort;
  personalRuntime?: PersonalDeviceControlRuntimePort;
  networkRuntime?: InterconnectNetworkRuntimePort;
  initializationRuntime?: ServerInitializationRuntimePort;
  initialSnapshot?: ServerControlSnapshot | null;
  initialWorkspaceSnapshot?: PersonalDeviceControlSnapshot | null;
  initialReadiness?: ServerInitializationReadiness | null;
  initialServerPort?: number | null;
  initialTab?: ServerControlTab;
  initialPage?: ServerManagementPage;
  modeChangeBusy?: boolean;
  onEnableServerMode?: () => Promise<boolean>;
  onWorkspaceProjectionRefresh?: (workspaceId: string) => Promise<void>;
}>;

export function ServerControlView(props: ServerControlViewProps) {
  return (
    <ServerControlErrorBoundary presentation={props.presentation}>
      {props.presentation === "sidebar" ? (
        <InterconnectStatusSidebar
          rosterRuntime={props.rosterRuntime}
          personalWorkspaceId={props.personalWorkspaceId}
          serverRuntime={props.serverRuntime ?? serverControlRuntime}
          personalRuntime={
            props.personalRuntime ?? personalDeviceControlRuntime
          }
          {...(props.initialSnapshot === undefined
            ? {}
            : { initialSnapshot: props.initialSnapshot })}
          {...(props.initialWorkspaceSnapshot === undefined
            ? {}
            : { initialWorkspaceSnapshot: props.initialWorkspaceSnapshot })}
          {...(props.onOpenFullPage === undefined
            ? {}
            : { onOpenFullPage: props.onOpenFullPage })}
        />
      ) : (
        <ServerControlViewContent {...props} />
      )}
    </ServerControlErrorBoundary>
  );
}

export class ServerControlErrorBoundary extends Component<
  Readonly<{
    children: ReactNode;
    presentation: "sidebar" | "full";
  }>,
  Readonly<{ failed: boolean }>
> {
  override state = { failed: false };

  static getDerivedStateFromError(): Readonly<{ failed: boolean }> {
    return { failed: true };
  }

  private readonly retry = () => {
    this.setState({ failed: false });
  };

  override render() {
    if (!this.state.failed) return this.props.children;
    const titleId = `server-control-${this.props.presentation}-recovery-title`;
    return (
      <section
        className="server-control-recovery"
        aria-labelledby={titleId}
        role="alert"
      >
        <ServerCog size={24} aria-hidden="true" />
        <div>
          <h1 id={titleId}>服务器管理需要重新加载</h1>
          <p>本页遇到界面错误，请重新加载以读取服务器与监听的最新状态。</p>
        </div>
        <button
          type="button"
          onClick={this.retry}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={15} aria-hidden="true" />
          重新加载服务器管理
        </button>
      </section>
    );
  }
}

function ServerControlViewContent({
  serverRuntime = serverControlRuntime,
  authorizationRuntime = localServerAuthorizationRuntime,
  personalRuntime = personalDeviceControlRuntime,
  networkRuntime = interconnectNetworkRuntime,
  initializationRuntime = serverInitializationRuntime,
  initialSnapshot = null,
  initialWorkspaceSnapshot = null,
  initialReadiness = null,
  initialServerPort = null,
  initialTab = "overview",
  initialPage = "personal_device",
  modeChangeBusy = false,
  onEnableServerMode,
  onWorkspaceProjectionRefresh,
  rosterRuntime,
  personalWorkspaceId,
}: ServerControlViewProps) {
  const [state, setState] = useState<ServerControlLoadState>(() =>
    initialSnapshot === null
      ? { phase: "loading" }
      : { phase: "ready", value: initialSnapshot },
  );
  const [tab, setTab] = useState<ServerControlTab>(initialTab);
  const [personalTab, setPersonalTab] =
    useState<PersonalControlTab>("overview");
  const [creationNetworkOpen, setCreationNetworkOpen] = useState(false);
  const [managementPage, setManagementPage] =
    useState<ServerManagementPage>(initialPage);
  const [refreshing, setRefreshing] = useState(false);
  const [pendingNetworkUpdates, setPendingNetworkUpdates] = useState(0);
  const refreshGeneration = useRef(0);
  const [pendingOperation, setOperation] = useState<string | null>(null);
  const operation = pendingOperation ?? (refreshing ? "snapshot-refresh" : null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [serverName, setServerName] = useState("我的易辰服务器");
  const [serverInitializationNetwork, setServerInitializationNetwork] =
    useState<ServerInitializationNetworkState>(() => ({
      serverAddress: loopbackServerAddress(initialServerPort ?? 28_451),
      serverPortState:
        initialServerPort === null
          ? { phase: "loading", value: 28_451 }
          : { phase: "ready", value: initialServerPort },
    }));
  const { serverPortState, listenScope } = serverInitializationNetwork;
  const loopbackOnly = listenScope === "loopback_only";
  const serverAddress = loopbackOnly
    ? loopbackServerAddress(serverPortState.value)
    : serverInitializationNetwork.serverAddress;
  const synchronizeNetworkSettings = useCallback(
    (settings: InterconnectNetworkSettingsSnapshot) => {
      setServerInitializationNetwork((current) =>
        reconcileServerInitializationNetwork(current, settings),
      );
    },
    [],
  );
  const [joinPassword, setJoinPassword] = useState("");
  const [personalHosting, setPersonalHosting] =
    useState<PersonalHostingLoadState>(() =>
      initialWorkspaceSnapshot === null
        ? { phase: "loading" }
        : { phase: "ready", value: initialWorkspaceSnapshot },
    );
  const [serverReadiness, setServerReadiness] =
    useState<ServerReadinessLoadState>(() =>
      initialReadiness === null
        ? { phase: "loading" }
        : { phase: "ready", value: initialReadiness },
    );
  const listenerCapacityWorkspaceId =
    state.phase === "ready" ? (state.value.workspace_id ?? null) : null;
  const serverNeedsInitialization =
    state.phase === "ready" && !state.value.initialized;
  const serverControlContext = useRef({
    active: true,
    workspaceId: listenerCapacityWorkspaceId,
    runtime: serverRuntime,
  });
  useEffect(() => {
    const context = {
      active: true,
      workspaceId: listenerCapacityWorkspaceId,
      runtime: serverRuntime,
    };
    serverControlContext.current = context;
    setOperation((current) =>
      current?.startsWith("account-reset:") ||
      current === "join-password" ||
      current === "registration-policy" ||
      current === "pdi-exposure"
        ? null
        : current,
    );
    setJoinPassword("");
    return () => {
      context.active = false;
    };
  }, [listenerCapacityWorkspaceId, serverRuntime]);
  const setListenerCapacity = useCallback(
    async (capacity: number): Promise<ServerControlListener> => {
      const context = serverControlContext.current;
      if (
        !context.active ||
        listenerCapacityWorkspaceId === null ||
        context.workspaceId !== listenerCapacityWorkspaceId ||
        context.runtime !== serverRuntime
      ) {
        throw new Error("server.listener_capacity_context_changed");
      }
      const next = await serverRuntime.setListenerCapacity(capacity);
      if (!context.active || serverControlContext.current !== context) {
        throw new Error("server.listener_capacity_context_changed");
      }
      setState((current) =>
        current.phase === "ready" &&
        current.value.workspace_id === listenerCapacityWorkspaceId
          ? {
              phase: "ready",
              value: mergeServerListenerCapacity(current.value, next),
            }
          : current,
      );
      return next;
    },
    [listenerCapacityWorkspaceId, serverRuntime],
  );
  const lastSnapshotRuntime = useRef(serverRuntime);
  const acceptServerSnapshot = useCallback(
    (next: ServerControlSnapshot) => {
      const context = serverControlContext.current;
      if (!context.active || context.runtime !== serverRuntime) return;
      const sameSource = lastSnapshotRuntime.current === serverRuntime;
      lastSnapshotRuntime.current = serverRuntime;
      setState((current) => ({
        phase: "ready",
        value: mergeServerHealthSnapshot(
          sameSource ? current : { phase: "loading" },
          next,
        ),
      }));
    },
    [serverRuntime],
  );
  useEffect(() => {
    let recoveryEventsUnavailable = false;
    let reportedRecoveryError: string | null = null;
    if (initialSnapshot === null) setState({ phase: "loading" });
    return observeServerListenerRecovery(
      serverRuntime,
      {
        onSnapshot(value, source) {
          acceptServerSnapshot(value);
          if (reportedRecoveryError !== null) {
            const previousError = reportedRecoveryError;
            reportedRecoveryError = null;
            setError((current) => (current === previousError ? null : current));
          }
          if (
            recoveryEventsUnavailable &&
            serverListenerNeedsRecoveryObservation(value)
          ) {
            setError(
              (current) =>
                current ??
                "无法自动接收服务器监听恢复结果，请使用刷新按钮手动读取状态",
            );
          }
          if (source === "event") setNotice(null);
        },
        onSnapshotError(cause, source) {
          if (source === "initial") {
            setState({ phase: "failed", code: runtimeErrorCode(cause) });
            return;
          }
          const recoveryError = serverControlErrorMessage(
            cause,
            "无法读取服务器监听恢复结果，请手动刷新",
          );
          setState((current) =>
            current.phase === "ready"
              ? {
                  phase: "ready",
                  value: {
                    ...current.value,
                    stale: true,
                    stale_reason_code: runtimeErrorCode(cause),
                  },
                }
              : current,
          );
          reportedRecoveryError = recoveryError;
          setError((current) => current ?? recoveryError);
        },
        onSubscriptionError() {
          recoveryEventsUnavailable = true;
          if (
            initialSnapshot !== null &&
            serverListenerNeedsRecoveryObservation(initialSnapshot)
          ) {
            setError(
              (current) =>
                current ??
                "无法自动接收服务器监听恢复结果，请使用刷新按钮手动读取状态",
            );
          }
        },
      },
      initialSnapshot === null,
    );
  }, [acceptServerSnapshot, initialSnapshot, serverRuntime]);

  useEffect(() => {
    if (initialWorkspaceSnapshot !== null) return;
    let active = true;
    setPersonalHosting({ phase: "loading" });
    void personalRuntime
      .snapshot()
      .then((value) => {
        if (active) setPersonalHosting({ phase: "ready", value });
      })
      .catch(() => {
        if (active) setPersonalHosting({ phase: "failed" });
      });
    return () => {
      active = false;
    };
  }, [initialWorkspaceSnapshot, personalRuntime]);

  useEffect(() => {
    if (
      initialReadiness !== null ||
      managementPage !== "server" ||
      !serverNeedsInitialization
    ) {
      return;
    }
    let active = true;
    setServerReadiness({ phase: "loading" });
    void initializationRuntime
      .readiness()
      .then((value) => {
        if (active) setServerReadiness({ phase: "ready", value });
      })
      .catch(() => {
        if (active) setServerReadiness({ phase: "failed" });
      });
    return () => {
      active = false;
    };
  }, [
    initialReadiness,
    managementPage,
    serverNeedsInitialization,
    initializationRuntime,
  ]);

  useEffect(() => {
    if (
      initialServerPort !== null ||
      managementPage !== "server" ||
      !serverNeedsInitialization ||
      serverPortState.phase !== "loading"
    )
      return;
    let active = true;
    setServerInitializationNetwork((current) => ({
      ...current,
      serverPortState: {
        phase: "loading",
        value: current.serverPortState.value,
      },
    }));
    void networkRuntime
      .status()
      .then((settings) => {
        if (!active) return;
        synchronizeNetworkSettings(settings);
      })
      .catch(() => {
        if (active) {
          setServerInitializationNetwork((current) => ({
            ...current,
            serverPortState: {
              phase: "failed",
              value: current.serverPortState.value,
            },
          }));
        }
      });
    return () => {
      active = false;
    };
  }, [
    initialServerPort,
    managementPage,
    serverNeedsInitialization,
    serverPortState.phase,
    networkRuntime,
    synchronizeNetworkSettings,
  ]);

  async function reloadServerPort() {
    setServerInitializationNetwork((current) => ({
      ...current,
      serverPortState: {
        phase: "loading",
        value: current.serverPortState.value,
      },
    }));
    try {
      synchronizeNetworkSettings(await networkRuntime.status());
    } catch {
      setServerInitializationNetwork((current) => ({
        ...current,
        serverPortState: {
          phase: "failed",
          value: current.serverPortState.value,
        },
      }));
    }
  }

  async function reloadServerReadiness() {
    if (operation !== null) return;
    setServerReadiness({ phase: "loading" });
    setError(null);
    try {
      setServerReadiness({
        phase: "ready",
        value: await initializationRuntime.readiness(),
      });
    } catch {
      setServerReadiness({ phase: "failed" });
      setError("无法检查服务器创建条件，请确认当前身份和运行模式后重试");
    }
  }

  async function enableServerMode() {
    if (
      operation !== null ||
      modeChangeBusy ||
      onEnableServerMode === undefined
    ) {
      return;
    }
    setOperation("server-mode");
    setError(null);
    setNotice(null);
    try {
      if (!(await onEnableServerMode())) {
        setError("无法启用混合模式，请检查运行模式设置后重试");
        return;
      }
      const [readinessResult, snapshotResult] = await Promise.allSettled([
        initializationRuntime.readiness(),
        serverRuntime.snapshot(),
      ]);
      if (readinessResult.status === "fulfilled") {
        setServerReadiness({ phase: "ready", value: readinessResult.value });
      } else {
        setServerReadiness({ phase: "failed" });
      }
      if (snapshotResult.status === "fulfilled") {
        acceptServerSnapshot(snapshotResult.value);
      }
      if (
        readinessResult.status === "rejected" ||
        snapshotResult.status === "rejected"
      ) {
        setError("混合模式已启用，但服务器状态刷新失败，请重新检查");
        return;
      }
      setNotice(
        readinessResult.value.can_initialize
          ? "混合模式已启用，可以创建服务器"
          : "混合模式已启用，请继续处理其余创建条件",
      );
    } catch {
      setError("无法启用混合模式，请检查运行模式设置后重试");
    } finally {
      setOperation(null);
    }
  }

  async function refresh(reason: "manual" | "network" | "server" = "manual") {
    const networkChanged = reason === "network";
    if (!networkChanged && operation !== null) return;
    const generation = ++refreshGeneration.current;
    setRefreshing(true);
    setError(null);
    setNotice(null);
    if (networkChanged) {
      setState((current) => current.phase !== "ready" ? current : {
        phase: "ready",
        value: clearServerListenPublication(current.value),
      });
      setPersonalHosting(clearPersonalListenPublication);
    }
    const shouldRefreshReadiness =
      managementPage === "server" &&
      (state.phase !== "ready" || !state.value.initialized);
    const [serverResult, personalResult, readinessResult] =
      await Promise.allSettled([
        serverRuntime.snapshot(),
        reason === "server" ? Promise.resolve(null) : personalRuntime.snapshot(),
        shouldRefreshReadiness
          ? initializationRuntime.readiness()
          : Promise.resolve(null),
      ]);
    if (generation !== refreshGeneration.current) return;
    if (serverResult.status === "fulfilled") {
      acceptServerSnapshot(serverResult.value);
    }
    if (personalResult.status === "fulfilled" && personalResult.value !== null) {
      setPersonalHosting({ phase: "ready", value: personalResult.value });
    }
    if (
      readinessResult.status === "fulfilled" &&
      readinessResult.value !== null
    ) {
      setServerReadiness({ phase: "ready", value: readinessResult.value });
    }
    const refreshErrors: Array<string> = [];
    if (serverResult.status === "rejected") {
      refreshErrors.push("服务器状态");
      setState((current) =>
        current.phase === "ready"
          ? {
              phase: "ready",
              value: {
                ...current.value,
                stale: true,
                stale_reason_code: "server.snapshot_refresh_failed",
              },
            }
          : { phase: "failed", code: runtimeErrorCode(serverResult.reason) },
      );
    }
    if (personalResult.status === "rejected") {
      refreshErrors.push("个人设备状态");
      setPersonalHosting((current) =>
        current.phase === "ready"
          ? { ...current, stale: true }
          : { phase: "failed" },
      );
    }
    if (readinessResult.status === "rejected") {
      refreshErrors.push("服务器创建条件");
      setServerReadiness({ phase: "failed" });
    }
    if (refreshErrors.length > 0) {
      setError(`${refreshErrors.join("、")}刷新失败`);
    }
    setRefreshing(false);
  }

  async function refreshServerHealth() {
    if (operation !== null) return;
    setOperation("health-refresh");
    setError(null);
    setNotice(null);
    try {
      acceptServerSnapshot(await serverRuntime.refreshHealth());
      setNotice("服务器只读自检已完成");
    } catch (cause) {
      setError(serverControlErrorMessage(cause, "服务器只读自检失败"));
    } finally {
      setOperation(null);
    }
  }

  async function repairServer() {
    if (operation !== null) return;
    setOperation("server-repair");
    setError(null);
    setNotice(null);
    try {
      acceptServerSnapshot(await serverRuntime.repair());
      setNotice("服务器显式修复已完成");
    } catch (cause) {
      setError(serverControlErrorMessage(cause, "服务器修复失败"));
    } finally {
      setOperation(null);
    }
  }

  async function saveWorkspaceProfile(
    displayName: string,
    description: string | null,
    personal: boolean,
  ) {
    if (operation !== null) return;
    setOperation("workspace-profile");
    setError(null);
    setNotice(null);
    try {
      let workspaceId: string | null | undefined;
      if (personal) {
        const next = await personalRuntime.setWorkspaceName(displayName);
        setPersonalHosting({ phase: "ready", value: next });
        workspaceId = next.workspaces.entries.find(
          (entry) => entry.kind === "local_personal",
        )?.workspace_id;
      } else {
        const next = await serverRuntime.setProfile(displayName, description);
        acceptServerSnapshot(next);
        workspaceId = next.workspace_id;
      }
      if (workspaceId)
        await onWorkspaceProjectionRefresh?.(workspaceId).catch(
          () => undefined,
        );
      setNotice("工作区资料已保存");
    } catch (cause) {
      setError(serverControlErrorMessage(cause, "无法保存工作区资料"));
    } finally {
      setOperation(null);
    }
  }

  async function setPersonalListenerEnabled(enabled: boolean) {
    if (personalHosting.phase !== "ready" || operation !== null) return;
    const previous = personalHosting.value;
    setOperation("personal-listener");
    setError(null);
    setNotice(null);
    try {
      setPersonalHosting({
        phase: "ready",
        value: await personalRuntime.setHosting(enabled),
      });
      setNotice(enabled ? "个人设备服务已开放" : "个人设备服务已停止开放");
    } catch (cause) {
      setPersonalHosting({ phase: "ready", value: previous });
      setError(
        enabled ? personalHostingErrorMessage(cause) : "无法停止个人设备服务",
      );
    } finally {
      setOperation(null);
    }
  }

  async function setPersonalBeichen(enabled: boolean) {
    if (
      personalHosting.phase !== "ready" ||
      operation !== null ||
      !personalRuntime.setBeichen
    )
      return;
    setOperation("personal-beichen");
    setError(null);
    try {
      setPersonalHosting({
        phase: "ready",
        value: await personalRuntime.setBeichen(enabled),
      });
    } catch (cause) {
      setError(personalHostingErrorMessage(cause));
    } finally {
      setOperation(null);
    }
  }

  async function setListenerEnabled(enabled: boolean) {
    if (state.phase !== "ready" || operation !== null) return;
    const previous = state.value;
    setOperation("listener");
    setError(null);
    setNotice(null);
    setState({
      phase: "ready",
      value: {
        ...previous,
        listener: {
          ...previous.listener,
          desired_enabled: enabled,
          recovery_state: enabled ? "pending" : "not_requested",
        },
      },
    });
    try {
      const next = await serverRuntime.setListenerEnabled(enabled);
      acceptServerSnapshot(next);
      if (next.listener.recovery_state === "failed") {
        setError(serverListenerRecoveryErrorMessage(next.listener.error_code));
      } else {
        setNotice(enabled ? "已保存自动开放连接设置" : "已取消自动开放连接");
      }
    } catch (cause) {
      try {
        acceptServerSnapshot(await serverRuntime.snapshot());
      } catch {
        setState({ phase: "ready", value: previous });
      }
      setError(
        serverControlErrorMessage(
          cause,
          enabled ? "无法保存并启动服务器监听" : "无法取消服务器自动监听",
        ),
      );
    } finally {
      setOperation(null);
    }
  }

  async function setPdiExposure(exposed: boolean) {
    if (
      state.phase !== "ready" ||
      operation !== null ||
      state.value.stale ||
      typeof state.value.pdi_server_exposed !== "boolean"
    )
      return;
    const context = serverControlContext.current;
    const isCurrent = () =>
      context.active && serverControlContext.current === context;
    if (
      !isCurrent() ||
      context.runtime !== serverRuntime ||
      context.workspaceId === null ||
      context.workspaceId !== state.value.workspace_id
    )
      return;
    setOperation("pdi-exposure");
    setError(null);
    setNotice(null);
    try {
      const next = await serverRuntime.setPdiExposure(
        context.workspaceId,
        exposed,
      );
      if (!isCurrent()) return;
      if (next.workspace_id !== context.workspaceId)
        throw new Error("remote.request_context_changed");
      setState((current) =>
        current.phase === "ready" &&
        current.value.workspace_id === context.workspaceId
          ? {
              phase: "ready",
              value: { ...current.value, pdi_server_exposed: next.exposed },
            }
          : current,
      );
      setNotice(next.exposed ? "已开放北辰中枢（AI）访问" : "已关闭北辰中枢（AI）访问");
    } catch (cause) {
      if (!isCurrent()) return;
      setState((current) =>
        current.phase === "ready" &&
        current.value.workspace_id === context.workspaceId
          ? {
              phase: "ready",
              value: { ...current.value, pdi_server_exposed: null },
            }
          : current,
      );
      setError(
        serverControlErrorMessage(
          cause,
          "还不能确认北辰中枢（AI）是否已开放访问，请刷新后重试",
        ),
      );
    } finally {
      if (isCurrent()) setOperation(null);
    }
  }

  async function reviewApplication(
    applicationId: string,
    approve: boolean,
    primaryRoleId: string,
  ) {
    if (operation !== null) return;
    setOperation(`application:${applicationId}`);
    setError(null);
    setNotice(null);
    try {
      acceptServerSnapshot(
        await serverRuntime.reviewApplication(
          applicationId,
          approve,
          primaryRoleId,
        ),
      );
    } catch {
      setError(approve ? "无法批准该申请" : "无法拒绝该申请");
    } finally {
      setOperation(null);
    }
  }
  async function setMemberProfile(
    request: ServerMemberProfileSetRequest,
  ): Promise<boolean> {
    if (state.phase !== "ready" || operation !== null) return false;
    setOperation(`member-profile:${request.member_id}`);
    setError(null);
    setNotice(null);
    try {
      acceptServerSnapshot(await serverRuntime.setMemberProfile(request));
      setNotice("成员资料已保存");
      return true;
    } catch {
      return false;
    } finally {
      setOperation(null);
    }
  }
  async function resetAccountPassword(
    memberId: string,
    newPassword: string,
  ): Promise<boolean> {
    if (
      state.phase !== "ready" ||
      operation !== null ||
      serverRuntime.resetAccountPassword === undefined
    )
      return false;
    const context = serverControlContext.current;
    const isCurrent = () =>
      context.active && serverControlContext.current === context;
    if (
      !isCurrent() ||
      context.runtime !== serverRuntime ||
      context.workspaceId !== state.value.workspace_id
    )
      return false;
    setOperation(`account-reset:${memberId}`);
    setError(null);
    setNotice(null);
    try {
      const next = await serverRuntime.resetAccountPassword(
        memberId,
        newPassword,
      );
      if (!isCurrent() || next.workspace_id !== context.workspaceId)
        return false;
      acceptServerSnapshot(next);
      setNotice("账号密码已重置，所有设备的旧登录授权已撤销");
      return true;
    } catch {
      if (isCurrent()) setError("无法重置这个服务器账号的密码");
      return false;
    } finally {
      if (isCurrent()) setOperation(null);
    }
  }

  async function createServer(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (
      operation !== null ||
      modeChangeBusy ||
      serverReadiness.phase !== "ready" ||
      !serverReadiness.value.can_initialize ||
      serverName.trim().length === 0 ||
      serverAddress.trim().length === 0 ||
      serverPortState.phase !== "ready" ||
      !serverInitializationAddressMatchesPort(serverAddress, serverPortState)
    ) {
      return;
    }
    setOperation("create-server");
    setError(null);
    setNotice(null);
    let initialized = false;
    try {
      const result = await initializationRuntime.start(
        serverName.trim(),
        [serverAddress.trim()],
        null,
      );
      setServerReadiness({ phase: "ready", value: result.readiness });
      if (result.status !== "initialized") {
        setError(serverReadinessMessage(result.readiness));
        return;
      }
      initialized = true;
      acceptServerSnapshot(await serverRuntime.snapshot());
      setTab("overview");
      setNotice("本机服务器已创建");
    } catch (cause) {
      if (initialized) {
        setState({ phase: "failed", code: "server.snapshot_refresh_failed" });
        setError("本机服务器已创建，但状态刷新失败，请重试");
      } else {
        setError(serverInitializationErrorMessage(cause));
      }
    } finally {
      setOperation(null);
    }
  }

  async function submitJoinPassword(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (operation !== null || joinPassword.length === 0) return;
    const context = serverControlContext.current;
    if (!context.active || context.runtime !== serverRuntime) return;
    const submittedPassword = joinPassword;
    setJoinPassword("");
    setOperation("join-password");
    setError(null);
    setNotice(null);
    try {
      const next = await serverRuntime.setJoinPassword(submittedPassword);
      if (!context.active || serverControlContext.current !== context) return;
      acceptServerSnapshot(next);
      setNotice("加入密码已更新");
    } catch {
      if (context.active && serverControlContext.current === context)
        setError("无法更新加入密码");
    } finally {
      if (context.active && serverControlContext.current === context)
        setOperation(null);
    }
  }

  async function disableJoinPassword() {
    if (operation !== null) return;
    const context = serverControlContext.current;
    if (!context.active || context.runtime !== serverRuntime) return;
    setOperation("join-password");
    setError(null);
    setNotice(null);
    try {
      const next = await serverRuntime.disableJoinPassword();
      if (!context.active || serverControlContext.current !== context) return;
      acceptServerSnapshot(next);
      setNotice("加入密码已关闭；新成员仍需提交签名凭证并通过审批");
    } catch {
      if (context.active && serverControlContext.current === context)
        setError("无法关闭加入密码");
    } finally {
      if (context.active && serverControlContext.current === context)
        setOperation(null);
    }
  }

  async function setContentAvailability(
    contentId: string,
    enabled: boolean,
    allowedRoleIds: ReadonlyArray<string> = [],
  ) {
    if (state.phase !== "ready" || operation !== null) return;
    if (contentId === "server.conversation") {
      setError("服务器成员对话是固定协作能力，不能通过内容开关关闭");
      return;
    }
    const target = state.value.content.find(
      (content) => content.content_id === contentId,
    );
    if (target?.source_availability !== "available") {
      setError(
        target === undefined
          ? "该服务器内容已经不在当前目录中，请刷新后重试"
          : contentConfigurationBlockedReason(target.source_availability),
      );
      return;
    }
    setOperation(`content:${contentId}`);
    setError(null);
    setNotice(null);
    try {
      const next = await serverRuntime.setContentAvailability(
        contentId,
        enabled,
        state.value.policy_generation,
        allowedRoleIds,
      );
      acceptServerSnapshot(next);
      if (
        typeof next.workspace_id === "string" &&
        onWorkspaceProjectionRefresh !== undefined
      ) {
        await onWorkspaceProjectionRefresh(next.workspace_id).catch(
          () => undefined,
        );
      }
      setNotice(
        enabled ? "该内容已向服务器成员开放" : "该内容已停止向服务器成员开放",
      );
    } catch {
      setError("无法更新服务器内容开关");
    } finally {
      setOperation(null);
    }
  }

  async function setRegistrationPolicy(
    expectedRevision: number,
    passwordRequired: boolean,
    fields: ReadonlyArray<ServerRegistrationFieldDefinition>,
  ): Promise<ServerRegistrationPolicy | null> {
    const context = serverControlContext.current;
    if (
      state.phase !== "ready" ||
      state.value.registration_policy == null ||
      operation !== null ||
      !context.active ||
      context.runtime !== serverRuntime
    ) {
      return null;
    }
    setOperation("registration-policy");
    setError(null);
    setNotice(null);
    try {
      const next = await serverRuntime.setRegistrationPolicy(
        expectedRevision,
        passwordRequired,
        fields,
      );
      if (!context.active || serverControlContext.current !== context)
        return null;
      acceptServerSnapshot(next);
      const saved = next.registration_policy;
      if (
        next.stale ||
        saved == null ||
        saved.workspace_id !== context.workspaceId ||
        saved.revision !== expectedRevision + 1 ||
        saved.password_required !== passwordRequired ||
        !registrationFieldsEqual(saved.fields, fields)
      ) {
        setNotice("认证设置已提交，但最新版本尚未核对；当前编辑仍保留，请刷新后核对");
        return null;
      }
      setNotice("服务器认证模式和注册申请表已保存");
      return saved;
    } catch (cause) {
      if (context.active && serverControlContext.current === context)
        setError(
          runtimeErrorCode(cause) === "server.registration_policy_changed"
            ? "服务器注册设置已变更，当前编辑仍保留；请刷新后核对"
            : "无法保存服务器注册设置；当前编辑仍保留，请刷新后重试",
        );
      return null;
    } finally {
      if (context.active && serverControlContext.current === context)
        setOperation(null);
    }
  }
  function beginNetworkUpdate() {
    setPendingNetworkUpdates((count) => count + 1);
  }

  function finishNetworkUpdate() {
    void refresh("network").finally(() => {
      setPendingNetworkUpdates((count) => count - 1);
    });
  }

  return (
    <section className="server-control" aria-labelledby="server-control-title">
      <header className="server-control-heading">
        <div>
          <h1 id="server-control-title">互联服务管理</h1>
          <p>本机工作区</p>
        </div>
        <button
          className="icon-command"
          type="button"
          aria-label="刷新互联状态"
          title="刷新"
          disabled={
            state.phase === "loading" || refreshing || operation !== null
          }
          onClick={() => void refresh()}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw
            className={refreshing ? "spin" : undefined}
            size={17}
            aria-hidden="true"
          />
        </button>
      </header>

      <div className="server-management-shell">
        <nav className="server-management-pages" aria-label="互联管理一级页面">
          <button
            type="button"
            aria-current={
              managementPage === "personal_device" ? "page" : undefined
            }
            onClick={() => setManagementPage("personal_device")}
            {...effectAttributes("press_feedback")}
          >
            <Laptop size={19} aria-hidden="true" />
            <span className="server-management-link-copy">
              <strong className="server-management-link-title">
                个人设备连接
              </strong>
              <small className="server-management-link-description">
                {personalHostingStateLabel(personalHosting)}
              </small>
            </span>
          </button>
          <button
            type="button"
            aria-current={managementPage === "server" ? "page" : undefined}
            onClick={() => {
              if (managementPage !== "server" && state.phase === "ready" && state.value.initialized) {
                void refresh("server");
              }
              setManagementPage("server");
            }}
            {...effectAttributes("press_feedback")}
          >
            <ServerCog size={19} aria-hidden="true" />
            <span className="server-management-link-copy">
              <strong className="server-management-link-title">
                服务器管理
              </strong>
              <small className="server-management-link-description">
                {serverHostingStateLabel(state)}
              </small>
            </span>
          </button>
        </nav>

        {managementPage === "personal_device" ? (
          <div className="server-management-page" data-page="personal-device">
            <header className="server-management-page-heading">
              <div>
                <h2>本人设备</h2>
              </div>
              <span>{personalHostingStateLabel(personalHosting)}</span>
            </header>
            <nav className="server-control-tabs" aria-label="个人设备控制分区">
              {(
                [
                  ["overview", "概览"],
                  ["devices", "设备与申请"],
                  ["network", "网络"],
                ] as const
              ).map(([target, label]) => (
                <button
                  key={target}
                  type="button"
                  aria-pressed={personalTab === target}
                  onClick={() => setPersonalTab(target)}
                  {...effectAttributes("press_feedback")}
                >
                  {label}
                </button>
              ))}
            </nav>
            {personalTab === "overview" ? (
              <div className="server-overview-stack">
                <PersonalHostingPanel
                  state={pendingNetworkUpdates === 0
                    ? personalHosting
                    : clearPersonalListenPublication(personalHosting)}
                  operation={operation}
                  onSetEnabled={(enabled) =>
                    void setPersonalListenerEnabled(enabled)
                  }
                  copyDisabled={pendingNetworkUpdates > 0}
                />
                <label className="server-field server-feature-toggle">
                  <span>允许个人设备访问本机的北辰中枢（AI）</span>
                  <input
                    type="checkbox"
                    checked={
                      personalHosting.phase === "ready" &&
                      personalHosting.value.personal_hosting.beichen_enabled
                    }
                    disabled={
                      personalHosting.phase !== "ready" ||
                      operation !== null ||
                      !personalRuntime.setBeichen
                    }
                    onChange={(event) =>
                      void setPersonalBeichen(event.currentTarget.checked)
                    }
                  />
                </label>
                <small>
                  要让本机的北辰中枢（AI）接收互联会话消息，请在「设置 → 北辰中枢 → 外部渠道 → 易辰原生框架对话设置」中开启接收。
                </small>
                {personalHosting.phase === "ready" ? (
                  <WorkspaceProfileForm
                    displayName={
                      personalHosting.value.workspaces.entries.find(
                        (entry) => entry.kind === "local_personal",
                      )?.display_name ?? "本机个人工作区"
                    }
                    personal
                    running={personalHosting.value.personal_hosting.enabled}
                    busy={operation !== null}
                    onSave={(name, description) =>
                      void saveWorkspaceProfile(name, description, true)
                    }
                  />
                ) : null}
              </div>
            ) : personalTab === "devices" ? (
              <PersonalDeviceTrustPanel
                enabled={
                  personalHosting.phase === "ready" &&
                  personalHosting.value.personal_hosting.enabled
                }
                runtime={personalRuntime}
                {...(onWorkspaceProjectionRefresh === undefined
                  ? {}
                  : {
                      onWorkspaceDirectoryRefresh: onWorkspaceProjectionRefresh,
                    })}
              />
            ) : (
              <ServerNetworkView
                serviceScope="personal_device"
                runtime={networkRuntime}
                onSettingsChange={synchronizeNetworkSettings}
                onSettingsApplying={beginNetworkUpdate}
                onSettingsSettled={finishNetworkUpdate}
              />
            )}
          </div>
        ) : (
          <div className="server-management-page" data-page="server">
            <header className="server-management-page-heading">
              <div>
                <h2>
                  {state.phase === "ready"
                    ? (state.value.display_name ?? "本机服务器")
                    : "本机服务器"}
                </h2>
              </div>
              <span>{serverHostingStateLabel(state)}</span>
            </header>
            {state.phase === "loading" ? (
              <ServerControlStatus
                icon={LoaderCircle}
                message="正在读取服务器状态"
                spin
              />
            ) : state.phase === "failed" ? (
              <ServerControlStatus
                icon={ServerCog}
                message={serverSnapshotErrorMessage(state.code)}
              />
            ) : !state.value.initialized ? (
              <>
                <ServerCreationReadiness
                  state={serverReadiness}
                  busy={operation !== null || modeChangeBusy}
                  onRetry={() => void reloadServerReadiness()}
                  {...(onEnableServerMode === undefined
                    ? {}
                    : { onEnableServerMode: () => void enableServerMode() })}
                />
                <ServerCreationForm
                  serverName={serverName}
                  serverAddress={serverAddress}
                  serverPortState={serverPortState}
                  loopbackOnly={loopbackOnly}
                  readiness={serverReadiness}
                  busy={operation !== null || modeChangeBusy}
                  onServerNameChange={setServerName}
                  onServerAddressChange={(value) =>
                    setServerInitializationNetwork((current) => ({
                      ...current,
                      serverAddress: value,
                    }))
                  }
                  onRetryServerPort={() => void reloadServerPort()}
                  onSubmit={(event) => void createServer(event)}
                />
                <details
                  className="server-creation-network"
                  onToggle={(event) =>
                    setCreationNetworkOpen(event.currentTarget.open)
                  }
                >
                  <summary>
                    <Network size={17} aria-hidden="true" />
                    网络设置
                  </summary>
                  {creationNetworkOpen ? (
                    <ServerNetworkView
                      serviceScope="server"
                      runtime={networkRuntime}
                      onSettingsChange={synchronizeNetworkSettings}
                      onSettingsApplying={beginNetworkUpdate}
                      onSettingsSettled={finishNetworkUpdate}
                    />
                  ) : null}
                </details>
              </>
            ) : (
              <>
                <nav
                  className="server-control-tabs"
                  aria-label="服务器控制分区"
                >
                  {(
                    [
                      ["overview", "概览"],
                      ["authentication", "认证与申请表"],
                      [
                        "applications",
                        `待审批 ${pendingApplicationCountLabel(state.value.pending_applications.length, false)}`,
                      ],
                      ["members", `成员 ${state.value.members.length}`],
                      ["roles", "分组与权限"],
                      ["content", `内容 ${state.value.content.length}`],
                    ] as const
                  ).map(([target, label]) => (
                    <button
                      key={target}
                      type="button"
                      aria-pressed={tab === target}
                      onClick={() => {
                        if (target === "applications" && tab !== target) void refresh("server");
                        setTab(target);
                      }}
                      {...effectAttributes("press_feedback")}
                    >
                      {label}
                    </button>
                  ))}
                </nav>
                {tab === "overview" ? (
                  <div className="server-overview-stack">
                    <ServerOverview
                      snapshot={pendingNetworkUpdates === 0
                        ? state.value
                        : clearServerListenPublication(state.value)}
                      listenerBusy={operation === "listener"}
                      healthBusy={operation === "health-refresh"}
                      repairBusy={operation === "server-repair"}
                      onSetListenerEnabled={(enabled) =>
                        void setListenerEnabled(enabled)
                      }
                      onRefreshHealth={() => void refreshServerHealth()}
                      onRepair={() => void repairServer()}
                      copyDisabled={pendingNetworkUpdates > 0}
                    />
                    <ServerPdiExposureControl
                      exposed={
                        state.value.stale
                          ? null
                          : (state.value.pdi_server_exposed ?? null)
                      }
                      busy={operation !== null}
                      serverSupported={state.value.server_supported}
                      onSetExposure={(exposed) => void setPdiExposure(exposed)}
                    />
                    <ServerNetworkView
                      key={state.value.workspace_id}
                      serviceScope="server"
                      runtime={networkRuntime}
                      listener={state.value.listener}
                      onSetListenerCapacity={setListenerCapacity}
                      onSettingsChange={synchronizeNetworkSettings}
                      onSettingsApplying={beginNetworkUpdate}
                      onSettingsSettled={finishNetworkUpdate}
                    />
                    <WorkspaceProfileForm
                      displayName={state.value.display_name ?? ""}
                      description={state.value.public_description ?? ""}
                      personal={false}
                      running={state.value.listener.enabled}
                      busy={operation !== null}
                      onSave={(name, description) =>
                        void saveWorkspaceProfile(name, description, false)
                      }
                    />
                    <label className="server-field server-feature-toggle">
                      <span>允许服务器成员与本机的北辰中枢（AI）对话</span>
                      <input
                        type="checkbox"
                        checked={
                          state.value.content.find(
                            (item) => item.content_id === "server.beichen_chat",
                          )?.enabled ?? false
                        }
                        disabled={operation !== null}
                        onChange={(event) =>
                          void setContentAvailability(
                            "server.beichen_chat",
                            event.currentTarget.checked,
                            state.value.content.find(
                              (item) =>
                                item.content_id === "server.beichen_chat",
                            )?.allowed_role_ids ?? [],
                          )
                        }
                      />
                    </label>
                  </div>
                ) : tab === "authentication" ? (
                  <ServerAuthentication
                    key={state.value.workspace_id}
                    source={serverRuntime}
                    snapshot={state.value}
                    operation={operation}
                    joinPassword={joinPassword}
                    onJoinPasswordChange={setJoinPassword}
                    onJoinPasswordSubmit={(event) =>
                      void submitJoinPassword(event)
                    }
                    onDisableJoinPassword={() => void disableJoinPassword()}
                    onSave={setRegistrationPolicy}
                  />
                ) : tab === "applications" ? (
                  <ServerApplications
                    snapshot={state.value}
                    operation={operation}
                    onReview={(applicationId, approve, primaryRoleId) =>
                      void reviewApplication(
                        applicationId,
                        approve,
                        primaryRoleId,
                      )
                    }
                  />
                ) : tab === "members" ? (
                  <>
                    {rosterRuntime === undefined ? null : <>
                      {personalWorkspaceId === undefined ? null : <WorkspaceMemberList runtime={rosterRuntime}
                        source={{ kind: "personal", workspaceId: personalWorkspaceId, localHost: true }} />}
                      {state.value.workspace_id == null ? null : <WorkspaceMemberList runtime={rosterRuntime}
                        source={{ kind: "server", workspaceId: state.value.workspace_id, localHost: true }} />}
                    </>}
                    <ServerAuthorizationPanel
                      runtime={authorizationRuntime}
                      initialTab="members"
                    />
                    <ServerMembers
                      snapshot={state.value}
                      operation={operation}
                      onSaveProfile={setMemberProfile}
                      onResetAccountPassword={
                        serverRuntime.resetAccountPassword === undefined
                          ? undefined
                          : resetAccountPassword
                      }
                    />
                  </>
                ) : tab === "roles" ? (
                  <ServerAuthorizationPanel runtime={authorizationRuntime} />
                ) : tab === "content" ? (
                  <ServerContent
                    snapshot={state.value}
                    operation={operation}
                    onSetEnabled={(contentId, enabled, roleIds) =>
                      void setContentAvailability(contentId, enabled, roleIds)
                    }
                  />
                ) : (
                  <ServerControlStatus
                    icon={ServerCog}
                    message="请选择服务器控制页面"
                  />
                )}
              </>
            )}
          </div>
        )}
      </div>
      {error === null ? null : (
        <p className="server-control-error" role="alert">
          {error}
        </p>
      )}
      {notice === null ? null : (
        <p className="server-control-notice" role="status">
          {notice}
        </p>
      )}
    </section>
  );
}

export function WorkspaceProfileForm({
  displayName,
  description = "",
  personal,
  running,
  busy,
  onSave,
}: {
  displayName: string;
  description?: string;
  personal: boolean;
  running: boolean;
  busy: boolean;
  onSave: (name: string, description: string | null) => void;
}) {
  const [name, setName] = useState(displayName);
  const [publicDescription, setPublicDescription] = useState(description);
  useEffect(() => {
    setName(displayName);
  }, [displayName]);
  useEffect(() => {
    setPublicDescription(description);
  }, [description]);
  const changed =
    name.trim() !== displayName ||
    (!personal && publicDescription.trim() !== description);
  return (
    <form
      className="workspace-profile-form"
      onSubmit={(event) => {
        event.preventDefault();
        if (!busy && changed && name.trim())
          onSave(
            name.trim(),
            personal ? null : publicDescription.trim() || null,
          );
      }}
    >
      <label className="server-field">
        <span>{personal ? "个人工作区名称" : "服务器名称"}</span>
        <input
          value={name}
          maxLength={128}
          required
          disabled={busy}
          onChange={(event) => setName(event.currentTarget.value)}
        />
      </label>
      {!personal ? (
        <label className="server-field">
          <span>公开简介</span>
          <input
            value={publicDescription}
            maxLength={512}
            disabled={busy}
            onChange={(event) =>
              setPublicDescription(event.currentTarget.value)
            }
          />
        </label>
      ) : null}
      {running ? <small>更改名称会短暂中断现有连接。</small> : null}
      <button
        type="submit"
        aria-label="保存工作区资料"
        title="保存工作区资料"
        disabled={busy || !changed || !name.trim()}
      >
        <Save size={16} aria-hidden="true" />
      </button>
    </form>
  );
}

function InvitationRow({ label, code, disabled }: Readonly<{
  label: string;
  code: string;
  disabled: boolean;
}>) {
  const [feedback, setFeedback] = useState<"copied" | "failed" | null>(null);
  const attempt = useRef(0);
  useEffect(() => {
    setFeedback(null);
    return () => { attempt.current += 1; };
  }, [code]);
  useEffect(() => {
    if (!feedback) return;
    const timer = window.setTimeout(() => setFeedback(null), 3500);
    return () => window.clearTimeout(timer);
  }, [feedback]);

  async function copy() {
    if (disabled || !code) return;
    const current = ++attempt.current;
    setFeedback(null);
    try {
      await navigator.clipboard.writeText(code);
      if (current === attempt.current) setFeedback("copied");
    } catch {
      if (current === attempt.current) setFeedback("failed");
    }
  }

  return (
    <div className="server-invitation-row">
      <div>
        <span>{label}<strong role="status" className={feedback === "failed" ? "server-control-error" : undefined}>
          {feedback === "copied" ? "已复制" : feedback === "failed" ? "复制失败" : ""}
        </strong></span>
        <code>{code}</code>
      </div>
      <button className="icon-command" type="button" disabled={disabled || !code}
        aria-label={`复制${label}`} title="复制邀请代码" onClick={() => void copy()}
        {...effectAttributes("press_feedback")}>
        {feedback === "copied" ? <Check size={16} aria-hidden="true" /> : <Clipboard size={16} aria-hidden="true" />}
      </button>
    </div>
  );
}

function PersonalHostingPanel({
  state,
  operation,
  onSetEnabled,
  copyDisabled,
}: Readonly<{
  state: PersonalHostingLoadState;
  operation: string | null;
  onSetEnabled: (enabled: boolean) => void;
  copyDisabled: boolean;
}>) {
  if (state.phase === "loading") {
    return (
      <ServerControlStatus
        icon={LoaderCircle}
        message="正在读取个人设备服务状态"
        spin
      />
    );
  }
  if (state.phase === "failed") {
    return (
      <ServerControlStatus icon={Network} message="个人设备服务状态暂不可读" />
    );
  }
  const hosting = state.value.personal_hosting;
  const listenerBusy = operation === "personal-listener";
  return (
    <section className="server-control-panel" aria-label="个人设备服务">
      <header className="server-service-heading">
        <div>
          <h2>个人设备服务</h2>
          <p>同一身份设备使用个人设备端口连接</p>
        </div>
        <span>{listenerLabel(hosting.listener_state)}</span>
      </header>
      <div className="server-listener-row">
        <div>
          <strong>个人设备对外服务</strong>
          <small>
            {hosting.supported
              ? "关闭后断开外部连接，本机工作区与数据保留。仅同一身份设备可申请，由源设备确认准入"
              : "当前运行模式不支持个人设备服务"}
          </small>
        </div>
        <label className="switch-control">
          <span className="visually-hidden">个人设备对外服务</span>
          <input
            type="checkbox"
            checked={hosting.enabled}
            disabled={
              !hosting.supported ||
              hosting.listener_state === "stopping" ||
              listenerBusy ||
              operation !== null
            }
            onChange={(event) => onSetEnabled(event.currentTarget.checked)}
          />
        </label>
      </div>
      {hosting.enabled && typeof hosting.invitation_code === "string" ? (
        <InvitationRow label="个人设备邀请代码" code={hosting.invitation_code} disabled={copyDisabled} />
      ) : null}
      {hosting.enabled && hosting.listen_addresses.length > 0 ? (
        <div className="server-addresses">
          <Network size={17} aria-hidden="true" />
          <span>{hosting.listen_addresses.join(" · ")}</span>
        </div>
      ) : null}
      {!hosting.enabled && hosting.error_code ? (
        <p className="server-control-error" role="alert">
          {personalHostingErrorMessage(hosting.error_code)}
        </p>
      ) : null}
    </section>
  );
}

export function ServerPdiExposureControl({
  exposed,
  busy,
  serverSupported,
  onSetExposure,
}: Readonly<{
  exposed: boolean | null;
  busy: boolean;
  serverSupported: boolean;
  onSetExposure: (exposed: boolean) => void;
}>) {
  return (
    <div className="server-listener-row">
      <div>
        <strong>开放个人互联设备上所有北辰中枢（AI）的访问权限</strong>
        <small role="status">
          {exposed === null ? "当前状态不可用" : exposed ? "已开启" : "已关闭"}
        </small>
      </div>
      {exposed === null ? null : (
        <label className="switch-control">
          <span className="visually-hidden">开放个人互联设备上所有北辰中枢（AI）的访问权限</span>
          <input
            type="checkbox"
            checked={exposed}
            disabled={busy || (!serverSupported && !exposed)}
            onChange={(event) => onSetExposure(event.currentTarget.checked)}
          />
        </label>
      )}
    </div>
  );
}

function ServerOverview({
  snapshot,
  listenerBusy,
  healthBusy,
  repairBusy,
  onSetListenerEnabled,
  onRefreshHealth,
  onRepair,
  copyDisabled,
}: Readonly<{
  snapshot: ServerControlSnapshot;
  listenerBusy: boolean;
  healthBusy: boolean;
  repairBusy: boolean;
  onSetListenerEnabled: (enabled: boolean) => void;
  onRefreshHealth: () => void;
  onRepair: () => void;
  copyDisabled: boolean;
}>) {
  const lastInteraction = snapshot.members.reduce<number | null>(
    (latest, member) => {
      const interaction = member.last_interaction_at_unix_ms;
      return typeof interaction === "number" &&
        (latest === null || interaction > latest)
        ? interaction
        : latest;
    },
    null,
  );
  const health = snapshot.health ?? null;
  const warningTotal = healthWarningTotal(health);
  const listenerNeedsAttention = !serverListenerIntentConverged(
    snapshot.listener,
  );
  return (
    <section className="server-control-panel" aria-label="服务器概览">
      <header className="server-service-heading">
        <div>
          <h2>服务器开放服务</h2>
          <p>管理服务器成员、审批、内容与加入许可</p>
        </div>
        <span>{listenerLabel(snapshot.listener.state)}</span>
      </header>
      {snapshot.stale ? (
        <div className="server-health-stale" role="status">
          <RefreshCw size={16} aria-hidden="true" />
          <span>
            <strong>正在显示上次成功读取的服务器数据</strong>
            <small>
              {staleSnapshotMessage(snapshot.stale_reason_code)} 最近成功刷新：
              {formatInteraction(snapshot.refreshed_at_unix_ms)}
            </small>
          </span>
        </div>
      ) : null}
      <div
        className="server-health-summary"
        data-state={health?.state ?? "unknown"}
      >
        <div className="server-health-heading">
          <span>
            {health?.state === "failed" ? (
              <ShieldX size={17} aria-hidden="true" />
            ) : (
              <ShieldCheck size={17} aria-hidden="true" />
            )}
            <strong>{serverHealthStateLabel(health?.state)}</strong>
          </span>
          <small>
            {health === null
              ? "尚未执行只读自检"
              : `自检于 ${formatInteraction(health.checked_at_unix_ms)}`}
          </small>
        </div>
        {health === null ? null : (
          <>
            <dl className="server-health-facts">
              <div>
                <dt>数据库</dt>
                <dd>{serverSubsystemStateLabel(health.database_state)}</dd>
              </div>
              <div>
                <dt>连接监听</dt>
                <dd>{serverSubsystemStateLabel(health.listener_state)}</dd>
              </div>
              <div>
                <dt>隔离记录</dt>
                <dd>{warningTotal}</dd>
              </div>
            </dl>
            {warningTotal > 0 ? (
              <p className="server-health-warning">
                自检已隔离格式异常记录：{healthWarningSummary(health)}
                。正常记录仍可读取， 隔离内容未在界面中暴露。
              </p>
            ) : null}
            {health.diagnostic_code == null ? null : (
              <p className="server-health-diagnostic">
                {serverHealthDiagnosticLabel(health.diagnostic_code)}
                {health.recovery_attempts > 0
                  ? `（已执行 ${health.recovery_attempts} 次有界恢复）`
                  : ""}
              </p>
            )}
          </>
        )}
        <div className="server-health-actions">
          <button
            type="button"
            disabled={healthBusy || repairBusy || !snapshot.server_supported}
            onClick={onRefreshHealth}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw
              className={healthBusy ? "spin" : undefined}
              size={15}
              aria-hidden="true"
            />
            只读自检
          </button>
          <button
            type="button"
            disabled={healthBusy || repairBusy || !snapshot.server_supported}
            onClick={onRepair}
            {...effectAttributes("press_feedback")}
          >
            <ServerCog
              className={repairBusy ? "spin" : undefined}
              size={15}
              aria-hidden="true"
            />
            显式修复
          </button>
        </div>
      </div>
      <div className="server-listener-row">
        <div>
          <strong>服务器对外服务</strong>
          <small>
            {!snapshot.listener.desired_enabled &&
            snapshot.listener.state === "stopped"
              ? "服务器已创建，当前未开放连接。开启后按已保存的监听范围提供服务，重启后自动开放。"
              : `当前${listenerLabel(snapshot.listener.state)}，重启后${snapshot.listener.desired_enabled ? "自动开放" : "不自动开放"}。`}
            关闭服务会断开连接并停止专属任务，本地论坛、工作区与数据保留。
          </small>
        </div>
        <label className="switch-control">
          <span className="visually-hidden">服务器对外服务</span>
          <input
            type="checkbox"
            checked={snapshot.listener.desired_enabled}
            disabled={
              listenerBusy ||
              snapshot.listener.state === "stopping" ||
              (!snapshot.server_supported && !snapshot.listener.desired_enabled)
            }
            onChange={(event) =>
              onSetListenerEnabled(event.currentTarget.checked)
            }
          />
        </label>
      </div>
      {listenerNeedsAttention ? (
        <div
          className="server-listener-recovery"
          data-state={snapshot.listener.recovery_state}
          role={
            snapshot.listener.recovery_state === "failed" ? "alert" : "status"
          }
        >
          <div>
            <strong>{listenerRecoveryLabel(snapshot.listener)}</strong>
            {typeof snapshot.listener.error_code !== "string" ? null : (
              <small>
                {serverListenerRecoveryErrorMessage(
                  snapshot.listener.error_code,
                )}{" "}
                <code>{snapshot.listener.error_code}</code>
              </small>
            )}
          </div>
          <span className="server-listener-recovery-actions">
            {!snapshot.listener.desired_enabled || snapshot.server_supported ? (
              <button
                type="button"
                disabled={listenerBusy}
                onClick={() =>
                  onSetListenerEnabled(snapshot.listener.desired_enabled)
                }
                {...effectAttributes("press_feedback")}
              >
                <RefreshCw size={15} aria-hidden="true" />
                {snapshot.listener.desired_enabled
                  ? "重试开放连接"
                  : "重试停止连接"}
              </button>
            ) : null}
            {snapshot.listener.desired_enabled ? (
              <button
                type="button"
                disabled={listenerBusy}
                onClick={() => onSetListenerEnabled(false)}
                {...effectAttributes("press_feedback")}
              >
                <X size={15} aria-hidden="true" />
                取消自动恢复
              </button>
            ) : null}
          </span>
        </div>
      ) : null}
      {!snapshot.server_supported ? (
        <p className="server-service-note" role="status">
          当前运行模式未启用服务器托管。请在常规设置中切换到服务器或混合模式，再启动监听。
        </p>
      ) : null}
      <dl className="server-overview-facts">
        <div>
          <dt>
            <ShieldCheck size={16} aria-hidden="true" /> 成员
          </dt>
          <dd>{snapshot.members.length}</dd>
        </div>
        <div>
          <dt>
            <UserCheck size={16} aria-hidden="true" /> 待审批
          </dt>
          <dd>
            {pendingApplicationCountLabel(
              snapshot.pending_applications.length,
              false,
            )}
          </dd>
        </div>
        <div>
          <dt>
            <Clock3 size={16} aria-hidden="true" /> 最后交互
          </dt>
          <dd>{formatInteraction(lastInteraction)}</dd>
        </div>
      </dl>
      <div className="server-addresses">
        <Network size={17} aria-hidden="true" />
        <span>
          {snapshot.listener.listen_addresses.length === 0
            ? "暂无监听地址"
            : snapshot.listener.listen_addresses.join(" · ")}
        </span>
      </div>
      {typeof snapshot.invitation_code !== "string" ? null : (
        <InvitationRow label="服务器邀请代码" code={snapshot.invitation_code} disabled={copyDisabled} />
      )}
    </section>
  );
}

function ServerAuthentication({
  source,
  snapshot,
  operation,
  joinPassword,
  onJoinPasswordChange,
  onJoinPasswordSubmit,
  onDisableJoinPassword,
  onSave,
}: Readonly<{
  source: ServerControlRuntimePort;
  snapshot: ServerControlSnapshot;
  operation: string | null;
  joinPassword: string;
  onJoinPasswordChange: (value: string) => void;
  onJoinPasswordSubmit: (event: FormEvent<HTMLFormElement>) => void;
  onDisableJoinPassword: () => void;
  onSave: (
    expectedRevision: number,
    passwordRequired: boolean,
    fields: ReadonlyArray<ServerRegistrationFieldDefinition>,
  ) => Promise<ServerRegistrationPolicy | null>;
}>) {
  const policy = snapshot.registration_policy;
  const [draft, setDraft] = useState(() => createRegistrationDraft(policy));
  const sourceContext = useRef({ source, active: true });

  useEffect(() => {
    const context = sourceContext.current;
    if (!context.active || context.source !== source) {
      context.active = false;
      sourceContext.current = { source, active: true };
      setDraft(createRegistrationDraft(policy));
    } else {
      setDraft((current) => reconcileRegistrationDraft(current, policy));
    }
  }, [source, policy]);

  useEffect(() => {
    const context = sourceContext.current;
    return () => {
      context.active = false;
    };
  }, [source]);

  const { passwordRequired, fields } = draft;
  const setPasswordRequired = (value: boolean) =>
    setDraft((current) => ({ ...current, passwordRequired: value }));
  const setFields = (
    update: (
      current: Array<ServerRegistrationFieldDefinition>,
    ) => Array<ServerRegistrationFieldDefinition>,
  ) => setDraft((current) => ({ ...current, fields: update(current.fields) }));

  if (policy == null || sourceContext.current.source !== source) {
    return (
      <ServerControlStatus icon={ShieldX} message="服务器注册策略暂不可读" />
    );
  }

  const busy = operation !== null;
  const canRequirePassword = snapshot.join_password_configured;
  const drifted = registrationDraftDrifted(draft, policy);

  async function save() {
    if (busy || drifted || draft.baseline === null) return;
    const submitted = draft;
    const context = sourceContext.current;
    const saved = await onSave(
      draft.baseline.revision,
      passwordRequired,
      fields,
    );
    if (
      saved === null ||
      !context.active ||
      sourceContext.current !== context
    )
      return;
    setDraft((current) =>
      synchronizeSavedRegistrationDraft(current, submitted, saved),
    );
  }

  return (
    <section className="server-control-panel server-authentication-panel">
      <header className="server-service-heading">
        <div>
          <h2>认证模式与注册申请表</h2>
          <p>密码只用于验证，不会出现在申请审核或成员列表中</p>
        </div>
        <span>版本 {policy.revision}</span>
      </header>

      {drifted ? (
        <div className="server-registration-conflict" role="status">
          <p>服务端注册设置已变更，当前编辑仍保留</p>
          <button
            type="button"
            disabled={busy}
            onClick={() =>
              setDraft((current) => ({ ...current, baseline: policy }))
            }
            {...effectAttributes("press_feedback")}
          >
            以当前版本继续保存
          </button>
        </div>
      ) : null}

      <div className="server-auth-mode-row">
        <div>
          <strong>注册时必须提供服务器密码</strong>
          <small>
            {canRequirePassword
              ? "启用后，申请人必须同时通过密码验证并提交申请表"
              : "请先在下方设置服务器密码，再启用此认证模式"}
          </small>
        </div>
        <label className="switch-control">
          <span className="visually-hidden">注册时必须提供服务器密码</span>
          <input
            type="checkbox"
            checked={passwordRequired}
            disabled={busy || (!canRequirePassword && !passwordRequired)}
            onChange={(event) =>
              setPasswordRequired(event.currentTarget.checked)
            }
          />
        </label>
      </div>

      <form
        className="server-entry-secret-form"
        onSubmit={onJoinPasswordSubmit}
      >
        <label>
          <span>服务器密码</span>
          <span className="server-secret-input">
            <KeyRound size={16} aria-hidden="true" />
            <input
              type="password"
              value={joinPassword}
              maxLength={256}
              required
              autoComplete="new-password"
              disabled={busy || !snapshot.server_supported}
              placeholder={
                snapshot.join_password_configured
                  ? "输入新密码以更换"
                  : "设置后才可要求申请人提供密码"
              }
              onChange={(event) =>
                onJoinPasswordChange(event.currentTarget.value)
              }
            />
          </span>
          <small>
            这是密码，不存在“首次暗号”。请勿使用银行卡密码或含私人信息的密码。
          </small>
        </label>
        <span className="server-password-actions">
          {snapshot.join_password_configured ? (
            <button
              type="button"
              disabled={busy}
              onClick={onDisableJoinPassword}
              {...effectAttributes("press_feedback")}
            >
              关闭密码
            </button>
          ) : null}
          <button
            type="submit"
            disabled={busy || joinPassword.length === 0}
            {...effectAttributes("press_feedback")}
          >
            {snapshot.join_password_configured ? "更换密码" : "设置密码"}
          </button>
        </span>
      </form>

      <div className="server-registration-field-list">
        {fields.map((field, index) => {
          const systemField =
            field.field_id === "user_nickname" ||
            field.field_id === "application_reason";
          return (
            <article key={field.field_id} className="server-registration-field">
              <header>
                <strong>{systemField ? "标准信息" : "自定义信息"}</strong>
                <code>{field.field_id}</code>
                {systemField ? null : (
                  <button
                    className="icon-command danger"
                    type="button"
                    aria-label={`删除${field.title}`}
                    title="删除信息条目"
                    disabled={busy}
                    onClick={() =>
                      setFields((current) =>
                        current
                          .filter(
                            (candidate) =>
                              candidate.field_id !== field.field_id,
                          )
                          .map((candidate, nextIndex) => ({
                            ...candidate,
                            sort_order: (nextIndex + 1) * 10,
                          })),
                      )
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    <X size={15} aria-hidden="true" />
                  </button>
                )}
              </header>
              <label>
                <span>标题</span>
                <input
                  value={field.title}
                  maxLength={80}
                  required
                  disabled={busy}
                  onChange={(event) => {
                    const title = event.currentTarget.value;
                    setFields((current) =>
                      replaceRegistrationField(current, index, {
                        ...field,
                        title,
                      }),
                    );
                  }}
                />
              </label>
              <label>
                <span>填写说明</span>
                <input
                  value={field.description}
                  maxLength={512}
                  disabled={busy}
                  onChange={(event) => {
                    const description = event.currentTarget.value;
                    setFields((current) =>
                      replaceRegistrationField(current, index, {
                        ...field,
                        description,
                      }),
                    );
                  }}
                />
              </label>
              <label>
                <span>输入方式</span>
                <select
                  value={field.input_kind}
                  disabled={busy}
                  onChange={(event) => {
                    const inputKind = event.currentTarget.value as
                      | "short_text"
                      | "long_text";
                    setFields((current) =>
                      replaceRegistrationField(current, index, {
                        ...field,
                        input_kind: inputKind,
                      }),
                    );
                  }}
                >
                  <option value="short_text">单行文字</option>
                  <option value="long_text">多行说明</option>
                </select>
              </label>
              <label className="server-registration-required">
                <input
                  type="checkbox"
                  checked={field.required}
                  disabled={busy || field.field_id === "user_nickname"}
                  onChange={(event) => {
                    const required = event.currentTarget.checked;
                    setFields((current) =>
                      replaceRegistrationField(current, index, {
                        ...field,
                        required,
                      }),
                    );
                  }}
                />
                <span>必填</span>
              </label>
            </article>
          );
        })}
      </div>
      <footer className="server-panel-actions">
        <button
          type="button"
          disabled={busy || fields.length >= 32}
          onClick={() =>
            setFields((current) => [...current, newRegistrationField(current)])
          }
          {...effectAttributes("press_feedback")}
        >
          添加信息条目
        </button>
        <button
          className="surface-primary-command"
          type="button"
          disabled={
            busy ||
            drifted ||
            (passwordRequired && !canRequirePassword) ||
            fields.some((field) => field.title.trim() === "")
          }
          onClick={() => void save()}
          {...effectAttributes("press_feedback")}
        >
          保存认证设置
        </button>
      </footer>
    </section>
  );
}

function replaceRegistrationField(
  fields: ReadonlyArray<ServerRegistrationFieldDefinition>,
  index: number,
  field: ServerRegistrationFieldDefinition,
): Array<ServerRegistrationFieldDefinition> {
  return fields.map((candidate, candidateIndex) =>
    candidateIndex === index ? field : candidate,
  );
}

function newRegistrationField(
  fields: ReadonlyArray<ServerRegistrationFieldDefinition>,
): ServerRegistrationFieldDefinition {
  let sequence = 1;
  const ids = new Set(fields.map((field) => field.field_id));
  while (ids.has(`custom_field_${sequence}`)) sequence += 1;
  return {
    field_id: `custom_field_${sequence}`,
    title: "新增信息：",
    description: "",
    required: false,
    input_kind: "short_text",
    sort_order: (fields.length + 1) * 10,
  };
}

function ServerCreationReadiness({
  state,
  busy,
  onRetry,
  onEnableServerMode,
}: Readonly<{
  state: ServerReadinessLoadState;
  busy: boolean;
  onRetry: () => void;
  onEnableServerMode?: () => void;
}>) {
  if (state.phase === "loading") {
    return (
      <section className="server-creation-readiness" data-state="loading">
        <LoaderCircle className="spin" size={20} aria-hidden="true" />
        <div>
          <strong>正在检查服务器创建条件</strong>
          <p>正在确认本机身份、运行模式和服务器数据目录。</p>
        </div>
      </section>
    );
  }
  if (state.phase === "failed") {
    return (
      <section className="server-creation-readiness" data-state="blocked">
        <ShieldX size={20} aria-hidden="true" />
        <div>
          <strong>无法读取服务器创建条件</strong>
          <p>请确认桌面运行时可用后重试。</p>
        </div>
        <button
          type="button"
          disabled={busy}
          onClick={onRetry}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={15} aria-hidden="true" />
          重试
        </button>
      </section>
    );
  }
  const readiness = state.value;
  const canEnableServerMode =
    readiness.reason === "circle_service_unavailable" &&
    onEnableServerMode !== undefined;
  return (
    <section
      className="server-creation-readiness"
      data-state={readiness.can_initialize ? "ready" : "blocked"}
    >
      {readiness.can_initialize ? (
        <ShieldCheck size={20} aria-hidden="true" />
      ) : (
        <ShieldX size={20} aria-hidden="true" />
      )}
      <div>
        <strong>
          {readiness.can_initialize
            ? "服务器创建条件已就绪"
            : "当前无法创建服务器"}
        </strong>
        <p>{serverReadinessMessage(readiness)}</p>
        <dl>
          <div>
            <dt>本机身份</dt>
            <dd>{readiness.authenticated ? "已认证" : "未认证"}</dd>
          </div>
          <div>
            <dt>服务器模式</dt>
            <dd>{readiness.circle_service_available ? "可用" : "未启用"}</dd>
          </div>
          <div>
            <dt>数据目录</dt>
            <dd>{readiness.server_root_available ? "可用" : "不可用"}</dd>
          </div>
        </dl>
      </div>
      {readiness.can_initialize ? null : (
        <button
          type="button"
          disabled={busy}
          onClick={canEnableServerMode ? onEnableServerMode : onRetry}
          {...effectAttributes("press_feedback")}
        >
          {canEnableServerMode ? (
            <ServerCog size={15} aria-hidden="true" />
          ) : (
            <RefreshCw size={15} aria-hidden="true" />
          )}
          {canEnableServerMode ? "启用混合模式" : "重新检查"}
        </button>
      )}
    </section>
  );
}

function serverReadinessMessage(
  readiness: ServerInitializationReadiness,
): string {
  if (readiness.can_initialize) {
    return "创建后将持续有效，直到服务器主人主动更改或撤销。";
  }
  const reason: string | null = readiness.reason ?? null;
  if (reason === "authentication_required") {
    return "尚未完成本机身份认证，请先登录或创建本机身份。";
  }
  if (reason === "circle_service_unavailable") {
    return "当前运行模式没有启用服务器服务，请切换到服务器或混合模式。";
  }
  if (reason === "server_root_unavailable") {
    return "服务器数据目录暂不可用，请检查本地存储后重试。";
  }
  if (reason === "server_root_incomplete") {
    return "检测到未完成的服务器目录，系统不会覆盖或删除，请使用显式修复。";
  }
  if (reason === "server_root_invalid") {
    return "检测到无效的服务器材料，系统已停止创建以保护现有数据，请使用显式修复。";
  }
  if (reason === "already_initialized") {
    return "检测到本机服务器已经创建，请刷新服务器状态。";
  }
  return "创建条件尚未满足，请刷新后重试。";
}

function ServerCreationForm({
  serverName,
  serverAddress,
  serverPortState,
  loopbackOnly,
  readiness,
  busy,
  onServerNameChange,
  onServerAddressChange,
  onRetryServerPort,
  onSubmit,
}: Readonly<{
  serverName: string;
  serverAddress: string;
  serverPortState: ServerPortLoadState;
  loopbackOnly: boolean;
  readiness: ServerReadinessLoadState;
  busy: boolean;
  onServerNameChange: (value: string) => void;
  onServerAddressChange: (value: string) => void;
  onRetryServerPort: () => void;
  onSubmit: (event: FormEvent<HTMLFormElement>) => void;
}>) {
  const addressMatchesConfiguration = serverInitializationAddressMatchesPort(
    serverAddress,
    serverPortState,
  );
  const creationReady =
    readiness.phase === "ready" && readiness.value.can_initialize;
  return (
    <form className="server-creation-form" onSubmit={onSubmit}>
      <header>
        <ServerCog size={22} aria-hidden="true" />
        <div>
          <h2>创建本机服务器</h2>
          <p>服务器数据与个人工作区分开保存。创建后需另行开启「服务器对外服务」。</p>
        </div>
      </header>
      <label>
        <span>服务器名称</span>
        <input
          value={serverName}
          maxLength={128}
          required
          disabled={busy}
          onChange={(event) => onServerNameChange(event.currentTarget.value)}
        />
      </label>
      <label>
        <span>邀请地址</span>
        <input
          type="url"
          value={serverAddress}
          maxLength={512}
          required
          disabled={busy || serverPortState.phase !== "ready"}
          readOnly={loopbackOnly}
          onChange={(event) => onServerAddressChange(event.currentTarget.value)}
        />
        {serverPortState.phase === "loading" ? (
          <small className="server-port-load-state" role="status">
            <LoaderCircle className="spin" size={13} aria-hidden="true" />
            正在读取服务器控制中的监听端口
          </small>
        ) : serverPortState.phase === "failed" ? (
          <small className="server-port-load-state error" role="alert">
            无法读取服务器端口
            <button
              type="button"
              disabled={busy}
              onClick={onRetryServerPort}
              {...effectAttributes("press_feedback")}
            >
              <RefreshCw size={13} aria-hidden="true" />
              重试
            </button>
          </small>
        ) : addressMatchesConfiguration ? null : (
          <small role="alert">
            邀请地址必须使用服务器控制中的监听端口 {serverPortState.value}
          </small>
        )}
      </label>
      <button
        className="surface-primary-command"
        type="submit"
        disabled={
          busy ||
          !creationReady ||
          serverPortState.phase !== "ready" ||
          serverName.trim().length === 0 ||
          serverAddress.trim().length === 0 ||
          !addressMatchesConfiguration
        }
        {...effectAttributes("press_feedback")}
      >
        {busy ? (
          <LoaderCircle className="spin" size={16} aria-hidden="true" />
        ) : (
          <ServerCog size={16} aria-hidden="true" />
        )}
        {busy ? "正在创建" : "创建服务器"}
      </button>
    </form>
  );
}

function loopbackServerAddress(port: number): string {
  return `https://127.0.0.1:${port}`;
}

export function reconcileServerInitializationNetwork(
  current: ServerInitializationNetworkState,
  settings: InterconnectNetworkSettingsSnapshot,
): ServerInitializationNetworkState {
  const previousPort = current.serverPortState.value;
  const currentAddress = current.serverAddress.trim();
  const shouldFollowConfiguredPort =
    currentAddress.length === 0 ||
    currentAddress === loopbackServerAddress(previousPort) ||
    currentAddress === loopbackServerAddress(28_451);
  return {
    listenScope: settings.listen_scope,
    serverAddress: shouldFollowConfiguredPort
      ? loopbackServerAddress(settings.circle_server_port)
      : current.serverAddress,
    serverPortState: {
      phase: "ready",
      value: settings.circle_server_port,
    },
  };
}

export function serverInitializationAddressMatchesPort(
  serverAddress: string,
  serverPortState: ServerPortLoadState,
): boolean {
  return (
    serverPortState.phase === "ready" &&
    httpsOriginPort(serverAddress.trim()) === serverPortState.value
  );
}

function httpsOriginPort(value: string): number | null {
  try {
    const parsed = new URL(value);
    if (
      parsed.protocol !== "https:" ||
      parsed.username.length > 0 ||
      parsed.password.length > 0 ||
      parsed.pathname !== "/" ||
      parsed.search.length > 0 ||
      parsed.hash.length > 0 ||
      parsed.port.length === 0
    ) {
      return null;
    }
    const port = Number(parsed.port);
    return Number.isSafeInteger(port) && port > 0 && port <= 65_535
      ? port
      : null;
  } catch {
    return null;
  }
}

function ServerApplications({
  snapshot,
  operation,
  onReview,
}: Readonly<{
  snapshot: ServerControlSnapshot;
  operation: string | null;
  onReview: (
    applicationId: string,
    approve: boolean,
    primaryRoleId: string,
  ) => void;
}>) {
  return (
    <section className="server-control-panel" aria-label="待审批申请">
      {snapshot.pending_applications.length >= 100 ? (
        <p className="server-service-note">
          待审批至少 100 项；当前显示前 100 项，处理后将读取后续申请。
        </p>
      ) : null}
      {snapshot.pending_applications.length === 0 ? (
        <p className="server-control-empty">暂无待审批申请</p>
      ) : (
        <div className="server-application-list">
          {snapshot.pending_applications.map((application) => (
            <ServerApplicationRow
              key={application.application_id}
              application={application}
              roles={snapshot.roles}
              operation={operation}
              onReview={onReview}
            />
          ))}
        </div>
      )}
    </section>
  );
}

function ServerApplicationRow({
  application,
  roles,
  operation,
  onReview,
}: Readonly<{
  application: ServerControlSnapshot["pending_applications"][number];
  roles: ReadonlyArray<ServerRoleDefinition>;
  operation: string | null;
  onReview: (
    applicationId: string,
    approve: boolean,
    primaryRoleId: string,
  ) => void;
}>) {
  const [roleId, setRoleId] = useState(
    roles.find((role) => role.kind === "member")?.role_id ?? "member",
  );
  const busy = operation === `application:${application.application_id}`;
  return (
    <article className="server-application-row">
      <header>
        <UserRoundCog size={18} aria-hidden="true" />
        <span>
          <strong>{application.display_name}</strong>
          <small>{application.device_name}</small>
        </span>
        <time>{formatInteraction(application.submitted_at_unix_ms)}</time>
      </header>
      <dl className="server-application-answers">
        {application.answers.map((answer) => (
          <div key={answer.field_id}>
            <dt>{answer.title}</dt>
            <dd>{answer.value}</dd>
          </div>
        ))}
      </dl>
      <footer>
        <label className="server-application-role-field">
          <span>批准后角色</span>
          <select
            value={roleId}
            disabled={operation !== null}
            onChange={(event) => setRoleId(event.currentTarget.value)}
          >
            {roles.map((role) => (
              <option key={role.role_id} value={role.role_id}>
                {role.display_name}
              </option>
            ))}
          </select>
        </label>
        <button
          type="button"
          disabled={operation !== null}
          onClick={() => onReview(application.application_id, true, roleId)}
          {...effectAttributes("press_feedback")}
        >
          {busy ? (
            <LoaderCircle className="spin" size={15} aria-hidden="true" />
          ) : (
            <Check size={16} aria-hidden="true" />
          )}
          批准
        </button>
        <button
          className="danger-command"
          type="button"
          disabled={operation !== null}
          onClick={() => onReview(application.application_id, false, roleId)}
          {...effectAttributes("press_feedback")}
        >
          <X size={16} aria-hidden="true" />
          拒绝
        </button>
      </footer>
    </article>
  );
}

function ServerMembers({
  snapshot,
  operation,
  onSaveProfile,
  onResetAccountPassword,
}: Readonly<{
  snapshot: ServerControlSnapshot;
  operation: string | null;
  onSaveProfile: (request: ServerMemberProfileSetRequest) => Promise<boolean>;
  onResetAccountPassword?:
    | ((memberId: string, newPassword: string) => Promise<boolean>)
    | undefined;
}>) {
  const [selectedMemberId, setSelectedMemberId] = useState<string | null>(null);
  const [editingMemberId, setEditingMemberId] = useState<string | null>(null);
  const editingMember = snapshot.members.find(
    (member) => member.member_id === editingMemberId,
  );
  const selectedMember = snapshot.members.find(
    (member) => member.member_id === selectedMemberId,
  );
  return (
    <section className="server-control-panel" aria-label="服务器成员资料">
      {snapshot.members.length === 0 ? (
        <p className="server-control-empty">暂无成员</p>
      ) : (
        <div className="server-member-list">
          {snapshot.members.map((member) => {
            return (
              <details className="server-member-row" key={member.member_id}>
                <summary>
                  <button
                    type="button"
                    className="server-member-avatar-button"
                    aria-label={`查看${member.display_name}的服务器资料`}
                    title="查看服务器资料"
                    onClick={(event) => {
                      event.preventDefault();
                      event.stopPropagation();
                      setSelectedMemberId(member.member_id);
                    }}
                    {...effectAttributes("press_feedback")}
                  >
                    <UserRoundCog size={18} aria-hidden="true" />
                  </button>
                  <span>
                    <strong>{member.display_name}</strong>
                    <small>
                      {serverRoleName(snapshot.roles, member)} ·{" "}
                      {memberStatusLabel(member.status)}
                    </small>
                  </span>
                  <time>
                    {formatInteraction(member.last_interaction_at_unix_ms)}
                  </time>
                  <span className="server-member-action">
                    <button
                      className="icon-command"
                      type="button"
                      title="编辑成员资料"
                      aria-label={`编辑${member.display_name}的成员资料`}
                      disabled={operation !== null}
                      onClick={(event) => {
                        event.preventDefault();
                        event.stopPropagation();
                        setEditingMemberId(member.member_id);
                      }}
                      {...effectAttributes("press_feedback")}
                    >
                      <Pencil size={16} aria-hidden="true" />
                    </button>
                  </span>
                </summary>
                <div className="server-member-details">
                  {onResetAccountPassword !== undefined &&
                  member.role !== "owner" &&
                  member.status !== "removed" ? (
                    <ServerAccountPasswordResetForm
                      memberId={member.member_id}
                      disabled={operation !== null}
                      onReset={onResetAccountPassword}
                    />
                  ) : null}
                  <dl>
                    <dt>身份</dt>
                    <dd>
                      {member.role === "owner" ? "本机所有者" : "共享成员"}
                    </dd>
                    <dt>设备</dt>
                    <dd>{member.devices.length}</dd>
                  </dl>
                  <div className="server-device-list">
                    {member.devices.map((device) => (
                      <div key={device.device_id}>
                        <span>
                          <strong>{device.device_name}</strong>
                          <small>{deviceStatusLabel(device.status)}</small>
                        </span>
                        <span className="server-device-actions">
                          <time>
                            {formatInteraction(
                              device.last_interaction_at_unix_ms,
                            )}
                          </time>
                        </span>
                      </div>
                    ))}
                    {member.devices.length === 0 ? <p>暂无已认证设备</p> : null}
                  </div>
                </div>
              </details>
            );
          })}
        </div>
      )}
      {selectedMember === undefined ? null : (
        <div className="server-member-public-card-layer">
          <section
            className="server-member-public-card-dialog"
            role="dialog"
            aria-modal="true"
            aria-label={`${selectedMember.display_name}的服务器资料`}
          >
            <button
              {...effectAttributes("press_feedback")}
              type="button"
              className="server-member-public-card-close"
              aria-label="关闭服务器资料"
              title="关闭"
              onClick={() => setSelectedMemberId(null)}
            >
              <X size={17} aria-hidden="true" />
            </button>
            <ServerMemberPublicCard
              key={selectedMember.member_id}
              displayName={selectedMember.display_name}
              businessAccountId={
                selectedMember.business_account_id ?? selectedMember.member_id
              }
              roleLabel={serverRoleName(snapshot.roles, selectedMember)}
              presence={null}
              statusText={`服务器成员状态：${memberStatusLabel(selectedMember.status)}`}
            />
          </section>
        </div>
      )}
      {editingMember === undefined ? null : (
        <ServerMemberProfileEditor
          key={editingMember.member_id}
          member={editingMember}
          fields={snapshot.registration_policy?.fields ?? []}
          busy={operation !== null}
          onSave={onSaveProfile}
          onClose={() => setEditingMemberId(null)}
        />
      )}
    </section>
  );
}

function ServerAccountPasswordResetForm({
  memberId,
  disabled,
  onReset,
}: Readonly<{
  memberId: string;
  disabled: boolean;
  onReset: (memberId: string, password: string) => Promise<boolean>;
}>) {
  const [password, setPassword] = useState("");
  const [confirmation, setConfirmation] = useState("");
  const [expanded, setExpanded] = useState(false);
  return expanded ? (
    <form
      className="server-password-actions"
      onSubmit={(event) => {
        event.preventDefault();
        if (disabled || password !== confirmation || password.length < 8)
          return;
        const value = password;
        setPassword("");
        setConfirmation("");
        void onReset(memberId, value).then((succeeded) => {
          if (succeeded) setExpanded(false);
        });
      }}
    >
      <label>
        <span>新账号密码</span>
        <input
          type="password"
          value={password}
          required
          minLength={8}
          maxLength={128}
          autoComplete="new-password"
          disabled={disabled}
          onChange={(event) => setPassword(event.currentTarget.value)}
        />
      </label>
      <label>
        <span>确认新账号密码</span>
        <input
          type="password"
          value={confirmation}
          required
          minLength={8}
          maxLength={128}
          autoComplete="new-password"
          disabled={disabled}
          onChange={(event) => setConfirmation(event.currentTarget.value)}
        />
      </label>
      <small>
        重置后所有设备需重新登录。请勿包含个人信息或复用重要账号密码。
      </small>
      <button
        type="submit"
        disabled={disabled || password.length < 8 || password !== confirmation}
      >
        <KeyRound size={15} aria-hidden="true" />
        确认重置
      </button>
      <button
        type="button"
        disabled={disabled}
        onClick={() => {
          setExpanded(false);
          setPassword("");
          setConfirmation("");
        }}
      >
        <X size={15} aria-hidden="true" />
        取消
      </button>
    </form>
  ) : (
    <button type="button" disabled={disabled} onClick={() => setExpanded(true)}>
      <KeyRound size={15} aria-hidden="true" />
      重置账号密码
    </button>
  );
}
function ServerContent({
  snapshot,
  operation,
  onSetEnabled,
}: Readonly<{
  snapshot: ServerControlSnapshot;
  operation: string | null;
  onSetEnabled: (
    contentId: string,
    enabled: boolean,
    allowedRoleIds: ReadonlyArray<string>,
  ) => void;
}>) {
  return (
    <section className="server-control-panel" aria-label="服务器开放内容">
      <header className="server-content-heading">
        <div>
          <h2>服务器内容权限</h2>
          <p>总开关与角色范围同时生效；无权角色不会在工作区看到该内容。</p>
        </div>
      </header>
      <div className="server-content-list">
        {snapshot.content.map((content) => {
          const fixedCollaboration =
            content.content_id === "server.conversation";
          const configurable =
            content.source_availability === "available" && !fixedCollaboration;
          const unavailableReason = fixedCollaboration
            ? "固定协作能力：所有已获准的服务器成员均可使用，不能在这里关闭。"
            : configurable
              ? null
              : contentConfigurationBlockedReason(content.source_availability);
          return (
            <article key={content.content_id} data-configurable={configurable}>
              <header>
                <span>
                  <strong>{content.display_name}</strong>
                  <small>
                    {contentKindLabel(content.kind)} · {content.content_id} ·{" "}
                    {availabilityLabel(content.source_availability)}
                  </small>
                  {unavailableReason === null ? null : (
                    <small
                      className="server-content-unavailable-reason"
                      role="status"
                    >
                      {unavailableReason}
                    </small>
                  )}
                </span>
                {fixedCollaboration ? (
                  <span className="server-content-fixed-state" role="status">
                    固定开放
                  </span>
                ) : (
                  <label className="switch-control">
                    <span className="visually-hidden">
                      向服务器成员开放{content.display_name}
                    </span>
                    <input
                      type="checkbox"
                      checked={content.enabled}
                      disabled={
                        operation !== null ||
                        !snapshot.server_supported ||
                        !configurable
                      }
                      onChange={(event) =>
                        onSetEnabled(
                          content.content_id,
                          event.currentTarget.checked,
                          content.allowed_role_ids,
                        )
                      }
                    />
                  </label>
                )}
              </header>
            </article>
          );
        })}
        {snapshot.content.length === 0 ? (
          <p className="server-control-empty">
            当前没有可导出的模块、组件或渠道
          </p>
        ) : null}
      </div>
    </section>
  );
}

function ServerControlStatus({
  icon: Icon,
  message,
  spin = false,
}: Readonly<{
  icon: typeof ServerCog;
  message: string;
  spin?: boolean;
}>) {
  return (
    <div className="server-control-status" role="status">
      <Icon
        className={spin ? "spin" : undefined}
        size={24}
        aria-hidden="true"
      />
      <span>{message}</span>
    </div>
  );
}

export function mergeServerHealthSnapshot(
  current: ServerControlLoadState,
  next: ServerControlSnapshot,
): ServerControlSnapshot {
  if (current.phase !== "ready") return next;
  const workspaceId = next.workspace_id;
  if (
    typeof workspaceId !== "string" ||
    current.value.workspace_id !== workspaceId
  ) {
    return next;
  }
  const currentPolicy = current.value.registration_policy;
  const nextPolicy = next.registration_policy;
  const preservePolicy =
    currentPolicy != null &&
    nextPolicy != null &&
    currentPolicy.workspace_id === nextPolicy.workspace_id &&
    currentPolicy.revision > nextPolicy.revision;
  const preserveHealth = next.health == null && current.value.health != null;
  if (!preservePolicy && !preserveHealth) return next;
  return {
    ...next,
    ...(preservePolicy ? { registration_policy: currentPolicy } : {}),
    ...(preserveHealth ? { health: current.value.health } : {}),
  };
}

function healthWarningTotal(health: ServerHealth | null): number {
  if (health === null) return 0;
  const counts = health.warning_counts;
  return (
    counts.pending_applications +
    counts.members +
    counts.member_devices +
    counts.orphan_member_devices
  );
}

function healthWarningSummary(health: ServerHealth): string {
  const counts = health.warning_counts;
  const parts: Array<string> = [];
  if (counts.pending_applications > 0) {
    parts.push(`申请 ${counts.pending_applications} 条`);
  }
  if (counts.members > 0) parts.push(`成员 ${counts.members} 条`);
  if (counts.member_devices > 0) {
    parts.push(`成员设备 ${counts.member_devices} 条`);
  }
  if (counts.orphan_member_devices > 0) {
    parts.push(`无归属设备 ${counts.orphan_member_devices} 条`);
  }
  return parts.join("、");
}

function serverHealthStateLabel(
  state: ServerHealth["state"] | undefined,
): string {
  if (state === "healthy") return "运行健康";
  if (state === "degraded") return "降级运行";
  if (state === "recovering") return "正在恢复";
  if (state === "failed") return "自检失败";
  return "等待首次自检";
}

function serverSubsystemStateLabel(
  state: ServerHealth["database_state"] | ServerHealth["listener_state"],
): string {
  if (state === "healthy") return "正常";
  if (state === "unavailable") return "暂不可用";
  if (state === "invalid") return "数据不一致";
  return "未要求开启";
}

function serverHealthDiagnosticLabel(code: string): string {
  if (code === "server.monitor_records_isolated") {
    return "部分格式异常记录已被安全隔离。";
  }
  if (
    code === "server.recovery_in_progress" ||
    code === "server.listener_refresh_required"
  ) {
    return "正在执行一次受限的连接恢复，自检不会修改服务器业务数据。";
  }
  if (code === "server.recovery_exhausted") {
    return "自动恢复次数已用尽，请检查数据库或监听端口后重新刷新。";
  }
  if (code === "server.workspace_projection_unavailable") {
    return "服务器数据已读取，但本机工作区入口暂未同步。";
  }
  if (code.includes("migration") || code.includes("core_record")) {
    return "自检发现服务器数据结构不一致，已停止自动修复以保护数据。";
  }
  if (code.includes("listener")) {
    return "服务器监听暂不可用，可检查端口和防火墙后重新刷新。";
  }
  if (code.includes("database") || code.includes("postgres")) {
    return "数据库连接暂不可用，系统只会尝试建立新的连接，不会重建数据。";
  }
  return "服务器自检发现需要处理的运行问题，请重新刷新确认。";
}

function staleSnapshotMessage(reasonCode: string | null | undefined): string {
  if (reasonCode === "server.health_check_in_progress") {
    return "另一项自检仍在进行，本次刷新没有重复启动恢复。";
  }
  return "本次只读自检未能完整刷新，现有数据不会被清空。";
}

function formatInteraction(value: number | null | undefined): string {
  if (typeof value !== "number" || value <= 0) return "暂无记录";
  return interactionFormatter.format(new Date(value));
}

function listenerLabel(state: string): string {
  if (state === "stopping") return "正在关闭对外服务";
  if (state === "listening") return "正在监听";
  if (state === "starting") return "正在启动";
  if (state === "failed") return "监听失败";
  return "已停止";
}

function listenerRecoveryLabel(
  listener: ServerControlSnapshot["listener"],
): string {
  const state = listener.recovery_state;
  if (listener.state === "stopping") {
    return "正在关闭对外服务并等待已受理任务收尾";
  }
  if (!listener.desired_enabled && listener.enabled) {
    return "自动开放已取消，但实际监听尚未停止";
  }
  if (!listener.desired_enabled && state === "failed") {
    return "停止服务器监听未成功";
  }
  if (state === "restoring") return "正在按已保存设置恢复监听";
  if (state === "pending") return "自动开放设置已保存，正在等待监听启动";
  if (state === "failed") return "自动开放连接未成功";
  if (state === "succeeded") return "自动开放连接已生效";
  return "未请求自动开放连接";
}

function serverListenerIntentConverged(
  listener: ServerControlSnapshot["listener"],
): boolean {
  if (listener.desired_enabled) {
    return (
      listener.enabled &&
      listener.state === "listening" &&
      listener.recovery_state === "succeeded"
    );
  }
  return (
    !listener.enabled &&
    listener.state === "stopped" &&
    listener.recovery_state === "not_requested"
  );
}

function serverListenerNeedsRecoveryObservation(
  snapshot: ServerControlSnapshot,
): boolean {
  const listener = snapshot.listener;
  return (
    (snapshot.server_supported || !listener.desired_enabled) &&
    !serverListenerIntentConverged(listener) &&
    (listener.recovery_state === "pending" ||
      listener.recovery_state === "restoring")
  );
}

function serverListenerRecoveryErrorMessage(
  code: string | null | undefined,
): string {
  if (code === "server.listener_bind_failed") {
    return "监听端口无法绑定，请检查端口是否被占用";
  }
  if (code === "interconnect.network.server_license_port_mismatch") {
    return "服务器许可中的端口与当前网络设置不一致";
  }
  if (code === "identity.authentication_required") {
    return "登录状态已失效，请重新登录后重试";
  }
  if (code?.includes("database") || code?.includes("postgres")) {
    return "服务器数据库暂不可用，请恢复数据库后重试";
  }
  if (code?.includes("credential")) {
    return "服务器运行凭据暂不可用，请检查系统凭据服务";
  }
  return "服务器监听未能启动，可重试或取消自动恢复";
}

function personalHostingStateLabel(state: PersonalHostingLoadState): string {
  if (state.phase === "loading") return "正在读取";
  if (state.phase === "failed") return "状态不可用";
  if (!state.value.personal_hosting.supported) return "当前模式不支持";
  const label = listenerLabel(state.value.personal_hosting.listener_state);
  return state.stale ? `上次：${label}` : label;
}

function serverHostingStateLabel(state: ServerControlLoadState): string {
  if (state.phase === "loading") return "正在读取";
  if (state.phase === "failed") return "状态不可用";
  if (state.value.stale) {
    return `上次：${serverHostingStateLabel({ phase: "ready", value: { ...state.value, stale: false } })}`;
  }
  if (!state.value.initialized) return "未创建";
  if (!state.value.server_supported) return "当前模式未启用";
  const listener = state.value.listener;
  if (
    listener.recovery_state === "pending" ||
    listener.recovery_state === "restoring"
  ) {
    return listener.desired_enabled ? "正在恢复监听" : "正在停止监听";
  }
  if (listener.recovery_state === "failed") return "自动恢复失败";
  if (
    listener.desired_enabled &&
    (!listener.enabled || listener.state !== "listening")
  ) {
    return "等待监听恢复";
  }
  if (
    !listener.desired_enabled &&
    (listener.enabled || listener.state !== "stopped")
  ) {
    return "正在停止监听";
  }
  return listenerLabel(listener.state);
}

function personalHostingErrorMessage(cause: unknown): string {
  const code = runtimeErrorCode(cause);
  if (code.includes("interconnect.personal_listener_bind_failed")) {
    return "无法监听个人设备端口，请确认端口未被占用或阻止";
  }
  if (code.includes("interconnect.tls")) {
    return "无法准备个人设备安全凭证，请检查 Windows 凭据服务";
  }
  if (code.includes("interconnect.workspace_page_invalid")) {
    return "本机工作区内容无法安全发布";
  }
  if (code.includes("interconnect.invitation_creation_failed")) {
    return "个人设备连接信息生成失败，请刷新网络状态后重试";
  }
  if (code.includes("identity.authentication_required")) {
    return "登录状态已失效，请重新登录后重试";
  }
  return "无法开放个人设备服务";
}

export function serverInitializationErrorMessage(cause: unknown): string {
  const code = runtimeErrorCode(cause);
  if (code.includes("interconnect.network.server_candidate_port_mismatch")) {
    return "监听地址端口与服务器端口不一致，请检查网络设置";
  }
  if (code.includes("server.initialization_request_invalid")) {
    return "服务器名称或监听地址格式无效";
  }
  if (
    code.includes("server.initialization_target_exists") ||
    code.includes("server.initialization_root_incomplete")
  ) {
    return "服务器目录中存在未完成的初始化材料，系统不会自动覆盖或删除，请先执行显式修复";
  }
  if (code.includes("server.initialization_root_invalid")) {
    return "服务器目录材料无效，系统已停止初始化以保护现有数据，请先执行显式修复";
  }
  if (code.includes("server.initialization_runtime_credential_failed")) {
    return "无法写入服务器运行凭据，请检查 Windows 凭据服务后重试";
  }
  if (code.includes("server.initialization_database_failed")) {
    return "服务器数据库创建或结构初始化失败，现有服务器目录不会被覆盖";
  }
  if (code.includes("postgres.runtime_start_failed")) {
    return "本机 PostgreSQL 运行时无法启动，请检查运行文件和系统端口后重试";
  }
  if (
    code.includes("postgres.cluster_initialization_failed") ||
    code.includes("postgres.runtime_path_invalid")
  ) {
    return "本机 PostgreSQL 运行目录不完整或不可用，请检查程序运行文件";
  }
  if (
    code.includes("postgres.credential_missing") ||
    code.includes("postgres.credential_store_unavailable")
  ) {
    return "本机 PostgreSQL 凭据不可用，请检查 Windows 凭据服务";
  }
  if (code.includes("server.initialization_license_invalid")) {
    return "服务器许可证材料校验失败，初始化已安全停止";
  }
  if (
    code.includes("server.initialization_crypto_failed") ||
    code.includes("server.initialization_io_failed")
  ) {
    return "服务器安全材料或本机文件写入失败，请检查数据目录权限后重试";
  }
  if (code.includes("server.initialization_failed")) {
    return "本机服务器数据初始化失败，请刷新状态后重试";
  }
  if (code.includes("identity.authentication_required")) {
    return "登录状态已失效，请重新登录后重试";
  }
  return "无法创建本机服务器，请刷新状态后重试";
}

function serverSnapshotErrorMessage(code: string): string {
  if (code.includes("identity.authentication_required")) {
    return "登录状态已失效，请重新登录后读取服务器状态";
  }
  if (code.includes("server.runtime_material")) {
    return "服务器运行材料暂不可读，请使用显式修复检查现有数据";
  }
  return code.length === 0
    ? "服务器状态暂不可读，请刷新后重试"
    : `服务器状态暂不可读（${code}）`;
}

function serverControlErrorMessage(cause: unknown, fallback: string): string {
  const code = runtimeErrorCode(cause);
  const managementText = serverAuthorizationManagementErrorText(code);
  if (managementText !== null) return managementText;
  if (code === "server.profile_update_recovery_required") {
    return "资料保存结果尚未确认，原有签名材料已保留。请先执行服务器显式修复。";
  }
  return code.length === 0 ? fallback : `${fallback}（${code}）`;
}

function runtimeErrorCode(cause: unknown): string {
  if (typeof cause === "string") return cause;
  if (
    typeof cause === "object" &&
    cause !== null &&
    "code" in cause &&
    typeof cause.code === "string"
  ) {
    return cause.code;
  }
  return cause instanceof Error ? cause.message : "";
}

function availabilityLabel(value: string): string {
  if (value === "available") return "可用";
  if (value === "blocked") return "被源服务阻止";
  if (value === "incompatible") return "不兼容";
  return "源内容缺失";
}

function contentConfigurationBlockedReason(value: string): string {
  if (value === "incompatible") {
    return "该内容未声明为工作区服务，或尚未提供远程执行适配器，不能向服务器成员开放。";
  }
  if (value === "blocked") {
    return "源服务当前已阻止导出；恢复源服务后才能修改开关和角色。";
  }
  return "本机未找到该内容；安装或恢复来源后才能修改服务器开放范围。";
}

function contentKindLabel(
  value: ServerControlSnapshot["content"][number]["kind"],
): string {
  if (value === "component") return "组件";
  if (value === "channel") return "渠道";
  return "模块";
}

function serverRoleName(
  roles: ReadonlyArray<ServerRoleDefinition>,
  member: ServerControlMember,
): string {
  if (member.role === "owner") return "服务器主人";
  return (
    roles.find((role) => role.role_id === member.primary_role_id)
      ?.display_name ?? member.primary_role_id
  );
}

function memberStatusLabel(status: ServerControlMember["status"]): string {
  if (status === "active") return "正常";
  if (status === "suspended") return "已暂停";
  return "已移除";
}

function deviceStatusLabel(status: string): string {
  if (status === "allowed") return "已认证";
  if (status === "revoked") return "已撤销";
  return "状态未知";
}
