import type { ComponentNativeToolPort } from "./component-tool-native-provider.js";
import type { ComponentUserDataEntry } from "../../../yichen-desktop-ui/src/platform/component-user-data-runtime.js";

const FILE_BYTES = 240 * 1024;
const BRIDGE_BYTES = 32 * 1024;
const LIST_BYTES = 14 + 4096 * (128 * 6 + 80);

type Call = Readonly<{ call_id: string }>;
type Path = Readonly<{ relative_path: string }>;
type StageStart = Readonly<{ stage_ref: string; next_offset: number }>;
type SealedStage = Readonly<{
  stage_ref: string; size_bytes: number; sha256: string; prepared_fingerprint: string;
}>;
export type UserDataResultReference = Readonly<{
  result_ref: string; kind: "file_bytes" | "list_json"; size_bytes: number;
  sha256: string; prepared_fingerprint: string;
}>;
type ResultChunk = Readonly<{
  result_ref: string; offset: number; next_offset: number; size_bytes: number;
  sha256: string; prepared_fingerprint: string; bytes: ReadonlyArray<number>;
}>;

// call_id is local author-port correlation, never a wire key or authority.
// Native owns the original ToolIntent, authenticated route, transfer key and
// source. None of those fields are supplied by this bridge.
export type ComponentUserDataBulkBridge = Readonly<{
  beginReplace(request: Call & Path & Readonly<{ size_bytes: number }>): Promise<StageStart>;
  appendReplace(request: Call & Readonly<{ stage_ref: string; offset: number; bytes: ReadonlyArray<number> }>): Promise<Readonly<{ next_offset: number }>>;
  sealReplace(request: Call & Readonly<{ stage_ref: string }>): Promise<SealedStage>;
  replaceSealed(request: Call & Readonly<{ stage_ref: string; prepared_fingerprint: string }>): Promise<Readonly<{ applied: true }>>;
  read(request: Call & Path): Promise<UserDataResultReference | null>;
  list(request: Call & Path): Promise<UserDataResultReference>;
  readResult(request: Call & Readonly<{ result_ref: string; offset: number; max_bytes: number }>): Promise<ResultChunk>;
  releaseResult(request: Call & Readonly<{ result_ref: string }>): Promise<void>;
}>;

type PendingReplace = {
  call_id: string; relative_path: string; bytes: Uint8Array;
  stage_ref?: string; offset: number; sealed?: SealedStage; inflight: boolean;
};
type PendingResult = {
  call_id: string; relative_path: string; kind: UserDataResultReference["kind"];
  reference?: UserDataResultReference; bytes?: Uint8Array; offset: number; inspectedEmpty: boolean; inflight: boolean;
};

function failure(code: string): Error { return Object.assign(new Error(code), { code }); }
function hex(value: unknown): value is string { return typeof value === "string" && /^[a-f0-9]{64}$/.test(value); }
function byte(value: unknown): value is number { return Number.isInteger(value) && (value as number) >= 0 && (value as number) <= 255; }
function sameBytes(a: Uint8Array, b: ReadonlyArray<number> | Uint8Array): boolean {
  return a.length === b.length && a.every((value, index) => value === b[index]);
}
function exactKeys(value: unknown, keys: ReadonlyArray<string>): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
}
function reference(value: UserDataResultReference, kind: UserDataResultReference["kind"]): void {
  const maximum = kind === "file_bytes" ? FILE_BYTES : LIST_BYTES;
  if (!exactKeys(value, ["result_ref", "kind", "size_bytes", "sha256", "prepared_fingerprint"])
    || !hex(value.result_ref) || value.kind !== kind || !hex(value.sha256) || !hex(value.prepared_fingerprint)
    || !Number.isSafeInteger(value.size_bytes) || value.size_bytes < 0 || value.size_bytes > maximum)
    throw failure("remote.capability_response_invalid");
}
function listing(bytes: Uint8Array): Readonly<{ entries: ReadonlyArray<ComponentUserDataEntry> }> {
  let value: unknown;
  try { value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes)); }
  catch { throw failure("remote.capability_response_invalid"); }
  if (!exactKeys(value, ["entries"]) || !Array.isArray(value.entries) || value.entries.length > 4096)
    throw failure("remote.capability_response_invalid");
  const entries = value.entries.map((entry: unknown): ComponentUserDataEntry => {
    if (!exactKeys(entry, ["name", "kind", "size_bytes"]) || typeof entry.name !== "string"
      || [...entry.name].length < 1 || [...entry.name].length > 128
      || (entry.kind !== "file" && entry.kind !== "directory")
      || (entry.size_bytes !== null && (!Number.isSafeInteger(entry.size_bytes)
        || (entry.size_bytes as number) < 0 || (entry.size_bytes as number) > FILE_BYTES)))
      throw failure("remote.capability_response_invalid");
    return Object.freeze({ name: entry.name, kind: entry.kind, size_bytes: entry.size_bytes as number | null });
  });
  return Object.freeze({ entries: Object.freeze(entries) });
}

export function createComponentUserDataBulkPort(
  bridge: ComponentUserDataBulkBridge,
  isCurrent: () => boolean,
  nextCallId: () => string = () => crypto.randomUUID(),
): Pick<ComponentNativeToolPort, "userDataList" | "userDataRead" | "userDataAtomicReplace"> {
  let pendingReplace: PendingReplace | undefined;
  let pendingResult: PendingResult | undefined;
  const current = () => { if (!isCurrent()) throw failure("component.tool_port_retired"); };
  const newCallId = () => {
    const id = nextCallId();
    if (!/^[A-Za-z0-9_-]{1,96}$/.test(id)) throw failure("component.port_request_invalid");
    return id;
  };

  const receive = async (path: Path, kind: PendingResult["kind"]): Promise<Uint8Array | null> => {
    current();
    if (pendingResult !== undefined && (pendingResult.relative_path !== path.relative_path || pendingResult.kind !== kind))
      throw failure("remote.idempotency_conflict");
    const operation = pendingResult ??= { call_id: newCallId(), relative_path: path.relative_path,
      kind, offset: 0, inspectedEmpty: false, inflight: false };
    if (operation.inflight) throw failure("component.port_request_pending");
    operation.inflight = true;
    try {
      if (operation.reference === undefined) {
        const request = { call_id: operation.call_id, relative_path: operation.relative_path };
        const response = kind === "file_bytes" ? await bridge.read(request) : await bridge.list(request);
        current();
        if (response === null) {
          if (kind !== "file_bytes") throw failure("remote.capability_response_invalid");
          pendingResult = undefined;
          return null;
        }
        reference(response, kind);
        operation.reference = Object.freeze({ ...response });
        operation.bytes = new Uint8Array(response.size_bytes);
      }
      const expected = operation.reference;
      const bytes = operation.bytes!;
      while (operation.offset < bytes.length || (bytes.length === 0 && !operation.inspectedEmpty)) {
        current();
        const offset = operation.offset;
        const result = await bridge.readResult({ call_id: operation.call_id, result_ref: expected.result_ref,
          offset, max_bytes: BRIDGE_BYTES });
        current();
        const length = Math.min(BRIDGE_BYTES, bytes.length - offset);
        if (!exactKeys(result, ["result_ref", "offset", "next_offset", "size_bytes", "sha256", "prepared_fingerprint", "bytes"])
          || result.result_ref !== expected.result_ref || result.offset !== offset
          || result.next_offset !== offset + length || result.size_bytes !== expected.size_bytes
          || result.sha256 !== expected.sha256 || result.prepared_fingerprint !== expected.prepared_fingerprint
          || !Array.isArray(result.bytes) || result.bytes.length !== length || !result.bytes.every(byte))
          throw failure("remote.capability_response_binding_invalid");
        bytes.set(result.bytes, offset);
        operation.offset = result.next_offset;
        if (bytes.length === 0) operation.inspectedEmpty = true;
      }
      current();
      await bridge.releaseResult({ call_id: operation.call_id, result_ref: expected.result_ref });
      current();
      pendingResult = undefined;
      return bytes;
    } finally { operation.inflight = false; }
  };

  return Object.freeze({
    async userDataList(request: Path) {
      const bytes = await receive(request, "list_json");
      if (bytes === null) throw failure("remote.capability_response_invalid");
      return listing(bytes);
    },
    async userDataRead(request: Path) {
      const bytes = await receive(request, "file_bytes");
      return Object.freeze({ bytes });
    },
    async userDataAtomicReplace(request: Path & Readonly<{ bytes: ReadonlyArray<number> | Uint8Array }>) {
      current();
      if ((!Array.isArray(request.bytes) && !(request.bytes instanceof Uint8Array))
        || request.bytes.length > FILE_BYTES || !request.bytes.every(byte))
        throw failure("component.port_request_invalid");
      if (pendingReplace !== undefined && (pendingReplace.relative_path !== request.relative_path
        || !sameBytes(pendingReplace.bytes, request.bytes))) throw failure("remote.idempotency_conflict");
      // One private input copy. Native owns the sealed body and original wire
      // intent; retries below never hash or stage the complete body again.
      const operation = pendingReplace ??= { call_id: newCallId(), relative_path: request.relative_path,
        bytes: Uint8Array.from(request.bytes), offset: 0, inflight: false };
      if (operation.inflight) throw failure("component.port_request_pending");
      operation.inflight = true;
      try {
        if (operation.stage_ref === undefined) {
          const result = await bridge.beginReplace({ call_id: operation.call_id,
            relative_path: operation.relative_path, size_bytes: operation.bytes.length });
          current();
          if (!exactKeys(result, ["stage_ref", "next_offset"]) || !hex(result.stage_ref) || result.next_offset !== 0)
            throw failure("remote.capability_response_invalid");
          operation.stage_ref = result.stage_ref;
        }
        while (operation.offset < operation.bytes.length) {
          current();
          const end = Math.min(operation.offset + BRIDGE_BYTES, operation.bytes.length);
          const result = await bridge.appendReplace({ call_id: operation.call_id, stage_ref: operation.stage_ref,
            offset: operation.offset, bytes: Array.from(operation.bytes.subarray(operation.offset, end)) });
          current();
          if (!exactKeys(result, ["next_offset"]) || result.next_offset !== end)
            throw failure("remote.capability_response_binding_invalid");
          operation.offset = end;
        }
        if (operation.sealed === undefined) {
          const result = await bridge.sealReplace({ call_id: operation.call_id, stage_ref: operation.stage_ref });
          current();
          if (!exactKeys(result, ["stage_ref", "size_bytes", "sha256", "prepared_fingerprint"])
            || result.stage_ref !== operation.stage_ref || result.size_bytes !== operation.bytes.length
            || !hex(result.sha256) || !hex(result.prepared_fingerprint)) throw failure("remote.capability_response_binding_invalid");
          operation.sealed = Object.freeze({ ...result });
        }
        current();
        const result = await bridge.replaceSealed({ call_id: operation.call_id, stage_ref: operation.stage_ref,
          prepared_fingerprint: operation.sealed.prepared_fingerprint });
        if (!isCurrent()) throw failure("remote.mutation_effect_uncertain");
        if (!exactKeys(result, ["applied"]) || result.applied !== true) throw failure("remote.mutation_effect_uncertain");
        pendingReplace = undefined;
        return Object.freeze({ applied: true as const });
      } finally {
        // Unknown outcomes retain this exact local call/ref. The native
        // original ToolIntent supplies the same wire key/status on recovery.
        operation.inflight = false;
      }
    },
  });
}
