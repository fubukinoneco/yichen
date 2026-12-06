import type {
  ComponentWorkbenchPrivateDocumentResource,
  PrivateToolDocumentHost,
} from "../../platform/private-tool-composition-runtime.js";

export type PrivateToolDocumentResolver = (
  resources: readonly ComponentWorkbenchPrivateDocumentResource[],
) => Promise<readonly PrivateToolDocumentHost[]>;

const resolvers = new WeakMap<object, PrivateToolDocumentResolver>();

/** Same-realm framework association only. Neither the key nor this map grants authority. */
export function bindPrivateToolDocumentScope(
  scope: object,
  resolver: PrivateToolDocumentResolver,
): void {
  if (resolvers.has(scope))
    throw new Error("llm.workbench.private_tool.document_owner_conflict");
  resolvers.set(scope, resolver);
}

export function privateToolDocumentScope(
  scope: object,
): PrivateToolDocumentResolver | undefined {
  return resolvers.get(scope);
}
