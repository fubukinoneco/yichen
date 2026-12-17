import { ChevronLeft, ChevronRight, Search } from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import { failureCode } from "../../../platform/resource-index-workspace-runtime.js";
import "./work-list-controls.css";

export const workPageSizes = [5, 10, 20, 50] as const;

type PagerProps = Readonly<{
  offset?: number;
  count?: number;
  total?: number;
  limit: number;
  onLimit: (limit: number) => void;
  previous?: (() => void) | undefined;
  next?: (() => void) | undefined;
  label: string;
  unit?: string;
  loading?: boolean;
  keepGroups?: boolean;
}>;

export function WorkListPager({
  offset = 0,
  count = 0,
  total,
  limit,
  onLimit,
  previous,
  next,
  label,
  unit = "项",
  loading,
  keepGroups,
}: PagerProps) {
  return (
    <nav className="resource-work-pager" aria-label={label}>
      <span className="resource-work-pager__range" role="status">
        {total !== undefined &&
          (count > 0
            ? `第 ${(offset + 1).toLocaleString()}–${(offset + count).toLocaleString()} ${unit}，共 ${total.toLocaleString()} ${unit}`
            : `共 ${total.toLocaleString()} ${unit}`)}
      </span>
      <label className="resource-work-pager__size">
        {keepGroups ? "每页约" : "每页"}
        <select
          value={limit}
          aria-label="每页"
          onChange={(event) => onLimit(Number(event.currentTarget.value))}
        >
          {workPageSizes.map((size) => (
            <option key={size} value={size}>
              {size} {unit}
            </option>
          ))}
        </select>
      </label>
      <div className="resource-work-pager__turn">
        <button
          type="button"
          aria-label="上一页"
          title="上一页"
          disabled={loading || !previous}
          onClick={previous}
        >
          <ChevronLeft size={16} aria-hidden="true" />
        </button>
        <button
          type="button"
          aria-label="下一页"
          title="下一页"
          disabled={loading || !next}
          onClick={next}
        >
          <ChevronRight size={16} aria-hidden="true" />
        </button>
      </div>
    </nav>
  );
}

export function WorkListSearch({
  label,
  value,
  onQuery,
  disabled,
  maxLength,
}: Readonly<{
  label: string;
  value: string;
  onQuery: (query: string) => void;
  disabled?: boolean;
  maxLength?: number;
}>) {
  return (
    <label className="resource-work-filter">
      <Search size={15} aria-hidden="true" />
      <input
        type="search"
        aria-label={label}
        placeholder={label}
        value={value}
        disabled={disabled}
        maxLength={maxLength}
        onChange={(event) => onQuery(event.currentTarget.value)}
      />
    </label>
  );
}

export function foldWorkText(value: string): string {
  return value.normalize("NFKC").toLocaleLowerCase().trim();
}

export function matchesWorkText(
  needle: string,
  fields: readonly (string | null | undefined)[],
): boolean {
  return fields.some(
    (field) => field != null && foldWorkText(field).includes(needle),
  );
}

export function useWorkList<T>(
  all: readonly T[],
  searchFields: (row: T) => readonly (string | null | undefined)[],
  initialLimit = 20,
  groupBy?: (row: T) => string,
) {
  const [query, setQuery] = useState("");
  const needle = foldWorkText(query);
  const filtered = useMemo(
    () =>
      needle
        ? all.filter((row) => matchesWorkText(needle, searchFields(row)))
        : all,
    [all, needle, searchFields],
  );
  const list = useResourceTablePages(filtered, { scope: needle, initialLimit, groupBy });
  return {
    ...list,
    query,
    filtered,
    changeQuery: setQuery,
  };
}

type TablePagination<T> = Readonly<{
  scope?: string;
  initialLimit?: number;
  groupBy?: ((row: T) => string) | undefined;
  countItems?: ((row: T) => number) | undefined;
}>;

export function useResourceTablePages<T>(
  filtered: readonly T[],
  { scope = "", initialLimit = 20, groupBy, countItems }: TablePagination<T> = {},
) {
  const [position, setPosition] = useState({ scope, page: 0 });
  const [limit, setLimit] = useState(initialLimit);
  const groups = new Map<string, T[]>();
  if (groupBy) {
    for (const row of filtered) {
      const key = groupBy(row);
      const group = groups.get(key);
      if (group) group.push(row);
      else groups.set(key, [row]);
    }
  }
  const pages: { rows: T[]; offset: number; count: number; weight: number }[] = [];
  let total = 0;
  for (const group of groupBy ? groups.values() : filtered.map((row) => [row])) {
    const count = group.reduce((sum, row) => sum + (countItems?.(row) ?? 1), 0);
    // An empty package still occupies a display row. A large package gets its own page.
    const weight = Math.max(1, count);
    let page = pages.at(-1);
    if (!page || page.weight >= limit || weight > limit) {
      page = { rows: [], offset: total, count: 0, weight: 0 };
      pages.push(page);
    }
    for (const row of group) page.rows.push(row);
    page.count += count;
    page.weight += weight;
    total += count;
  }
  const index = Math.min(position.scope === scope ? position.page : 0, Math.max(0, pages.length - 1));
  if (position.scope !== scope || position.page !== index) setPosition({ scope, page: index });
  const page = pages[index];
  const turn = (page: number) => setPosition({ scope, page });
  return {
    rows: page?.rows ?? [],
    pageKey: JSON.stringify([scope, index, limit]),
    pager: {
      offset: page?.offset ?? 0,
      count: page?.count ?? 0,
      total,
      limit,
      keepGroups: Boolean(groupBy || countItems),
      onLimit: (size: number) => {
        setLimit(size);
        turn(0);
      },
      previous: index > 0 ? () => turn(index - 1) : undefined,
      next: index + 1 < pages.length ? () => turn(index + 1) : undefined,
    },
  };
}

type Read<T> = Readonly<
  { data: T; error?: never } | { data?: never; error: string }
>;

export function useWorkPage<Q, T>(
  query: Q | null,
  load: (query: Q) => Promise<T>,
): Read<T> | null {
  const [settled, setSettled] = useState<{
    query: Q;
    load: typeof load;
    read: Read<T>;
  } | null>(null);
  useEffect(() => {
    if (query === null) return;
    let current = true;
    void load(query).then(
      (data) => {
        if (current) setSettled({ query, load, read: { data } });
      },
      (cause) => {
        if (current)
          setSettled({ query, load, read: { error: failureCode(cause) } });
      },
    );
    return () => {
      current = false;
    };
  }, [query, load]);
  return settled && settled.query === query && settled.load === load
    ? settled.read
    : null;
}
