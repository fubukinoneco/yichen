import { runtimeLeaseProjections } from "./runtime-projection-policy.js";
import type {
  DesktopWindowRecord,
  WindowManagerState,
} from "./window-state.js";

export type RuntimeLeaseTarget = Readonly<{
  kind: "browser" | "component" | "module";
  definitionId: string;
  instanceId: string;
}>;

export type RuntimeLeaseTargetResolver = (
  window: DesktopWindowRecord,
) => RuntimeLeaseTarget | null;

export type IntrinsicRuntimeLease = Readonly<{
  sourceId: string;
  target: RuntimeLeaseTarget;
}>;

export type RuntimeLease = Readonly<{
  target: RuntimeLeaseTarget;
  sourceIds: ReadonlyArray<string>;
}>;

export type RuntimeLeaseSnapshot = ReadonlyArray<RuntimeLease>;

export type RuntimeLeaseTransition = Readonly<{
  target: RuntimeLeaseTarget;
  previousSourceIds: ReadonlyArray<string>;
  nextSourceIds: ReadonlyArray<string>;
}>;

export type RuntimeLeasePlan = Readonly<{
  acquired: ReadonlyArray<RuntimeLeaseTransition>;
  retained: ReadonlyArray<RuntimeLeaseTransition>;
  /** Retained owners whose contributing projection/intrinsic sources changed. */
  transferred: ReadonlyArray<RuntimeLeaseTransition>;
  released: ReadonlyArray<RuntimeLeaseTransition>;
}>;

export type RuntimeLeaseSnapshotOptions = Readonly<{
  desktopId?: string;
  resolveTarget?: RuntimeLeaseTargetResolver;
  intrinsicLeases?: ReadonlyArray<IntrinsicRuntimeLease>;
}>;

/**
 * Resolves only generic components and the browser module. Other modules must
 * opt in through their registry-backed resolver or an intrinsic lease; the
 * coordinator deliberately contains no module-specific lifecycle exceptions.
 */
export function defaultRuntimeLeaseTarget(
  window: DesktopWindowRecord,
): RuntimeLeaseTarget | null {
  if (window.kind === "component_view") {
    return {
      kind: "component",
      definitionId: window.componentId,
      instanceId: window.instanceId,
    };
  }
  if (window.kind === "browser") {
    return {
      kind: "browser",
      definitionId: "system.browser",
      instanceId: window.contextRef,
    };
  }
  return null;
}

/**
 * Produces the complete desired lease set in one pass. A target shared by
 * several projections is represented once, so a desktop transfer cannot
 * create a transient zero-lease state for that instance.
 */
export function deriveRuntimeLeaseSnapshot(
  state: WindowManagerState,
  options: RuntimeLeaseSnapshotOptions = {},
): RuntimeLeaseSnapshot {
  const resolveTarget = options.resolveTarget ?? defaultRuntimeLeaseTarget;
  const leases = new Map<
    string,
    { target: RuntimeLeaseTarget; sourceIds: Set<string> }
  >();

  for (const window of runtimeLeaseProjections(
    state,
    options.desktopId ?? state.activeDesktopId,
  )) {
    const target = resolveTarget(window);
    if (target === null) continue;
    addLease(leases, target, `projection:${window.desktopId}:${window.id}`);
  }
  for (const lease of options.intrinsicLeases ?? []) {
    addLease(leases, lease.target, `intrinsic:${lease.sourceId}`);
  }

  return [...leases.values()]
    .sort((left, right) =>
      runtimeLeaseTargetKey(left.target).localeCompare(
        runtimeLeaseTargetKey(right.target),
      ),
    )
    .map((lease) => ({
      target: lease.target,
      sourceIds: [...lease.sourceIds].sort((left, right) =>
        left.localeCompare(right),
      ),
    }));
}

/**
 * Diffs complete snapshots, not reducer actions. Callers acquire/resume first,
 * keep retained targets untouched, then freeze released targets. This file
 * never owns or disposes component resources.
 */
export function planRuntimeLeaseTransition(
  previous: RuntimeLeaseSnapshot,
  next: RuntimeLeaseSnapshot,
): RuntimeLeasePlan {
  const previousByKey = new Map(
    previous.map((lease) => [runtimeLeaseTargetKey(lease.target), lease]),
  );
  const nextByKey = new Map(
    next.map((lease) => [runtimeLeaseTargetKey(lease.target), lease]),
  );
  const acquired: RuntimeLeaseTransition[] = [];
  const retained: RuntimeLeaseTransition[] = [];
  const transferred: RuntimeLeaseTransition[] = [];
  const released: RuntimeLeaseTransition[] = [];

  for (const [key, nextLease] of nextByKey) {
    const previousLease = previousByKey.get(key);
    const transition = {
      target: nextLease.target,
      previousSourceIds: previousLease?.sourceIds ?? [],
      nextSourceIds: nextLease.sourceIds,
    };
    if (previousLease === undefined) {
      acquired.push(transition);
    } else {
      retained.push(transition);
      if (!sameSources(previousLease.sourceIds, nextLease.sourceIds)) {
        transferred.push(transition);
      }
    }
  }
  for (const [key, previousLease] of previousByKey) {
    if (nextByKey.has(key)) continue;
    released.push({
      target: previousLease.target,
      previousSourceIds: previousLease.sourceIds,
      nextSourceIds: [],
    });
  }

  return { acquired, retained, transferred, released };
}

export function runtimeLeaseTargetKey(target: RuntimeLeaseTarget): string {
  return `${target.kind}\u0000${target.definitionId}\u0000${target.instanceId}`;
}

function addLease(
  leases: Map<string, { target: RuntimeLeaseTarget; sourceIds: Set<string> }>,
  target: RuntimeLeaseTarget,
  sourceId: string,
): void {
  const key = runtimeLeaseTargetKey(target);
  const current = leases.get(key);
  if (current === undefined) {
    leases.set(key, { target, sourceIds: new Set([sourceId]) });
    return;
  }
  current.sourceIds.add(sourceId);
}

function sameSources(
  left: ReadonlyArray<string>,
  right: ReadonlyArray<string>,
): boolean {
  return (
    left.length === right.length &&
    left.every((sourceId, index) => sourceId === right[index])
  );
}
