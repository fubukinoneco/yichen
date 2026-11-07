import type {
  WorkspaceRemoteResourceRequest,
  WorkspaceRemoteResourceResult,
} from "../../../../.tmp/yichen-contracts/index.js";

import { invokeDesktopCommand } from "./ipc-client.js";
import {
  type RemoteWorkspaceConnectionState,
  remoteCapabilityRuntime,
} from "./remote-capability-runtime.js";

export type WorkspaceResourceInvokeRequest =
  Readonly<WorkspaceRemoteResourceRequest>;

export type WorkspaceResourceInvokeResult =
  Readonly<WorkspaceRemoteResourceResult>;

export interface WorkspaceResourceRuntimePort {
  invoke(
    request: WorkspaceResourceInvokeRequest,
  ): Promise<WorkspaceResourceInvokeResult>;
}

export type WorkspaceResourceCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export const REMOTE_WORKSPACE_RESOURCE_TAURI_COMMAND =
  "workspace_remote_resource_invoke";
export const REMOTE_WORKSPACE_RESOURCE_PROTOCOL_COMMAND =
  "workspace.remote_resource.invoke";
export const LOCAL_SERVER_RESOURCE_TAURI_COMMAND =
  "server_local_resource_invoke";
export const LOCAL_SERVER_RESOURCE_PROTOCOL_COMMAND =
  "server.local_resource.invoke";

export function createWorkspaceResourceRuntime(
  tauriCommand: string,
  protocolCommand: string,
  invokeCommand: WorkspaceResourceCommandInvoker = invokeDesktopCommand,
  connectionState?: RemoteWorkspaceConnectionState,
): WorkspaceResourceRuntimePort {
  return Object.freeze({
    invoke(request: WorkspaceResourceInvokeRequest) {
      const invoke = () =>
        invokeCommand<
          WorkspaceResourceInvokeRequest,
          WorkspaceResourceInvokeResult
        >(tauriCommand, protocolCommand, request);
      return connectionState === undefined
        ? invoke()
        : connectionState.run(request.workspace_id, invoke);
    },
  });
}

export const remoteWorkspaceResourceRuntime = createWorkspaceResourceRuntime(
  REMOTE_WORKSPACE_RESOURCE_TAURI_COMMAND,
  REMOTE_WORKSPACE_RESOURCE_PROTOCOL_COMMAND,
  invokeDesktopCommand,
  remoteCapabilityRuntime.connectionState,
);

export const localServerResourceRuntime = createWorkspaceResourceRuntime(
  LOCAL_SERVER_RESOURCE_TAURI_COMMAND,
  LOCAL_SERVER_RESOURCE_PROTOCOL_COMMAND,
);
