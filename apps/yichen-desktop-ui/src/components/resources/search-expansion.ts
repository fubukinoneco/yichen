import { useCallback, useMemo, useState } from "react";

export function searchExpansionIsOpen(
  manuallyExpanded: boolean,
  searchDefault: boolean,
  collapsedDuringSearch: boolean,
  searchActive: boolean,
): boolean {
  return searchActive
    ? !collapsedDuringSearch && (searchDefault || manuallyExpanded)
    : manuallyExpanded;
}

export type SearchExpansionController<Key> = Readonly<{
  isExpanded: (key: Key, searchDefault?: boolean) => boolean;
  toggle: (key: Key, searchDefault?: boolean) => void;
}>;

export function useSearchExpansion<Key>({
  query,
  initialExpandedKeys = [],
}: Readonly<{
  query: string;
  initialExpandedKeys?: readonly Key[];
}>): SearchExpansionController<Key> {
  const normalizedQuery = query.trim();
  const searchActive = normalizedQuery !== "";
  const [manuallyExpanded, setManuallyExpanded] = useState<ReadonlySet<Key>>(
    () => new Set(initialExpandedKeys),
  );
  const [searchCollapseOverride, setSearchCollapseOverride] = useState<
    Readonly<{ query: string; keys: ReadonlySet<Key> }>
  >(() => ({ query: "", keys: new Set() }));
  const collapsedKeys =
    searchCollapseOverride.query === normalizedQuery
      ? searchCollapseOverride.keys
      : null;

  const isExpanded = useCallback(
    (key: Key, searchDefault = false) =>
      searchExpansionIsOpen(
        manuallyExpanded.has(key),
        searchDefault,
        collapsedKeys?.has(key) === true,
        searchActive,
      ),
    [collapsedKeys, manuallyExpanded, searchActive],
  );

  const toggle = useCallback(
    (key: Key, searchDefault = false) => {
      const expanded = searchExpansionIsOpen(
        manuallyExpanded.has(key),
        searchDefault,
        collapsedKeys?.has(key) === true,
        searchActive,
      );
      if (!searchActive) {
        setManuallyExpanded((current) => {
          const next = new Set(current);
          if (next.has(key)) next.delete(key);
          else next.add(key);
          return next;
        });
        return;
      }

      setSearchCollapseOverride((current) => {
        const next = new Set(
          current.query === normalizedQuery ? current.keys : [],
        );
        if (expanded) next.add(key);
        else next.delete(key);
        return { query: normalizedQuery, keys: next };
      });
      if (!expanded && !searchDefault && !manuallyExpanded.has(key)) {
        setManuallyExpanded((current) => new Set(current).add(key));
      }
    },
    [collapsedKeys, manuallyExpanded, normalizedQuery, searchActive],
  );

  return useMemo(() => ({ isExpanded, toggle }), [isExpanded, toggle]);
}
