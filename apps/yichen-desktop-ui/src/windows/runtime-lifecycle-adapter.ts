import {
  type ComponentInstanceResourceMetrics,
  componentInstanceResourceMetrics,
  disposeComponentInstanceResources,
} from "../components/component-instance-resource-owner.js";
import {
  type ComponentProjectionTransitionReason,
  runComponentProjectionTransition,
} from "../components/component-projection-handoff.js";
import {
  type RuntimeLifecycleRegistration,
  type RuntimeLifecycleSubjectKind,
  resolveRuntimeLifecycleRegistration,
} from "./runtime-lifecycle-registry.js";

export type RuntimeLifecycleKey = Readonly<{
  kind: RuntimeLifecycleSubjectKind;
  subjectId: string;
  ownerId: string;
}>;

export type CanonicalRuntimeLifecycleKey = Readonly<{
  kind: RuntimeLifecycleSubjectKind;
  subjectId: string;
  ownerId: string;
}>;

export type RuntimeExecutionBudget = "running" | "frozen";

export type RuntimePresentationBudget =
  | "active"
  | "parked"
  | "preview"
  | "detached"
  | "unloaded";

export type RuntimeResourcePressure = "normal" | "constrained" | "critical";

export type RuntimeLifecycleTransitionReason =
  | "projection_open"
  | "projection_minimize"
  | "projection_expand"
  | "projection_close"
  | "desktop_switch"
  | "layout_restore"
  | "preview_open"
  | "preview_close"
  | "memory_pressure"
  | "instance_destroy"
  | "host_shutdown"
  | "reconcile";

export type RuntimeLifecycleTransitionContext = Readonly<{
  generation: number;
  reason: RuntimeLifecycleTransitionReason;
}>;

export type RuntimeLifecycleAdapterContext = Readonly<{
  generation: number;
  key: CanonicalRuntimeLifecycleKey;
  reason: RuntimeLifecycleTransitionReason;
}>;

/**
 * Optional runtime hooks. The adapter never owns resources: it only asks the
 * existing component/module owner to change execution or presentation cost.
 */
export type RuntimeLifecycleAdapter = Readonly<{
  setExecutionBudget?: (
    budget: RuntimeExecutionBudget,
    context: RuntimeLifecycleAdapterContext,
  ) => void | Promise<void>;
  setPresentationBudget?: (
    surfaceId: string,
    budget: RuntimePresentationBudget,
    context: RuntimeLifecycleAdapterContext,
  ) => void | Promise<void>;
  trimRecomputableResources?: (
    pressure: RuntimeResourcePressure,
    context: RuntimeLifecycleAdapterContext,
  ) => void | Promise<void>;
  destroy?: (context: RuntimeLifecycleAdapterContext) => void | Promise<void>;
}>;

export type RuntimeLifecycleApplyResult =
  | "applied"
  | "deferred"
  | "stale"
  | "unsupported";

export type RuntimeLifecycleAdapterMetrics = Readonly<{
  adapters: number;
  failedOperations: number;
  owners: number;
  pendingOperations: number;
  pendingTargets: number;
  surfaces: number;
}>;

export type ComponentRuntimeLifecyclePort = Readonly<{
  freeze: () => void | Promise<void>;
  thaw: () => void | Promise<void>;
  destroy?: () => void | Promise<void>;
  setPresentationBudget?: RuntimeLifecycleAdapter["setPresentationBudget"];
  trimRecomputableResources?: RuntimeLifecycleAdapter["trimRecomputableResources"];
}>;

export type ReloadingSurfaceRuntimeLifecyclePort = Readonly<{
  setExecutionBudget?: RuntimeLifecycleAdapter["setExecutionBudget"];
  setPresentationBudget?: RuntimeLifecycleAdapter["setPresentationBudget"];
  unloadSurface: (
    context: RuntimeLifecycleAdapterContext,
  ) => void | Promise<void>;
  destroy?: RuntimeLifecycleAdapter["destroy"];
}>;

type AdapterRegistration = Readonly<{
  adapter: RuntimeLifecycleAdapter;
  token: symbol;
}>;

type DesiredTarget<T> = Readonly<{
  context: RuntimeLifecycleTransitionContext;
  value: T;
}>;

type AppliedTarget<T> = Readonly<{
  adapterToken: symbol;
  generation: number;
  value: T;
}>;

type SurfaceState = {
  applied: AppliedTarget<RuntimePresentationBudget> | null;
  desired: DesiredTarget<RuntimePresentationBudget> | null;
};

type OwnerState = {
  readonly key: CanonicalRuntimeLifecycleKey;
  adapter: AdapterRegistration | null;
  executionApplied: AppliedTarget<RuntimeExecutionBudget> | null;
  executionDesired: DesiredTarget<RuntimeExecutionBudget> | null;
  pressureApplied: AppliedTarget<RuntimeResourcePressure> | null;
  pressureDesired: DesiredTarget<RuntimeResourcePressure> | null;
  readonly surfaces: Map<string, SurfaceState>;
  destroyApplied: AppliedTarget<"destroy"> | null;
  destroyDesired: DesiredTarget<"destroy"> | null;
  tail: Promise<void>;
  pendingOperations: number;
  failedOperations: number;
};

const owners = new Map<string, OwnerState>();

export class RuntimeLifecycleAdapterError extends Error {
  readonly code:
    | "generation_conflict"
    | "invalid_generation"
    | "invalid_owner_id"
    | "invalid_surface_id"
    | "subject_not_registered";

  constructor(code: RuntimeLifecycleAdapterError["code"]) {
    super(`runtime.lifecycle_adapter.${code}`);
    this.name = "RuntimeLifecycleAdapterError";
    this.code = code;
  }
}

export function canonicalRuntimeLifecycleKey(
  key: RuntimeLifecycleKey,
): CanonicalRuntimeLifecycleKey {
  assertOwnerId(key.ownerId);
  const registration = resolveRuntimeLifecycleRegistration(
    key.kind,
    key.subjectId,
  );
  if (registration === null) {
    throw new RuntimeLifecycleAdapterError("subject_not_registered");
  }
  return Object.freeze({
    kind: registration.subjectKind,
    subjectId: registration.canonicalSubjectId,
    ownerId: key.ownerId,
  });
}

export function runtimeLifecycleRegistrationForKey(
  key: RuntimeLifecycleKey,
): RuntimeLifecycleRegistration {
  const registration = resolveRuntimeLifecycleRegistration(
    key.kind,
    key.subjectId,
  );
  if (registration === null) {
    throw new RuntimeLifecycleAdapterError("subject_not_registered");
  }
  assertOwnerId(key.ownerId);
  return registration;
}

/** Replacing an adapter is token-safe; a stale unregister cannot remove it. */
export function registerRuntimeLifecycleAdapter(
  key: RuntimeLifecycleKey,
  adapter: RuntimeLifecycleAdapter,
): () => void {
  const state = ownerState(key);
  const registration: AdapterRegistration = Object.freeze({
    adapter,
    token: Symbol(runtimeLifecycleOwnerKey(state.key)),
  });
  state.adapter = registration;
  state.executionApplied = null;
  state.pressureApplied = null;
  state.destroyApplied = null;
  for (const surface of state.surfaces.values()) surface.applied = null;
  replayDesiredTargets(state);
  return () => {
    if (state.adapter?.token !== registration.token) return;
    state.adapter = null;
    state.executionApplied = null;
    state.pressureApplied = null;
    state.destroyApplied = null;
    for (const surface of state.surfaces.values()) surface.applied = null;
    pruneOwnerState(state);
  };
}

export function reconcileRuntimeExecutionBudget(
  key: RuntimeLifecycleKey,
  budget: RuntimeExecutionBudget,
  context: RuntimeLifecycleTransitionContext,
): Promise<RuntimeLifecycleApplyResult> {
  assertTransitionContext(context);
  const state = ownerState(key);
  if (state.destroyDesired !== null) return Promise.resolve("stale");
  const accepted = acceptDesiredTarget(state.executionDesired, budget, context);
  if (accepted === "stale") return Promise.resolve("stale");
  state.executionDesired = { value: budget, context };
  if (state.adapter === null) return Promise.resolve("deferred");
  return enqueueExecution(state, state.executionDesired);
}

export function reconcileRuntimePresentationBudget(
  key: RuntimeLifecycleKey,
  surfaceId: string,
  budget: RuntimePresentationBudget,
  context: RuntimeLifecycleTransitionContext,
): Promise<RuntimeLifecycleApplyResult> {
  assertSurfaceId(surfaceId);
  assertTransitionContext(context);
  const state = ownerState(key);
  if (state.destroyDesired !== null) return Promise.resolve("stale");
  const surface = state.surfaces.get(surfaceId) ?? {
    desired: null,
    applied: null,
  };
  state.surfaces.set(surfaceId, surface);
  const accepted = acceptDesiredTarget(surface.desired, budget, context);
  if (accepted === "stale") return Promise.resolve("stale");
  surface.desired = { value: budget, context };
  if (state.adapter === null) return Promise.resolve("deferred");
  return enqueuePresentation(state, surfaceId, surface.desired);
}

export function reconcileRuntimeResourcePressure(
  key: RuntimeLifecycleKey,
  pressure: RuntimeResourcePressure,
  context: RuntimeLifecycleTransitionContext,
): Promise<RuntimeLifecycleApplyResult> {
  assertTransitionContext(context);
  const state = ownerState(key);
  if (state.destroyDesired !== null) return Promise.resolve("stale");
  const accepted = acceptDesiredTarget(
    state.pressureDesired,
    pressure,
    context,
  );
  if (accepted === "stale") return Promise.resolve("stale");
  state.pressureDesired = { value: pressure, context };
  if (state.adapter === null) return Promise.resolve("deferred");
  return enqueuePressure(state, state.pressureDesired);
}

export function destroyRuntimeLifecycleOwner(
  key: RuntimeLifecycleKey,
  context: RuntimeLifecycleTransitionContext,
): Promise<RuntimeLifecycleApplyResult> {
  assertTransitionContext(context);
  const state = ownerState(key);
  const accepted = acceptDesiredTarget(
    state.destroyDesired,
    "destroy",
    context,
  );
  if (accepted === "stale") return Promise.resolve("stale");
  state.destroyDesired = { value: "destroy", context };
  state.executionDesired = null;
  state.pressureDesired = null;
  state.surfaces.clear();
  if (state.adapter === null) return Promise.resolve("deferred");
  return enqueueDestroy(state, state.destroyDesired);
}

/** Forgets one detached/unloaded surface after its host is irreversibly gone. */
export async function releaseRuntimePresentationSurfaceState(
  key: RuntimeLifecycleKey,
  surfaceId: string,
): Promise<void> {
  assertSurfaceId(surfaceId);
  const state = owners.get(
    runtimeLifecycleOwnerKey(canonicalRuntimeLifecycleKey(key)),
  );
  if (state === undefined) return;
  await state.tail;
  state.surfaces.delete(surfaceId);
  pruneOwnerState(state);
}

/** Waits for all queued calls for one owner, including desired-state replay. */
export async function synchronizeRuntimeLifecycleAdapter(
  key: RuntimeLifecycleKey,
): Promise<void> {
  const state = owners.get(
    runtimeLifecycleOwnerKey(canonicalRuntimeLifecycleKey(key)),
  );
  await state?.tail;
}

/**
 * Drops coordinator bookkeeping after an owner is irreversibly destroyed.
 * An installed adapter must unregister first so a live owner cannot be lost.
 */
export async function releaseRuntimeLifecycleOwnerState(
  key: RuntimeLifecycleKey,
): Promise<void> {
  const canonical = canonicalRuntimeLifecycleKey(key);
  const mapKey = runtimeLifecycleOwnerKey(canonical);
  const state = owners.get(mapKey);
  if (state === undefined) return;
  await state.tail;
  if (state.adapter !== null) {
    throw new Error("runtime.lifecycle_adapter.owner_still_registered");
  }
  owners.delete(mapKey);
}

export function runtimeLifecycleAdapterMetrics(): RuntimeLifecycleAdapterMetrics {
  let adapters = 0;
  let failedOperations = 0;
  let pendingOperations = 0;
  let pendingTargets = 0;
  let surfaces = 0;
  for (const state of owners.values()) {
    if (state.adapter !== null) adapters += 1;
    failedOperations += state.failedOperations;
    pendingOperations += state.pendingOperations;
    if (
      state.executionDesired !== null &&
      !isCurrentTargetApplied(
        state.executionDesired,
        state.executionApplied,
        state.adapter,
      )
    ) {
      pendingTargets += 1;
    }
    if (
      state.pressureDesired !== null &&
      !isCurrentTargetApplied(
        state.pressureDesired,
        state.pressureApplied,
        state.adapter,
      )
    ) {
      pendingTargets += 1;
    }
    if (
      state.destroyDesired !== null &&
      !isCurrentTargetApplied(
        state.destroyDesired,
        state.destroyApplied,
        state.adapter,
      )
    ) {
      pendingTargets += 1;
    }
    for (const surface of state.surfaces.values()) {
      surfaces += 1;
      if (
        surface.desired !== null &&
        !isCurrentTargetApplied(surface.desired, surface.applied, state.adapter)
      ) {
        pendingTargets += 1;
      }
    }
  }
  return Object.freeze({
    adapters,
    failedOperations,
    owners: owners.size,
    pendingOperations,
    pendingTargets,
    surfaces,
  });
}

/**
 * Standard components keep their established handoff and instance-resource
 * owners. This adapter only translates the coordinator's execution budget.
 */
export function createComponentRuntimeLifecycleAdapter(
  componentId: string,
  instanceId: string,
  port: ComponentRuntimeLifecyclePort,
): RuntimeLifecycleAdapter {
  const key = canonicalRuntimeLifecycleKey({
    kind: "component",
    subjectId: componentId,
    ownerId: instanceId,
  });
  if (key.subjectId !== componentId) {
    throw new Error("runtime.lifecycle_adapter.component_alias_invalid");
  }
  return Object.freeze({
    setExecutionBudget: (budget, context) =>
      runComponentProjectionTransition(
        componentId,
        instanceId,
        budget === "running" ? port.thaw : port.freeze,
        {
          executionDisposition: budget === "running" ? "continue" : "suspend",
          resourceDisposition:
            budget === "running" ? "transfer" : "retain_instance",
          reason: componentTransitionReason(context.reason, budget),
        },
      ),
    ...(port.setPresentationBudget === undefined
      ? {}
      : { setPresentationBudget: port.setPresentationBudget }),
    ...(port.trimRecomputableResources === undefined
      ? {}
      : { trimRecomputableResources: port.trimRecomputableResources }),
    ...(port.destroy === undefined
      ? {}
      : {
          destroy: async (context: RuntimeLifecycleAdapterContext) => {
            await runComponentProjectionTransition(
              componentId,
              instanceId,
              port.destroy as () => void | Promise<void>,
              {
                executionDisposition: "suspend",
                // Keep the reversible owner until backend destruction commits.
                resourceDisposition: "retain_instance",
                reason: "instance_destroy",
              },
            );
            disposeComponentInstanceResources(instanceId);
            void context;
          },
        }),
  });
}

/**
 * Browser-like modules retain their logical instance on desktop switches but
 * discard the native surface only for the explicit `unloaded` budget.
 */
export function createReloadingSurfaceRuntimeLifecycleAdapter(
  key: RuntimeLifecycleKey,
  port: ReloadingSurfaceRuntimeLifecyclePort,
): RuntimeLifecycleAdapter {
  const registration = runtimeLifecycleRegistrationForKey(key);
  if (registration.policy.closeBehavior !== "freeze_reload_surface") {
    throw new Error("runtime.lifecycle_adapter.reload_policy_required");
  }
  return Object.freeze({
    ...(port.setExecutionBudget === undefined
      ? {}
      : { setExecutionBudget: port.setExecutionBudget }),
    setPresentationBudget: async (surfaceId, budget, context) => {
      if (budget === "unloaded") {
        await port.unloadSurface(context);
        return;
      }
      await port.setPresentationBudget?.(surfaceId, budget, context);
    },
    ...(port.destroy === undefined ? {} : { destroy: port.destroy }),
  });
}

/** Exposes existing owner metrics without introducing another resource owner. */
export function componentRuntimeResourceMetrics(): ComponentInstanceResourceMetrics {
  return componentInstanceResourceMetrics();
}

function ownerState(key: RuntimeLifecycleKey): OwnerState {
  const canonical = canonicalRuntimeLifecycleKey(key);
  const mapKey = runtimeLifecycleOwnerKey(canonical);
  let state = owners.get(mapKey);
  if (state !== undefined) return state;
  state = {
    key: canonical,
    adapter: null,
    executionApplied: null,
    executionDesired: null,
    pressureApplied: null,
    pressureDesired: null,
    surfaces: new Map(),
    destroyApplied: null,
    destroyDesired: null,
    tail: Promise.resolve(),
    pendingOperations: 0,
    failedOperations: 0,
  };
  owners.set(mapKey, state);
  return state;
}

function replayDesiredTargets(state: OwnerState): void {
  if (state.destroyDesired !== null) {
    void enqueueDestroy(state, state.destroyDesired).catch(() => undefined);
    return;
  }
  if (state.executionDesired !== null) {
    void enqueueExecution(state, state.executionDesired).catch(() => undefined);
  }
  if (state.pressureDesired !== null) {
    void enqueuePressure(state, state.pressureDesired).catch(() => undefined);
  }
  for (const [surfaceId, surface] of state.surfaces) {
    if (surface.desired !== null) {
      void enqueuePresentation(state, surfaceId, surface.desired).catch(
        () => undefined,
      );
    }
  }
}

function enqueueDestroy(
  state: OwnerState,
  desired: DesiredTarget<"destroy">,
): Promise<RuntimeLifecycleApplyResult> {
  return enqueue(state, async () => {
    if (!desiredTargetMatches(state.destroyDesired, desired)) return "stale";
    const registration = state.adapter;
    if (registration === null) return "deferred";
    if (
      appliedTargetMatches(state.destroyApplied, desired, registration.token)
    ) {
      return "applied";
    }
    const hook = registration.adapter.destroy;
    if (hook === undefined) return "unsupported";
    await hook(adapterContext(state.key, desired.context));
    if (
      state.adapter?.token !== registration.token ||
      !desiredTargetMatches(state.destroyDesired, desired)
    ) {
      return "stale";
    }
    state.destroyApplied = appliedTarget(desired, registration.token);
    return "applied";
  });
}

function enqueueExecution(
  state: OwnerState,
  desired: DesiredTarget<RuntimeExecutionBudget>,
): Promise<RuntimeLifecycleApplyResult> {
  return enqueue(state, async () => {
    if (!desiredTargetMatches(state.executionDesired, desired)) return "stale";
    const registration = state.adapter;
    if (registration === null) return "deferred";
    if (
      appliedTargetMatches(state.executionApplied, desired, registration.token)
    ) {
      return "applied";
    }
    const hook = registration.adapter.setExecutionBudget;
    if (hook === undefined) return "unsupported";
    await hook(desired.value, adapterContext(state.key, desired.context));
    if (
      state.adapter?.token !== registration.token ||
      !desiredTargetMatches(state.executionDesired, desired)
    ) {
      return "stale";
    }
    state.executionApplied = appliedTarget(desired, registration.token);
    return "applied";
  });
}

function enqueuePresentation(
  state: OwnerState,
  surfaceId: string,
  desired: DesiredTarget<RuntimePresentationBudget>,
): Promise<RuntimeLifecycleApplyResult> {
  return enqueue(state, async () => {
    const surface = state.surfaces.get(surfaceId);
    if (
      surface === undefined ||
      !desiredTargetMatches(surface.desired, desired)
    ) {
      return "stale";
    }
    const registration = state.adapter;
    if (registration === null) return "deferred";
    if (appliedTargetMatches(surface.applied, desired, registration.token)) {
      return "applied";
    }
    const hook = registration.adapter.setPresentationBudget;
    if (hook === undefined) return "unsupported";
    await hook(
      surfaceId,
      desired.value,
      adapterContext(state.key, desired.context),
    );
    if (
      state.adapter?.token !== registration.token ||
      !desiredTargetMatches(surface.desired, desired)
    ) {
      return "stale";
    }
    surface.applied = appliedTarget(desired, registration.token);
    return "applied";
  });
}

function enqueuePressure(
  state: OwnerState,
  desired: DesiredTarget<RuntimeResourcePressure>,
): Promise<RuntimeLifecycleApplyResult> {
  return enqueue(state, async () => {
    if (!desiredTargetMatches(state.pressureDesired, desired)) return "stale";
    const registration = state.adapter;
    if (registration === null) return "deferred";
    if (
      appliedTargetMatches(state.pressureApplied, desired, registration.token)
    ) {
      return "applied";
    }
    const hook = registration.adapter.trimRecomputableResources;
    if (hook === undefined) return "unsupported";
    await hook(desired.value, adapterContext(state.key, desired.context));
    if (
      state.adapter?.token !== registration.token ||
      !desiredTargetMatches(state.pressureDesired, desired)
    ) {
      return "stale";
    }
    state.pressureApplied = appliedTarget(desired, registration.token);
    return "applied";
  });
}

function enqueue(
  state: OwnerState,
  operation: () => Promise<RuntimeLifecycleApplyResult>,
): Promise<RuntimeLifecycleApplyResult> {
  state.pendingOperations += 1;
  const result = state.tail.then(operation);
  state.tail = result.then(
    () => {
      state.pendingOperations -= 1;
      pruneOwnerState(state);
    },
    () => {
      state.pendingOperations -= 1;
      state.failedOperations += 1;
    },
  );
  return result;
}

function acceptDesiredTarget<T>(
  current: DesiredTarget<T> | null,
  value: T,
  context: RuntimeLifecycleTransitionContext,
): "accepted" | "stale" {
  if (current === null || context.generation > current.context.generation) {
    return "accepted";
  }
  if (context.generation < current.context.generation) return "stale";
  if (current.value !== value || current.context.reason !== context.reason) {
    throw new RuntimeLifecycleAdapterError("generation_conflict");
  }
  return "accepted";
}

function desiredTargetMatches<T>(
  current: DesiredTarget<T> | null,
  expected: DesiredTarget<T>,
): boolean {
  return (
    current !== null &&
    current.value === expected.value &&
    current.context.generation === expected.context.generation &&
    current.context.reason === expected.context.reason
  );
}

function appliedTargetMatches<T>(
  applied: AppliedTarget<T> | null,
  desired: DesiredTarget<T>,
  adapterToken: symbol,
): boolean {
  return (
    applied !== null &&
    applied.adapterToken === adapterToken &&
    applied.generation === desired.context.generation &&
    applied.value === desired.value
  );
}

function isCurrentTargetApplied<T>(
  desired: DesiredTarget<T>,
  applied: AppliedTarget<T> | null,
  adapter: AdapterRegistration | null,
): boolean {
  return (
    adapter !== null && appliedTargetMatches(applied, desired, adapter.token)
  );
}

function appliedTarget<T>(
  desired: DesiredTarget<T>,
  adapterToken: symbol,
): AppliedTarget<T> {
  return {
    adapterToken,
    generation: desired.context.generation,
    value: desired.value,
  };
}

function adapterContext(
  key: CanonicalRuntimeLifecycleKey,
  context: RuntimeLifecycleTransitionContext,
): RuntimeLifecycleAdapterContext {
  return Object.freeze({ ...context, key });
}

function componentTransitionReason(
  reason: RuntimeLifecycleTransitionReason,
  budget: RuntimeExecutionBudget,
): ComponentProjectionTransitionReason {
  if (reason === "instance_destroy") return "instance_destroy";
  if (budget === "running") return "instance_thaw";
  return reason === "desktop_switch" ? "desktop_switch" : "instance_freeze";
}

function runtimeLifecycleOwnerKey(key: CanonicalRuntimeLifecycleKey): string {
  return `${key.kind}\u0000${key.subjectId}\u0000${key.ownerId}`;
}

function pruneOwnerState(state: OwnerState): void {
  if (
    state.adapter !== null ||
    state.executionDesired !== null ||
    state.pressureDesired !== null ||
    state.surfaces.size > 0 ||
    state.pendingOperations > 0 ||
    state.destroyDesired !== null
  ) {
    return;
  }
  owners.delete(runtimeLifecycleOwnerKey(state.key));
}

function assertTransitionContext(
  context: RuntimeLifecycleTransitionContext,
): void {
  if (!Number.isSafeInteger(context.generation) || context.generation < 0) {
    throw new RuntimeLifecycleAdapterError("invalid_generation");
  }
}

function assertOwnerId(ownerId: string): void {
  if (
    ownerId.length < 1 ||
    ownerId.length > 192 ||
    ownerId.includes("\u0000")
  ) {
    throw new RuntimeLifecycleAdapterError("invalid_owner_id");
  }
}

function assertSurfaceId(surfaceId: string): void {
  if (
    surfaceId.length < 1 ||
    surfaceId.length > 192 ||
    surfaceId.includes("\u0000")
  ) {
    throw new RuntimeLifecycleAdapterError("invalid_surface_id");
  }
}
