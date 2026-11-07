import type { ServerAuthorizationRuntimePort } from "../../../yichen-desktop-ui/src/platform/server-authorization-runtime.js";
import type { ServerAuthorizationManagementRequest, ServerAuthorizationManagementResponse } from "../../../../.tmp/yichen-contracts/index.js";
import { native, type Selection } from "./native.js";
import { selectionKey } from "./session-mutations.js";

export interface AuthorizationNativePort {
  serverAuthorizationManage(selection: Selection, request: ServerAuthorizationManagementRequest): Promise<ServerAuthorizationManagementResponse>;
}

export interface ClientAuthorizationPort extends ServerAuthorizationRuntimePort {
  dispose(): void;
}

export function createAuthorizationPort(selected: Selection, broker: AuthorizationNativePort = native): ClientAuthorizationPort {
  const selection = Object.freeze({ ...selected });
  const listeners = new Set<(reason: "connection_paused" | "scope_changed") => void>();
  let active = true;
  return Object.freeze({
    contextKey: `client-authorization:${selectionKey(selection)}`,
    source: "remote" as const,
    workspaceId: selection.workspace_id,
    subscribeInvalidation(listener) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    async manage(request) {
      if (!active) throw "remote.request_context_changed";
      if (request.kind === "initialize" || request.kind === "migration_dry_run" || request.kind === "activate_migration") {
        throw "server.owner_required";
      }
      const result = await broker.serverAuthorizationManage(selection, structuredClone(request));
      if (!active) throw "remote.request_context_changed";
      if (result.kind === "snapshot" && (result.snapshot.workspace_id !== selection.workspace_id || result.snapshot.local_owner)) {
        throw "remote.response_binding_invalid";
      }
      return result;
    },
    dispose() {
      if (!active) return;
      active = false;
      for (const listener of listeners) listener("scope_changed");
      listeners.clear();
    },
  } satisfies ClientAuthorizationPort);
}
