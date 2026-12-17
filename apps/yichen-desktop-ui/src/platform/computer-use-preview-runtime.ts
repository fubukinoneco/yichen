import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createCommand, invokeDesktopCommand, normalizeInvokeError } from "./ipc-client.js";

export type ComputerUsePreviewScope =
  | Readonly<{ host: "beichen"; workspace_id: string; session_id: string }>
  | Readonly<{ host: "workbench"; project_id: string; conversation_id: string; owner_epoch: number; design?: true }>;

export type ComputerUsePreviewReceipt = Readonly<{
  preview_ref: string;
  captured_at_unix_ms: number;
  expires_at_unix_ms: number;
  available: boolean;
}> & (
  | Readonly<{ host: "beichen"; request_id: string }>
  | Readonly<{ host: "workbench"; turn_id: string; turn_epoch: string; attempt_id: string }>
);

const changedEvent = "computer-use-preview:changed";
const id = /^[a-f0-9]{32}$/u;
const identifier = /^[a-zA-Z0-9._:-]{1,256}$/u;
const maxReceipts = 128;
const maxPngBytes = 12 * 1024 * 1024;
const unavailable = "computer_use.preview_unavailable";

function checkedReceipt(value: unknown, host: ComputerUsePreviewScope["host"]): ComputerUsePreviewReceipt {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new Error(unavailable);
  const row = value as Record<string, unknown>;
  const { preview_ref, captured_at_unix_ms, expires_at_unix_ms, available } = row;
  if (row.host !== host || typeof preview_ref !== "string" || !id.test(preview_ref) || typeof available !== "boolean"
    || typeof captured_at_unix_ms !== "number" || !Number.isSafeInteger(captured_at_unix_ms) || captured_at_unix_ms <= 0
    || typeof expires_at_unix_ms !== "number" || !Number.isSafeInteger(expires_at_unix_ms) || expires_at_unix_ms <= captured_at_unix_ms) {
    throw new Error(unavailable);
  }
  const receipt = { preview_ref, captured_at_unix_ms, expires_at_unix_ms, available };
  if (host === "beichen") {
    const { request_id } = row;
    if (typeof request_id !== "string" || !identifier.test(request_id)) throw new Error(unavailable);
    return { ...receipt, host, request_id };
  }
  const { turn_id, turn_epoch, attempt_id } = row;
  if (typeof turn_id !== "string" || !id.test(turn_id) || typeof turn_epoch !== "string" || !id.test(turn_epoch)
    || typeof attempt_id !== "string" || !id.test(attempt_id)) throw new Error(unavailable);
  return { ...receipt, host, turn_id, turn_epoch, attempt_id };
}

// Design changes the permission lookup, not the host's original frame identity.
function previewTarget(scope: ComputerUsePreviewScope) {
  if (scope.host !== "workbench" || !scope.design) return { scope };
  const { design, ...target } = scope;
  return { scope: target, design };
}

export async function listComputerUsePreviews(scope: ComputerUsePreviewScope): Promise<readonly ComputerUsePreviewReceipt[]> {
  if (!isTauri()) return [];
  const rows = await invokeDesktopCommand<{ scope: ComputerUsePreviewScope }, unknown>(
    "computer_use_preview_list", "computer_use.preview.list", previewTarget(scope),
  );
  if (!Array.isArray(rows) || rows.length > maxReceipts) throw new Error(unavailable);
  return rows.map((row: unknown) => checkedReceipt(row, scope.host));
}

export async function readComputerUsePreview(scope: ComputerUsePreviewScope, receipt: ComputerUsePreviewReceipt): Promise<ArrayBuffer> {
  if (!isTauri() || receipt.host !== scope.host || !receipt.available || receipt.expires_at_unix_ms <= Date.now()) {
    throw new Error(unavailable);
  }
  const request = createCommand("computer_use.preview.read", { ...previewTarget(scope), preview_ref: receipt.preview_ref });
  let bytes: ArrayBuffer;
  try {
    bytes = await invoke<ArrayBuffer>("computer_use_preview_read", { request });
  } catch (cause) {
    throw normalizeInvokeError(cause, request.trace.trace_id);
  }
  if (receipt.expires_at_unix_ms <= Date.now() || !(bytes instanceof ArrayBuffer) || bytes.byteLength < 33 || bytes.byteLength > maxPngBytes) {
    throw new Error(unavailable);
  }
  const header = new Uint8Array(bytes, 0, 16);
  if (![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52]
    .every((byte, index) => header[index] === byte)) throw new Error(unavailable);
  return bytes;
}

function subscribe(event: string, receive: (payload: unknown) => void, ready?: () => void): () => void {
  if (!isTauri()) return () => undefined;
  let stopped = false;
  let unlisten: (() => void) | undefined;
  void listen(event, (message) => { if (!stopped) receive(message?.payload); }).then((stop) => {
    if (stopped) stop();
    else { unlisten = stop; ready?.(); }
  }).catch(() => undefined);
  return () => { stopped = true; unlisten?.(); };
}

export function subscribeComputerUsePreviews(onChange: () => void): () => void {
  return subscribe(changedEvent, onChange, onChange);
}

export function subscribeReadOnlyFailure(
  scope: Extract<ComputerUsePreviewScope, { host: "beichen" }>,
  receive: (requestId: string, expired: boolean) => void,
): () => void {
  return subscribe("computer-use:read-only-not-granted", (value) => {
    if (value === null || typeof value !== "object") return;
    const row = value as Record<string, unknown>;
    if (row.workspace_id !== scope.workspace_id || row.session_id !== scope.session_id ||
      typeof row.request_id !== "string" || !identifier.test(row.request_id) || typeof row.expired !== "boolean") return;
    receive(row.request_id, row.expired);
  });
}
