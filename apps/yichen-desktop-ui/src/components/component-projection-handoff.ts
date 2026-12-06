import { recordYichenDiagnostic } from "../diagnostics/yichen-diagnostics.js";
import {
  releaseComponentInstanceResourceRetention,
  retainComponentInstanceResources,
  retainComponentInstanceResourcesForHandoff,
} from "./component-instance-resource-owner.js";

export type ComponentProjectionTransitionReason =
  | "full_page_close"
  | "full_page_open"
  | "projection_close"
  | "projection_minimize"
  | "projection_expand"
  | "desktop_switch"
  | "instance_freeze"
  | "instance_thaw"
  | "instance_destroy"
  | "layout_restore"
  | "refresh"
  | "style_change"
  | "app_exit"
  | "identity_logout"
  | "unspecified";

export type ComponentProjectionExecutionDisposition =
  | "continue"
  | "pause"
  | "suspend";

export type ComponentProjectionResourceDisposition =
  | "transfer"
  | "retain_instance"
  | "release";

export type ComponentProjectionHandoffContext = Readonly<{
  executionDisposition?: ComponentProjectionExecutionDisposition;
  resourceDisposition: ComponentProjectionResourceDisposition | "preserve";
  reason: ComponentProjectionTransitionReason;
}>;

export type ComponentProjectionHandoffRequestContext =
  ComponentProjectionHandoffContext;

export type NormalizedComponentProjectionHandoffContext = Readonly<{
  executionDisposition: ComponentProjectionExecutionDisposition;
  resourceDisposition: ComponentProjectionResourceDisposition;
  reason: ComponentProjectionTransitionReason;
}>;

export type ComponentProjectionHandoffHandler = (
  context: NormalizedComponentProjectionHandoffContext,
) => void | Promise<void>;

export const COMPONENT_PROJECTION_HANDOFF_TIMEOUT_MS = 4_000;

type HandoffRegistration = Readonly<{
  token: symbol;
  handler: ComponentProjectionHandoffHandler;
  componentId: string;
  instanceId: string;
}>;

const registrations = new Map<string, HandoffRegistration>();
type HandoffFailureReport = {
  reported: boolean;
};

type HandoffOperation = {
  registrationToken: symbol;
  context: NormalizedComponentProjectionHandoffContext;
  promise: Promise<void>;
  quarantinedError: ComponentProjectionHandoffError | null;
  failureReport: HandoffFailureReport;
};

const operations = new Map<string, HandoffOperation>();

export function componentProjectionHandoffMetrics(): Readonly<{
  operations: number;
  quarantinedOperations: number;
  registrations: number;
}> {
  return Object.freeze({
    operations: operations.size,
    quarantinedOperations: [...operations.values()].filter(
      (operation) => operation.quarantinedError !== null,
    ).length,
    registrations: registrations.size,
  });
}

export class ComponentProjectionHandoffError extends Error {
  readonly code: "handler_failed" | "timeout";

  constructor(
    code: ComponentProjectionHandoffError["code"],
    options?: ErrorOptions,
  ) {
    super(`component.projection_handoff.${code}`, options);
    this.name = "ComponentProjectionHandoffError";
    this.code = code;
  }
}

/** Host-only registration. Author ports bind the owner ids before exposing it. */
export function registerComponentProjectionHandoff(
  componentId: string,
  instanceId: string,
  handler: ComponentProjectionHandoffHandler,
): () => void {
  const key = handoffKey(componentId, instanceId);
  const registration = { token: Symbol(key), handler, componentId, instanceId };
  registrations.set(key, registration);
  const previousOperation = operations.get(key);
  if (
    previousOperation !== undefined &&
    previousOperation.registrationToken !== registration.token
  ) {
    operations.delete(key);
  }
  return () => {
    if (registrations.get(key)?.token === registration.token) {
      registrations.delete(key);
      if (operations.get(key)?.registrationToken === registration.token) {
        operations.delete(key);
      }
    }
  };
}

export async function synchronizeAllComponentProjectionHandoffs(
  reason: "app_exit" | "identity_logout",
): Promise<void> {
  const owners = [...registrations.values()];
  const results = await Promise.allSettled(owners.map(({ componentId, instanceId }) =>
    synchronizeComponentProjectionHandoff(componentId, instanceId, COMPONENT_PROJECTION_HANDOFF_TIMEOUT_MS, {
      executionDisposition: "continue", resourceDisposition: "retain_instance", reason,
    })));
  const failure = results.find((result): result is PromiseRejectedResult => result.status === "rejected");
  if (failure) throw failure.reason;
}

/**
 * Waits for the currently mounted projection to publish its latest state.
 * Concurrent equivalent transitions share one flush. A final release arriving
 * behind a preserving flush is serialized as a second, stronger handoff.
 */
export async function synchronizeComponentProjectionHandoff(
  componentId: string,
  instanceId: string,
  timeoutMs = COMPONENT_PROJECTION_HANDOFF_TIMEOUT_MS,
  requestContext: ComponentProjectionHandoffRequestContext = Object.freeze({
    executionDisposition: "continue",
    resourceDisposition: "transfer",
    reason: "unspecified",
  }),
): Promise<void> {
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1) {
    void recordYichenDiagnostic({
      code: "component.handoff_timeout",
      componentId,
      instanceId,
    });
    throw new ComponentProjectionHandoffError("timeout");
  }
  const context = normalizeComponentProjectionHandoffContext(requestContext);
  const deadline = monotonicNow() + timeoutMs;
  const key = handoffKey(componentId, instanceId);
  let scheduledRegistrationToken: symbol | null = null;
  while (true) {
    const registration = registrations.get(key);
    if (registration === undefined) return;

    let operation = operations.get(key);
    if (scheduledRegistrationToken !== registration.token) {
      if (
        operation === undefined ||
        operation.registrationToken !== registration.token
      ) {
        operation = createHandoffOperation(registration, context);
        operations.set(key, operation);
        trackOperation(key, operation);
      } else if (operation.quarantinedError !== null) {
        throw operation.quarantinedError;
      } else if (!handoffContextsEqual(operation.context, context)) {
        operation = queueHandoffOperation(operation, registration, context);
        operations.set(key, operation);
        trackOperation(key, operation);
      }
      scheduledRegistrationToken = registration.token;
    } else if (operation === undefined) {
      return;
    } else if (operation.quarantinedError !== null) {
      throw operation.quarantinedError;
    }

    const remainingMs = Math.ceil(deadline - monotonicNow());
    try {
      await waitForHandoff(operation.promise, remainingMs);
    } catch (error) {
      const handoffError =
        error instanceof ComponentProjectionHandoffError
          ? error
          : new ComponentProjectionHandoffError("handler_failed", {
              cause: error,
            });
      if (
        handoffError.code === "timeout" &&
        operations.get(key) === operation
      ) {
        operation.quarantinedError = handoffError;
      }
      reportHandoffFailure(operation, handoffError, componentId, instanceId);
      throw handoffError;
    }
    const latestRegistration = registrations.get(key);
    if (latestRegistration === undefined) return;
    if (latestRegistration.token !== operation.registrationToken) {
      scheduledRegistrationToken = null;
      continue;
    }
    const latest = operations.get(key);
    if (latest === undefined) return;
    if (latest === operation) return;
  }
}

function createHandoffOperation(
  registration: HandoffRegistration,
  context: NormalizedComponentProjectionHandoffContext,
): HandoffOperation {
  return {
    registrationToken: registration.token,
    context,
    promise: Promise.resolve().then(() => registration.handler(context)),
    quarantinedError: null,
    failureReport: { reported: false },
  };
}

function queueHandoffOperation(
  previous: HandoffOperation,
  registration: HandoffRegistration,
  context: NormalizedComponentProjectionHandoffContext,
): HandoffOperation {
  const operation: HandoffOperation = {
    registrationToken: registration.token,
    context,
    promise: Promise.resolve(),
    quarantinedError: null,
    failureReport: previous.failureReport,
  };
  operation.promise = previous.promise.then(() => {
    const quarantine = previous.quarantinedError ?? operation.quarantinedError;
    if (quarantine !== null) throw quarantine;
    return registration.handler(context);
  });
  return operation;
}

function reportHandoffFailure(
  operation: HandoffOperation,
  error: ComponentProjectionHandoffError,
  componentId: string,
  instanceId: string,
): void {
  if (operation.failureReport.reported) return;
  operation.failureReport.reported = true;
  void recordYichenDiagnostic({
    code:
      error.code === "timeout"
        ? "component.handoff_timeout"
        : "component.handoff_failed",
    componentId,
    instanceId,
  });
}

function trackOperation(key: string, operation: HandoffOperation): void {
  void operation.promise
    .finally(() => {
      if (operations.get(key) === operation) operations.delete(key);
    })
    .catch(() => undefined);
}

/** Keeps the host transition itself behind the completed handoff boundary. */
export async function runComponentProjectionTransition<T>(
  componentId: string,
  instanceId: string,
  operation: () => T | Promise<T>,
  options:
    | number
    | Readonly<{
        timeoutMs?: number;
        executionDisposition?: ComponentProjectionExecutionDisposition;
        preserveInstanceResources?: boolean;
        reason?: ComponentProjectionTransitionReason;
        resourceDisposition?: ComponentProjectionResourceDisposition;
      }> = COMPONENT_PROJECTION_HANDOFF_TIMEOUT_MS,
): Promise<T> {
  const timeoutMs =
    typeof options === "number"
      ? options
      : (options.timeoutMs ?? COMPONENT_PROJECTION_HANDOFF_TIMEOUT_MS);
  const reason =
    typeof options === "number"
      ? "unspecified"
      : (options.reason ?? "unspecified");
  const legacyPreserve =
    typeof options !== "number" && options.preserveInstanceResources === true;
  const resourceDisposition =
    typeof options !== "number" && options.resourceDisposition !== undefined
      ? options.resourceDisposition
      : legacyPreserve
        ? preservedResourceDisposition(reason)
        : defaultResourceDisposition(reason);
  const executionDisposition =
    typeof options !== "number" && options.executionDisposition !== undefined
      ? options.executionDisposition
      : defaultExecutionDisposition(resourceDisposition, reason);
  const context: NormalizedComponentProjectionHandoffContext = Object.freeze({
    executionDisposition,
    resourceDisposition,
    reason,
  });
  await synchronizeComponentProjectionHandoff(
    componentId,
    instanceId,
    timeoutMs,
    context,
  );
  if (resourceDisposition === "transfer") {
    retainComponentInstanceResourcesForHandoff(componentId, instanceId);
  } else if (resourceDisposition === "retain_instance") {
    retainComponentInstanceResources(componentId, instanceId);
  } else {
    releaseComponentInstanceResourceRetention(componentId, instanceId);
  }
  return operation();
}

export function normalizeComponentProjectionHandoffContext(
  context: ComponentProjectionHandoffRequestContext,
): NormalizedComponentProjectionHandoffContext {
  const resourceDisposition =
    context.resourceDisposition === "preserve"
      ? preservedResourceDisposition(context.reason)
      : context.resourceDisposition;
  return Object.freeze({
    executionDisposition:
      context.executionDisposition ??
      defaultExecutionDisposition(resourceDisposition, context.reason),
    resourceDisposition,
    reason: context.reason,
  });
}

function defaultExecutionDisposition(
  resourceDisposition: ComponentProjectionResourceDisposition,
  reason: ComponentProjectionTransitionReason,
): ComponentProjectionExecutionDisposition {
  if (resourceDisposition === "release") return "suspend";
  if (reason === "projection_close" || reason === "instance_freeze") {
    return "suspend";
  }
  if (reason === "projection_minimize") return "continue";
  if (
    resourceDisposition === "retain_instance" ||
    reason === "desktop_switch"
  ) {
    return "pause";
  }
  return "continue";
}

function defaultResourceDisposition(
  reason: ComponentProjectionTransitionReason,
): ComponentProjectionResourceDisposition {
  if (
    reason === "projection_close" ||
    reason === "projection_minimize" ||
    reason === "instance_freeze" ||
    reason === "desktop_switch"
  ) {
    return "retain_instance";
  }
  if (
    reason === "full_page_close" ||
    reason === "full_page_open" ||
    reason === "projection_expand" ||
    reason === "instance_thaw" ||
    reason === "layout_restore" ||
    reason === "refresh" ||
    reason === "style_change"
  ) {
    return "transfer";
  }
  return "release";
}

function preservedResourceDisposition(
  reason: ComponentProjectionTransitionReason,
): ComponentProjectionResourceDisposition {
  const disposition = defaultResourceDisposition(reason);
  return disposition === "release" ? "transfer" : disposition;
}

function handoffContextsEqual(
  left: NormalizedComponentProjectionHandoffContext,
  right: NormalizedComponentProjectionHandoffContext,
): boolean {
  return (
    left.executionDisposition === right.executionDisposition &&
    left.resourceDisposition === right.resourceDisposition &&
    left.reason === right.reason
  );
}

async function waitForHandoff(
  operation: Promise<void>,
  timeoutMs: number,
): Promise<void> {
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1) {
    throw new ComponentProjectionHandoffError("timeout");
  }
  let timer: ReturnType<typeof globalThis.setTimeout> | null = null;
  const timeout = new Promise<never>((_resolve, reject) => {
    timer = globalThis.setTimeout(
      () => reject(new ComponentProjectionHandoffError("timeout")),
      timeoutMs,
    );
  });
  try {
    await Promise.race([operation, timeout]);
  } catch (error) {
    if (error instanceof ComponentProjectionHandoffError) throw error;
    throw new ComponentProjectionHandoffError("handler_failed", {
      cause: error,
    });
  } finally {
    if (timer !== null) globalThis.clearTimeout(timer);
  }
}

function handoffKey(componentId: string, instanceId: string): string {
  if (componentId.length === 0 || instanceId.length === 0) {
    throw new Error("component projection handoff owner is required");
  }
  return `${componentId}\u0000${instanceId}`;
}

function monotonicNow(): number {
  return globalThis.performance?.now() ?? Date.now();
}
