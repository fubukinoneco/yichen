import { invoke } from "@tauri-apps/api/core";
import type {
  WorkspaceForgetRequest,
  WorkspaceInterconnectSnapshot as WorkspaceInterconnectSnapshotContract,
  WorkspaceInterconnectSnapshotRequest,
  WorkspaceJoinRequest as WorkspaceJoinRequestContract,
  WorkspaceLocalAliasSetRequest,
  WorkspaceReconnectRequest,
  WorkspaceServerAccountLoginRequest,
  WorkspaceServerAccountLoginResult,
  WorkspaceServerAccountManageRequest,
  WorkspaceServerAccountRegisterRequest,
  WorkspaceServerJoinPrepareRequest,
  WorkspaceServerJoinPrepareResult,
  WorkspaceTargetLocatorGetRequest,
  WorkspaceTargetLocatorResult,
  WorkspaceTargetLocatorSetRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import type { RemoteWorkspaceConnectionState } from "./remote-capability-runtime.js";

const SNAPSHOT_COMMAND = "workspace.interconnect.snapshot";
const JOIN_COMMAND = "workspace.interconnect.join";
const PREPARE_SERVER_JOIN_COMMAND =
  "workspace.interconnect.server_join_prepare";
const RECONNECT_COMMAND = "workspace.interconnect.reconnect";
const FORGET_COMMAND = "workspace.interconnect.forget";
const SET_LOCAL_ALIAS_COMMAND = "workspace.interconnect.local_alias_set";

export type WorkspaceInterconnectSnapshot =
  Readonly<WorkspaceInterconnectSnapshotContract>;
export type WorkspaceJoinRequest = Readonly<WorkspaceJoinRequestContract>;

export interface WorkspaceInterconnectRuntimePort {
  snapshot(): Promise<WorkspaceInterconnectSnapshot>;
  prepareServerJoin(
    invitationCode: string,
    targetLocator?: string,
  ): Promise<Readonly<WorkspaceServerJoinPrepareResult>>;
  join(request: WorkspaceJoinRequest): Promise<WorkspaceInterconnectSnapshot>;
  registerServerAccount?(
    request: WorkspaceServerAccountRegisterRequest,
  ): Promise<WorkspaceInterconnectSnapshot>;
  loginServerAccount?(
    request: WorkspaceServerAccountLoginRequest,
  ): Promise<Readonly<WorkspaceServerAccountLoginResult>>;
  manageServerAccount?(
    request: WorkspaceServerAccountManageRequest,
  ): Promise<WorkspaceInterconnectSnapshot>;
  reconnect(
    workspaceId: string,
    targetLocator?: string,
  ): Promise<WorkspaceInterconnectSnapshot>;
  getTargetLocator?(
    workspaceId: string,
  ): Promise<Readonly<WorkspaceTargetLocatorResult>>;
  setTargetLocator?(
    workspaceId: string,
    targetLocator: string | null,
    expectedLocatorBindingId: string,
    expectedLocatorRevision: number,
  ): Promise<Readonly<WorkspaceTargetLocatorResult>>;
  forget(workspaceId: string): Promise<WorkspaceInterconnectSnapshot>;
  setLocalAlias(
    workspaceId: string,
    localAlias: string | null,
  ): Promise<WorkspaceInterconnectSnapshot>;
}

export type WorkspaceInterconnectCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createWorkspaceInterconnectRuntime(
  invokeCommand: WorkspaceInterconnectCommandInvoker = invokeDesktopCommand,
  connectionState?: RemoteWorkspaceConnectionState,
): WorkspaceInterconnectRuntimePort {
  let snapshotInFlight: Promise<WorkspaceInterconnectSnapshot> | null = null;
  return {
    snapshot() {
      if (snapshotInFlight !== null) return snapshotInFlight;
      const request = invokeCommand<
        WorkspaceInterconnectSnapshotRequest,
        WorkspaceInterconnectSnapshot
      >("workspace_interconnect_snapshot", SNAPSHOT_COMMAND, {});
      const tracked = request.finally(() => {
        if (snapshotInFlight === tracked) snapshotInFlight = null;
      });
      snapshotInFlight = tracked;
      return tracked;
    },

    prepareServerJoin(invitationCode, targetLocator) {
      return invokeCommand<
        WorkspaceServerJoinPrepareRequest,
        Readonly<WorkspaceServerJoinPrepareResult>
      >(
        "workspace_interconnect_prepare_server_join",
        PREPARE_SERVER_JOIN_COMMAND,
        {
          invitation_code: invitationCode,
          ...(targetLocator === undefined
            ? {}
            : { target_locator: targetLocator }),
        },
      );
    },

    join(request) {
      return invokeCommand<WorkspaceJoinRequest, WorkspaceInterconnectSnapshot>(
        "workspace_interconnect_join",
        JOIN_COMMAND,
        request,
      );
    },

    registerServerAccount(request) {
      return invokeCommand<
        WorkspaceServerAccountRegisterRequest,
        WorkspaceInterconnectSnapshot
      >(
        "workspace_server_account_register",
        "workspace.server_account.register",
        request,
      );
    },

    loginServerAccount(request) {
      return invokeCommand<
        WorkspaceServerAccountLoginRequest,
        WorkspaceServerAccountLoginResult
      >(
        "workspace_server_account_login",
        "workspace.server_account.login",
        request,
      ).then((result) => {
        connectionState?.resume(result.workspace_id);
        return result;
      });
    },

    manageServerAccount(request) {
      return invokeCommand<
        WorkspaceServerAccountManageRequest,
        WorkspaceInterconnectSnapshot
      >(
        "workspace_server_account_manage",
        "workspace.server_account.manage",
        request,
      );
    },

    reconnect(workspaceId, targetLocator) {
      const reconnect = () =>
        invokeCommand<WorkspaceReconnectRequest, WorkspaceInterconnectSnapshot>(
          "workspace_interconnect_reconnect",
          RECONNECT_COMMAND,
          {
            workspace_id: workspaceId,
            ...(targetLocator === undefined
              ? {}
              : { target_locator: targetLocator }),
          },
        );
      return connectionState === undefined
        ? reconnect()
        : connectionState.connect(workspaceId, reconnect);
    },

    getTargetLocator(workspaceId) {
      return invokeCommand<
        WorkspaceTargetLocatorGetRequest,
        WorkspaceTargetLocatorResult
      >(
        "workspace_interconnect_get_target_locator",
        "workspace.interconnect.target_locator_get",
        { workspace_id: workspaceId },
      );
    },

    setTargetLocator(
      workspaceId,
      targetLocator,
      expectedLocatorBindingId,
      expectedLocatorRevision,
    ) {
      return invokeCommand<
        WorkspaceTargetLocatorSetRequest,
        WorkspaceTargetLocatorResult
      >(
        "workspace_interconnect_set_target_locator",
        "workspace.interconnect.target_locator_set",
        {
          workspace_id: workspaceId,
          target_locator: targetLocator,
          expected_locator_binding_id: expectedLocatorBindingId,
          expected_locator_revision: expectedLocatorRevision,
        },
      );
    },

    forget(workspaceId) {
      return invokeCommand<
        WorkspaceForgetRequest,
        WorkspaceInterconnectSnapshot
      >("workspace_interconnect_forget", FORGET_COMMAND, {
        workspace_id: workspaceId,
      });
    },

    setLocalAlias(workspaceId, localAlias) {
      return invokeCommand<
        WorkspaceLocalAliasSetRequest,
        WorkspaceInterconnectSnapshot
      >("workspace_interconnect_set_local_alias", SET_LOCAL_ALIAS_COMMAND, {
        workspace_id: workspaceId,
        local_alias: localAlias,
      });
    },
  };
}

export const workspaceInterconnectRuntime =
  createWorkspaceInterconnectRuntime();

export function exportConnectionDebug(): Promise<string> {
  return invoke<string>("workspace_interconnect_debug_export");
}
