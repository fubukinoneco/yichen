import type {
  DesktopWindowRecord,
  WindowManagerState,
} from "./window-state.js";
import { windowPresentation } from "./window-state.js";

export type ComponentRuntimeTarget = Readonly<{
  componentId: string;
  instanceId: string;
}>;

/**
 * Runtime activity follows desktop and minimized projections on the logical
 * desktop. Focus, z-order, preview surfaces and geometric occlusion are
 * deliberately absent from this policy.
 */
export function runningBrowserInstanceIds(
  state: WindowManagerState,
  desktopId = state.activeDesktopId,
): ReadonlyArray<string> {
  return uniqueSorted(
    runtimeLeaseProjections(state, desktopId)
      .filter(
        (window): window is Extract<DesktopWindowRecord, { kind: "browser" }> =>
          window.kind === "browser",
      )
      .map((window) => window.contextRef),
  );
}

export function runningComponentTargets(
  state: WindowManagerState,
  desktopId = state.activeDesktopId,
): ReadonlyArray<ComponentRuntimeTarget> {
  const targets = new Map<string, ComponentRuntimeTarget>();
  for (const window of runtimeLeaseProjections(state, desktopId)) {
    if (window.kind !== "component_view") continue;
    const key = componentRuntimeKey(window.componentId, window.instanceId);
    if (!targets.has(key)) {
      targets.set(key, {
        componentId: window.componentId,
        instanceId: window.instanceId,
      });
    }
  }
  return [...targets.values()].sort((left, right) =>
    componentRuntimeKey(left.componentId, left.instanceId).localeCompare(
      componentRuntimeKey(right.componentId, right.instanceId),
    ),
  );
}

export function browserExecutionSignature(state: WindowManagerState): string {
  return runningBrowserInstanceIds(state).join("\u0000");
}

export function componentRuntimeKey(
  componentId: string,
  instanceId: string,
): string {
  return `${componentId}\u0000${instanceId}`;
}

export function runtimeLeaseProjections(
  state: WindowManagerState,
  desktopId: string,
): ReadonlyArray<DesktopWindowRecord> {
  return state.windows.filter(
    (window) =>
      window.desktopId === desktopId && windowPresentation(window) !== "closed",
  );
}

function uniqueSorted(values: ReadonlyArray<string>): ReadonlyArray<string> {
  return [...new Set(values)].sort((left, right) => left.localeCompare(right));
}
