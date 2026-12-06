import type {
  WorkspaceInterconnectSnapshot,
  WorkspaceListRequest,
  WorkspaceListResult,
  WorkspaceReconnectRequest,
  WorkspaceSwitchRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import type { RemoteWorkspaceConnectionState } from "./remote-capability-runtime.js";

const WORKSPACE_LIST_COMMAND = "workspace.list";
const WORKSPACE_SWITCH_COMMAND = "workspace.switch";
const WORKSPACE_ACTIVATE_COMMAND = "workspace.activate";

export interface WorkspaceRuntimePort {
  list(): Promise<WorkspaceListResult>;
  switchTo(workspaceId: string): Promise<WorkspaceListResult>;
  activate(
    workspaceId: string,
    connectionState?: RemoteWorkspaceConnectionState,
  ): Promise<WorkspaceListResult>;
}

export function createWorkspaceRuntime(
  invokeCommand = invokeDesktopCommand,
): WorkspaceRuntimePort {
  return {
    list() {
      return invokeCommand<WorkspaceListRequest, WorkspaceListResult>(
        "workspace_list",
        WORKSPACE_LIST_COMMAND,
        {},
      );
    },

    switchTo(workspaceId) {
      return invokeCommand<WorkspaceSwitchRequest, WorkspaceListResult>(
        "workspace_switch",
        WORKSPACE_SWITCH_COMMAND,
        { workspace_id: workspaceId },
      );
    },

    activate(workspaceId, connectionState) {
      const activate = async () => {
        if (connectionState?.isPaused(workspaceId)) {
          await invokeCommand<
            WorkspaceReconnectRequest,
            WorkspaceInterconnectSnapshot
          >(
            "workspace_interconnect_reconnect",
            "workspace.interconnect.reconnect",
            { workspace_id: workspaceId },
          );
        }
        return invokeCommand<WorkspaceSwitchRequest, WorkspaceListResult>(
          "workspace_activate",
          WORKSPACE_ACTIVATE_COMMAND,
          {
            workspace_id: workspaceId,
          },
        );
      };
      return connectionState === undefined
        ? activate()
        : connectionState.connect(workspaceId, activate);
    },
  };
}

export const workspaceRuntime = createWorkspaceRuntime();
