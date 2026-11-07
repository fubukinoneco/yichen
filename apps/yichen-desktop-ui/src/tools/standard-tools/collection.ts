import {
  appendCollectionPage,
  changeCollectionQuery,
  createCollectionQuery,
  queryNextPage,
  queryTreeChildren,
} from "../collection/collection-state.js";
import { CollectionViewTool } from "../collection/collection-view.js";
import type { StandardCollectionTool } from "./types.js";

export const standardCollectionTool: StandardCollectionTool = Object.freeze({
  kind: "collection_renderer",
  packageId: "yichen.collection",
  toolIds: Object.freeze(["yichen.collection.render"]),
  version: "0.1.0",
  featureSlices: Object.freeze([
    "collection.list",
    "collection.table",
    "collection.tree",
    "query.search",
    "query.filter",
    "query.sort",
    "query.multi_select",
  ]),
  renderer: CollectionViewTool,
  appendPage: appendCollectionPage,
  changeQuery: changeCollectionQuery,
  createQuery: createCollectionQuery,
  nextPage: queryNextPage,
  treeChildren: queryTreeChildren,
});

export function requireStandardCollectionTool(): StandardCollectionTool {
  return standardCollectionTool;
}

export type {
  CollectionCapabilities,
  StandardCollectionTool,
} from "./types.js";
