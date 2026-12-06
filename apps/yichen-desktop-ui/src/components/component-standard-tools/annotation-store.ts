import type {
  AnnotationDeleteInput,
  AnnotationListOptions,
  AnnotationObjectScope,
  AnnotationPage,
  AnnotationRecord,
  AnnotationStoreHandle,
  AnnotationUpsertInput,
} from "../../tools/annotation-store/index.js";
import {
  requireStandardAnnotationStoreTool as requireHostAnnotationStoreTool,
  type StandardAnnotationStoreTool,
} from "../../tools/standard-tools/annotation-store.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

export type ComponentAnnotationStoreTool = Readonly<{
  durability: AnnotationStoreHandle["durability"];
  forObject?: (object: AnnotationObjectScope) => ComponentAnnotationStoreTool;
  list(options?: AnnotationListOptions): Promise<AnnotationPage>;
  upsert(input: AnnotationUpsertInput): Promise<AnnotationRecord>;
  deleteRecord(input: AnnotationDeleteInput): Promise<AnnotationRecord>;
}>;

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  ComponentAnnotationStoreTool
>();

export function requireStandardAnnotationStoreTool(
  runtime: ComponentAuthorRuntimePort,
  object?: AnnotationObjectScope,
): ComponentAnnotationStoreTool {
  const existing = object === undefined ? authorizedTools.get(runtime) : undefined;
  if (existing !== undefined) return existing;
  const host: StandardAnnotationStoreTool = requireHostAnnotationStoreTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    host.packageId,
    host.featureSlices,
  );
  const scoped = host.forScope({
    componentId: runtime.componentId,
    instanceId: runtime.instanceId,
    ...(object === undefined ? {} : { object }),
  });
  const tool: ComponentAnnotationStoreTool = Object.freeze({
    durability: scoped.durability,
    ...(scoped.objectScopeRequired === true
      ? {
          forObject: (next: AnnotationObjectScope) =>
            requireStandardAnnotationStoreTool(runtime, next),
        }
      : {}),
    list: (...args) => {
      assertComponentStandardToolFeature(authorization, "annotation.records");
      return scoped.list(...args);
    },
    upsert: (...args) => {
      assertComponentStandardToolFeature(authorization, "annotation.records");
      assertComponentStandardToolFeature(authorization, "annotation.cas");
      return scoped.upsert(...args);
    },
    deleteRecord: (...args) => {
      assertComponentStandardToolFeature(authorization, "annotation.records");
      assertComponentStandardToolFeature(authorization, "annotation.cas");
      return scoped.deleteRecord(...args);
    },
  });
  if (object === undefined) authorizedTools.set(runtime, tool);
  return tool;
}

export type {
  AnnotationAnchor,
  AnnotationDeleteInput,
  AnnotationListOptions,
  AnnotationObjectScope,
  AnnotationPage,
  AnnotationRecord,
  AnnotationRecordType,
  AnnotationUpsertInput,
} from "../../tools/annotation-store/index.js";
