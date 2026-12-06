import { createAnnotationStore } from "../annotation-store/index.js";
import type { StandardAnnotationStoreTool } from "./types.js";

export const standardAnnotationStoreTool: StandardAnnotationStoreTool =
  Object.freeze({
    kind: "annotation_store",
    packageId: "yichen.annotation_store",
    toolIds: Object.freeze([
      "yichen.annotation_store.delete",
      "yichen.annotation_store.list",
      "yichen.annotation_store.upsert",
    ]),
    version: "0.1.0",
    featureSlices: Object.freeze(["annotation.cas", "annotation.records"]),
    forScope: createAnnotationStore,
  });

export function requireStandardAnnotationStoreTool(): StandardAnnotationStoreTool {
  return standardAnnotationStoreTool;
}

export type { StandardAnnotationStoreTool } from "./types.js";
