import { useCallback, useEffect, useRef, useState } from "react";
import type { PlanningRuntimePort } from "./api.js";

export type PlanningRowsPage<Row> = Readonly<{
  rows: ReadonlyArray<Row>;
  next_cursor: string | null;
  change_cursor: number;
}>;
type State<Row> = Readonly<{
  runtime: PlanningRuntimePort;
  key: string;
  data: PlanningRowsPage<Row> | null;
  error: unknown;
  pending: boolean;
}>;
export function usePlanningPagedRows<Row>(
  runtime: PlanningRuntimePort,
  key: string,
  load: (cursor: string | null) => Promise<PlanningRowsPage<Row>>,
  identify: (row: Row) => string,
  enabled = true,
) {
  const [state, setState] = useState<State<Row> | null>(null);
  const current = useRef(state);
  current.current = state;
  const loader = useRef(load);
  loader.current = load;
  const rowId = useRef(identify);
  rowId.current = identify;
  const live = useRef(false);
  const sequence = useRef(0);
  const store = useCallback((next: State<Row>) => {
    current.current = next;
    setState(next);
  }, []);
  const request = useCallback(
    (cursor: string | null) => {
      const revision = ++sequence.current;
      const old = current.current;
      store({
        runtime,
        key,
        data: old?.runtime === runtime && old.key === key ? old.data : null,
        error: null,
        pending: true,
      });
      void loader.current(cursor).then(
        (page) => {
          if (!live.current || revision !== sequence.current) return;
          const latest = current.current;
          const prior =
            cursor !== null && latest?.runtime === runtime && latest.key === key
              ? latest.data
              : null;
          if (prior !== null && prior.change_cursor !== page.change_cursor) {
            request(null);
            return;
          }
          const rows = new Map(
            prior?.rows.map((row) => [rowId.current(row), row]) ?? [],
          );
          for (const row of page.rows) rows.set(rowId.current(row), row);
          store({
            runtime,
            key,
            data: { ...page, rows: Array.from(rows.values()) },
            error: null,
            pending: false,
          });
        },
        (error: unknown) => {
          if (live.current && revision === sequence.current) {
            const latest = current.current;
            store({
              runtime,
              key,
              data:
                latest?.runtime === runtime && latest.key === key
                  ? latest.data
                  : null,
              error,
              pending: false,
            });
          }
        },
      );
    },
    [key, runtime, store],
  );
  useEffect(() => {
    if (!enabled) return;
    live.current = true;
    let active = true;
    let queued = false;
    const release = runtime.subscribeChanged(() => {
      sequence.current += 1;
      if (queued) return;
      queued = true;
      queueMicrotask(() => {
        queued = false;
        if (active) request(null);
      });
    });
    request(null);
    return () => {
      active = false;
      live.current = false;
      sequence.current += 1;
      release();
    };
  }, [enabled, request, runtime]);
  const value = state?.runtime === runtime && state.key === key ? state : null;
  return {
    data: enabled ? (value?.data ?? null) : null,
    error: enabled ? (value?.error ?? null) : null,
    pending: enabled && (value?.pending ?? true),
    refresh: () => request(null),
    loadMore: () => {
      const next = current.current;
      if (
        next?.runtime === runtime &&
        next.key === key &&
        !next.pending &&
        next.data?.next_cursor != null
      )
        request(next.data.next_cursor);
    },
  };
}
