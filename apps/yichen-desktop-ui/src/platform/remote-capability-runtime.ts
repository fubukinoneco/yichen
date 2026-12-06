import type {
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";

import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
export { RemoteMutationKeyLease } from "./remote-mutation-key-lease.js";

const CONNECTION_FAILURE_CODES = new Set([
  "remote.no_candidate_addresses",
  "remote.candidate_address_invalid",
  "remote.name_resolution_failed",
  "remote.connection_timed_out",
  "remote.connection_refused",
  "remote.port_closed_or_unreachable",
  "remote.connection_failed",
  "remote.tls_rejected",
  "remote.tls_configuration_failed",
  "remote.tls_handshake_failed",
  "remote.tls_handshake_timed_out",
  "remote.protocol_mismatch",
  "remote.request_send_failed",
  "remote.response_receive_failed",
  "remote.session_expired",
  "remote.authentication_rejected",
  "remote.authentication_binding_invalid",
  "remote.peer_identity_rejected",
  "remote.member_card_invalid",
  "remote.member_card_binding_invalid",
  "server.membership_required",
  "server.account.credentials_rejected",
  "server.account_login_required",
  "server.account.pending_review",
]);

export function remoteConnectionFailed(error: unknown): boolean {
  return (
    error instanceof DesktopRuntimeError &&
    CONNECTION_FAILURE_CODES.has(error.code)
  );
}

// Scoped to the authenticated runtime, not persisted directory availability.
export class RemoteWorkspaceConnectionState {
  readonly #failures = new Map<string, unknown>();
  readonly #generations = new Map<string, number>();
  readonly #listeners = new Map<string, Set<() => void>>();

  isPaused(workspaceId: string): boolean {
    return this.#failures.has(workspaceId);
  }

  subscribe(workspaceId: string, listener: () => void): () => void {
    const listeners = this.#listeners.get(workspaceId) ?? new Set();
    listeners.add(listener);
    this.#listeners.set(workspaceId, listeners);
    return () => {
      listeners.delete(listener);
      if (listeners.size === 0) this.#listeners.delete(workspaceId);
    };
  }

  polling(workspaceId: string) {
    return {
      enabled: () => !this.isPaused(workspaceId),
      subscribe: (listener: () => void) =>
        this.subscribe(workspaceId, listener),
    };
  }

  resume(workspaceId: string): void {
    this.#generations.set(
      workspaceId,
      (this.#generations.get(workspaceId) ?? 0) + 1,
    );
    this.#failures.delete(workspaceId);
    this.#notify(workspaceId);
  }

  async run<T>(workspaceId: string, operation: () => Promise<T>): Promise<T> {
    if (this.#failures.has(workspaceId)) throw this.#failures.get(workspaceId);
    return this.#execute(workspaceId, operation, false);
  }

  connect<T>(workspaceId: string, operation: () => Promise<T>): Promise<T> {
    return this.#execute(workspaceId, operation, true);
  }

  async #execute<T>(
    workspaceId: string,
    operation: () => Promise<T>,
    connecting: boolean,
  ): Promise<T> {
    const generation =
      (this.#generations.get(workspaceId) ?? 0) + (connecting ? 1 : 0);
    if (connecting) this.#generations.set(workspaceId, generation);
    try {
      const result = await operation();
      if (generation !== (this.#generations.get(workspaceId) ?? 0)) {
        throw new DesktopRuntimeError(
          "remote.request_context_changed",
          "remote-workspace",
        );
      }
      if (connecting) this.resume(workspaceId);
      return result;
    } catch (error) {
      if (
        remoteConnectionFailed(error) &&
        generation === (this.#generations.get(workspaceId) ?? 0)
      ) {
        this.#failures.set(workspaceId, error);
        this.#notify(workspaceId);
      }
      throw error;
    }
  }

  #notify(workspaceId: string): void {
    for (const listener of this.#listeners.get(workspaceId) ?? []) listener();
  }
}

export const SERVER_FORUM_CONTENT_ID = "server.forum";
export const FORUM_BOARDS_LIST_ACTION = "forum.boards_list";
export const FORUM_TAGS_LIST_ACTION = "forum.tags_list";
export const FORUM_THREADS_LIST_ACTION = "forum.threads_list";
export const FORUM_THREAD_GET_ACTION = "forum.thread_get";
export const FORUM_LATEST_POSTS_ACTION = "forum.latest_posts";
export const FORUM_THREAD_CREATE_ACTION = "forum.thread_create";
export const FORUM_REPLY_CREATE_ACTION = "forum.reply_create";

export interface WorkspaceCapabilityRuntimePort {
  readonly connectionState?: RemoteWorkspaceConnectionState;
  invoke(
    request: WorkspaceRemoteCapabilityInvokeRequest,
  ): Promise<WorkspaceRemoteCapabilityInvokeResult>;
}

export type RemoteCapabilityCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createRemoteCapabilityRuntime(
  invokeCommand: RemoteCapabilityCommandInvoker = invokeDesktopCommand,
  connectionState = new RemoteWorkspaceConnectionState(),
): WorkspaceCapabilityRuntimePort {
  return Object.freeze({
    connectionState,
    invoke(
      request: WorkspaceRemoteCapabilityInvokeRequest,
    ): Promise<WorkspaceRemoteCapabilityInvokeResult> {
      return connectionState.run(request.workspace_id, () =>
        invokeCommand<
          WorkspaceRemoteCapabilityInvokeRequest,
          WorkspaceRemoteCapabilityInvokeResult
        >(
          "workspace_remote_capability_invoke",
          "workspace.remote_capability.invoke",
          request,
        ),
      );
    },
  });
}

export const remoteCapabilityRuntime = createRemoteCapabilityRuntime();
