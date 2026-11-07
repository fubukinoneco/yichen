import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import { requireComponentTaskImageReader } from "./component-standard-tools/task-image.js";
import { createBoundedRpcByteTransfers } from "../tools/component-user-data/bounded-rpc-transfer.js";
import { MAX_COMPONENT_TASK_IMAGE_BYTES } from "../tools/standard-tools/task-image-contract.js";

const methods = new Set(["taskImageImport", "taskImageRead", "taskImageRelease"]);
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== keys.length
    || keys.some(key => !Object.hasOwn(value, key))) throw new Error("component_image.request_invalid");
}
export function createLocalComponentStandardTaskImageHost(ports: Readonly<{
  runtime: ComponentAuthorRuntimePort; isCurrent: () => boolean;
  reader?: ReturnType<typeof requireComponentTaskImageReader>;
}>) {
  const transfers = createBoundedRpcByteTransfers({ isCurrent: ports.isCurrent });
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    dispatch: async (method: string, input: unknown): Promise<unknown> => {
      switch (method) {
        case "taskImageImport": {
          exact(input, ["execution_ref", "artifact_ref"]);
          const read = ports.reader ?? requireComponentTaskImageReader(ports.runtime);
          const image = await read({ execution_ref: input.execution_ref as string, artifact_ref: input.artifact_ref as string });
          const { bytes, ...metadata } = image;
          const transport = await transfers.publishRead(bytes, MAX_COMPONENT_TASK_IMAGE_BYTES);
          return { ...metadata, transport };
        }
        case "taskImageRead":
          exact(input, ["result_ref", "offset"]);
          return transfers.read(input.result_ref as string, input.offset as number);
        case "taskImageRelease":
          exact(input, ["result_ref"]);
          transfers.releaseRead(input.result_ref as string); return null;
        default: throw new Error("component_image.request_invalid");
      }
    },
    retire: transfers.retire,
  });
}
