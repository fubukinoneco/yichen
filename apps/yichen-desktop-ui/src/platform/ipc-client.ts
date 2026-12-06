import { invoke } from "@tauri-apps/api/core";

import type {
  CommandEnvelope,
  CommandResponseEnvelope,
  TraceContext,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../core/desktop-runtime-error.js";
export { DesktopRuntimeError } from "../core/desktop-runtime-error.js";

export const PROTOCOL_VERSION = { major: 0, minor: 1 } as const;

function randomHex(byteLength: number): string {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const bytes = globalThis.crypto.getRandomValues(new Uint8Array(byteLength));
    if (bytes.some((byte) => byte !== 0)) {
      return Array.from(bytes, (byte) =>
        byte.toString(16).padStart(2, "0"),
      ).join("");
    }
  }
  throw new Error("Secure random source returned an invalid identifier");
}

function createTrace(): TraceContext {
  return {
    trace_id: randomHex(16),
    span_id: randomHex(8),
  };
}

export function createCommand<T>(
  command: string,
  payload: T,
): CommandEnvelope<T> {
  return {
    protocol_version: PROTOCOL_VERSION,
    trace: createTrace(),
    command_id: `command-${randomHex(8)}`,
    command,
    payload,
  };
}

export function unwrapResponse<T>(
  response: CommandResponseEnvelope<T>,
  commandId: string,
): T {
  if (
    response.protocol_version.major !== PROTOCOL_VERSION.major ||
    response.protocol_version.minor !== PROTOCOL_VERSION.minor ||
    response.command_id !== commandId
  ) {
    throw new DesktopRuntimeError(
      "ipc.invalid_response_envelope",
      response.trace.trace_id,
    );
  }
  if (response.outcome.status === "failed") {
    throw new DesktopRuntimeError(
      response.outcome.error.code,
      response.outcome.error.trace_id,
      response.outcome.error,
    );
  }
  return response.outcome.data;
}

export async function invokeDesktopCommand<TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
): Promise<TResponse> {
  const request = createCommand(protocolCommand, payload);
  let response: CommandResponseEnvelope<TResponse>;
  try {
    response = await invoke<CommandResponseEnvelope<TResponse>>(tauriCommand, {
      request,
    });
  } catch (cause) {
    throw normalizeInvokeError(cause, request.trace.trace_id);
  }
  return unwrapResponse(response, request.command_id);
}

export function normalizeInvokeError(cause: unknown, traceId: string): unknown {
  if (cause instanceof DesktopRuntimeError) return cause;
  if (typeof cause === "string" && cause.trim() !== "") {
    return new DesktopRuntimeError(cause, traceId);
  }
  return cause;
}
