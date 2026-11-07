import type {
  PlanningMutationAction,
  PlanningMutationResult,
  PlanningOperationReceipt,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly, PlanningRuntimePort } from "./api.js";

export type PlanningPendingOperation = Readonly<{
  mutationId: string;
  action: PlanningMutationAction;
  status: "running" | "uncertain" | "resolving";
  send: () => Promise<PlanningReadonly<PlanningMutationResult>>;
}>;

export type PlanningOperationResolution =
  | Readonly<{
      mutationId: string;
      status: "committed";
      receipt: PlanningReadonly<PlanningOperationReceipt>;
    }>
  | Readonly<{ mutationId: string; status: "rejected"; error: unknown }>;

const EMPTY: ReadonlyArray<PlanningPendingOperation> = Object.freeze([]);
type OperationState = {
  snapshot: ReadonlyArray<PlanningPendingOperation>;
  listeners: Set<() => void>;
  resolutionListeners: Set<(resolution: PlanningOperationResolution) => void>;
};
const states = new WeakMap<PlanningRuntimePort, OperationState>();
const closedScopes = new WeakSet<PlanningRuntimePort>();

function stateFor(runtime: PlanningRuntimePort): OperationState {
  let state = states.get(runtime);
  if (state === undefined) {
    state = {
      snapshot: EMPTY,
      listeners: new Set(),
      resolutionListeners: new Set(),
    };
    states.set(runtime, state);
  }
  return state;
}

function publish(
  state: OperationState,
  snapshot: ReadonlyArray<PlanningPendingOperation>,
) {
  state.snapshot = Object.freeze(snapshot);
  for (const listener of Array.from(state.listeners)) {
    if (!state.listeners.has(listener)) continue;
    try {
      listener();
    } catch {
      /* A metadata observer cannot change the write outcome. */
    }
  }
}

export function retainPlanningOperation(
  runtime: PlanningRuntimePort,
  operation: PlanningPendingOperation,
): PlanningPendingOperation {
  if (closedScopes.has(runtime)) return Object.freeze(operation);
  const state = stateFor(runtime);
  const prior = state.snapshot.find(
    (item) => item.mutationId === operation.mutationId,
  );
  if (prior !== undefined && prior.action !== operation.action)
    throw Object.assign(new Error("Planning mutation action changed"), {
      code: "planning.mutation_conflict",
    });
  const next = Object.freeze({
    ...prior,
    ...operation,
    status:
      operation.status === "running" &&
      (prior?.status === "uncertain" || prior?.status === "resolving")
        ? ("resolving" as const)
        : operation.status,
    send: prior?.send ?? operation.send,
  });
  publish(state, [
    ...state.snapshot.filter(
      (item) => item.mutationId !== operation.mutationId,
    ),
    next,
  ]);
  return next;
}

export function finishPlanningOperation(
  runtime: PlanningRuntimePort,
  mutationId: string,
  resolution?: PlanningOperationResolution,
): void {
  if (closedScopes.has(runtime)) return;
  const state = stateFor(runtime);
  const next = state.snapshot.filter((item) => item.mutationId !== mutationId);
  if (next.length === state.snapshot.length) return;
  publish(state, next);
  if (resolution === undefined) return;
  const result = Object.freeze(resolution);
  for (const listener of Array.from(state.resolutionListeners)) {
    if (!state.resolutionListeners.has(listener)) continue;
    try {
      listener(result);
    } catch {
      /* View teardown must not alter a committed result. */
    }
  }
}

export function clearPlanningOperations(runtime: PlanningRuntimePort): void {
  closedScopes.add(runtime);
  const state = states.get(runtime);
  if (state === undefined) return;
  publish(state, EMPTY);
  state.listeners.clear();
  state.resolutionListeners.clear();
  states.delete(runtime);
}

export function planningPendingOperations(
  runtime: PlanningRuntimePort,
): ReadonlyArray<PlanningPendingOperation> {
  if (closedScopes.has(runtime)) return EMPTY;
  return stateFor(runtime).snapshot;
}

export function subscribePlanningOperations(
  runtime: PlanningRuntimePort,
  listener: () => void,
): () => void {
  if (closedScopes.has(runtime)) return () => {};
  const state = stateFor(runtime);
  state.listeners.add(listener);
  return () => {
    state.listeners.delete(listener);
  };
}

export function subscribePlanningOperationResults(
  runtime: PlanningRuntimePort,
  listener: (resolution: PlanningOperationResolution) => void,
): () => void {
  if (closedScopes.has(runtime)) return () => {};
  const state = stateFor(runtime);
  state.resolutionListeners.add(listener);
  return () => {
    state.resolutionListeners.delete(listener);
  };
}
