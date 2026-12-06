import { createElement } from "react";
import {
  type CollectionCapabilities,
  requireStandardCollectionTool as requireHostCollectionTool,
  type StandardCollectionTool,
} from "../../tools/standard-tools/collection.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  type ComponentStandardToolAuthorization,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  StandardCollectionTool
>();

export function requireStandardCollectionTool(
  runtime: ComponentAuthorRuntimePort,
): StandardCollectionTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const hostTool = requireHostCollectionTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    hostTool.packageId,
    hostTool.featureSlices,
  );
  const renderer: StandardCollectionTool["renderer"] = (props) => {
    assertComponentStandardToolFeature(
      authorization,
      `collection.${props.definition.kind}`,
    );
    assertCollectionCapabilities(authorization, props.capabilities);
    return createElement(hostTool.renderer, props);
  };
  const tool: StandardCollectionTool = Object.freeze({
    ...hostTool,
    featureSlices: authorization.featureSlices,
    renderer,
    appendPage: (...args) => {
      assertCollectionMode(authorization);
      return hostTool.appendPage(...args);
    },
    changeQuery: (query, change) => {
      assertCollectionMode(authorization);
      if (change.search !== undefined) {
        assertComponentStandardToolFeature(authorization, "query.search");
      }
      if (change.filters !== undefined) {
        assertComponentStandardToolFeature(authorization, "query.filter");
      }
      if (change.sorts !== undefined) {
        assertComponentStandardToolFeature(authorization, "query.sort");
      }
      return hostTool.changeQuery(query, change);
    },
    createQuery: (...args) => {
      assertCollectionMode(authorization);
      return hostTool.createQuery(...args);
    },
    nextPage: (...args) => {
      assertCollectionMode(authorization);
      return hostTool.nextPage(...args);
    },
    treeChildren: (...args) => {
      assertComponentStandardToolFeature(authorization, "collection.tree");
      return hostTool.treeChildren(...args);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

function assertCollectionMode(
  authorization: ComponentStandardToolAuthorization,
): void {
  if (
    authorization.hasFeatureSlice("collection.list") ||
    authorization.hasFeatureSlice("collection.table") ||
    authorization.hasFeatureSlice("collection.tree")
  ) {
    return;
  }
  assertComponentStandardToolFeature(authorization, "collection.list");
}

function assertCollectionCapabilities(
  authorization: ComponentStandardToolAuthorization,
  capabilities: CollectionCapabilities,
): void {
  for (const [enabled, featureSlice] of [
    [capabilities.search, "query.search"],
    [capabilities.filter, "query.filter"],
    [capabilities.sort, "query.sort"],
    [capabilities.multiSelect, "query.multi_select"],
  ] as const) {
    if (enabled) {
      assertComponentStandardToolFeature(authorization, featureSlice);
    }
  }
}

export type { CollectionCapabilities, StandardCollectionTool };
