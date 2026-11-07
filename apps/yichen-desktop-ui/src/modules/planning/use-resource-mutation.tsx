import { RefreshCw } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { PlanningRuntimePort } from "./api.js";
import {
  PlanningMutationUncertainError,
  planningErrorMessage,
} from "./errors.js";
import {
  executePlanningResourceMutation,
  lookupPlanningResourceOperation,
  type PlanningResourceOperation,
  type PlanningResourceReceipt,
  type PlanningResourceSubmission,
  planningResourceOperations,
  subscribePlanningResourceOperations,
  subscribePlanningResourceResults,
} from "./resource-operations.js";

export function usePlanningResourceMutation(runtime: PlanningRuntimePort) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const submission = useRef<PlanningResourceSubmission | null>(null);
  const callback = useRef<
    ((receipt: PlanningResourceReceipt) => void) | undefined
  >(undefined);
  const active = useRef(true);
  const running = useRef(false);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);
  useEffect(
    () =>
      subscribePlanningResourceResults(runtime, (result) => {
        if (
          !active.current ||
          running.current ||
          submission.current?.mutationId !== result.mutationId
        )
          return;
        submission.current = null;
        if (result.status === "committed") {
          setError(null);
          callback.current?.(result.receipt);
        } else setError(result.error);
      }),
    [runtime],
  );
  const execute = async (
    next: PlanningResourceSubmission,
    complete?: (receipt: PlanningResourceReceipt) => void,
  ) => {
    if (running.current || error instanceof PlanningMutationUncertainError)
      return;
    running.current = true;
    submission.current = next;
    callback.current = complete;
    setBusy(true);
    setError(null);
    try {
      const receipt = await executePlanningResourceMutation(runtime, next);
      if (active.current) {
        submission.current = null;
        setError(null);
        complete?.(receipt);
      }
    } catch (failure) {
      if (active.current) {
        setError(failure);
        if (!(failure instanceof PlanningMutationUncertainError))
          submission.current = null;
      }
    } finally {
      running.current = false;
      if (active.current) setBusy(false);
    }
  };
  const resolve = async (
    retry: boolean,
    selected?: PlanningResourceSubmission,
  ) => {
    const next = selected ?? submission.current;
    if (next === null || running.current) return;
    running.current = true;
    submission.current = next;
    setBusy(true);
    try {
      const receipt = retry
        ? await executePlanningResourceMutation(runtime, next)
        : await lookupPlanningResourceOperation(runtime, next);
      if (active.current && receipt !== null) {
        submission.current = null;
        setError(null);
        callback.current?.(receipt);
      } else if (active.current) {
        setError(
          new PlanningMutationUncertainError(
            next.mutationId,
            new Error("Planning receipt is not available"),
          ),
        );
      }
    } catch (failure) {
      if (active.current) setError(failure);
    } finally {
      running.current = false;
      if (active.current) setBusy(false);
    }
  };
  const uncertain = error instanceof PlanningMutationUncertainError;
  return {
    busy,
    error,
    uncertain,
    frozen: busy || uncertain,
    execute,
    lookup: () => resolve(false),
    lookupSubmission: (next: PlanningResourceSubmission) =>
      resolve(false, next),
    retry: () => resolve(true),
    clearError: () => {
      if (!running.current && !uncertain) setError(null);
    },
  };
}

export function PlanningResourceMutationFeedback({
  state,
}: Readonly<{ state: ReturnType<typeof usePlanningResourceMutation> }>) {
  if (state.error === null) return null;
  return (
    <div className="planning-resource-feedback">
      <p className="planning-error" role="alert">
        {planningErrorMessage(state.error)}
      </p>
      {state.uncertain ? (
        <div className="planning-actions">
          <button
            type="button"
            className="planning-button"
            disabled={state.busy}
            onClick={() => void state.lookup()}
          >
            <RefreshCw size={15} aria-hidden="true" />
            查询结果
          </button>
          <button
            type="button"
            className="planning-button"
            disabled={state.busy}
            onClick={() => void state.retry()}
          >
            重试同次操作
          </button>
        </div>
      ) : null}
    </div>
  );
}

export function PlanningResourcePendingView({
  runtime,
}: Readonly<{ runtime: PlanningRuntimePort }>) {
  const operations = useSyncExternalStore(
    (listener) => subscribePlanningResourceOperations(runtime, listener),
    () => planningResourceOperations(runtime),
    () => planningResourceOperations(runtime),
  );
  if (operations.every((operation) => operation.status === "running"))
    return null;
  return (
    <section className="planning-pending-operations" aria-label="待确认操作">
      <h3>待确认操作</h3>
      {operations
        .filter((operation) => operation.status !== "running")
        .map((operation) => (
          <PlanningResourcePendingOperation
            key={operation.mutationId}
            runtime={runtime}
            operation={operation}
          />
        ))}
    </section>
  );
}

function PlanningResourcePendingOperation({
  runtime,
  operation,
}: Readonly<{
  runtime: PlanningRuntimePort;
  operation: PlanningResourceOperation;
}>) {
  const state = usePlanningResourceMutation(runtime);
  const resolving = state.busy || operation.status !== "uncertain";
  return (
    <div className="planning-pending-operation">
      <strong>{operation.label}</strong>
      <code>{operation.mutationId}</code>
      <div className="planning-actions">
        <button
          type="button"
          className="planning-text-button"
          disabled={resolving}
          onClick={() =>
            void (state.uncertain ? state.retry() : state.execute(operation))
          }
        >
          重试同次操作
        </button>
        <button
          type="button"
          className="planning-text-button"
          disabled={resolving}
          onClick={() => void state.lookupSubmission(operation)}
        >
          查询结果
        </button>
      </div>
      {state.error !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(state.error)}
        </p>
      ) : null}
    </div>
  );
}
