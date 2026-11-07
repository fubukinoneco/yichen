import { invokeDesktopCommand } from "./ipc-client.js";
import { assertComponentTaskImageMetadata, assertComponentTaskImageRequest, componentTaskImageError,
  type ComponentTaskImage, type ComponentTaskImageRequest, type ComponentTaskImageScope } from "../tools/standard-tools/task-image-contract.js";

/** Local host helper, intentionally separate from the six public Task methods. */
export async function readComponentTaskImage(scope: ComponentTaskImageScope, request: ComponentTaskImageRequest): Promise<ComponentTaskImage> {
  if (scope.sourcePersonId !== undefined) throw componentTaskImageError("component_image.local_host_required");
  assertComponentTaskImageRequest(request);
  const result = await invokeDesktopCommand<unknown, unknown>("component_llm_workbench_delivered_image_read",
    "component.llm_workbench.delivered_image.read", { contract_version: 2,
      component_id: scope.componentId, instance_id: scope.instanceId, request });
  if (result && typeof result === "object" && "error_code" in result && typeof result.error_code === "string"
    && /^component_image\.[a-z0-9_.]{1,100}$/u.test(result.error_code)) throw componentTaskImageError(result.error_code);
  assertComponentTaskImageMetadata(result, request);
  const data = (result as unknown as Record<string, unknown>).data_base64;
  if (typeof data !== "string" || data.length !== 4 * Math.ceil(result.size_bytes / 3)
    || !/^[A-Za-z0-9+/]*={0,2}$/u.test(data)) throw componentTaskImageError("component_image.response_invalid");
  const decoded = atob(data);
  if (decoded.length !== result.size_bytes) throw componentTaskImageError("component_image.response_invalid");
  return { execution_ref: result.execution_ref, report_ref: result.report_ref, artifact_ref: result.artifact_ref,
    sha256: result.sha256, media_type: result.media_type, size_bytes: result.size_bytes,
    bytes: Uint8Array.from(decoded, value => value.charCodeAt(0)) };
}
