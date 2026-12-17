import type {
  WorkspaceInterconnectSnapshot,
  WorkspaceListRequest,
  WorkspaceListResult,
  WorkspaceReconnectRequest,
  WorkspaceSwitchRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { RemoteWorkspaceConnectionState } from "./remote-capability-runtime.js";

const WORKSPACE_LIST_COMMAND = "workspace.list";
const WORKSPACE_SWITCH_COMMAND = "workspace.switch";

interface WorkspaceSelection {
  disconnected: boolean;
  isCurrent(): boolean;
  setConnecting(value: boolean): void;
}

export interface WorkspaceRuntimePort {
  list(): Promise<WorkspaceListResult>;
  switchTo(workspaceId: string): Promise<WorkspaceListResult>;
  activate(
    workspaceId: string,
    connectionState?: RemoteWorkspaceConnectionState,
    selection?: WorkspaceSelection,
  ): Promise<WorkspaceListResult>;
}

export function createWorkspaceRuntime(
  invokeCommand = invokeDesktopCommand,
): WorkspaceRuntimePort {
  const switchTo = (workspaceId: string) =>
    invokeCommand<WorkspaceSwitchRequest, WorkspaceListResult>(
      "workspace_switch",
      WORKSPACE_SWITCH_COMMAND,
      { workspace_id: workspaceId },
    );
  return {
    list() {
      return invokeCommand<WorkspaceListRequest, WorkspaceListResult>(
        "workspace_list",
        WORKSPACE_LIST_COMMAND,
        {},
      );
    },

    switchTo,

    async activate(workspaceId, connectionState, selection) {
      const requireCurrent = () => {
        if (selection && !selection.isCurrent()) {
          throw new DesktopRuntimeError("remote.request_context_changed", "workspace-selection");
        }
      };
      requireCurrent();
      if (!selection?.disconnected && !connectionState?.isPaused(workspaceId)) {
        try {
          return await switchTo(workspaceId);
        } catch (error) {
          // Only an explicit pre-commit cache miss can request authentication.
          if (!(error instanceof DesktopRuntimeError) ||
              (error.code !== "workspace.remote_connection_required" &&
               error.code !== "workspace.remote_projection_unavailable")) throw error;
        }
      }

      // Reconnect installs the authenticated projection without selecting it.
      // A superseded request must never initiate a later native switch.
      requireCurrent();
      selection?.setConnecting(true);
      const prepare = async () => {
        await invokeCommand<WorkspaceReconnectRequest, WorkspaceInterconnectSnapshot>(
          "workspace_interconnect_reconnect",
          "workspace.interconnect.reconnect",
          { workspace_id: workspaceId },
        );
        requireCurrent();
        selection?.setConnecting(false);
        return switchTo(workspaceId);
      };
      return connectionState ? connectionState.connect(workspaceId, prepare) : prepare();
    },
  };
}

export const workspaceRuntime = createWorkspaceRuntime();
