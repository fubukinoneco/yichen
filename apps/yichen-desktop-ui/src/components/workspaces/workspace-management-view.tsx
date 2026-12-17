import {
  KeyRound,
  Link2,
  LoaderCircle,
  LogOut,
  Monitor,
  Plug,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Server,
  ShieldCheck,
  X,
} from "lucide-react";
import type { FormEvent } from "react";
import { useCallback, useEffect, useRef, useState } from "react";

import type {
  ServerRegistrationAnswer,
  ServerRegistrationFieldDefinition,
  WorkspaceEntry,
  WorkspaceListResult,
  WorkspacePageDeclaration,
  WorkspaceServerJoinPrepareResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import type { ServerAuthorizationRuntimePort } from "../../platform/server-authorization-runtime.js";
import {
  type WorkspaceInterconnectRuntimePort,
  type WorkspaceInterconnectSnapshot,
  workspaceInterconnectRuntime,
} from "../../platform/workspace-interconnect-runtime.js";
import {
  WorkspaceProjectionRefreshGuard,
  type WorkspaceProjectionRefreshTicket,
} from "../../platform/workspace-projection-refresh-guard.js";
import { ServerAuthorizationPanel } from "../server/server-authorization-panel.js";
import { ConnectionDebugExport } from "./connection-debug-export.js";
import { type PendingWorkspace, WorkspaceConnectionStatus } from "./workspace-connection-status.js";
import {
  selectedWorkspaceEntry,
  WorkspaceDirectoryDetail,
  WorkspaceDirectoryList,
} from "./workspace-directory.js";

type ManagementRequest = Readonly<{
  ticket: WorkspaceProjectionRefreshTicket;
  runtime: WorkspaceInterconnectRuntimePort;
  directory: WorkspaceListResult;
  page: WorkspacePageDeclaration;
  readOnly: boolean;
}>;

export function WorkspaceManagementView({
  workspaces,
  workspacePage,
  workspaceClientAvailable,
  personalHostingAvailable,
  onDirectoryChanged,
  onSelectWorkspace,
  pendingWorkspace,
  runtime = workspaceInterconnectRuntime,
  initialSnapshot = null,
  authorizationRuntimeForWorkspace,
}: Readonly<{
  workspaces: WorkspaceListResult;
  workspacePage: WorkspacePageDeclaration;
  workspaceClientAvailable: boolean;
  personalHostingAvailable: boolean;
  onDirectoryChanged: (workspaces: WorkspaceListResult) => void;
  onSelectWorkspace: (
    workspaceId: string,
    forceReload?: boolean,
  ) => Promise<void>;
  pendingWorkspace?: PendingWorkspace | null | undefined;
  runtime?: WorkspaceInterconnectRuntimePort;
  initialSnapshot?: WorkspaceInterconnectSnapshot | null;
  authorizationRuntimeForWorkspace?: (
    workspaceId: string,
  ) => ServerAuthorizationRuntimePort;
}>) {
  const [snapshot, setSnapshot] = useState<WorkspaceInterconnectSnapshot>(
    () =>
      initialSnapshot ?? fallbackSnapshot(workspaces, personalHostingAvailable),
  );
  const [refreshing, setRefreshing] = useState(initialSnapshot === null);
  const [operation, setOperation] = useState<string | null>(null);
  const [selectedWorkspaceId, setSelectedWorkspaceId] = useState<string | null>(
    workspaces.active_workspace_id ?? null,
  );
  const [joinExpanded, setJoinExpanded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [invitationCode, setInvitationCode] = useState("");
  const [joinLocator, setJoinLocator] = useState("");
  const [serverNickname, setServerNickname] = useState("");
  const [joinPassword, setJoinPassword] = useState("");
  const [serverAccountMode, setServerAccountMode] = useState<
    "register" | "login"
  >("register");
  const [accountName, setAccountName] = useState("");
  const [accountPassword, setAccountPassword] = useState("");
  const [accountPasswordConfirmation, setAccountPasswordConfirmation] =
    useState("");
  const [serverJoinPreparation, setServerJoinPreparation] =
    useState<Readonly<WorkspaceServerJoinPrepareResult> | null>(null);
  const [registrationAnswers, setRegistrationAnswers] = useState<
    Readonly<Record<string, string>>
  >({});
  const [joinTarget, setJoinTarget] = useState<"personal_device" | "server">(
    "personal_device",
  );
  const [forgetCandidate, setForgetCandidate] = useState<string | null>(null);
  const [aliasCandidate, setAliasCandidate] = useState<string | null>(null);
  const [aliasDraft, setAliasDraft] = useState("");
  const [locatorCandidate, setLocatorCandidate] = useState<string | null>(null);
  const [locatorDraft, setLocatorDraft] = useState("");
  const [locatorRevision, setLocatorRevision] = useState(0);
  const [locatorBindingId, setLocatorBindingId] = useState("");
  const [accountCandidate, setAccountCandidate] = useState<string | null>(null);
  const [authorizationCandidate, setAuthorizationCandidate] = useState<
    string | null
  >(null);
  const [currentAccountPassword, setCurrentAccountPassword] = useState("");
  const [nextAccountPassword, setNextAccountPassword] = useState("");
  const [logoutAllDevices, setLogoutAllDevices] = useState(false);
  const joinSection = useRef<HTMLElement | null>(null);
  const invitationInput = useRef<HTMLInputElement | null>(null);
  const mounted = useRef(false);
  const requestGuard = useRef(new WorkspaceProjectionRefreshGuard());
  const operationRequest = useRef<ManagementRequest | null>(null);
  const refreshRequest = useRef<ManagementRequest | null>(null);
  const context = useRef({ runtime, workspaces, workspacePage });
  context.current = { runtime, workspaces, workspacePage };
  const previousScope = useRef({
    runtime,
    workspaceId: workspaces.active_workspace_id,
    workspacePage,
  });
  const directoryChanged = useRef(onDirectoryChanged);
  directoryChanged.current = onDirectoryChanged;
  const selectedWorkspace = selectedWorkspaceEntry(
    snapshot.workspaces,
    selectedWorkspaceId,
  );

  const applySnapshot = useCallback((next: WorkspaceInterconnectSnapshot) => {
    setSnapshot(next);
    directoryChanged.current(next.workspaces);
  }, []);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      requestGuard.current.invalidateAll();
    };
  }, []);

  useEffect(() => {
    if (
      previousScope.current.runtime === runtime &&
      previousScope.current.workspaceId === workspaces.active_workspace_id &&
      previousScope.current.workspacePage === workspacePage
    )
      return;
    previousScope.current = {
      runtime,
      workspaceId: workspaces.active_workspace_id,
      workspacePage,
    };
    requestGuard.current.invalidateAll();
    // Already submitted operations continue, but cannot own the new view.
    operationRequest.current = null;
    refreshRequest.current = null;
    setOperation(null);
    setRefreshing(false);
    setSelectedWorkspaceId(workspaces.active_workspace_id ?? null);
    setError(null);
    setNotice(null);
    setJoinExpanded(false);
    setInvitationCode("");
    setJoinLocator("");
    setServerNickname("");
    setJoinPassword("");
    setAccountName("");
    setAccountPassword("");
    setAccountPasswordConfirmation("");
    setServerJoinPreparation(null);
    setRegistrationAnswers({});
    setForgetCandidate(null);
    setAliasCandidate(null);
    setAliasDraft("");
    setLocatorCandidate(null);
    setLocatorDraft("");
    setLocatorRevision(0);
    setLocatorBindingId("");
    setAccountCandidate(null);
    setAuthorizationCandidate(null);
    setCurrentAccountPassword("");
    setNextAccountPassword("");
    setLogoutAllDevices(false);
  }, [runtime, workspacePage, workspaces.active_workspace_id]);

  useEffect(() => {
    if (!joinExpanded) return;
    joinSection.current?.scrollIntoView({ block: "start" });
    invitationInput.current?.focus({ preventScroll: true });
  }, [joinExpanded]);

  const beginRequest = useCallback((readOnly = true): ManagementRequest => {
    return {
      ticket: requestGuard.current.begin("workspace-management"),
      runtime: context.current.runtime,
      directory: context.current.workspaces,
      page: context.current.workspacePage,
      readOnly,
    };
  }, []);

  const requestIsCurrent = useCallback(
    (request: ManagementRequest): boolean => {
      return (
        mounted.current &&
        requestGuard.current.isCurrent(request.ticket) &&
        context.current.runtime === request.runtime &&
        context.current.workspacePage === request.page &&
        context.current.workspaces.active_workspace_id ===
          request.directory.active_workspace_id &&
        (!request.readOnly || context.current.workspaces === request.directory)
      );
    },
    [],
  );

  function beginOperation(name: string): ManagementRequest | null {
    if (operationRequest.current !== null) return null;
    const request = beginRequest(false);
    operationRequest.current = request;
    refreshRequest.current = null;
    setRefreshing(false);
    setOperation(name);
    setError(null);
    setNotice(null);
    return request;
  }

  function finishOperation(request: ManagementRequest) {
    if (operationRequest.current !== request) return;
    operationRequest.current = null;
    if (mounted.current) setOperation(null);
  }

  useEffect(() => {
    setSnapshot((current) => ({ ...current, workspaces }));
  }, [workspaces]);

  useEffect(() => {
    if (initialSnapshot !== null) return;
    let active = true;
    const request = beginRequest();
    refreshRequest.current = request;
    setRefreshing(true);
    void runtime
      .snapshot()
      .then((next) => {
        if (!active || !requestIsCurrent(request)) return;
        applySnapshot(next);
        setError(null);
      })
      .catch(() => {
        if (active && requestIsCurrent(request))
          setError("无法读取工作区互联状态");
      })
      .finally(() => {
        if (active && refreshRequest.current === request) {
          refreshRequest.current = null;
          setRefreshing(false);
        }
      });
    return () => {
      active = false;
    };
  }, [applySnapshot, beginRequest, initialSnapshot, requestIsCurrent, runtime]);

  async function refresh() {
    if (refreshRequest.current !== null || operationRequest.current !== null)
      return;
    const request = beginRequest();
    refreshRequest.current = request;
    setRefreshing(true);
    setError(null);
    setNotice(null);
    try {
      const next = await request.runtime.snapshot();
      if (!requestIsCurrent(request)) return;
      applySnapshot(next);
    } catch {
      if (requestIsCurrent(request)) setError("工作区状态刷新失败");
    } finally {
      if (refreshRequest.current === request) {
        refreshRequest.current = null;
        if (mounted.current) setRefreshing(false);
      }
    }
  }

  async function join(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (operationRequest.current !== null || invitationCode.trim().length === 0)
      return;
    if (
      joinTarget === "server" &&
      serverAccountMode === "register" &&
      serverJoinPreparation === null
    ) {
      await prepareServerJoin();
      return;
    }
    const password = joinPasswordForRequest(
      joinTarget,
      serverJoinPreparation?.registration_policy.password_required === true,
      joinPassword,
    );
    const request = beginOperation("join");
    if (request === null) return;
    setJoinPassword("");
    try {
      if (
        joinTarget === "server" &&
        serverAccountMode === "register" &&
        accountPassword !== accountPasswordConfirmation
      ) {
        throw new Error("server.account_password_confirmation_mismatch");
      }
      const serverAccount = {
        account_name: accountName.trim().toLowerCase(),
        password: accountPassword,
      };
      setAccountPassword("");
      setAccountPasswordConfirmation("");
      const joinRequest = {
        target: joinTarget,
        invitation_code: invitationCode.trim(),
        ...targetLocatorInput(joinLocator),
        server_nickname:
          joinTarget === "server"
            ? normalizedOptional(
                registrationAnswers.user_nickname ?? serverNickname,
              )
            : null,
        join_password: password,
        registration_policy_revision:
          joinTarget === "server"
            ? (serverJoinPreparation?.registration_policy.revision ?? null)
            : null,
        registration_answers:
          joinTarget === "server"
            ? normalizedRegistrationAnswers(registrationAnswers)
            : [],
      };
      let next: WorkspaceInterconnectSnapshot;
      let loggedInWorkspaceId: string | null = null;
      if (joinTarget === "server") {
        if (serverAccountMode === "login") {
          if (request.runtime.loginServerAccount === undefined)
            throw new Error("server.account_adapter_unavailable");
          const login = await request.runtime.loginServerAccount({
            invitation_code: invitationCode.trim(),
            ...targetLocatorInput(joinLocator),
            ...serverAccount,
          });
          next = login.snapshot;
          loggedInWorkspaceId = login.workspace_id;
        } else {
          if (request.runtime.registerServerAccount === undefined)
            throw new Error("server.account_adapter_unavailable");
          next = await request.runtime.registerServerAccount({
            join: joinRequest,
            account: serverAccount,
          });
        }
      } else {
        next = await request.runtime.join(joinRequest);
      }
      if (!requestIsCurrent(request)) return;
      applySnapshot(next);
      const addedWorkspace = next.workspaces.entries.find(
        (entry) =>
          !request.directory.entries.some(
            (known) => known.workspace_id === entry.workspace_id,
          ),
      );
      setSelectedWorkspaceId(
        loggedInWorkspaceId ??
          serverJoinPreparation?.workspace_id ??
          addedWorkspace?.workspace_id ??
          selectedWorkspaceId,
      );
      setJoinExpanded(false);
      setInvitationCode("");
      setJoinLocator("");
      setLocatorCandidate(null);
      setServerNickname("");
      setServerJoinPreparation(null);
      setRegistrationAnswers({});
      setNotice(
        serverAccountMode === "login" && joinTarget === "server"
          ? "账号已登录"
          : "加入请求已处理，可以从列表查看连接状态",
      );
      if (
        loggedInWorkspaceId !== null &&
        next.workspaces.active_workspace_id === loggedInWorkspaceId
      ) {
        await onSelectWorkspace(loggedInWorkspaceId, true);
      }
    } catch (cause) {
      if (requestIsCurrent(request)) {
        if (errorDetail(cause).includes("registration_policy_changed")) {
          setServerJoinPreparation(null);
          setRegistrationAnswers({});
        }
        setError(joinErrorMessage(cause));
      }
    } finally {
      finishOperation(request);
    }
  }

  async function prepareServerJoin() {
    if (
      operationRequest.current !== null ||
      joinTarget !== "server" ||
      invitationCode.trim().length === 0
    ) {
      return;
    }
    const request = beginOperation("prepare-server-join");
    if (request === null) return;
    try {
      const prepared = await request.runtime.prepareServerJoin(
        invitationCode.trim(),
        normalizedOptional(joinLocator) ?? undefined,
      );
      if (!requestIsCurrent(request)) return;
      setServerJoinPreparation(prepared);
      setRegistrationAnswers(
        Object.fromEntries(
          prepared.registration_policy.fields.map((field) => [
            field.field_id,
            field.field_id === "user_nickname" ? serverNickname : "",
          ]),
        ),
      );
      setNotice(`已连接到“${prepared.display_name}”，请填写注册申请表`);
    } catch (cause) {
      if (!requestIsCurrent(request)) return;
      setServerJoinPreparation(null);
      setRegistrationAnswers({});
      setError(joinErrorMessage(cause));
    } finally {
      finishOperation(request);
    }
  }

  async function reconnect(workspaceId: string) {
    const request = beginOperation(`reconnect:${workspaceId}`);
    if (request === null) return;
    try {
      const next = await request.runtime.reconnect(workspaceId);
      if (!requestIsCurrent(request)) return;
      applySnapshot(next);
      setSelectedWorkspaceId(workspaceId);
      setNotice("连接已恢复");
    } catch (cause) {
      if (requestIsCurrent(request)) setError(joinErrorMessage(cause));
    } finally {
      finishOperation(request);
    }
  }

  async function enter(workspaceId: string) {
    const request = beginOperation(`switch:${workspaceId}`);
    if (request === null) return;
    try {
      await onSelectWorkspace(workspaceId);
    } catch {
      if (requestIsCurrent(request)) setError("无法进入该工作区");
    } finally {
      finishOperation(request);
    }
  }

  async function forget(workspaceId: string) {
    const workspace = snapshot.workspaces.entries.find(
      (entry) => entry.workspace_id === workspaceId,
    );
    if (
      workspace === undefined ||
      workspace.is_current ||
      workspace.kind === "local_personal" ||
      (workspace.kind === "server" && workspace.cached_role === "owner")
    )
      return;
    const request = beginOperation(`forget:${workspaceId}`);
    if (request === null) return;
    try {
      const next = await request.runtime.forget(workspaceId);
      if (!requestIsCurrent(request)) return;
      applySnapshot(next);
      setSelectedWorkspaceId(next.workspaces.active_workspace_id ?? null);
      setForgetCandidate(null);
      setLocatorCandidate(null);
      setNotice(
        workspace?.kind === "server" &&
          (workspace.cached_role != null || workspace.cached_role_id != null)
          ? "已移除本设备的服务器账号记录，其他设备不受影响"
          : workspace?.connection_state === "membership_required"
            ? "已移除本机申请记录；服务器端待审批申请不会自动撤回"
            : "已从本机移除该工作区记录",
      );
    } catch (cause) {
      if (requestIsCurrent(request))
        setError(workspaceLeaveErrorMessage(cause, workspace?.kind));
    } finally {
      finishOperation(request);
    }
  }

  async function saveAlias(workspaceId: string) {
    const request = beginOperation(`alias:${workspaceId}`);
    if (request === null) return;
    try {
      const next = await request.runtime.setLocalAlias(
        workspaceId,
        normalizedOptional(aliasDraft),
      );
      if (!requestIsCurrent(request)) return;
      applySnapshot(next);
      setAliasCandidate(null);
      setAliasDraft("");
      setNotice("本地备注名称已保存，不会发送到工作区");
    } catch {
      if (requestIsCurrent(request)) setError("无法保存本地备注名称");
    } finally {
      finishOperation(request);
    }
  }

  async function editLocator(workspaceId: string) {
    const request = beginOperation(`locator-read:${workspaceId}`);
    if (request === null) return;
    try {
      if (request.runtime.getTargetLocator === undefined)
        throw new Error("workspace.target_locator_adapter_unavailable");
      const current = await request.runtime.getTargetLocator(workspaceId);
      if (!requestIsCurrent(request)) return;
      if (current.workspace_id !== workspaceId)
        throw new Error("remote.request_context_changed");
      setLocatorCandidate(workspaceId);
      setLocatorDraft(current.target_locator ?? "");
      setLocatorRevision(current.locator_revision);
      setLocatorBindingId(current.locator_binding_id);
      setForgetCandidate(null);
    } catch (cause) {
      if (requestIsCurrent(request)) setError(joinErrorMessage(cause));
    } finally {
      finishOperation(request);
    }
  }

  async function saveLocator(workspaceId: string, clear = false) {
    const request = beginOperation(`locator-save:${workspaceId}`);
    if (request === null) return;
    try {
      if (request.runtime.setTargetLocator === undefined)
        throw new Error("workspace.target_locator_adapter_unavailable");
      const saved = await request.runtime.setTargetLocator(
        workspaceId,
        clear ? null : normalizedOptional(locatorDraft),
        locatorBindingId,
        locatorRevision,
      );
      if (!requestIsCurrent(request)) return;
      if (saved.workspace_id !== workspaceId)
        throw new Error("remote.request_context_changed");
      setLocatorDraft(saved.target_locator ?? "");
      setLocatorRevision(saved.locator_revision);
      setLocatorBindingId(saved.locator_binding_id);
      setNotice(clear ? "已恢复邀请中的连接地址" : "连接地址已保存");
    } catch (cause) {
      if (requestIsCurrent(request)) setError(joinErrorMessage(cause));
    } finally {
      finishOperation(request);
    }
  }

  async function manageAccount(changePassword: boolean) {
    if (
      accountCandidate === null ||
      operationRequest.current !== null ||
      runtime.manageServerAccount === undefined
    )
      return;
    const workspaceId = accountCandidate;
    const request = beginOperation(`account:${workspaceId}`);
    if (request === null) return;
    const action = changePassword
      ? {
          kind: "change_password" as const,
          current_password: currentAccountPassword,
          new_password: nextAccountPassword,
        }
      : { kind: "logout" as const, all_devices: logoutAllDevices };
    setCurrentAccountPassword("");
    setNextAccountPassword("");
    try {
      if (request.runtime.manageServerAccount === undefined)
        throw new Error("server.account_adapter_unavailable");
      const next = await request.runtime.manageServerAccount({
        workspace_id: workspaceId,
        action,
      });
      if (!requestIsCurrent(request)) return;
      applySnapshot(next);
      setAccountCandidate(null);
      setLocatorCandidate(null);
      setNotice(
        changePassword
          ? "密码已更换，所有设备需重新登录"
          : "账号已退出，请重新登录后连接",
      );
      if (next.workspaces.active_workspace_id === workspaceId) {
        const personal = next.workspaces.entries.find(
          (entry) => entry.kind === "local_personal",
        );
        if (personal !== undefined)
          await onSelectWorkspace(personal.workspace_id);
        else await onSelectWorkspace(workspaceId, true);
      }
    } catch (cause) {
      if (requestIsCurrent(request)) setError(joinErrorMessage(cause));
    } finally {
      finishOperation(request);
    }
  }

  function selectDetails(workspaceId: string) {
    setSelectedWorkspaceId(workspaceId);
    setForgetCandidate(null);
    setAliasCandidate(null);
    setAliasDraft("");
    setLocatorCandidate(null);
    setLocatorDraft("");
    setLocatorRevision(0);
    setLocatorBindingId("");
    setAccountCandidate(null);
    setCurrentAccountPassword("");
    setNextAccountPassword("");
    setLogoutAllDevices(false);
  }

  function closeJoin() {
    setJoinExpanded(false);
    setJoinPassword("");
    setAccountPassword("");
    setAccountPasswordConfirmation("");
  }

  return (
    <section
      className="workspace-management"
      aria-labelledby="workspaces-title"
    >
      <header className="workspace-management-heading">
        <div>
          <h1 id="workspaces-title">工作区</h1>
          <p>
            {snapshot.workspaces.entries.find((entry) => entry.is_current)
              ?.display_name ?? "暂无活动工作区"}
          </p>
        </div>
        <div className="workspace-heading-commands">
          {workspaceClientAvailable ? (
            <button
              className="surface-command"
              type="button"
              aria-expanded={joinExpanded}
              aria-controls="workspace-join-section"
              disabled={operation !== null}
              onClick={() =>
                joinExpanded ? closeJoin() : setJoinExpanded(true)
              }
            >
              <Plus size={16} aria-hidden="true" />
              加入工作区
            </button>
          ) : null}
          <button
            className="icon-command"
            type="button"
            aria-label="刷新工作区"
            title="刷新工作区"
            disabled={refreshing || operation !== null}
            onClick={() => void refresh()}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw
              size={17}
              className={refreshing ? "spin" : undefined}
              aria-hidden="true"
            />
          </button>
          <ConnectionDebugExport />
        </div>
      </header>
      {error === null ? null : (
        <p className="workspace-management-message error" role="alert">
          {error}
        </p>
      )}
      {notice === null ? null : (
        <p className="workspace-management-message" role="status">
          {notice}
        </p>
      )}
      <WorkspaceConnectionStatus
        pending={pendingWorkspace && {
          name: pendingWorkspace.name,
          cancel() {
            pendingWorkspace.cancel();
            const request = operationRequest.current;
            if (request && operation?.startsWith("switch:")) finishOperation(request);
          },
        }}
        connecting={
          operation === "join" ||
          operation === "prepare-server-join" ||
          operation?.startsWith("reconnect:") === true ||
          operation?.startsWith("switch:") === true
        }
      />
      <section
        className="workspace-management-section"
        aria-labelledby="known-workspaces-title"
      >
        <header>
          <h2 id="known-workspaces-title">已知工作区</h2>
          <span>{snapshot.workspaces.entries.length} 个</span>
        </header>
        <div className="workspace-directory-layout">
          <WorkspaceDirectoryList
            directory={snapshot.workspaces}
            selectedId={selectedWorkspace?.workspace_id ?? null}
            workspaceClientAvailable={workspaceClientAvailable}
            operation={operation}
            onSelect={selectDetails}
            onEnter={(workspaceId) => void enter(workspaceId)}
            onReconnect={(workspaceId) => void reconnect(workspaceId)}
          />
          <div className="workspace-detail-pane">
            {selectedWorkspace === null ? (
              <p className="workspace-empty-state">暂无工作区</p>
            ) : (
              <WorkspaceDirectoryDetail
                workspace={selectedWorkspace}
                busy={operation !== null}
                forgetPending={
                  forgetCandidate === selectedWorkspace.workspace_id
                }
                aliasEditing={aliasCandidate === selectedWorkspace.workspace_id}
                aliasDraft={aliasDraft}
                onRequestForget={() =>
                  setForgetCandidate(selectedWorkspace.workspace_id)
                }
                onCancelForget={() => setForgetCandidate(null)}
                onConfirmForget={() =>
                  void forget(selectedWorkspace.workspace_id)
                }
                onStartAlias={() => {
                  setAliasCandidate(selectedWorkspace.workspace_id);
                  setAliasDraft(selectedWorkspace.local_alias ?? "");
                  setForgetCandidate(null);
                }}
                onAliasDraftChange={setAliasDraft}
                onCancelAlias={() => setAliasCandidate(null)}
                onSaveAlias={() =>
                  void saveAlias(selectedWorkspace.workspace_id)
                }
                onAccount={
                  runtime.manageServerAccount === undefined
                    ? undefined
                    : () => {
                        setAccountCandidate(selectedWorkspace.workspace_id);
                        setCurrentAccountPassword("");
                        setNextAccountPassword("");
                        setLogoutAllDevices(false);
                        setForgetCandidate(null);
                      }
                }
              />
            )}
            {selectedWorkspace !== null &&
            selectedWorkspace.kind !== "local_personal" &&
            workspaceClientAvailable &&
            runtime.getTargetLocator !== undefined &&
            runtime.setTargetLocator !== undefined ? (
              <section className="workspace-account-settings">
                <button
                  type="button"
                  className="surface-command"
                  disabled={operation !== null}
                  aria-expanded={
                    locatorCandidate === selectedWorkspace.workspace_id
                  }
                  onClick={() => {
                    if (locatorCandidate === selectedWorkspace.workspace_id)
                      setLocatorCandidate(null);
                    else void editLocator(selectedWorkspace.workspace_id);
                  }}
                >
                  <Link2 size={16} aria-hidden="true" />
                  连接地址
                </button>
                {locatorCandidate === selectedWorkspace.workspace_id ? (
                  <WorkspaceTargetLocatorEditor
                    value={locatorDraft}
                    disabled={operation !== null}
                    onChange={setLocatorDraft}
                    onSave={() =>
                      void saveLocator(selectedWorkspace.workspace_id)
                    }
                    onClear={() =>
                      void saveLocator(selectedWorkspace.workspace_id, true)
                    }
                  />
                ) : null}
              </section>
            ) : null}
            {selectedWorkspace?.kind === "server" &&
            selectedWorkspace.connection_state === "connected" &&
            authorizationRuntimeForWorkspace !== undefined ? (
              <section className="workspace-authorization-settings">
                <button
                  type="button"
                  className="surface-command"
                  disabled={operation !== null}
                  aria-expanded={
                    authorizationCandidate === selectedWorkspace.workspace_id
                  }
                  onClick={() =>
                    setAuthorizationCandidate((current) =>
                      current === selectedWorkspace.workspace_id
                        ? null
                        : selectedWorkspace.workspace_id,
                    )
                  }
                >
                  <ShieldCheck size={16} aria-hidden="true" />
                  用户与权限
                </button>
                {authorizationCandidate === selectedWorkspace.workspace_id ? (
                  <ServerAuthorizationPanel
                    key={selectedWorkspace.workspace_id}
                    runtime={authorizationRuntimeForWorkspace(
                      selectedWorkspace.workspace_id,
                    )}
                  />
                ) : null}
              </section>
            ) : null}
            {accountCandidate === selectedWorkspace?.workspace_id ? (
              <section
                className="workspace-account-settings"
                aria-labelledby="server-account-settings-title"
              >
                <header>
                  <h2 id="server-account-settings-title">服务器账号</h2>
                  <button
                    type="button"
                    className="icon-command"
                    aria-label="关闭账号设置"
                    title="关闭账号设置"
                    disabled={operation !== null}
                    onClick={() => {
                      setAccountCandidate(null);
                      setCurrentAccountPassword("");
                      setNextAccountPassword("");
                    }}
                  >
                    <X size={16} aria-hidden="true" />
                  </button>
                </header>
                <form
                  className="workspace-account-password-form"
                  onSubmit={(event) => {
                    event.preventDefault();
                    void manageAccount(true);
                  }}
                >
                  <label>
                    <span>当前账号密码</span>
                    <input
                      type="password"
                      value={currentAccountPassword}
                      required
                      minLength={8}
                      maxLength={128}
                      autoComplete="current-password"
                      disabled={operation !== null}
                      onChange={(event) =>
                        setCurrentAccountPassword(event.currentTarget.value)
                      }
                    />
                  </label>
                  <label>
                    <span>新账号密码</span>
                    <input
                      type="password"
                      value={nextAccountPassword}
                      required
                      minLength={8}
                      maxLength={128}
                      autoComplete="new-password"
                      disabled={operation !== null}
                      onChange={(event) =>
                        setNextAccountPassword(event.currentTarget.value)
                      }
                    />
                    <small>
                      请勿包含个人信息，也不要复用重要账号密码。更换后所有设备的旧登录授权失效。
                    </small>
                  </label>
                  <button type="submit" disabled={operation !== null}>
                    <KeyRound size={15} aria-hidden="true" />
                    更换密码
                  </button>
                </form>
                <label className="workspace-checkbox-label">
                  <input
                    type="checkbox"
                    checked={logoutAllDevices}
                    disabled={operation !== null}
                    onChange={(event) =>
                      setLogoutAllDevices(event.currentTarget.checked)
                    }
                  />
                  退出这个账号的所有设备
                </label>
                <button
                  className="surface-command"
                  type="button"
                  disabled={operation !== null}
                  onClick={() => void manageAccount(false)}
                >
                  <LogOut size={15} aria-hidden="true" />
                  {logoutAllDevices ? "退出所有设备" : "退出本设备账号"}
                </button>
              </section>
            ) : null}
          </div>
        </div>
      </section>

      {workspaceClientAvailable && joinExpanded ? (
        <section
          ref={joinSection}
          id="workspace-join-section"
          className="workspace-management-section workspace-join-section"
          aria-labelledby="join-workspace-title"
        >
          <header>
            <h2 id="join-workspace-title">加入工作区</h2>
            <button
              className="icon-command"
              type="button"
              aria-label="关闭加入工作区"
              title="关闭"
              disabled={operation !== null}
              onClick={closeJoin}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </header>
          <fieldset className="workspace-join-target">
            <legend>目标类型</legend>
            <button
              type="button"
              aria-pressed={joinTarget === "personal_device"}
              disabled={operation !== null}
              onClick={() => {
                setJoinTarget("personal_device");
                setJoinPassword("");
                setAccountPassword("");
                setAccountPasswordConfirmation("");
                setServerJoinPreparation(null);
                setRegistrationAnswers({});
                setError(null);
                setNotice(null);
              }}
              {...effectAttributes("press_feedback")}
            >
              <Monitor size={15} aria-hidden="true" />
              个人设备
            </button>
            <button
              type="button"
              aria-pressed={joinTarget === "server"}
              disabled={operation !== null}
              onClick={() => {
                setJoinTarget("server");
                setJoinPassword("");
                setAccountPassword("");
                setAccountPasswordConfirmation("");
                setServerJoinPreparation(null);
                setRegistrationAnswers({});
                setError(null);
                setNotice(null);
              }}
              {...effectAttributes("press_feedback")}
            >
              <Server size={15} aria-hidden="true" />
              服务器
            </button>
          </fieldset>
          <p className="workspace-join-guidance">
            {joinTarget === "personal_device"
              ? "本人设备 · 首次加入需对方确认"
              : "服务器 · 新账号需管理员审批"}
          </p>
          <form className="workspace-join-form" onSubmit={join}>
            <label className="workspace-invitation-field">
              <span>
                {joinTarget === "server"
                  ? "服务器邀请代码"
                  : "个人设备邀请代码"}
                （必填）
              </span>
              <span className="workspace-input-with-icon">
                <Link2 size={16} aria-hidden="true" />
                <input
                  ref={invitationInput}
                  value={invitationCode}
                  maxLength={256 * 1024}
                  required
                  autoComplete="off"
                  disabled={operation !== null}
                  onChange={(event) => {
                    setInvitationCode(event.currentTarget.value);
                    setJoinPassword("");
                    setAccountPassword("");
                    setAccountPasswordConfirmation("");
                    setServerJoinPreparation(null);
                    setRegistrationAnswers({});
                    setError(null);
                    setNotice(null);
                  }}
                />
              </span>
            </label>
            <label className="workspace-invitation-field">
              <span>连接地址（选填）</span>
              <input
                type="url"
                inputMode="url"
                value={joinLocator}
                maxLength={512}
                placeholder="https://ddns.example:28450"
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                disabled={operation !== null}
                onChange={(event) => {
                  setJoinLocator(event.currentTarget.value);
                  setServerJoinPreparation(null);
                  setRegistrationAnswers({});
                  setJoinPassword("");
                  setError(null);
                  setNotice(null);
                }}
              />
            </label>
            <fieldset
              className={
                joinTarget === "server"
                  ? "workspace-server-join-step"
                  : "workspace-personal-join-step"
              }
              aria-label={
                joinTarget === "server" ? "目标服务器账号" : "个人设备验证"
              }
            >
              {joinTarget === "server" ? (
                <>
                  <header className="workspace-server-join-heading">
                    <Server size={17} aria-hidden="true" />
                    <h3>
                      {serverJoinPreparation?.display_name ?? "服务器账号"}
                    </h3>
                  </header>
                  <fieldset className="workspace-server-account-mode">
                    <legend>账号方式</legend>
                    {(["register", "login"] as const).map((mode) => (
                      <button
                        key={mode}
                        type="button"
                        aria-pressed={serverAccountMode === mode}
                        disabled={operation !== null}
                        onClick={() => {
                          setServerAccountMode(mode);
                          setAccountPassword("");
                          setAccountPasswordConfirmation("");
                          setJoinPassword("");
                          setError(null);
                          setNotice(null);
                        }}
                      >
                        {mode === "register" ? "申请新账号" : "登录已有账号"}
                      </button>
                    ))}
                  </fieldset>
                </>
              ) : null}
              {joinTarget === "server" &&
              (serverAccountMode === "login" ||
                serverJoinPreparation !== null) ? (
                <>
                  <label>
                    <span>账号（必填）</span>
                    <input
                      value={accountName}
                      required
                      minLength={3}
                      maxLength={64}
                      pattern="[A-Za-z0-9_.-]{3,64}"
                      autoComplete="username"
                      disabled={operation !== null}
                      onChange={(event) =>
                        setAccountName(event.currentTarget.value)
                      }
                    />
                    <small>
                      3 至 64 位字母、数字、点、下划线或短横线，不区分大小写。
                    </small>
                  </label>
                  <label>
                    <span>账号密码（必填）</span>
                    <input
                      type="password"
                      value={accountPassword}
                      required
                      minLength={8}
                      maxLength={128}
                      disabled={operation !== null}
                      autoComplete={
                        serverAccountMode === "register"
                          ? "new-password"
                          : "current-password"
                      }
                      onChange={(event) =>
                        setAccountPassword(event.currentTarget.value)
                      }
                    />
                    <small>
                      请勿包含个人信息，也不要复用银行卡、邮箱等重要账号的密码。
                    </small>
                  </label>
                  {serverAccountMode === "register" ? (
                    <label>
                      <span>确认账号密码（必填）</span>
                      <input
                        type="password"
                        value={accountPasswordConfirmation}
                        required
                        minLength={8}
                        maxLength={128}
                        disabled={operation !== null}
                        autoComplete="new-password"
                        onChange={(event) =>
                          setAccountPasswordConfirmation(
                            event.currentTarget.value,
                          )
                        }
                      />
                    </label>
                  ) : null}
                </>
              ) : null}
              {joinTarget === "server" &&
              serverAccountMode === "register" &&
              serverJoinPreparation !== null ? (
                <ServerRegistrationForm
                  fields={serverJoinPreparation.registration_policy.fields}
                  answers={registrationAnswers}
                  disabled={operation !== null}
                  onAnswerChange={(fieldId, value) => {
                    setRegistrationAnswers((current) => ({
                      ...current,
                      [fieldId]: value,
                    }));
                    if (fieldId === "user_nickname") setServerNickname(value);
                  }}
                />
              ) : null}
              {joinTarget === "server" &&
              serverAccountMode === "register" &&
              serverJoinPreparation?.registration_policy.password_required ===
                true ? (
                <label>
                  <span>服务器密码（必填）</span>
                  <span className="workspace-input-with-icon">
                    <KeyRound size={16} aria-hidden="true" />
                    <input
                      type="password"
                      value={joinPassword}
                      maxLength={256}
                      autoComplete="off"
                      required
                      disabled={operation !== null}
                      placeholder="此服务器要求密码"
                      onChange={(event) =>
                        setJoinPassword(event.currentTarget.value)
                      }
                    />
                  </span>
                  <small>
                    这是密码，请勿使用银行卡密码或含私人信息的密码。
                  </small>
                </label>
              ) : null}
            </fieldset>
            <button
              className="surface-primary-command"
              type="submit"
              disabled={
                operation !== null ||
                invitationCode.trim().length === 0 ||
                (joinTarget === "server" &&
                  serverAccountMode === "register" &&
                  serverJoinPreparation !== null &&
                  !registrationFormComplete(
                    serverJoinPreparation.registration_policy.fields,
                    registrationAnswers,
                  ))
              }
              {...effectAttributes("press_feedback")}
            >
              {operation === "join" || operation === "prepare-server-join" ? (
                <LoaderCircle className="spin" size={16} aria-hidden="true" />
              ) : (
                <Plug size={16} aria-hidden="true" />
              )}
              {operation === "join"
                ? "正在提交"
                : operation === "prepare-server-join"
                  ? "正在读取申请表"
                  : joinTarget === "server" && serverAccountMode === "login"
                    ? "登录服务器账号"
                    : joinTarget === "server" && serverJoinPreparation === null
                      ? "连接并读取申请表"
                      : joinTarget === "server"
                        ? "提交注册申请"
                        : "加入个人设备"}
            </button>
          </form>
        </section>
      ) : null}
    </section>
  );
}

export function targetLocatorInput(
  raw: string,
): Readonly<{ target_locator?: string }> {
  const locator = normalizedOptional(raw);
  return locator === null ? {} : { target_locator: locator };
}

export function WorkspaceTargetLocatorEditor({
  value,
  disabled,
  onChange,
  onSave,
  onClear,
}: Readonly<{
  value: string;
  disabled: boolean;
  onChange: (value: string) => void;
  onSave: () => void;
  onClear: () => void;
}>) {
  return (
    <form
      className="workspace-account-password-form"
      onSubmit={(event) => {
        event.preventDefault();
        onSave();
      }}
    >
      <label>
        <span>连接地址</span>
        <input
          type="url"
          inputMode="url"
          value={value}
          maxLength={512}
          placeholder="https://ddns.example:28450"
          autoComplete="off"
          autoCapitalize="none"
          spellCheck={false}
          disabled={disabled}
          onChange={(event) => onChange(event.currentTarget.value)}
        />
      </label>
      <button type="submit" disabled={disabled}>
        <Save size={15} aria-hidden="true" />
        保存地址
      </button>
      <button type="button" disabled={disabled} onClick={onClear}>
        <RotateCcw size={15} aria-hidden="true" />
        恢复邀请地址
      </button>
    </form>
  );
}

export function ServerRegistrationForm({
  fields,
  answers,
  disabled,
  onAnswerChange,
}: Readonly<{
  fields: ReadonlyArray<ServerRegistrationFieldDefinition>;
  answers: Readonly<Record<string, string>>;
  disabled: boolean;
  onAnswerChange: (fieldId: string, value: string) => void;
}>) {
  return (
    <fieldset className="workspace-registration-form">
      <legend>服务器注册申请表</legend>
      {fields.map((field) => {
        const value = answers[field.field_id] ?? "";
        const inputId = `workspace-registration-${field.field_id}`;
        return (
          <label key={field.field_id} htmlFor={inputId}>
            <span>
              {field.title}（{field.required ? "必填" : "选填"}）
            </span>
            {field.input_kind === "long_text" ? (
              <textarea
                id={inputId}
                value={value}
                rows={4}
                maxLength={2_000}
                required={field.required}
                aria-required={field.required}
                disabled={disabled}
                onChange={(event) =>
                  onAnswerChange(field.field_id, event.currentTarget.value)
                }
              />
            ) : (
              <input
                id={inputId}
                value={value}
                maxLength={256}
                required={field.required}
                aria-required={field.required}
                autoComplete={
                  field.field_id === "user_nickname" ? "nickname" : "off"
                }
                disabled={disabled}
                onChange={(event) =>
                  onAnswerChange(field.field_id, event.currentTarget.value)
                }
              />
            )}
            {field.description.length === 0 ? null : (
              <small>{field.description}</small>
            )}
          </label>
        );
      })}
      <p>
        身份凭证会由易辰安全提交用于识别成员，但服务器主人只能看到上面的申请内容，不会看到密码或凭证原文。
      </p>
    </fieldset>
  );
}

function fallbackSnapshot(
  workspaces: WorkspaceListResult,
  personalHostingAvailable: boolean,
): WorkspaceInterconnectSnapshot {
  return {
    schema_version: 1,
    workspaces,
    personal_hosting: {
      beichen_enabled: false,
      supported: personalHostingAvailable,
      enabled: false,
      join_password_configured: false,
      listener_state: "stopped",
      invitation_code: null,
      listen_addresses: [],
      tls_fingerprint: null,
      error_code: null,
    },
    hosting_mode: "none",
  };
}

export function joinErrorMessage(cause: unknown): string {
  const code = errorDetail(cause);
  if (
    code.includes("target_locator_invalid") ||
    code.includes("locator_forbidden")
  )
    return "手填的连接地址不可用。同机测试请清空「连接地址」，直接使用邀请。跨设备请填写 https://域名或IP:端口，不能使用回环、未指定或多播地址。";
  if (code.includes("target_locator_account_unavailable"))
    return "请先完成账号注册或登录，再保存这个账号的连接地址";
  if (code.includes("target_locator_adapter_unavailable"))
    return "当前客户端没有启用连接地址设置";
  if (code.includes("connection_store_version_unsupported"))
    return "本机连接记录来自更新版本，已停止连接；请使用兼容版本读取";
  if (code.includes("personal.identity_mismatch"))
    return "个人设备互联只允许同一身份，请在两台设备上导入同一个 .yid 根凭证；服务器账号登录不受此限制";
  if (code.includes("personal.independent_root_link_retired"))
    return "旧的跨身份个人配对已停用，请使用同一 .yid 身份并从源设备重新生成邀请";
  if (code.includes("account_password_confirmation_mismatch"))
    return "两次输入的账号密码不一致";
  if (code.includes("account_login_required"))
    return "登录已失效，请重新登录服务器账号";
  if (code.includes("account_registration_required"))
    return "注册服务器账号时必须填写账号和密码";
  if (code.includes("account.server_identity_changed"))
    return "服务器身份与本机记录不一致，已停止发送账号密码；请核实邀请来源";
  if (code.includes("account.pending_review"))
    return "账号申请尚未审批，请等待服务器管理员处理";
  if (code.includes("account.device_limit_reached"))
    return "这个账号的设备数已达到上限，请联系服务器管理员";
  if (code.includes("account.state_conflict"))
    return "账号状态已变化，请刷新后重新登录";
  if (code.includes("account.owner_required"))
    return "此操作只能由服务器本机管理员执行";
  if (code.includes("account.unavailable"))
    return "服务器账号服务暂时无法读取，请稍后重试";
  if (code.includes("account_adapter_unavailable"))
    return "当前客户端没有启用服务器账号连接功能";
  if (code.includes("account.credentials_rejected"))
    return "账号或密码不正确，或账号当前不可登录";
  if (code.includes("account.name_unavailable"))
    return "这个账号已被注册，请登录已有账号或更换账号名";
  if (code.includes("account.rate_limited") || code.includes("account.busy"))
    return "登录请求较多，请稍后重试";
  if (code.includes("account.name_invalid"))
    return "账号需为 3 至 64 位小写字母、数字、下划线、短横线或英文句点";
  if (code.includes("account.password_invalid"))
    return "账号密码需为 8 至 128 位，不能全部为空格或包含控制字符";
  if (
    code.includes("account_registration_invalid") ||
    code.includes("account_login_invalid") ||
    code.includes("account.request_invalid")
  )
    return "提交的信息不完整或格式不正确，请检查表单后重试";
  if (code.includes("account_credential_store_unavailable"))
    return "无法安全保存登录授权，请检查 Windows 凭据服务后重试";
  if (
    code.includes("account_credential_invalid") ||
    code.includes("account_credential_binding_invalid")
  )
    return "本机登录授权无法校验，请重新登录服务器账号";
  if (
    code.includes("account_grant_invalid") ||
    code.includes("account_grant_expired")
  )
    return "收到的服务器登录授权无效或已过期，请重新登录";
  if (code.includes("link_host_credential_not_yet_valid")) {
    return "对方设备凭证尚未生效，双方系统时间可能存在偏差；请同步两台设备时间后重试";
  }
  if (code.includes("link_clock_skew_exceeded")) {
    return "双方系统时间偏差超过连接允许范围，请同步两台设备时间后重试";
  }
  if (code.includes("link_invitation_expired")) {
    return "个人设备邀请已过期，或本机时间明显超前；请核对时间并让对方重新生成邀请";
  }
  if (code.includes("link_host_credential_expired")) {
    return "对方设备凭证已过期，或本机时间明显超前；请核对时间并让对方重新生成邀请";
  }
  if (code.includes("link_host_credential_rejected")) {
    return "已连接到对方，但设备凭证校验失败；请核对双方系统时间、身份与邀请";
  }
  if (code.includes("join_target_mismatch")) {
    return "邀请类型与所选目标不一致，请确认是个人设备邀请还是服务器邀请";
  }
  if (
    code.includes("invitation_invalid") ||
    code.includes("candidate_address_invalid")
  ) {
    return "邀请代码无效或已损坏，请重新从对方复制完整代码";
  }
  if (code.includes("no_candidate_addresses")) {
    return "邀请中没有可连接地址，请让对方重新开放服务并生成邀请";
  }
  if (code.includes("name_resolution_failed")) {
    return "无法解析设备或服务器地址，请检查当前联网状态和地址";
  }
  if (code.includes("port_closed_or_unreachable")) {
    return "已找到地址，但目标端口未开放或被防火墙阻止";
  }
  if (code.includes("connection_timed_out")) {
    return "连接目标超时，请确认双方网络可达且目标端口正在监听";
  }
  if (code.includes("tls_handshake_timed_out")) {
    return "安全连接握手超时，请检查目标服务和网络状态；尚不能判定证书是否匹配";
  }
  if (code.includes("tls_configuration_failed")) {
    return "本机无法初始化安全连接配置，尚未完成目标身份校验";
  }
  if (code.includes("protocol_mismatch")) {
    return "目标端口的安全协议与易辰互联协议不匹配，请核对目标服务和端口";
  }
  if (code.includes("tls_rejected") || code.includes("tls_handshake_failed")) {
    return "安全连接握手失败，当前信息不足以确认是证书不匹配；请核对目标地址、端口和邀请";
  }
  if (code.includes("fingerprint")) {
    return "安全连接校验失败，目标证书或设备指纹与邀请不一致";
  }
  if (code.includes("join_password_required")) {
    return "对方要求加入密码，请填写密码后重试";
  }
  if (code.includes("join_password_rejected")) {
    return "加入密码不正确，请核对后重试";
  }
  if (code.includes("device_approval_required")) {
    return "申请已发送，请在另一台本人设备上确认；确认后再次进入工作区即可连接";
  }
  if (code.includes("registration_policy_changed")) {
    return "服务器注册要求已经更新，请重新读取申请表后填写";
  }
  if (code.includes("registration_policy") || code.includes("form_invalid")) {
    return "无法读取或校验服务器注册申请表，请确认服务器仍在运行";
  }
  if (code.includes("registration_answer_required")) {
    return "注册申请表仍有必填信息未填写";
  }
  if (code.includes("membership_required")) {
    return "加入申请已提交，需等待服务器管理员审批";
  }
  if (code.includes("nickname_required")) {
    return "加入服务器时必须填写供管理员识别的昵称";
  }
  if (code.includes("network") || code.includes("connection_failed")) {
    return "当前网络不可用或连接失败，请检查联网状态后重试";
  }
  return "无法加入该工作区；请确认邀请类型、目标服务状态和网络连接";
}

function errorDetail(cause: unknown): string {
  if (typeof cause === "string") return cause;
  if (!(cause instanceof Error)) return String(cause);
  const stableCode = "code" in cause ? String(cause.code) : "";
  return `${cause.message} ${stableCode}`;
}

function workspaceLeaveErrorMessage(
  cause: unknown,
  kind: WorkspaceEntry["kind"] | undefined,
): string {
  const code = errorDetail(cause);
  if (code.includes("membership_leave_failed")) {
    return "服务器拒绝退出请求，成员关系和本机记录均未更改";
  }
  if (
    code.includes("connection") ||
    code.includes("name_resolution") ||
    code.includes("port_closed")
  ) {
    return kind === "server"
      ? "当前无法连接服务器完成退出，成员关系和本机记录均未更改"
      : "无法移除该工作区记录";
  }
  return kind === "server" ? "无法退出该服务器" : "无法移除该工作区记录";
}

function normalizedRegistrationAnswers(
  values: Readonly<Record<string, string>>,
): Array<ServerRegistrationAnswer> {
  return Object.entries(values)
    .map(([field_id, value]) => ({ field_id, value: value.trim() }))
    .filter((answer) => answer.value.length > 0)
    .sort((left, right) => left.field_id.localeCompare(right.field_id));
}

function registrationFormComplete(
  fields: ReadonlyArray<ServerRegistrationFieldDefinition>,
  values: Readonly<Record<string, string>>,
): boolean {
  return fields.every(
    (field) =>
      !field.required || (values[field.field_id]?.trim().length ?? 0) > 0,
  );
}

function normalizedOptional(value: string): string | null {
  const normalized = value.trim();
  return normalized.length === 0 ? null : normalized;
}

export function joinPasswordForRequest(
  target: "personal_device" | "server",
  serverPasswordRequired: boolean,
  value: string,
): string | null {
  if (target !== "server" || !serverPasswordRequired) return null;
  return optionalSecret(value);
}

function optionalSecret(value: string): string | null {
  return value.length === 0 ? null : value;
}
