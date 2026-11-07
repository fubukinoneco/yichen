import type {
  InterconnectNetworkSettings,
  InterconnectNetworkSettingsRequest,
  InterconnectNetworkSettingsUpdateRequest,
} from "../../../../.tmp/yichen-contracts/index.js";

import { invokeDesktopCommand } from "./ipc-client.js";

const STATUS_COMMAND = "interconnect.network_settings.status";
const UPDATE_COMMAND = "interconnect.network_settings.update";
const UPDATE_DEADLINE_MS = 60_000;

export type InterconnectNetworkSettingsSnapshot =
  Readonly<InterconnectNetworkSettings>;

export interface InterconnectNetworkRuntimePort {
  status(): Promise<InterconnectNetworkSettingsSnapshot>;
  update(
    request: Readonly<InterconnectNetworkSettingsUpdateRequest>,
  ): Promise<InterconnectNetworkSettingsSnapshot>;
}

export type InterconnectNetworkCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createInterconnectNetworkRuntime(
  invokeCommand: InterconnectNetworkCommandInvoker = invokeDesktopCommand,
): InterconnectNetworkRuntimePort {
  let statusInFlight: Promise<InterconnectNetworkSettingsSnapshot> | null =
    null;
  return {
    status() {
      if (statusInFlight !== null) return statusInFlight;
      const request = invokeCommand<
        InterconnectNetworkSettingsRequest,
        InterconnectNetworkSettingsSnapshot
      >("interconnect_network_settings_status", STATUS_COMMAND, {});
      const tracked = request.finally(() => {
        if (statusInFlight === tracked) statusInFlight = null;
      });
      statusInFlight = tracked;
      return tracked;
    },

    update(request) {
      return withDeadline(
        invokeCommand<
          InterconnectNetworkSettingsUpdateRequest,
          InterconnectNetworkSettingsSnapshot
        >("interconnect_network_settings_update", UPDATE_COMMAND, request),
        UPDATE_DEADLINE_MS,
      );
    },
  };
}

export const interconnectNetworkRuntime = createInterconnectNetworkRuntime();

function withDeadline<T>(operation: Promise<T>, timeoutMs: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = globalThis.setTimeout(() => {
      reject(new Error("interconnect.network.update_timeout"));
    }, timeoutMs);
    void operation.then(
      (value) => {
        globalThis.clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        globalThis.clearTimeout(timer);
        reject(error instanceof Error ? error : new Error(String(error)));
      },
    );
  });
}
