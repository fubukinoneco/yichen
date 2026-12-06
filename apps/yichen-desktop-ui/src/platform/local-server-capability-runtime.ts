import type {
  WorkspacePageDeclaration,
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import type { WorkspaceCapabilityRuntimePort } from "./remote-capability-runtime.js";
import { createServerConversationRuntime } from "./server-conversation-runtime.js";
import { createServerPresenceCoordinator } from "./server-presence-coordinator.js";

const LOCAL_PAGE_COMMAND = "server.local_workspace_page";
const LOCAL_CAPABILITY_COMMAND = "server.local_capability.invoke";

export interface LocalServerCapabilityRuntimePort
  extends WorkspaceCapabilityRuntimePort {
  page(): Promise<WorkspacePageDeclaration | null>;
}

export type LocalServerCapabilityCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createLocalServerCapabilityRuntime(
  invokeCommand: LocalServerCapabilityCommandInvoker = invokeDesktopCommand,
): LocalServerCapabilityRuntimePort {
  let pageInFlight: Promise<WorkspacePageDeclaration | null> | null = null;
  return {
    page() {
      if (pageInFlight !== null) return pageInFlight;
      pageInFlight = invokeCommand<
        Record<string, never>,
        WorkspacePageDeclaration | null
      >("server_local_workspace_page", LOCAL_PAGE_COMMAND, {}).finally(() => {
        pageInFlight = null;
      });
      return pageInFlight;
    },

    invoke(request: WorkspaceRemoteCapabilityInvokeRequest) {
      return invokeCommand<
        WorkspaceRemoteCapabilityInvokeRequest,
        WorkspaceRemoteCapabilityInvokeResult
      >("server_local_capability_invoke", LOCAL_CAPABILITY_COMMAND, request);
    },
  };
}

export const localServerCapabilityRuntime =
  createLocalServerCapabilityRuntime();
export const localServerConversationRuntime = createServerConversationRuntime(
  localServerCapabilityRuntime,
);
export const localServerPresenceCoordinator = createServerPresenceCoordinator(
  localServerConversationRuntime,
);
