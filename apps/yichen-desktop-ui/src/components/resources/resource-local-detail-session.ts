import type { ResourceManagerResourceInfo } from "../../../../../.tmp/yichen-contracts/index.js";

export type ResourceLocalDetailSessionToken = Readonly<{
  identityKey: string;
  generation: number;
}>;

export function resourceLocalDetailIdentityKey(
  entryId: string,
  itemId: string,
): string {
  return JSON.stringify([entryId, itemId]);
}

export function resourceLocalDetailSessionAccepts(
  token: ResourceLocalDetailSessionToken,
  activeIdentityKey: string,
  activeGeneration: number,
): boolean {
  return (
    token.identityKey === activeIdentityKey &&
    token.generation === activeGeneration
  );
}

type ResourceCatalogProjectionShape = Readonly<{
  scope: Readonly<{ generation: number }>;
  resources: readonly ResourceManagerResourceInfo[];
}>;

export type ResourceCatalogLocalProjectionDecision<
  Catalog extends ResourceCatalogProjectionShape,
> =
  | Readonly<{ action: "apply"; catalog: Catalog }>
  | Readonly<{ action: "reload" }>
  | Readonly<{ action: "ignore" }>;

export function resourceCatalogWithLocalProjection<
  Catalog extends ResourceCatalogProjectionShape,
>(
  current: Catalog,
  resource: ResourceManagerResourceInfo,
  baseCatalogGeneration: number,
  catalogGeneration: number,
): ResourceCatalogLocalProjectionDecision<Catalog> {
  if (catalogGeneration < current.scope.generation) {
    return { action: "ignore" };
  }
  if (
    current.scope.generation !== baseCatalogGeneration &&
    current.scope.generation !== catalogGeneration
  ) {
    return { action: "reload" };
  }
  const currentResource = current.resources.find(
    (item) => item.entry_id === resource.entry_id,
  );
  if (currentResource === undefined) return { action: "reload" };
  if (
    catalogGeneration === current.scope.generation &&
    resource.record_revision < currentResource.record_revision
  ) {
    return { action: "ignore" };
  }
  return {
    action: "apply",
    catalog: {
      ...current,
      scope: { ...current.scope, generation: catalogGeneration },
      resources: current.resources.map((item) =>
        item.entry_id === resource.entry_id ? resource : item,
      ),
    },
  };
}
