import { recordYichenDiagnostic } from "../diagnostics/yichen-diagnostics.js";

export type ComponentInstanceResource<T> = Readonly<{
  value: T;
  dispose: () => void | Promise<void>;
  /**
   * Instance services may defer their final release to the next microtask so
   * React replacement mounts can adopt the same owner. Ordinary resources
   * remain synchronous by default.
   */
  releasePolicy?: "deferred" | "immediate";
}>;

export type ComponentInstanceResourceLease<T> = Readonly<{
  value: T;
  release: () => void;
}>;

type ResourceEntry = {
  readonly componentId: string;
  readonly instanceId: string;
  readonly resourceId: string;
  readonly value: unknown;
  readonly dispose: () => void | Promise<void>;
  readonly releasePolicy: "deferred" | "immediate";
  readonly holders: Set<symbol>;
  handoffToken: symbol | null;
  handoffTimer: ReturnType<typeof globalThis.setTimeout> | null;
  releaseGeneration: number;
  releaseQueued: boolean;
  disposed: boolean;
};

type InstanceRetention = Readonly<{
  componentId: string;
  instanceId: string;
  token: symbol;
}>;

type DisposingResourceEntry = Readonly<{
  componentId: string;
  instanceId: string;
  token: symbol;
}> & {
  diagnosticReported: boolean;
  failed: boolean;
  timer: ReturnType<typeof globalThis.setTimeout> | null;
  timedOut: boolean;
};

const resources = new Map<string, ResourceEntry>();
const disposingResources = new Map<string, DisposingResourceEntry>();
const retainedInstances = new Map<string, InstanceRetention>();
const pendingCreations = new Map<
  string,
  Readonly<{ componentId: string; instanceId: string }>
>();

export const COMPONENT_INSTANCE_RESOURCE_HANDOFF_TIMEOUT_MS = 8_000;
export const COMPONENT_INSTANCE_RESOURCE_DISPOSE_TIMEOUT_MS = 1_000;
export const COMPONENT_INSTANCE_RESOURCE_MAX_PER_INSTANCE = 16;
export const COMPONENT_INSTANCE_RESOURCE_MAX_GLOBAL = 256;
export const COMPONENT_INSTANCE_RESOURCE_MAX_HOLDERS = 8;

export type ComponentInstanceResourceMetrics = Readonly<{
  activeEntries: number;
  disposeTimers: number;
  disposingEntries: number;
  entries: number;
  failedDisposals: number;
  handoffTimers: number;
  holders: number;
  pendingCreations: number;
  retainedEntries: number;
  timedOutDisposals: number;
}>;

export type ComponentInstanceResourceErrorCode =
  | "global_capacity_exceeded"
  | "holder_capacity_exceeded"
  | "instance_capacity_exceeded"
  | "invalid_factory_result"
  | "dispose_in_progress"
  | "reentrant_factory";

export class ComponentInstanceResourceError extends Error {
  readonly code: ComponentInstanceResourceErrorCode;

  constructor(code: ComponentInstanceResourceErrorCode) {
    super(`component.instance_resource.${code}`);
    this.name = "ComponentInstanceResourceError";
    this.code = code;
  }
}

export function isComponentInstanceResourceCapacityError(
  error: unknown,
): error is ComponentInstanceResourceError {
  return (
    error instanceof ComponentInstanceResourceError &&
    (error.code === "global_capacity_exceeded" ||
      error.code === "holder_capacity_exceeded" ||
      error.code === "instance_capacity_exceeded")
  );
}

/**
 * Owns one side-effect resource outside a projection tree while keeping its
 * lifetime bound to the component instance rather than a component global.
 */
export function acquireComponentInstanceResource<T>(
  componentId: string,
  instanceId: string,
  resourceId: string,
  create: () => ComponentInstanceResource<T>,
): ComponentInstanceResourceLease<T> {
  assertOwnerPart("componentId", componentId);
  assertOwnerPart("instanceId", instanceId);
  assertResourceId(resourceId);

  const key = resourceKey(componentId, instanceId, resourceId);
  if (disposingResources.has(key)) {
    throw new ComponentInstanceResourceError("dispose_in_progress");
  }
  let entry = resources.get(key);
  if (entry === undefined) {
    if (pendingCreations.has(key)) {
      throw new ComponentInstanceResourceError("reentrant_factory");
    }
    assertCreationCapacity(componentId, instanceId);
    pendingCreations.set(key, { componentId, instanceId });
    try {
      const created = create();
      if (
        created === null ||
        typeof created !== "object" ||
        typeof created.dispose !== "function" ||
        (created.releasePolicy !== undefined &&
          created.releasePolicy !== "deferred" &&
          created.releasePolicy !== "immediate")
      ) {
        throw new ComponentInstanceResourceError("invalid_factory_result");
      }
      entry = {
        componentId,
        instanceId,
        resourceId,
        value: created.value,
        dispose: created.dispose,
        releasePolicy: created.releasePolicy ?? "immediate",
        holders: new Set(),
        handoffToken: null,
        handoffTimer: null,
        releaseGeneration: 0,
        releaseQueued: false,
        disposed: false,
      };
      resources.set(key, entry);
    } finally {
      pendingCreations.delete(key);
    }
  } else {
    if (entry.holders.size >= COMPONENT_INSTANCE_RESOURCE_MAX_HOLDERS) {
      void recordYichenDiagnostic({
        code: "component.resource_capacity_exceeded",
        componentId,
        instanceId,
        causeCode: "component.resource_holder_capacity_reached",
      });
      throw new ComponentInstanceResourceError("holder_capacity_exceeded");
    }
    cancelDeferredRelease(entry);
    clearHandoffRetention(entry);
  }

  const holder = Symbol(resourceId);
  entry.holders.add(holder);
  thawComponentInstanceResources(componentId, instanceId);
  let released = false;
  return Object.freeze({
    value: entry.value as T,
    release: () => {
      if (released) return;
      released = true;
      entry?.holders.delete(holder);
      disposeIfUnowned(key, entry);
    },
  });
}

/**
 * Acquires one controller/service owner for an instance. Its final release is
 * deferred by one microtask so a replacement projection can adopt it without
 * constructing a competing side-effect tree.
 */
export function acquireComponentInstanceService<T>(
  componentId: string,
  instanceId: string,
  serviceId: string,
  create: () => ComponentInstanceResource<T>,
): ComponentInstanceResourceLease<T> {
  return acquireComponentInstanceResource(
    componentId,
    instanceId,
    serviceId,
    () => {
      const service = create();
      return {
        ...service,
        releasePolicy: "deferred",
      };
    },
  );
}

/** Retains currently owned resources across one host-controlled remount. */
export function retainComponentInstanceResourcesForHandoff(
  componentId: string,
  instanceId: string,
  timeoutMs = COMPONENT_INSTANCE_RESOURCE_HANDOFF_TIMEOUT_MS,
): void {
  assertOwnerPart("componentId", componentId);
  assertOwnerPart("instanceId", instanceId);
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1) {
    throw new Error("component.instance_resource.invalid_handoff_timeout");
  }
  retainedInstances.delete(instanceKey(componentId, instanceId));
  for (const [key, entry] of resources) {
    if (
      entry.componentId !== componentId ||
      entry.instanceId !== instanceId ||
      entry.disposed
    ) {
      continue;
    }
    clearHandoffRetention(entry);
    const token = Symbol("projection-handoff");
    entry.handoffToken = token;
    entry.handoffTimer = globalThis.setTimeout(() => {
      if (entry.handoffToken !== token) return;
      entry.handoffToken = null;
      entry.handoffTimer = null;
      disposeIfUnowned(key, entry);
    }, timeoutMs);
  }
}

/**
 * Pins every resource owned by one live instance without a time bound. This
 * represents an intentionally dormant instance, not a slow remount.
 */
export function retainComponentInstanceResources(
  componentId: string,
  instanceId: string,
): void {
  assertOwnerPart("componentId", componentId);
  assertOwnerPart("instanceId", instanceId);
  let ownsResource = false;
  for (const entry of resources.values()) {
    if (
      entry.componentId !== componentId ||
      entry.instanceId !== instanceId ||
      entry.disposed
    ) {
      continue;
    }
    ownsResource = true;
    clearHandoffRetention(entry);
  }
  if (!ownsResource) return;
  const key = instanceKey(componentId, instanceId);
  retainedInstances.set(key, {
    componentId,
    instanceId,
    token: Symbol(key),
  });
}

/** Clears a dormant-instance pin when a projection adopts the owner again. */
export function thawComponentInstanceResources(
  componentId: string,
  instanceId: string,
): void {
  assertOwnerPart("componentId", componentId);
  assertOwnerPart("instanceId", instanceId);
  if (!retainedInstances.delete(instanceKey(componentId, instanceId))) return;
  disposeUnownedInstanceResources(componentId, instanceId);
}

/** Clears both bounded transfer retention and an instance-level pin. */
export function releaseComponentInstanceResourceRetention(
  componentId: string,
  instanceId: string,
): void {
  assertOwnerPart("componentId", componentId);
  assertOwnerPart("instanceId", instanceId);
  retainedInstances.delete(instanceKey(componentId, instanceId));
  for (const entry of resources.values()) {
    if (entry.componentId === componentId && entry.instanceId === instanceId) {
      clearHandoffRetention(entry);
    }
  }
  disposeUnownedInstanceResources(componentId, instanceId);
}

export function componentInstanceResourceRetentionCount(): number {
  return retainedInstances.size;
}

/** Force-releases every resource after irreversible instance destruction. */
export function disposeComponentInstanceResources(instanceId: string): void {
  assertOwnerPart("instanceId", instanceId);
  for (const [key, retention] of retainedInstances) {
    if (retention.instanceId === instanceId) retainedInstances.delete(key);
  }
  for (const [key, entry] of resources) {
    if (entry.instanceId === instanceId) disposeEntry(key, entry);
  }
}

/** Clears every person-scoped frontend owner during identity/app teardown. */
export function disposeAllComponentInstanceResources(): void {
  retainedInstances.clear();
  for (const [key, entry] of resources) disposeEntry(key, entry);
}

export function componentInstanceResourceCount(
  componentId?: string,
  instanceId?: string,
): number {
  let count = 0;
  for (const entry of resources.values()) {
    if (
      (componentId === undefined || entry.componentId === componentId) &&
      (instanceId === undefined || entry.instanceId === instanceId)
    ) {
      count += 1;
    }
  }
  for (const entry of disposingResources.values()) {
    if (
      (componentId === undefined || entry.componentId === componentId) &&
      (instanceId === undefined || entry.instanceId === instanceId)
    ) {
      count += 1;
    }
  }
  return count;
}

export function componentInstanceResourceMetrics(): ComponentInstanceResourceMetrics {
  let handoffTimers = 0;
  let holders = 0;
  let retainedEntries = 0;
  let disposeTimers = 0;
  let failedDisposals = 0;
  let timedOutDisposals = 0;
  for (const entry of resources.values()) {
    holders += entry.holders.size;
    if (entry.handoffToken !== null) retainedEntries += 1;
    if (entry.handoffTimer !== null) handoffTimers += 1;
  }
  for (const entry of disposingResources.values()) {
    if (entry.timer !== null) disposeTimers += 1;
    if (entry.failed) failedDisposals += 1;
    if (entry.timedOut) timedOutDisposals += 1;
  }
  return Object.freeze({
    activeEntries: resources.size,
    disposeTimers,
    disposingEntries: disposingResources.size,
    entries: resources.size + disposingResources.size,
    failedDisposals,
    handoffTimers,
    holders,
    pendingCreations: pendingCreations.size,
    retainedEntries,
    timedOutDisposals,
  });
}

function assertCreationCapacity(componentId: string, instanceId: string): void {
  if (
    resources.size + disposingResources.size + pendingCreations.size >=
    COMPONENT_INSTANCE_RESOURCE_MAX_GLOBAL
  ) {
    void recordYichenDiagnostic({
      code: "component.resource_capacity_exceeded",
      componentId,
      instanceId,
      causeCode: "component.resource_global_capacity_reached",
    });
    throw new ComponentInstanceResourceError("global_capacity_exceeded");
  }
  let owned = 0;
  for (const entry of resources.values()) {
    if (entry.componentId === componentId && entry.instanceId === instanceId) {
      owned += 1;
    }
  }
  for (const owner of pendingCreations.values()) {
    if (owner.componentId === componentId && owner.instanceId === instanceId) {
      owned += 1;
    }
  }
  for (const entry of disposingResources.values()) {
    if (entry.componentId === componentId && entry.instanceId === instanceId) {
      owned += 1;
    }
  }
  if (owned >= COMPONENT_INSTANCE_RESOURCE_MAX_PER_INSTANCE) {
    void recordYichenDiagnostic({
      code: "component.resource_capacity_exceeded",
      componentId,
      instanceId,
      causeCode: "component.resource_instance_capacity_reached",
    });
    throw new ComponentInstanceResourceError("instance_capacity_exceeded");
  }
}

function disposeIfUnowned(key: string, entry: ResourceEntry | undefined): void {
  if (
    entry === undefined ||
    entry.disposed ||
    entry.holders.size > 0 ||
    entry.handoffToken !== null ||
    retainedInstances.has(instanceKey(entry.componentId, entry.instanceId))
  ) {
    return;
  }
  if (entry.releasePolicy === "deferred") {
    if (entry.releaseQueued) return;
    entry.releaseQueued = true;
    const generation = ++entry.releaseGeneration;
    queueMicrotask(() => {
      if (
        entry.disposed ||
        entry.releaseGeneration !== generation ||
        !entry.releaseQueued
      ) {
        return;
      }
      entry.releaseQueued = false;
      if (
        entry.holders.size > 0 ||
        entry.handoffToken !== null ||
        retainedInstances.has(instanceKey(entry.componentId, entry.instanceId))
      ) {
        return;
      }
      disposeEntry(key, entry);
    });
    return;
  }
  disposeEntry(key, entry);
}

function disposeEntry(key: string, entry: ResourceEntry): void {
  if (entry.disposed) return;
  entry.disposed = true;
  cancelDeferredRelease(entry);
  clearHandoffRetention(entry);
  entry.holders.clear();
  resources.delete(key);
  try {
    const result = entry.dispose();
    if (result !== undefined) {
      trackAsyncDisposal(key, entry, result);
    }
  } catch {
    const disposing = createDisposingEntry(key, entry);
    disposing.failed = true;
    disposingResources.set(key, disposing);
    reportDisposeFailure(disposing, "component.resource_dispose_threw");
  }
}

function disposeUnownedInstanceResources(
  componentId: string,
  instanceId: string,
): void {
  for (const [key, entry] of resources) {
    if (entry.componentId === componentId && entry.instanceId === instanceId) {
      disposeIfUnowned(key, entry);
    }
  }
}

function trackAsyncDisposal(
  key: string,
  entry: ResourceEntry,
  result: PromiseLike<void>,
): void {
  const disposing = createDisposingEntry(key, entry);
  disposing.timer = globalThis.setTimeout(() => {
    if (disposingResources.get(key)?.token !== disposing.token) return;
    disposing.timer = null;
    disposing.timedOut = true;
    reportDisposeFailure(disposing, "component.resource_dispose_timeout");
  }, COMPONENT_INSTANCE_RESOURCE_DISPOSE_TIMEOUT_MS);
  disposingResources.set(key, disposing);
  void Promise.resolve(result).then(
    () => settleAsyncDisposal(key, disposing),
    () => {
      disposing.failed = true;
      reportDisposeFailure(disposing, "component.resource_dispose_rejected");
      clearDisposeTimer(disposing);
    },
  );
}

function createDisposingEntry(
  key: string,
  entry: ResourceEntry,
): DisposingResourceEntry {
  return {
    componentId: entry.componentId,
    instanceId: entry.instanceId,
    token: Symbol(key),
    diagnosticReported: false,
    failed: false,
    timer: null,
    timedOut: false,
  };
}

function settleAsyncDisposal(
  key: string,
  disposing: DisposingResourceEntry,
): void {
  clearDisposeTimer(disposing);
  if (disposingResources.get(key)?.token === disposing.token) {
    disposingResources.delete(key);
  }
}

function clearDisposeTimer(disposing: DisposingResourceEntry): void {
  if (disposing.timer === null) return;
  globalThis.clearTimeout(disposing.timer);
  disposing.timer = null;
}

function reportDisposeFailure(
  disposing: DisposingResourceEntry,
  causeCode:
    | "component.resource_dispose_rejected"
    | "component.resource_dispose_threw"
    | "component.resource_dispose_timeout",
): void {
  if (disposing.diagnosticReported) return;
  disposing.diagnosticReported = true;
  void recordYichenDiagnostic({
    code: "component.resource_dispose_failed",
    componentId: disposing.componentId,
    instanceId: disposing.instanceId,
    causeCode,
  });
}

function clearHandoffRetention(entry: ResourceEntry): void {
  entry.handoffToken = null;
  if (entry.handoffTimer !== null) {
    globalThis.clearTimeout(entry.handoffTimer);
    entry.handoffTimer = null;
  }
}

function cancelDeferredRelease(entry: ResourceEntry): void {
  entry.releaseGeneration += 1;
  entry.releaseQueued = false;
}

function resourceKey(
  componentId: string,
  instanceId: string,
  resourceId: string,
): string {
  return `${componentId}\u0000${instanceId}\u0000${resourceId}`;
}

function instanceKey(componentId: string, instanceId: string): string {
  return `${componentId}\u0000${instanceId}`;
}

function assertOwnerPart(name: string, value: string): void {
  if (value.length < 1 || value.length > 192 || value.includes("\u0000")) {
    throw new Error(`component.instance_resource.invalid_${name}`);
  }
}

function assertResourceId(resourceId: string): void {
  if (
    resourceId.length < 3 ||
    resourceId.length > 128 ||
    !/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/u.test(resourceId)
  ) {
    throw new Error("component.instance_resource.invalid_resource_id");
  }
}
