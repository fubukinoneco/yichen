import type {
  ComponentSummary,
  ComponentViewBinding,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { DesktopWindowRecord } from "../windows/window-state.js";

export type ComponentProjectionWindow = Extract<
  DesktopWindowRecord,
  { kind: "component_view" }
>;

export type ComponentFullPageResolution =
  | Readonly<{
      status: "resolved";
      viewId: string;
      viewportStyleId: string;
    }>
  | Readonly<{
      status: "unsupported";
      reason:
        | "component_mismatch"
        | "current_view_unknown"
        | "current_view_not_window"
        | "full_page_unavailable"
        | "full_page_ambiguous"
        | "default_style_unavailable";
    }>;

export type ComponentFullPageSession = Readonly<{
  windowId: string;
  bindingId: string;
  componentId: string;
  instanceId: string;
  logicalDesktopId: string;
  originalViewId: string;
  originalViewportStyleId: string;
  fullPageViewId: string;
  fullPageViewportStyleId: string;
}>;

export type ComponentProjectionActivation = (
  instanceId: string,
  expectedInstanceRevision: number,
  viewId: string,
  logicalDesktopId: string,
  viewportStyleId: string,
) => Promise<ComponentViewBinding>;

/** Resolves a full-page host only inside the current view's declared surface. */
export function resolveComponentFullPageProjection(
  window: ComponentProjectionWindow,
  component: ComponentSummary,
): ComponentFullPageResolution {
  if (component.component_id !== window.componentId) {
    return { status: "unsupported", reason: "component_mismatch" };
  }
  const current = component.views.find(
    (view) => view.view_id === window.viewId,
  );
  if (current === undefined) {
    return { status: "unsupported", reason: "current_view_unknown" };
  }
  if (current.kind !== "window") {
    return { status: "unsupported", reason: "current_view_not_window" };
  }
  const candidates = component.views.filter(
    (view) =>
      view.surface_id === current.surface_id && view.kind === "full_page",
  );
  if (candidates.length === 0) {
    return { status: "unsupported", reason: "full_page_unavailable" };
  }
  if (candidates.length !== 1) {
    return { status: "unsupported", reason: "full_page_ambiguous" };
  }
  const target = candidates[0];
  if (target === undefined) {
    return { status: "unsupported", reason: "full_page_unavailable" };
  }
  const style = component.viewport_styles.find(
    (candidate) =>
      candidate.viewport_style_id === target.default_viewport_style_id,
  );
  if (
    style === undefined ||
    !style.supported_view_ids.includes(target.view_id)
  ) {
    return { status: "unsupported", reason: "default_style_unavailable" };
  }
  return {
    status: "resolved",
    viewId: target.view_id,
    viewportStyleId: target.default_viewport_style_id,
  };
}

export async function activateComponentFullPageProjection(
  window: ComponentProjectionWindow,
  resolution: Extract<ComponentFullPageResolution, { status: "resolved" }>,
  expectedInstanceRevision: number,
  activate: ComponentProjectionActivation,
): Promise<
  Readonly<{ binding: ComponentViewBinding; session: ComponentFullPageSession }>
> {
  const binding = await activate(
    window.instanceId,
    expectedInstanceRevision,
    resolution.viewId,
    window.desktopId,
    resolution.viewportStyleId,
  );
  assertProjectedBinding(
    binding,
    window,
    resolution.viewId,
    resolution.viewportStyleId,
    "full_page",
  );
  return {
    binding,
    session: {
      windowId: window.id,
      bindingId: window.bindingId,
      componentId: window.componentId,
      instanceId: window.instanceId,
      logicalDesktopId: window.desktopId,
      originalViewId: window.viewId,
      originalViewportStyleId: window.viewportStyleId,
      fullPageViewId: resolution.viewId,
      fullPageViewportStyleId: resolution.viewportStyleId,
    },
  };
}

export async function restoreComponentWindowProjection(
  session: ComponentFullPageSession,
  expectedInstanceRevision: number,
  activate: ComponentProjectionActivation,
): Promise<ComponentViewBinding> {
  const binding = await activate(
    session.instanceId,
    expectedInstanceRevision,
    session.originalViewId,
    session.logicalDesktopId,
    session.originalViewportStyleId,
  );
  if (
    binding.state !== "active" ||
    binding.binding_id !== session.bindingId ||
    binding.instance_id !== session.instanceId ||
    binding.logical_desktop_id !== session.logicalDesktopId ||
    binding.view_id !== session.originalViewId ||
    binding.viewport_style_id !== session.originalViewportStyleId ||
    binding.view_kind !== "window"
  ) {
    throw new Error("component.full_page_restore_binding_mismatch");
  }
  return binding;
}

export class ComponentFullPageOperationGate {
  #generation = 0;
  #phase: "idle" | "opening" | "open" | "closing" = "idle";
  #windowId: string | null = null;

  isIdle(): boolean {
    return this.#phase === "idle";
  }

  beginOpen(windowId: string): number | null {
    if (this.#phase !== "idle") return null;
    this.#phase = "opening";
    this.#windowId = windowId;
    this.#generation += 1;
    return this.#generation;
  }

  commitOpen(token: number): boolean {
    if (!this.#matches(token, "opening")) return false;
    this.#phase = "open";
    return true;
  }

  abortOpen(token: number): void {
    if (this.#matches(token, "opening")) this.#reset();
  }

  beginClose(windowId: string): number | null {
    if (this.#phase !== "open" || this.#windowId !== windowId) return null;
    this.#phase = "closing";
    this.#generation += 1;
    return this.#generation;
  }

  commitClose(token: number): boolean {
    if (!this.#matches(token, "closing")) return false;
    this.#reset();
    return true;
  }

  abortClose(token: number): void {
    if (this.#matches(token, "closing")) this.#phase = "open";
  }

  isCurrent(token: number, phase: "opening" | "closing"): boolean {
    return this.#matches(token, phase);
  }

  invalidate(): void {
    this.#generation += 1;
    this.#reset();
  }

  #matches(token: number, phase: "opening" | "closing"): boolean {
    return this.#generation === token && this.#phase === phase;
  }

  #reset(): void {
    this.#phase = "idle";
    this.#windowId = null;
  }
}

function assertProjectedBinding(
  binding: ComponentViewBinding,
  window: ComponentProjectionWindow,
  viewId: string,
  viewportStyleId: string,
  viewKind: ComponentViewBinding["view_kind"],
): void {
  if (
    binding.state !== "active" ||
    binding.binding_id !== window.bindingId ||
    binding.instance_id !== window.instanceId ||
    binding.logical_desktop_id !== window.desktopId ||
    binding.view_id !== viewId ||
    binding.viewport_style_id !== viewportStyleId ||
    binding.view_kind !== viewKind
  ) {
    throw new Error("component.full_page_binding_mismatch");
  }
}
