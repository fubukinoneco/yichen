import type { ResourceStage3KnowledgeBatchSelection } from "../../platform/resource-manager-runtime.js";

export type ResourceSelectionState = Readonly<{
  selectedEntryIds: ReadonlySet<string>;
  selectedItemKeys: ReadonlySet<string>;
  wholePackageEntryIds: ReadonlySet<string>;
}>;

export type ResourceSelectionStateResult = Readonly<{
  selectedEntryIds: Set<string>;
  selectedItemKeys: Set<string>;
  wholePackageEntryIds: Set<string>;
}>;

type ResourceSelectionResource = Readonly<{
  entry_id: string;
  items: readonly Readonly<{ item_id: string }>[];
}>;

export function resourceItemSelectionKey(
  entryId: string,
  itemId: string,
): string {
  return JSON.stringify([entryId, itemId]);
}

export function resourceManagerNextPackageSelection(
  current: ResourceSelectionState,
  entryId: string,
  packageItemKeys: ReadonlySet<string>,
  checked: boolean,
): ResourceSelectionStateResult {
  const selectedEntryIds = new Set(current.selectedEntryIds);
  const selectedItemKeys = new Set(
    [...current.selectedItemKeys].filter((key) => !packageItemKeys.has(key)),
  );
  const wholePackageEntryIds = new Set(current.wholePackageEntryIds);
  if (checked) {
    selectedEntryIds.add(entryId);
    wholePackageEntryIds.add(entryId);
  } else {
    selectedEntryIds.delete(entryId);
    wholePackageEntryIds.delete(entryId);
  }
  return { selectedEntryIds, selectedItemKeys, wholePackageEntryIds };
}

export function resourceManagerNextItemSelection(
  current: ResourceSelectionState,
  entryId: string,
  itemKey: string,
  packageItemKeys: ReadonlySet<string>,
  checked: boolean,
): ResourceSelectionStateResult {
  const selectedEntryIds = new Set(current.selectedEntryIds);
  const selectedItemKeys = new Set(current.selectedItemKeys);
  const wholePackageEntryIds = new Set(current.wholePackageEntryIds);
  if (!checked && !selectedItemKeys.has(itemKey)) {
    return { selectedEntryIds, selectedItemKeys, wholePackageEntryIds };
  }

  wholePackageEntryIds.delete(entryId);
  if (checked) {
    selectedEntryIds.add(entryId);
    selectedItemKeys.add(itemKey);
  } else {
    selectedItemKeys.delete(itemKey);
    if (![...packageItemKeys].some((key) => selectedItemKeys.has(key))) {
      selectedEntryIds.delete(entryId);
    }
  }
  return { selectedEntryIds, selectedItemKeys, wholePackageEntryIds };
}

export function resourceManagerKnowledgeIndexTargets(
  resources: readonly ResourceSelectionResource[],
  selectedEntryIds: ReadonlySet<string>,
  selectedItemKeys: ReadonlySet<string>,
): readonly ResourceStage3KnowledgeBatchSelection[] {
  return resources
    .filter((resource) => selectedEntryIds.has(resource.entry_id))
    .map((resource) => ({
      source_kind: "local" as const,
      entry_id: resource.entry_id,
      selected_item_ids: resource.items
        .filter((item) =>
          selectedItemKeys.has(
            resourceItemSelectionKey(resource.entry_id, item.item_id),
          ),
        )
        .map((item) => item.item_id)
        .sort(),
    }))
    .map((selection) => ({
      ...selection,
      selected_item_ids:
        selection.selected_item_ids.length === 0
          ? null
          : selection.selected_item_ids,
    }))
    .sort((left, right) => left.entry_id.localeCompare(right.entry_id));
}
