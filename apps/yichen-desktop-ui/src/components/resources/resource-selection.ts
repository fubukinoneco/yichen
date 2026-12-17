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

export function resourceItemSelectionKey(
  entryId: string,
  itemId: string,
): string {
  return JSON.stringify([entryId, itemId]);
}

type ContentSelectionTarget = Readonly<{ entry_id: string; item_id: string }>;

export function resourceManagerContentItemSelected(
  target: ContentSelectionTarget,
  selectedItemKeys: ReadonlySet<string>,
  wholePackageEntryIds: ReadonlySet<string>,
): boolean {
  return (
    wholePackageEntryIds.has(target.entry_id) ||
    selectedItemKeys.has(
      resourceItemSelectionKey(target.entry_id, target.item_id),
    )
  );
}

export function resourceManagerSelectedContentItems<
  Item extends Readonly<{ target: ContentSelectionTarget }>,
>(
  packages: readonly Readonly<{ items: readonly Item[] }>[],
  selectedItemKeys: ReadonlySet<string>,
  wholePackageEntryIds: ReadonlySet<string>,
): Item[] {
  if (selectedItemKeys.size === 0 && wholePackageEntryIds.size === 0) return [];
  return packages.flatMap(({ items }) =>
    items.filter(({ target }) =>
      resourceManagerContentItemSelected(
        target,
        selectedItemKeys,
        wholePackageEntryIds,
      ),
    ),
  );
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
  wholePackageIncludesItems = false,
): ResourceSelectionStateResult {
  const selectedEntryIds = new Set(current.selectedEntryIds);
  const selectedItemKeys = new Set(current.selectedItemKeys);
  const wholePackageEntryIds = new Set(current.wholePackageEntryIds);
  if (wholePackageIncludesItems) {
    const whole = wholePackageEntryIds.has(entryId);
    if (!packageItemKeys.has(itemKey) || (whole && checked)) {
      return { selectedEntryIds, selectedItemKeys, wholePackageEntryIds };
    }
    // A whole package only needs explicit keys after a child is unchecked.
    if (whole) for (const key of packageItemKeys) selectedItemKeys.add(key);
  }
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
