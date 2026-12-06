import {
  type ComponentUserDataHandle,
  componentUserDataRuntime,
} from "../../platform/component-user-data-runtime.js";
import type { StandardComponentUserDataTool } from "./types.js";

export const standardComponentUserDataTool: StandardComponentUserDataTool =
  Object.freeze({
    kind: "component_user_data",
    packageId: "yichen.component_user_data",
    toolIds: Object.freeze([
      "yichen.component_user_data.atomic_replace",
      "yichen.component_user_data.delete",
      "yichen.component_user_data.list",
      "yichen.component_user_data.read",
    ]),
    version: "0.1.0",
    featureSlices: Object.freeze([
      "user_data.atomic_replace",
      "user_data.delete",
      "user_data.list",
      "user_data.read",
    ]),
    forScope: (scope): ComponentUserDataHandle =>
      Object.freeze({
        list: (relativePath) =>
          componentUserDataRuntime.list(scope, relativePath),
        read: (relativePath) =>
          componentUserDataRuntime.read(scope, relativePath),
        atomicReplace: (relativePath, bytes) =>
          componentUserDataRuntime.atomicReplace(scope, relativePath, bytes),
        delete: (relativePath) =>
          componentUserDataRuntime.delete(scope, relativePath),
      }),
  });

export function requireStandardComponentUserDataTool(): StandardComponentUserDataTool {
  return standardComponentUserDataTool;
}

export type { StandardComponentUserDataTool } from "./types.js";
