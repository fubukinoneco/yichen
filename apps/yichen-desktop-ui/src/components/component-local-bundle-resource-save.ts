import type { SystemResourceSaveResult, SystemSaveFileRequest } from "../../../../.tmp/yichen-contracts/index.js";
import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import {
  createBoundedRpcByteTransfers,
  sendBoundedRpcBytes,
  type BoundedRpcWriteInput,
} from "../tools/component-user-data/bounded-rpc-transfer.js";
import { localComponentBundleError } from "./component-local-bundle-contract.js";

const MAXIMUM_BYTES = 33_554_432;
type Metadata = Omit<SystemSaveFileRequest, "bytes">;
const methods = new Set(["resourceSaveBegin", "resourceSaveChunk", "resourceSaveCommit", "resourceSaveRelease"]);
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const invalid = () => localComponentBundleError("component.local_bundle.resource_save_request_invalid");
function exact(value: unknown, names: readonly string[]): asserts value is Record<string, unknown> {
  if (!record(value) || Object.keys(value).length !== names.length || names.some(name => !Object.hasOwn(value, name))) throw invalid();
}

/** Owns transport bytes only; the original standard saver remains the only sink. */
export function createLocalComponentResourceSaveBroker(ports: Readonly<{
  isCurrent: () => boolean;
  save: (request: SystemSaveFileRequest) => Promise<SystemResourceSaveResult>;
}>) {
  const bytes = createBoundedRpcByteTransfers({ isCurrent: ports.isCurrent });
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    dispatch: async (method: string, args: unknown): Promise<unknown> => {
      switch (method) {
        case "resourceSaveBegin": {
          exact(args, ["call_id", "size_bytes", "sha256", "file"]);
          exact(args.file, ["suggested_name", "format", "mime_type"]);
          const file = args.file;
          if (typeof file.suggested_name !== "string" || typeof file.format !== "string" || typeof file.mime_type !== "string") throw invalid();
          const captured: Metadata = Object.freeze({ suggested_name: file.suggested_name, format: file.format, mime_type: file.mime_type });
          return bytes.beginWrite(args as unknown as BoundedRpcWriteInput, MAXIMUM_BYTES, JSON.stringify(captured),
            body => ports.save({ ...captured, bytes: Array.from(body) }));
        }
        case "resourceSaveChunk":
          exact(args, ["stage_ref", "offset", "bytes"]);
          return bytes.appendWrite(args.stage_ref as string, args.offset as number, args.bytes as readonly number[]);
        case "resourceSaveCommit":
          exact(args, ["stage_ref"]);
          return bytes.commitWrite(args.stage_ref as string);
        case "resourceSaveRelease":
          exact(args, ["stage_ref"]);
          bytes.releaseWrite(args.stage_ref as string); return null;
        default: throw invalid();
      }
    },
    retire: bytes.retire,
  });
}

let bound: ReturnType<typeof createComponentAuthorRpc> | undefined;

/** Fixed framework bootstrap only; this is correlation, never a grant. */
export function bindLocalComponentResourceSave(rpc: ReturnType<typeof createComponentAuthorRpc>): void {
  if (bound !== undefined) throw localComponentBundleError("component.local_bundle.resource_save_already_bound");
  bound = rpc;
}

export function saveLocalComponentResource(request: SystemSaveFileRequest): Promise<SystemResourceSaveResult> {
  const rpc = bound;
  if (rpc === undefined) throw localComponentBundleError("component.local_bundle.resource_save_unavailable");
  if (!Array.isArray(request.bytes) || request.bytes.length > MAXIMUM_BYTES
    || !request.bytes.every(value => Number.isInteger(value) && value >= 0 && value <= 255)) throw invalid();
  const { bytes, ...file } = request;
  return sendBoundedRpcBytes<SystemResourceSaveResult>(Uint8Array.from(bytes), MAXIMUM_BYTES, {
    begin: input => rpc.call("resourceSaveBegin", { ...input, file }),
    append: (stageRef, offset, chunk) => rpc.call("resourceSaveChunk", { stage_ref: stageRef, offset, bytes: chunk }),
    commit: stageRef => rpc.call("resourceSaveCommit", { stage_ref: stageRef }),
    release: stageRef => rpc.call("resourceSaveRelease", { stage_ref: stageRef }),
  });
}
