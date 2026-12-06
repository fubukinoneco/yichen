import { boundedRpcBytesSha256, createBoundedRpcByteTransfers, type BoundedRpcBytes } from "../tools/component-user-data/bounded-rpc-transfer.js";
import type { createLocalComponentBundleBroker } from "./component-local-bundle-broker.js";

const FILE_BYTES = 240 * 1024;
const LIST_BYTES = 14 + 4096 * (128 * 6 + 80);
const methods = new Set(["userDataReplaceBegin", "userDataReplaceChunk", "userDataReplaceSeal", "userDataReplaceSealed",
  "userDataBulkRead", "userDataBulkList", "userDataResultRead", "userDataResultRelease", "userDataDelete"]);
const fail = (code: string) => Object.assign(new Error(`component.local_bundle.${code}`), { code: `component.local_bundle.${code}` });
const natural = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== keys.length
    || keys.some(key => !Object.hasOwn(value, key))) throw fail("bulk_request_invalid");
}
type Stage = { call: string; path: string; ref: string; body: Uint8Array; size: number; offset: number;
  sealed?: Promise<{ stage_ref: string; size_bytes: number; sha256: string; prepared_fingerprint: string }>;
  physical?: string; commit?: Promise<unknown> };
type Result = { call: string; path: string; kind: "file_bytes" | "list_json"; physical: BoundedRpcBytes; fingerprint: string };

/** Transport staging only. The original broker is the sole physical writer. */
export function createLocalComponentBundleBulkHost(ports: Readonly<{
  data: ReturnType<typeof createLocalComponentBundleBroker>["userData"]; isCurrent: () => boolean;
}>) {
  let retired = false;
  const current = () => { if (retired || !ports.isCurrent()) throw fail("port_retired"); };
  const transfers = createBoundedRpcByteTransfers({ isCurrent: () => !retired && ports.isCurrent(), maximumRetainedBytes: 16 * 1024 * 1024,
    nextRef: () => Array.from(crypto.getRandomValues(new Uint8Array(32)), value => value.toString(16).padStart(2, "0")).join("") });
  const stages = new Map<string, Stage>();
  const results = new Map<string, Result>();
  const reads = new Map<string, { path: string; kind: Result["kind"]; promise: Promise<unknown> }>();
  const ref = () => Array.from(crypto.getRandomValues(new Uint8Array(32)), value => value.toString(16).padStart(2, "0")).join("");
  const call = (args: Record<string, unknown>) => {
    if (typeof args.call_id !== "string" || !/^[A-Za-z0-9_-]{1,96}$/.test(args.call_id)) throw fail("bulk_request_invalid");
    return args.call_id;
  };
  const stage = (args: Record<string, unknown>) => {
    const value = stages.get(args.stage_ref as string);
    if (!value || value.call !== call(args)) throw fail("bulk_reference_invalid");
    return value;
  };
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    dispatch: async (method: string, input: unknown): Promise<unknown> => {
      current();
      switch (method) {
        case "userDataReplaceBegin": {
          exact(input, ["call_id", "relative_path", "size_bytes"]); const id = call(input);
          if (typeof input.relative_path !== "string" || input.relative_path.length > 1024 || !natural(input.size_bytes) || input.size_bytes > FILE_BYTES)
            throw fail("bulk_request_invalid");
          const prior = [...stages.values()].find(item => item.call === id);
          if (prior) {
            if (prior.path !== input.relative_path || prior.size !== input.size_bytes) throw fail("bulk_conflict");
            return { stage_ref: prior.ref, next_offset: 0 };
          }
          // Completed receipts remain bounded and are not silently evicted/replayed.
          if (stages.size >= 64 || [...stages.values()].filter(item => !item.commit).length >= 4) throw fail("bulk_busy");
          const value: Stage = { call: id, path: input.relative_path, ref: ref(), size: input.size_bytes,
            body: new Uint8Array(input.size_bytes), offset: 0 };
          stages.set(value.ref, value); return { stage_ref: value.ref, next_offset: 0 };
        }
        case "userDataReplaceChunk": {
          exact(input, ["call_id", "stage_ref", "offset", "bytes"]); const value = stage(input);
          if (value.sealed || !natural(input.offset) || !Array.isArray(input.bytes) || input.bytes.length > 32768
            || !input.bytes.every(byte => Number.isInteger(byte) && byte >= 0 && byte <= 255)
            || input.offset + input.bytes.length > value.size) throw fail("bulk_request_invalid");
          if (input.offset === value.offset) { value.body.set(input.bytes, input.offset); value.offset += input.bytes.length; }
          else if (input.offset + input.bytes.length > value.offset || !input.bytes.every((byte, index) => value.body[(input.offset as number) + index] === byte))
            throw fail("bulk_conflict");
          return { next_offset: input.offset + input.bytes.length };
        }
        case "userDataReplaceSeal": {
          exact(input, ["call_id", "stage_ref"]); const value = stage(input);
          if (value.offset !== value.size) throw fail("bulk_request_invalid");
          return value.sealed ??= (async () => {
            const sha = await boundedRpcBytesSha256(value.body); current();
            const physical = transfers.beginWrite({ call_id: value.call, size_bytes: value.size, sha256: sha }, FILE_BYTES, value.path,
              async bytes => { await ports.data.atomicReplace(value.path, Array.from(bytes)); return { applied: true }; });
            value.physical = physical.stage_ref;
            for (let offset = 0; offset < value.size; offset += 32768) transfers.appendWrite(physical.stage_ref, offset, Array.from(value.body.subarray(offset, offset + 32768)));
            value.body = new Uint8Array(0);
            return { stage_ref: value.ref, size_bytes: value.size, sha256: sha, prepared_fingerprint: ref() };
          })();
        }
        case "userDataReplaceSealed": {
          exact(input, ["call_id", "stage_ref", "prepared_fingerprint"]); const value = stage(input);
          const sealed = await value.sealed;
          if (!sealed || sealed.prepared_fingerprint !== input.prepared_fingerprint || !value.physical) throw fail("bulk_reference_invalid");
          current(); return value.commit ??= transfers.commitWrite(value.physical);
        }
        case "userDataBulkRead": case "userDataBulkList": {
          exact(input, ["call_id", "relative_path"]); const id = call(input);
          if (typeof input.relative_path !== "string" || input.relative_path.length > 1024) throw fail("bulk_request_invalid");
          const path = input.relative_path, kind = method === "userDataBulkRead" ? "file_bytes" : "list_json";
          const prior = reads.get(id);
          if (prior) { if (prior.path !== path || prior.kind !== kind) throw fail("bulk_conflict"); return prior.promise; }
          if (reads.size >= 4) throw fail("bulk_busy");
          const promise = (async () => {
            const data = kind === "file_bytes" ? await ports.data.read(path) : new TextEncoder().encode(JSON.stringify({ entries: await ports.data.list(path) }));
            current(); if (data === null) return null;
            const physical = await transfers.publishRead(data, kind === "file_bytes" ? FILE_BYTES : LIST_BYTES); current();
            const fingerprint = ref(); results.set(physical.result_ref, { call: id, path, kind, physical, fingerprint });
            return { ...physical, kind, prepared_fingerprint: fingerprint };
          })();
          reads.set(id, { path, kind, promise });
          void promise.then(result => { if (result === null) reads.delete(id); }, () => { reads.delete(id); });
          return promise;
        }
        case "userDataResultRead": case "userDataResultRelease": {
          exact(input, method === "userDataResultRead" ? ["call_id", "result_ref", "offset", "max_bytes"] : ["call_id", "result_ref"]);
          const id = call(input);
          const value = results.get(input.result_ref as string);
          // A lost release acknowledgement must not recreate a download.
          if (!value && method === "userDataResultRelease" && typeof input.result_ref === "string" && /^[0-9a-f]{64}$/.test(input.result_ref)) return null;
          if (!value || value.call !== id) throw fail("bulk_reference_invalid");
          if (method === "userDataResultRelease") {
            transfers.releaseRead(value.physical.result_ref); results.delete(value.physical.result_ref); reads.delete(value.call); return null;
          }
          if (!natural(input.max_bytes) || input.max_bytes < 1 || input.max_bytes > 32768) throw fail("bulk_request_invalid");
          const chunk = transfers.read(value.physical.result_ref, input.offset as number);
          const bytes = chunk.bytes.slice(0, input.max_bytes);
          return { ...chunk, bytes, next_offset: chunk.offset + bytes.length, size_bytes: value.physical.size_bytes,
            sha256: value.physical.sha256, prepared_fingerprint: value.fingerprint };
        }
        case "userDataDelete": exact(input, ["relative_path"]);
          if (typeof input.relative_path !== "string") throw fail("bulk_request_invalid");
          await ports.data.delete(input.relative_path); return { applied: true };
        default: throw fail("bulk_method_unsupported");
      }
    },
    retire: async () => { retired = true; await transfers.retire(); stages.clear(); results.clear(); reads.clear(); },
  });
}
