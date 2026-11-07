import { invoke } from "@tauri-apps/api/core";
import type {
  ServerAuthorizationManagementRequest,
  ServerAuthorizationManagementResponse,
  WorkspaceServerAuthorizationManageRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { RemoteWorkspaceConnectionState } from "./remote-capability-runtime.js";

export interface ServerAuthorizationRuntimePort {
  readonly contextKey: string;
  readonly source: "local" | "remote";
  readonly workspaceId?: string;
  manage(
    request: ServerAuthorizationManagementRequest,
  ): Promise<ServerAuthorizationManagementResponse>;
  subscribeInvalidation?(
    listener: (reason: "connection_paused" | "scope_changed") => void,
  ): () => void;
}

export type ServerAuthorizationNativeInvoker = <T>(
  command: string,
  args: Record<string, unknown>,
) => Promise<T>;
export type ServerAuthorizationRemoteInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createLocalServerAuthorizationRuntime(
  contextKey = "local-authorization",
  invokeNative: ServerAuthorizationNativeInvoker = invoke,
): ServerAuthorizationRuntimePort {
  return Object.freeze({
    contextKey,
    source: "local" as const,
    manage(request: ServerAuthorizationManagementRequest) {
      return invokeNative<ServerAuthorizationManagementResponse>(
        "server_authorization_manage",
        { request },
      );
    },
  });
}

export function createRemoteServerAuthorizationRuntime(
  workspaceId: string,
  contextKey: string,
  connectionState: RemoteWorkspaceConnectionState,
  invokeCommand: ServerAuthorizationRemoteInvoker = invokeDesktopCommand,
): ServerAuthorizationRuntimePort {
  return Object.freeze({
    contextKey: `${contextKey}:${workspaceId}`,
    source: "remote" as const,
    workspaceId,
    subscribeInvalidation(
      listener: (reason: "connection_paused" | "scope_changed") => void,
    ) {
      return connectionState.subscribe(workspaceId, () => {
        if (connectionState.isPaused(workspaceId))
          listener("connection_paused");
      });
    },
    manage(request: ServerAuthorizationManagementRequest) {
      if (
        request.kind === "initialize" ||
        request.kind === "migration_dry_run" ||
        request.kind === "activate_migration"
      ) {
        return Promise.reject(
          new DesktopRuntimeError(
            "server.owner_required",
            "server-authorization",
          ),
        );
      }
      return connectionState.run(workspaceId, async () => {
        const response = await invokeCommand<
          WorkspaceServerAuthorizationManageRequest,
          ServerAuthorizationManagementResponse
        >(
          "workspace_server_authorization_manage",
          "workspace.server_authorization.manage",
          { workspace_id: workspaceId, request },
        );
        if (
          response.kind === "snapshot" &&
          (response.snapshot.workspace_id !== workspaceId ||
            response.snapshot.local_owner)
        ) {
          throw new DesktopRuntimeError(
            "remote.response_binding_invalid",
            "server-authorization",
          );
        }
        return response;
      });
    },
  });
}

export const localServerAuthorizationRuntime =
  createLocalServerAuthorizationRuntime();
