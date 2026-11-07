import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import { receiveBoundedRpcBytes, type BoundedRpcBytes } from "../tools/component-user-data/bounded-rpc-transfer.js";
import { assertComponentTaskImageMetadata, assertComponentTaskImageRequest, MAX_COMPONENT_TASK_IMAGE_BYTES,
  type ComponentTaskImage, type ComponentTaskImageRequest, type ComponentTaskImageScope } from "../tools/standard-tools/task-image-contract.js";

let bound: Readonly<{ scope: ComponentTaskImageScope; rpc: ReturnType<typeof createComponentAuthorRpc> }> | undefined;
export function bindLocalComponentTaskImage(scope: ComponentTaskImageScope, rpc: ReturnType<typeof createComponentAuthorRpc>): void {
  if (bound) throw new Error("component_image.port_already_bound");
  bound = { scope: Object.freeze({ ...scope }), rpc };
}

/** Fixed raw proxy; it cannot select a native command, owner or source path. */
export async function readComponentTaskImage(scope: ComponentTaskImageScope, request: ComponentTaskImageRequest): Promise<ComponentTaskImage> {
  const port = bound;
  if (!port || !port.rpc.isCurrent() || scope.sourcePersonId !== undefined
    || scope.componentId !== port.scope.componentId || scope.instanceId !== port.scope.instanceId) throw new Error("component_image.local_host_required");
  assertComponentTaskImageRequest(request);
  const result = await port.rpc.call<ComponentTaskImage & { transport: BoundedRpcBytes }>("taskImageImport", { ...request });
  const reference = result.transport;
  try {
    assertComponentTaskImageMetadata(result, request);
    const bytes = await receiveBoundedRpcBytes(reference, MAX_COMPONENT_TASK_IMAGE_BYTES,
      (result_ref, offset) => port.rpc.call("taskImageRead", { result_ref, offset }),
      async result_ref => { await port.rpc.call("taskImageRelease", { result_ref }); });
    if (bytes.length !== result.size_bytes || reference.sha256 !== result.sha256) throw new Error("component_image.response_invalid");
    return { execution_ref: result.execution_ref, report_ref: result.report_ref, artifact_ref: result.artifact_ref,
      sha256: result.sha256, media_type: result.media_type, size_bytes: result.size_bytes, bytes };
  } catch (cause) {
    if (reference?.result_ref) await port.rpc.call("taskImageRelease", { result_ref: reference.result_ref }).catch(() => undefined);
    throw cause;
  }
}
