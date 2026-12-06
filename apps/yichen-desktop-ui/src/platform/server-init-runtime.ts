import type {
  ServerInitializationReadiness,
  ServerInitializationReadinessRequest,
  ServerInitializationStartRequest,
  ServerInitializationStartResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

const SERVER_INITIALIZATION_READINESS_COMMAND =
  "server.initialization_readiness";
const SERVER_INITIALIZATION_START_COMMAND = "server.initialization_start";

export interface ServerInitializationRuntimePort {
  readiness(): Promise<ServerInitializationReadiness>;
  start(
    displayName: string,
    candidateAddresses: ReadonlyArray<string>,
    licenseExpiresAtUnixMs: number | null,
    requestedAtUnixMs?: number,
  ): Promise<ServerInitializationStartResult>;
}

export type ServerInitializationCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createServerInitializationRuntime(
  invokeCommand: ServerInitializationCommandInvoker = invokeDesktopCommand,
): ServerInitializationRuntimePort {
  let readinessInFlight: Promise<ServerInitializationReadiness> | null = null;
  return {
    readiness() {
      if (readinessInFlight !== null) return readinessInFlight;
      const request = invokeCommand<
        ServerInitializationReadinessRequest,
        ServerInitializationReadiness
      >(
        "server_initialization_readiness",
        SERVER_INITIALIZATION_READINESS_COMMAND,
        {},
      );
      const tracked = request.finally(() => {
        if (readinessInFlight === tracked) readinessInFlight = null;
      });
      readinessInFlight = tracked;
      return tracked;
    },

    start(
      displayName,
      candidateAddresses,
      licenseExpiresAtUnixMs,
      requestedAtUnixMs = Date.now(),
    ) {
      return invokeCommand<
        ServerInitializationStartRequest,
        ServerInitializationStartResult
      >("server_initialization_start", SERVER_INITIALIZATION_START_COMMAND, {
        display_name: displayName,
        candidate_addresses: [...candidateAddresses],
        requested_at_unix_ms: requestedAtUnixMs,
        license_expires_at_unix_ms: licenseExpiresAtUnixMs,
      });
    },
  };
}

export const serverInitializationRuntime = createServerInitializationRuntime();
