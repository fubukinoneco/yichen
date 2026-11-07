import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import { assertComponentStandardToolFeature, requireComponentStandardToolAuthorization } from "../component-standard-tool-authority.js";
import { readComponentTaskImage } from "../../platform/component-task-image-runtime.js";
import type { ComponentTaskImageRequest } from "../../tools/standard-tools/task-image-contract.js";
import { inspectOfficeRasterBytes } from "../../tools/office/host/raster-assets.js";
export { MAX_COMPONENT_TASK_IMAGE_BYTES } from "../../tools/standard-tools/task-image-contract.js";
export type { ComponentTaskImage, ComponentTaskImageRequest } from "../../tools/standard-tools/task-image-contract.js";

const features = ["llm.task.cancel", "llm.task.get", "llm.task.list", "llm.task.submit", "llm.task.terminal_report.ack", "llm.task.terminal_report.pull"];

export const inspectComponentTaskPng = (bytes: Uint8Array) => inspectOfficeRasterBytes(bytes, "image/png");

export function requireComponentTaskImageReader(runtime: ComponentAuthorRuntimePort) {
  const authorization = requireComponentStandardToolAuthorization(runtime, "yichen.workbench", features);
  return (request: ComponentTaskImageRequest) => {
    assertComponentStandardToolFeature(authorization, "llm.task.terminal_report.pull");
    return readComponentTaskImage({ componentId: runtime.componentId, instanceId: runtime.instanceId,
      ...(runtime.sourcePersonId === undefined ? {} : { sourcePersonId: runtime.sourcePersonId }) }, request);
  };
}
