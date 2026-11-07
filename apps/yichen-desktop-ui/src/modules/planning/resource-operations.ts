import type { PlanningRuntimePort } from "./api.js";
import {
  isPlanningDefiniteRejection,
  PlanningMutationUncertainError,
} from "./errors.js";

export type PlanningResourceReceipt = Readonly<{
  mutation_id: string;
  change_cursor: number;
  action?: string;
  operation?: string;
}>;
export type PlanningResourceSubmission = Readonly<{
  mutationId: string;
  operation: string;
  label: string;
  send: () => Promise<Readonly<{ receipt: PlanningResourceReceipt }>>;
  lookup: () => Promise<Readonly<{ receipt: PlanningResourceReceipt | null }>>;
}>;
export type PlanningResourceOperation = PlanningResourceSubmission &
  Readonly<{ status: "running" | "uncertain" | "resolving" }>;
export type PlanningResourceResolution =
  | Readonly<{
      mutationId: string;
      status: "committed";
      receipt: PlanningResourceReceipt;
    }>
  | Readonly<{ mutationId: string; status: "rejected"; error: unknown }>;

const EMPTY: ReadonlyArray<PlanningResourceOperation> = Object.freeze([]);
type State = {
  snapshot: ReadonlyArray<PlanningResourceOperation>;
  listeners: Set<() => void>;
  results: Set<(value: PlanningResourceResolution) => void>;
};
const scopes = new WeakMap<PlanningRuntimePort, State>();
const closed = new WeakSet<PlanningRuntimePort>();
function state(runtime: PlanningRuntimePort): State {
  let value = scopes.get(runtime);
  if (value === undefined) {
    value = { snapshot: EMPTY, listeners: new Set(), results: new Set() };
    scopes.set(runtime, value);
  }
  return value;
}
function publish(
  value: State,
  snapshot: ReadonlyArray<PlanningResourceOperation>,
) {
  value.snapshot = Object.freeze(snapshot);
  for (const listener of Array.from(value.listeners)) {
    if (!value.listeners.has(listener)) continue;
    try {
      listener();
    } catch {
      /* Metadata observers are isolated. */
    }
  }
}
function retain(
  runtime: PlanningRuntimePort,
  submission: PlanningResourceSubmission,
  status: PlanningResourceOperation["status"],
): PlanningResourceOperation {
  if (closed.has(runtime)) return { ...submission, status };
  const value = state(runtime);
  const prior = value.snapshot.find(
    (entry) => entry.mutationId === submission.mutationId,
  );
  if (prior !== undefined && prior.operation !== submission.operation)
    throw Object.assign(new Error("Planning operation changed"), {
      code: "planning.mutation_conflict",
    });
  const next = Object.freeze({
    ...(prior ?? submission),
    status:
      status === "running" && prior !== undefined
        ? ("resolving" as const)
        : status,
  });
  publish(value, [
    ...value.snapshot.filter((entry) => entry.mutationId !== next.mutationId),
    next,
  ]);
  return next;
}
function finish(
  runtime: PlanningRuntimePort,
  resolution: PlanningResourceResolution,
) {
  if (closed.has(runtime)) return;
  const value = state(runtime);
  const snapshot = value.snapshot.filter(
    (entry) => entry.mutationId !== resolution.mutationId,
  );
  if (snapshot.length === value.snapshot.length) return;
  publish(value, snapshot);
  for (const listener of Array.from(value.results)) {
    if (!value.results.has(listener)) continue;
    try {
      listener(resolution);
    } catch {
      /* A closed editor cannot alter a committed operation. */
    }
  }
}
function matches(
  submission: PlanningResourceSubmission,
  receipt: PlanningResourceReceipt | null,
): receipt is PlanningResourceReceipt {
  return (
    receipt !== null &&
    receipt.mutation_id === submission.mutationId &&
    (receipt.operation ?? receipt.action) === submission.operation
  );
}
export async function executePlanningResourceMutation(
  runtime: PlanningRuntimePort,
  submission: PlanningResourceSubmission,
): Promise<PlanningResourceReceipt> {
  const operation = retain(runtime, submission, "running");
  try {
    const value = await operation.send();
    if (!matches(operation, value.receipt))
      throw new Error("Planning receipt did not match the submitted operation");
    finish(runtime, {
      mutationId: operation.mutationId,
      status: "committed",
      receipt: value.receipt,
    });
    return value.receipt;
  } catch (error) {
    if (isPlanningDefiniteRejection(error)) {
      finish(runtime, {
        mutationId: operation.mutationId,
        status: "rejected",
        error,
      });
      throw error;
    }
    try {
      const value = await operation.lookup();
      if (matches(operation, value.receipt)) {
        finish(runtime, {
          mutationId: operation.mutationId,
          status: "committed",
          receipt: value.receipt,
        });
        return value.receipt;
      }
    } catch {
      /* An unavailable receipt is not evidence that the write failed. */
    }
    retain(runtime, operation, "uncertain");
    throw new PlanningMutationUncertainError(operation.mutationId, error);
  }
}
export async function lookupPlanningResourceOperation(
  runtime: PlanningRuntimePort,
  submission: PlanningResourceSubmission,
): Promise<PlanningResourceReceipt | null> {
  const operation = retain(runtime, submission, "resolving");
  try {
    const result = await operation.lookup();
    if (matches(operation, result.receipt)) {
      finish(runtime, {
        mutationId: operation.mutationId,
        status: "committed",
        receipt: result.receipt,
      });
      return result.receipt;
    }
    retain(runtime, operation, "uncertain");
    return null;
  } catch (error) {
    retain(runtime, operation, "uncertain");
    throw new PlanningMutationUncertainError(operation.mutationId, error);
  }
}
export function planningResourceOperations(
  runtime: PlanningRuntimePort,
): ReadonlyArray<PlanningResourceOperation> {
  return closed.has(runtime) ? EMPTY : state(runtime).snapshot;
}
export function subscribePlanningResourceOperations(
  runtime: PlanningRuntimePort,
  listener: () => void,
): () => void {
  if (closed.has(runtime)) return () => {};
  const value = state(runtime);
  value.listeners.add(listener);
  return () => value.listeners.delete(listener);
}
export function subscribePlanningResourceResults(
  runtime: PlanningRuntimePort,
  listener: (value: PlanningResourceResolution) => void,
): () => void {
  if (closed.has(runtime)) return () => {};
  const value = state(runtime);
  value.results.add(listener);
  return () => value.results.delete(listener);
}
export function clearPlanningResourceOperations(
  runtime: PlanningRuntimePort,
): void {
  closed.add(runtime);
  const value = scopes.get(runtime);
  if (value === undefined) return;
  publish(value, EMPTY);
  value.listeners.clear();
  value.results.clear();
  scopes.delete(runtime);
}
