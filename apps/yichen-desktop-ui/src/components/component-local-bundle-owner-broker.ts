import type { PrivateToolOwner } from "../platform/private-tool-owner-runtime.js";
import { privateToolResourcePath } from "../platform/private-tool-resource-path.js";
import type { UserDataDocumentOperationPort } from "../tools/component-user-data/document-store.js";
import { createBoundedRpcByteTransfers, type BoundedRpcWriteInput } from "../tools/component-user-data/bounded-rpc-transfer.js";
import { localComponentBundleError } from "./component-local-bundle-contract.js";
import type { LocalComponentCapturedOwnerResource } from "./component-local-bundle-owner.js";

type Captured = Readonly<{ owner: PrivateToolOwner; resources: readonly LocalComponentCapturedOwnerResource[] }>;
type Operation = "read" | "list" | "atomic_replace" | "delete";
const MAXIMUM_FILE_BYTES = 240 * 1024;
const MAXIMUM_LIST_BYTES = 4 * 1024 * 1024;
const methods = new Set([
  "privateOwnerRawRead", "privateOwnerRawList", "privateOwnerRawDelete",
  "privateOwnerRawResultRead", "privateOwnerRawResultRelease", "privateOwnerRawWriteBegin",
  "privateOwnerRawWriteChunk", "privateOwnerRawWriteCommit", "privateOwnerRawWriteRelease",
]);
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const fail = (code: string) => localComponentBundleError(`component.local_bundle.${code}`);
function exact(value: unknown, required: readonly string[]): asserts value is Record<string, unknown> {
  if (!record(value) || Object.keys(value).length !== required.length || required.some(key => !Object.hasOwn(value, key))) throw fail("private_request_invalid");
}

/** All roots and ports come from the captured original owner, never author JSON. */
export function createLocalComponentOwnerRawBroker(ports: Readonly<{
  isCurrent: () => boolean;
  get: (handleRef: string) => Promise<Captured>;
  verify: (handleRef: string) => Promise<void>;
  withRaw: <T>(path: string, mutating: boolean, work: () => Promise<T>) => Promise<T>;
}>) {
  const bytes = createBoundedRpcByteTransfers({ isCurrent: ports.isCurrent });
  const results = new Map<string, string>();
  const stages = new Map<string, string>();
  const handle = async (args: Record<string, unknown>) => {
    if (typeof args.handle_ref !== "string") throw fail("private_request_invalid");
    return ports.get(args.handle_ref);
  };
  const target = async (args: Record<string, unknown>, operation: Operation) => {
    const captured = await handle(args);
    if (typeof args.resource_ref !== "string" || typeof args.relative_path !== "string"
      || args.port_kind !== "component" && args.port_kind !== "resource") throw fail("private_request_invalid");
    const resource = captured.resources.find(item => item.resource_ref === args.resource_ref);
    if (resource === undefined) throw fail("private_owner_resource_unavailable");
    if (!resource.operations.includes(operation)) throw new Error("llm.workbench.private_tool.owner_resource_denied");
    const port = args.port_kind === "component" ? captured.owner.componentUserDataPort(resource.resource_ref) : captured.owner.resourcePort(resource.resource_ref);
    const relativePath = args.relative_path;
    const componentPath = args.port_kind === "component" ? relativePath : privateToolResourcePath(resource, relativePath, operation);
    return Object.freeze({ port, relativePath, componentPath });
  };
  const resultOwner = (args: Record<string, unknown>) => {
    if (typeof args.result_ref !== "string" || results.get(args.result_ref) !== args.handle_ref) throw fail("private_handle_conflict");
    return args.result_ref;
  };
  const stageOwner = (args: Record<string, unknown>) => {
    if (typeof args.stage_ref !== "string" || stages.get(args.stage_ref) !== args.handle_ref) throw fail("private_handle_conflict");
    return args.stage_ref;
  };
  const publish = async (handleRef: string, body: Uint8Array, maximumBytes: number) => {
    await ports.verify(handleRef);
    const result = await bytes.publishRead(body, maximumBytes);
    results.set(result.result_ref, handleRef);
    try { await ports.verify(handleRef); }
    catch (error) { bytes.releaseRead(result.result_ref); results.delete(result.result_ref); throw error; }
    return result;
  };
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    dispatch: async (method: string, args: unknown): Promise<unknown> => {
      switch (method) {
        case "privateOwnerRawRead": {
          exact(args, ["handle_ref", "resource_ref", "port_kind", "relative_path"]);
          const { port, relativePath, componentPath } = await target(args, "read");
          const body = await ports.withRaw(componentPath, false, () => port.read(relativePath));
          return body === null ? null : publish(args.handle_ref as string, body, MAXIMUM_FILE_BYTES);
        }
        case "privateOwnerRawList": {
          exact(args, ["handle_ref", "resource_ref", "port_kind", "relative_path"]);
          const { port, relativePath, componentPath } = await target(args, "list");
          const entries = await ports.withRaw(componentPath, false, () => port.list(relativePath));
          return publish(args.handle_ref as string, new TextEncoder().encode(JSON.stringify(entries)), MAXIMUM_LIST_BYTES);
        }
        case "privateOwnerRawDelete": {
          exact(args, ["handle_ref", "resource_ref", "port_kind", "relative_path"]);
          const { port, relativePath, componentPath } = await target(args, "delete");
          const remove = port.delete;
          if (remove === undefined) throw fail("private_owner_resource_unavailable");
          await ports.withRaw(componentPath, true, () => remove(relativePath)); return null;
        }
        case "privateOwnerRawResultRead": {
          exact(args, ["handle_ref", "result_ref", "offset"]);
          await handle(args);
          await ports.verify(args.handle_ref as string);
          const result = bytes.read(resultOwner(args), args.offset as number);
          await ports.verify(args.handle_ref as string);
          return result;
        }
        case "privateOwnerRawResultRelease": {
          exact(args, ["handle_ref", "result_ref"]);
          await handle(args);
          const ref = resultOwner(args);
          bytes.releaseRead(ref); results.delete(ref); return null;
        }
        case "privateOwnerRawWriteBegin": {
          exact(args, ["handle_ref", "resource_ref", "port_kind", "relative_path", "call_id", "size_bytes", "sha256"]);
          const { port, relativePath, componentPath } = await target(args, "atomic_replace");
          const metadata = JSON.stringify([args.handle_ref, args.resource_ref, args.port_kind, relativePath]);
          const stage = bytes.beginWrite(args as unknown as BoundedRpcWriteInput, MAXIMUM_FILE_BYTES, metadata,
            body => ports.withRaw(componentPath, true, async () => { await port.atomicReplace(relativePath, Array.from(body)); return null; }));
          stages.set(stage.stage_ref, args.handle_ref as string);
          for (const ref of stages.keys()) if (!bytes.hasWrite(ref)) stages.delete(ref);
          return stage;
        }
        case "privateOwnerRawWriteChunk": {
          exact(args, ["handle_ref", "stage_ref", "offset", "bytes"]);
          await handle(args);
          return bytes.appendWrite(stageOwner(args), args.offset as number, args.bytes as readonly number[]);
        }
        case "privateOwnerRawWriteCommit": {
          exact(args, ["handle_ref", "stage_ref"]);
          await handle(args);
          const ref = stageOwner(args);
          if (!bytes.hasStartedWrite(ref)) return bytes.commitWrite(ref);
          await ports.verify(args.handle_ref as string);
          const result = await bytes.commitWrite(ref);
          await ports.verify(args.handle_ref as string);
          return result;
        }
        case "privateOwnerRawWriteRelease": {
          exact(args, ["handle_ref", "stage_ref"]);
          await handle(args);
          const ref = stageOwner(args);
          bytes.releaseWrite(ref); stages.delete(ref); return null;
        }
        default: throw fail("private_method_unsupported");
      }
    },
    interrupt: (handleRef: string) => {
      for (const [ref, owner] of results) if (owner === handleRef) { bytes.releaseRead(ref); results.delete(ref); }
      for (const [ref, owner] of stages) if (owner === handleRef) {
        if (!bytes.hasStartedWrite(ref)) { bytes.releaseWrite(ref); stages.delete(ref); }
        else {
          // The original physical sink must settle; this is not cancellation.
          void bytes.commitWrite(ref).finally(() => { bytes.releaseWrite(ref); stages.delete(ref); }).catch(() => undefined);
        }
      }
    },
    retire: async () => { await bytes.retire(); results.clear(); stages.clear(); },
  });
}

export type { UserDataDocumentOperationPort };
