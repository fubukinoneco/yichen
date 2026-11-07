import { useCallback, useEffect, useRef, useState } from "react";
import type { PlanningRuntimePort } from "./api.js";

type QueryState<Result> = Readonly<{
  runtime: PlanningRuntimePort;
  key: string;
  data: Result | null;
  error: unknown;
  pending: boolean;
  refreshIndex: number;
}>;

export function usePlanningQuery<Result>(
  runtime: PlanningRuntimePort,
  key: string,
  load: () => Promise<Result>,
  enabled = true,
  observeChanges = true,
): Readonly<{
  data: Result | null;
  error: unknown;
  pending: boolean;
  refresh: () => void;
}> {
  const [state, setState] = useState<QueryState<Result> | null>(null);
  const [refreshIndex, setRefreshIndex] = useState(0);
  const loader = useRef(load);
  loader.current = load;
  const sequence = useRef(0);
  const refresh = useCallback(() => setRefreshIndex((index) => index + 1), []);

  useEffect(() => {
    if (!enabled || !observeChanges) return;
    let live = true;
    let queued = false;
    const release = runtime.subscribeChanged(() => {
      sequence.current += 1;
      if (queued) return;
      queued = true;
      queueMicrotask(() => {
        queued = false;
        if (live) refresh();
      });
    });
    return () => {
      live = false;
      sequence.current += 1;
      release();
    };
  }, [enabled, observeChanges, refresh, runtime]);

  useEffect(() => {
    if (!enabled) return;
    let live = true;
    const request = ++sequence.current;
    setState((previous) => ({
      runtime,
      key,
      data:
        previous?.runtime === runtime && previous.key === key
          ? previous.data
          : null,
      error: null,
      pending: true,
      refreshIndex,
    }));
    void loader.current().then(
      (data) => {
        if (live && request === sequence.current)
          setState({
            runtime,
            key,
            data,
            error: null,
            pending: false,
            refreshIndex,
          });
      },
      (error: unknown) => {
        if (live && request === sequence.current)
          setState((previous) => ({
            runtime,
            key,
            data:
              previous?.runtime === runtime && previous.key === key
                ? previous.data
                : null,
            error,
            pending: false,
            refreshIndex,
          }));
      },
    );
    return () => {
      live = false;
    };
  }, [enabled, key, refreshIndex, runtime]);

  const current =
    state?.runtime === runtime && state.key === key ? state : null;
  return {
    data: enabled ? (current?.data ?? null) : null,
    error: enabled ? (current?.error ?? null) : null,
    pending:
      enabled && (current?.refreshIndex !== refreshIndex || current.pending),
    refresh,
  };
}
