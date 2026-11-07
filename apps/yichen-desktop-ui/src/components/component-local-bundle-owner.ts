import type { PrivateToolOwner, PrivateToolOwnerStatus } from "../platform/private-tool-owner-runtime.js";
import type { UserDataDocumentOperationPort } from "../tools/component-user-data/document-store.js";
import { receiveBoundedRpcBytes, sendBoundedRpcBytes, type BoundedRpcBytes } from "../tools/component-user-data/bounded-rpc-transfer.js";
import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import { localComponentBundleError, markLocalComponentOwnerPort } from "./component-local-bundle-contract.js";

/** Historical native capture shape only. Every real I/O still uses its held native owner. */
export type LocalComponentCapturedOwnerResource = Readonly<{
  resource_ref: string;
  kind: "file" | "directory";
  relative_path: string;
  operations: readonly ("read" | "list" | "atomic_replace" | "delete")[];
}>;

const MAXIMUM_FILE_BYTES = 240 * 1024;
const MAXIMUM_LIST_BYTES = 4 * 1024 * 1024;
const responseInvalid = () => localComponentBundleError("component.local_bundle.private_response_invalid");
const object = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);

export function readLocalComponentCapturedOwnerResources(value: unknown): readonly LocalComponentCapturedOwnerResource[] {
  if (!Array.isArray(value) || value.length > 32) throw responseInvalid();
  const refs = new Set<string>();
  return Object.freeze(value.map(item => {
    if (!object(item) || Object.keys(item).length !== 4
      || typeof item.resource_ref !== "string" || item.resource_ref.length < 1 || item.resource_ref.length > 192 || refs.has(item.resource_ref)
      || item.kind !== "file" && item.kind !== "directory"
      || typeof item.relative_path !== "string" || item.relative_path.length < 1 || item.relative_path.length > 1024
      || !Array.isArray(item.operations) || item.operations.length > 4
      || item.operations.some(operation => !["read", "list", "atomic_replace", "delete"].includes(operation as string))
      || new Set(item.operations).size !== item.operations.length) throw responseInvalid();
    refs.add(item.resource_ref);
    return Object.freeze({ resource_ref: item.resource_ref, kind: item.kind, relative_path: item.relative_path,
      operations: Object.freeze([...item.operations]) }) as LocalComponentCapturedOwnerResource;
  }));
}

/** Synchronous SDK port factories over finite RPC, not marker-only document ports. */
export function createLocalComponentOwnerProxy(
  handleRef: string,
  rpc: ReturnType<typeof createComponentAuthorRpc>,
  capturedResources: readonly LocalComponentCapturedOwnerResource[],
): PrivateToolOwner {
  const resources = readLocalComponentCapturedOwnerResources(capturedResources);
  const scope = Object.freeze({ handle_ref: handleRef });
  const port = (resourceRef: string, kind: "resource" | "component"): UserDataDocumentOperationPort => {
    const resource = resources.find(item => item.resource_ref === resourceRef);
    if (resource === undefined) throw new Error("llm.workbench.private_tool.owner_resource_unavailable");
    const binding = Object.freeze({ ...scope, resource_ref: resourceRef, port_kind: kind });
    const readResult = (reference: BoundedRpcBytes, maximumBytes: number) => receiveBoundedRpcBytes(reference, maximumBytes,
      (resultRef, offset) => rpc.call("privateOwnerRawResultRead", { ...scope, result_ref: resultRef, offset }),
      resultRef => rpc.call("privateOwnerRawResultRelease", { ...scope, result_ref: resultRef }));
    const result = Object.freeze<UserDataDocumentOperationPort>({
      read: async relativePath => {
        const reference = await rpc.call<BoundedRpcBytes | null>("privateOwnerRawRead", { ...binding, relative_path: relativePath });
        return reference === null ? null : readResult(reference, MAXIMUM_FILE_BYTES);
      },
      list: async relativePath => {
        const reference = await rpc.call<BoundedRpcBytes>("privateOwnerRawList", { ...binding, relative_path: relativePath });
        const bytes = await readResult(reference, MAXIMUM_LIST_BYTES);
        const entries: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
        if (!Array.isArray(entries) || entries.length > 512 || entries.some(entry => !object(entry)
          || typeof entry.name !== "string" || entry.kind !== "file" && entry.kind !== "directory"
          || !(entry.size_bytes === null || Number.isSafeInteger(entry.size_bytes) && (entry.size_bytes as number) >= 0))) throw responseInvalid();
        return entries.map(entry => Object.freeze({ name: entry.name as string, kind: entry.kind as "file" | "directory", size_bytes: entry.size_bytes as number | null }));
      },
      atomicReplace: async (relativePath, input) => {
        if (!Array.isArray(input) || input.length > MAXIMUM_FILE_BYTES
          || !input.every(value => Number.isInteger(value) && value >= 0 && value <= 255)) throw responseInvalid();
        await sendBoundedRpcBytes<void>(Uint8Array.from(input), MAXIMUM_FILE_BYTES, {
          begin: value => rpc.call("privateOwnerRawWriteBegin", { ...binding, relative_path: relativePath, ...value }),
          append: (stageRef, offset, bytes) => rpc.call("privateOwnerRawWriteChunk", { ...scope, stage_ref: stageRef, offset, bytes }),
          commit: stageRef => rpc.call("privateOwnerRawWriteCommit", { ...scope, stage_ref: stageRef }),
          release: stageRef => rpc.call("privateOwnerRawWriteRelease", { ...scope, stage_ref: stageRef }),
        });
      },
      ...(resource.operations.includes("delete") ? { delete: (relativePath: string) => rpc.call<void>("privateOwnerRawDelete", { ...binding, relative_path: relativePath }) } : {}),
    });
    markLocalComponentOwnerPort(result, { owner_ref: handleRef, resource_ref: resourceRef, port_kind: kind });
    return result;
  };
  return Object.freeze<PrivateToolOwner>({
    status: () => rpc.call("privateOwnerStatus", { ...scope }),
    taskGet: () => rpc.call("privateOwnerTaskGet", { ...scope }),
    terminalReportPull: () => rpc.call("privateOwnerReportPull", { ...scope }),
    terminalReportAck: request => rpc.call("privateOwnerReportAck", { ...scope, request }),
    resourcePort: ref => port(ref, "resource"),
    componentUserDataPort: ref => port(ref, "component"),
    consume: request => rpc.call("privateOwnerConsume", { ...scope, request }),
    finish: request => rpc.call("privateOwnerFinish", { ...scope, request }),
    subscribe: async listener => rpc.subscribeEvents(value => {
      if (!object(value) || value.kind !== "private_owner_status" || value.handle_ref !== handleRef || !object(value.status)) return;
      void Promise.resolve().then(() => listener(structuredClone(value.status) as PrivateToolOwnerStatus)).catch(() => undefined);
    }),
  });
}
