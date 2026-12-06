import { useCallback, useEffect, useRef, useState } from "react";
import type { PlanningListResult } from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly, PlanningRuntimePort } from "./api.js";

type ListState = Readonly<{
  runtime: PlanningRuntimePort;
  key: string;
  data: PlanningReadonly<PlanningListResult> | null;
  error: unknown;
  pending: boolean;
}>;

export function usePlanningList(
  runtime: PlanningRuntimePort,
  key: string,
  load: (
    cursor: string | null,
  ) => Promise<PlanningReadonly<PlanningListResult>>,
  enabled = true,
): Readonly<{
  data: PlanningReadonly<PlanningListResult> | null;
  error: unknown;
  pending: boolean;
  refresh: () => void;
  loadMore: () => void;
}> {
  const [state, setState] = useState<ListState | null>(null);
  const loader = useRef(load);
  loader.current = load;
  const sequence = useRef(0);
  const live = useRef(false);
  const currentState = useRef(state);
  currentState.current = state;
  const store = useCallback((value: ListState) => {
    currentState.current = value;
    setState(value);
  }, []);

  const request = useCallback(
    (cursor: string | null): void => {
      const requestSequence = ++sequence.current;
      const previous = currentState.current;
      store({
        runtime,
        key,
        data:
          previous?.runtime === runtime && previous.key === key
            ? previous.data
            : null,
        error: null,
        pending: true,
      });
      void loader.current(cursor).then(
        (result) => {
          if (!live.current || requestSequence !== sequence.current) return;
          const latest = currentState.current;
          const prior =
            cursor !== null && latest?.runtime === runtime && latest.key === key
              ? latest.data
              : null;
          if (prior !== null && prior.change_cursor !== result.change_cursor) {
            request(null);
            return;
          }
          const items = new Map(
            prior?.items.map((item) => [item.item_id, item]) ?? [],
          );
          for (const item of result.items) items.set(item.item_id, item);
          const progress = new Map(
            prior?.task_progress.map((value) => [value.task_id, value]) ?? [],
          );
          for (const value of result.task_progress)
            progress.set(value.task_id, value);
          store({
            runtime,
            key,
            data: {
              ...result,
              items: Array.from(items.values()),
              task_progress: Array.from(progress.values()),
            },
            error: null,
            pending: false,
          });
        },
        (error: unknown) => {
          if (live.current && requestSequence === sequence.current) {
            const latest = currentState.current;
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

  const current =
    state?.runtime === runtime && state.key === key ? state : null;
  return {
    data: enabled ? (current?.data ?? null) : null,
    error: enabled ? (current?.error ?? null) : null,
    pending: enabled && (current?.pending ?? true),
    refresh: () => request(null),
    loadMore: () => {
      const value = currentState.current;
      if (
        value?.runtime === runtime &&
        value.key === key &&
        !value.pending &&
        value.data?.next_cursor != null
      )
        request(value.data.next_cursor);
    },
  };
}
