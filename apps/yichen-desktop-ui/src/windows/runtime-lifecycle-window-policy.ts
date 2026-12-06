import type { RuntimeLeaseTarget } from "./runtime-lease-coordinator.js";
import type { RuntimeLifecycleKey } from "./runtime-lifecycle-adapter.js";
import {
  type RuntimeLifecyclePolicy,
  type RuntimeLifecycleRegistration,
  resolveModuleLifecycleRegistrationForWindowKind,
  resolveRuntimeLifecycleRegistration,
} from "./runtime-lifecycle-registry.js";
import type { DesktopWindowRecord } from "./window-state.js";
import { windowPresentation } from "./window-state.js";

export type RuntimeLifecycleWindowResolution = Readonly<{
  key: RuntimeLifecycleKey;
  registration: RuntimeLifecycleRegistration;
}>;

export type RuntimeLifecycleHostEffects = "connected" | "disconnected";

/** Resolves component and module windows exclusively through generated declarations. */
export function resolveRuntimeLifecycleWindow(
  window: DesktopWindowRecord,
): RuntimeLifecycleWindowResolution | null {
  if (window.kind === "component_view") {
    const registration = resolveRuntimeLifecycleRegistration(
      "component",
      window.componentId,
    );
    return registration === null
      ? null
      : {
          registration,
          key: {
            kind: "component",
            subjectId: registration.canonicalSubjectId,
            ownerId: window.instanceId,
          },
        };
  }

  const registration =
    window.kind === "fixed_module"
      ? resolveRuntimeLifecycleRegistration("module", window.contextRef)
      : resolveModuleLifecycleRegistrationForWindowKind(window.kind);
  if (registration === null) return null;
  return {
    registration,
    key: {
      kind: "module",
      subjectId: registration.canonicalSubjectId,
      ownerId:
        registration.policy.executionOwner === "projection_leases"
          ? window.contextRef
          : registration.canonicalSubjectId,
    },
  };
}

export function runtimeLifecyclePolicyForWindow(
  window: DesktopWindowRecord,
): RuntimeLifecyclePolicy | null {
  return resolveRuntimeLifecycleWindow(window)?.registration.policy ?? null;
}

/** Maps only projection-leased subjects into the generic lease coordinator. */
export function runtimeLeaseTargetForWindow(
  window: DesktopWindowRecord,
): RuntimeLeaseTarget | null {
  const resolution = resolveRuntimeLifecycleWindow(window);
  if (
    resolution === null ||
    resolution.registration.policy.executionOwner !== "projection_leases"
  ) {
    return null;
  }
  return {
    kind:
      window.kind === "browser"
        ? "browser"
        : resolution.key.kind === "component"
          ? "component"
          : "module",
    definitionId: resolution.key.subjectId,
    instanceId: resolution.key.ownerId,
  };
}

/**
 * Application/module-owned runtimes stay connected when their projection is
 * closed or inactive. Projection-leased subjects disconnect their effects.
 */
export function runtimeLifecycleHostEffectsForWindow(
  window: DesktopWindowRecord,
  activeDesktopId: string,
): RuntimeLifecycleHostEffects {
  const presentation = windowPresentation(window);
  if (
    window.desktopId === activeDesktopId &&
    (presentation === "desktop" || presentation === "minimized")
  ) {
    return "connected";
  }
  const policy = runtimeLifecyclePolicyForWindow(window);
  return policy !== null && policy.executionOwner !== "projection_leases"
    ? "connected"
    : "disconnected";
}
