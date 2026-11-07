import type {
  CollectionFilter,
  CollectionQueryRequest,
  CollectionQueryResult,
  CollectionSort,
} from "../../../../../.tmp/yichen-contracts/index.js";

export function createCollectionQuery(limit = 50): CollectionQueryRequest {
  if (!Number.isInteger(limit) || limit < 1 || limit > 200) {
    throw new Error("Collection page size must be between 1 and 200.");
  }
  return {
    page: { cursor: null, limit },
    search: null,
    filters: [],
    sorts: [],
    parent_id: null,
  };
}

export function changeCollectionQuery(
  query: CollectionQueryRequest,
  change: Readonly<{
    search?: string | null;
    filters?: ReadonlyArray<CollectionFilter>;
    sorts?: ReadonlyArray<CollectionSort>;
  }>,
): CollectionQueryRequest {
  return {
    ...query,
    page: { ...query.page, cursor: null },
    search:
      change.search === undefined
        ? query.search
        : normalizeSearch(change.search),
    filters: change.filters === undefined ? query.filters : [...change.filters],
    sorts: change.sorts === undefined ? query.sorts : [...change.sorts],
  };
}

export function queryNextPage(
  query: CollectionQueryRequest,
  nextCursor: string | null | undefined,
): CollectionQueryRequest | null {
  if (nextCursor === null || nextCursor === undefined || nextCursor === "") {
    return null;
  }
  return { ...query, page: { ...query.page, cursor: nextCursor } };
}

export function queryTreeChildren(
  query: CollectionQueryRequest,
  parentId: string,
  cursor: string | null = null,
): CollectionQueryRequest {
  if (parentId.trim() === "") {
    throw new Error("Tree parent ID is required.");
  }
  return {
    ...query,
    page: { ...query.page, cursor },
    parent_id: parentId,
  };
}

export function appendCollectionPage(
  current: CollectionQueryResult,
  incoming: CollectionQueryResult,
): CollectionQueryResult {
  if (
    current.query_id !== incoming.query_id ||
    current.view_id !== incoming.view_id ||
    current.parent_id !== incoming.parent_id ||
    current.revision !== incoming.revision
  ) {
    throw new Error(
      "Collection pages do not belong to the same query snapshot.",
    );
  }
  const itemIds = new Set(current.page.items.map((item) => item.item_id));
  for (const item of incoming.page.items) {
    if (itemIds.has(item.item_id)) {
      throw new Error("Collection page contains a duplicate item.");
    }
    itemIds.add(item.item_id);
  }
  return {
    ...current,
    page: {
      ...current.page,
      items: [...current.page.items, ...incoming.page.items],
      next_cursor: incoming.page.next_cursor ?? null,
    },
  };
}

function normalizeSearch(search: string | null): string | null {
  if (search === null) return null;
  const normalized = search.trim();
  return normalized === "" ? null : normalized;
}
