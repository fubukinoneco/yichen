import { LoaderCircle } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { BrowserSurfaceBounds, BrowserSurfaceRegion } from "../../../../.tmp/yichen-contracts/index.js";
import { desktopNativeSurfaceLayout } from "./browser/browser-window-view.js";

export type ComponentLocalBundleSurfaceState = Readonly<{
  surface_ref: string;
  surface_session_id: string;
  source_generation: number;
  native_state: "initializing" | "ready" | "failed";
  renderer_mounted: boolean;
}>;

export type ComponentLocalBundleSurfaceHost = Readonly<{
  open(request: Readonly<{
    binding_id: string;
    expected_binding_revision: number;
    surface_session_id: string;
  }>): Promise<ComponentLocalBundleSurfaceState>;
  subscribe(listener: (state: ComponentLocalBundleSurfaceState) => void): Promise<() => void>;
  layout(request: Readonly<{
    surface_ref: string;
    surface_session_id: string;
    bounds: BrowserSurfaceBounds;
    visible_regions: readonly BrowserSurfaceRegion[];
    visible: boolean;
  }>): Promise<void>;
  focus(surfaceRef: string, surfaceSessionId: string): Promise<void>;
  hide(surfaceRef: string, surfaceSessionId: string): Promise<void>;
}>;

let installedHost: ComponentLocalBundleSurfaceHost | null = null;
const hostListeners = new Set<() => void>();
const subscribeHost = (listener: () => void) => { hostListeners.add(listener); return () => { hostListeners.delete(listener); }; };
const readHost = () => installedHost;

/** Trusted desktop assembly only; user bundles never import or bind this host. */
export function bindComponentLocalBundleSurfaceHost(host: ComponentLocalBundleSurfaceHost): () => void {
  if (installedHost !== null) throw new Error("component.local_bundle.surface_host_already_bound");
  installedHost = host;
  for (const listener of hostListeners) listener();
  return () => {
    if (installedHost !== host) return;
    installedHost = null;
    for (const listener of hostListeners) listener();
  };
}

/** No author code or bundle bytes enter the main-window React renderer. */
export function ComponentLocalBundleSurface({ bindingId, bindingRevision, componentId, instanceId }: Readonly<{
  bindingId: string;
  bindingRevision: number;
  componentId: string;
  instanceId: string;
}>) {
  const host = useSyncExternalStore(subscribeHost, readHost, () => null);
  const element = useRef<HTMLDivElement>(null);
  const [state, setState] = useState<ComponentLocalBundleSurfaceState | null>(null);
  const [failed, setFailed] = useState(false);
  const displayed = useRef<ComponentLocalBundleSurfaceState | null>(null);

  useEffect(() => {
    setState(null); setFailed(host === null); displayed.current = null;
    if (host === null) return;
    let stopped = false;
    let unsubscribe: (() => void) | undefined;
    let surface: ComponentLocalBundleSurfaceState | undefined;
    let early: ComponentLocalBundleSurfaceState | undefined;
    const session = crypto.randomUUID();
    const accept = (value: ComponentLocalBundleSurfaceState) => {
      if (stopped || value.surface_session_id !== session) return;
      if (surface === undefined) { early = value; return; }
      if (value.surface_ref !== surface.surface_ref || value.source_generation !== surface.source_generation) return;
      if (displayed.current?.native_state === "failed") return;
      if (displayed.current?.native_state === "ready" && value.native_state === "initializing") return;
      displayed.current = value; setState(value); setFailed(value.native_state === "failed");
    };
    void (async () => {
      try {
        unsubscribe = await host.subscribe(accept);
        if (stopped) { unsubscribe(); return; }
        surface = await host.open({ binding_id: bindingId, expected_binding_revision: bindingRevision, surface_session_id: session });
        if (surface.surface_session_id !== session || surface.surface_ref.length === 0
          || !Number.isSafeInteger(surface.source_generation) || surface.source_generation < 1)
          throw new Error("component.local_bundle.surface_response_invalid");
        if (stopped) { await host.hide(surface.surface_ref, session); return; }
        accept(surface);
        if (early !== undefined) accept(early);
      } catch { if (!stopped) setFailed(true); }
    })();
    return () => {
      stopped = true; unsubscribe?.();
      if (surface !== undefined) void host.hide(surface.surface_ref, session).catch(() => undefined);
      // Display detachment does not retire an instance, Task, store or owner service.
    };
  }, [bindingId, bindingRevision, host]);

  useEffect(() => {
    const node = element.current;
    if (node === null || host === null || state === null || state.native_state === "failed") return;
    const captured = state;
    let stopped = false;
    let frame: number | undefined;
    let sending = false;
    let pending: ReturnType<typeof desktopNativeSurfaceLayout> | undefined;
    let previous = "";
    const flush = async () => {
      if (sending) return;
      sending = true;
      try {
        while (!stopped && pending !== undefined) {
          const next = pending; pending = undefined;
          try {
            await host.layout({ surface_ref: captured.surface_ref, surface_session_id: captured.surface_session_id,
              bounds: next.bounds, visible: next.visible, visible_regions: next.visibleRegions });
          } catch {
            void host.hide(captured.surface_ref, captured.surface_session_id).catch(() => undefined);
            if (!stopped) setFailed(true);
          }
        }
      } finally { sending = false; }
    };
    const schedule = () => {
      if (stopped || frame !== undefined) return;
      frame = requestAnimationFrame(() => {
        frame = undefined;
        const layout = desktopNativeSurfaceLayout(node);
        const signature = JSON.stringify(layout);
        if (signature !== previous) { previous = signature; pending = layout; void flush(); }
      });
    };
    const desktop = node.closest<HTMLElement>(".desktop-system");
    const resize = new ResizeObserver(schedule);
    resize.observe(node);
    if (desktop !== null) resize.observe(desktop);
    const mutation = new MutationObserver(schedule);
    if (desktop !== null) mutation.observe(desktop, { attributes: true, childList: true, subtree: true,
      attributeFilter: ["style", "data-subpage-open", "data-native-surface-blocked", "data-ui-scale", "data-layout-mode", "data-window-id", "data-window-z"] });
    mutation.observe(document.documentElement, { attributes: true, attributeFilter: ["data-yichen-notification-visible"] });
    window.addEventListener("resize", schedule);
    document.addEventListener("visibilitychange", schedule);
    document.addEventListener("scroll", schedule, true);
    schedule();
    return () => {
      stopped = true; pending = undefined;
      if (frame !== undefined) cancelAnimationFrame(frame);
      resize.disconnect(); mutation.disconnect();
      window.removeEventListener("resize", schedule);
      document.removeEventListener("visibilitychange", schedule);
      document.removeEventListener("scroll", schedule, true);
    };
  }, [host, state?.surface_ref, state?.source_generation, state?.native_state]);

  const ready = !failed && state?.native_state === "ready" && state.renderer_mounted;
  return <div ref={element} className="component-local-bundle-surface" data-component-id={componentId}
    data-instance-id={instanceId} data-state={failed ? "error" : ready ? "ready" : "loading"}
    style={{ position: "relative", width: "100%", height: "100%", minWidth: 0, minHeight: 0, overflow: "hidden" }}
    onPointerDown={() => {
      const current = displayed.current;
      if (host !== null && current?.native_state === "ready") void host.focus(current.surface_ref, current.surface_session_id).catch(() => undefined);
    }}>
    {!ready && <div className="component-renderer-state" role={failed ? "alert" : "status"}>
      {!failed && <LoaderCircle size={20} aria-hidden="true" />}
      <strong>{failed ? "组件视图不可用" : "组件视图加载中"}</strong>
    </div>}
  </div>;
}
