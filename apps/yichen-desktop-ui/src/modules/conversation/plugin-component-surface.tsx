import { Component, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { PanelsTopLeft } from "lucide-react";
import { resolveComponentRenderer } from "../../components/component-renderer-registry.js";
import type { ComponentPresentationPort } from "../../components/component-authoring-api.js";
import { useComponentWorkbenchDock } from "../../components/component-workbench-dock.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import type { InteractiveComponentProjection, InteractivePlugin, InteractivePluginRuntime } from "../../platform/interactive-plugin-runtime.js";
import "./plugin-component-surface.css";

type Runtime = NonNullable<InteractivePluginRuntime["component"]>;
const fullPage: ComponentPresentationPort = {
  hostKind: "full_page",
  appContentFullscreen: false,
  setAppContentFullscreen: async () => {},
  isDisplayFullscreen: () => false,
  setDisplayFullscreen: async () => {},
  subscribeDisplayFullscreen: () => () => {},
};

type Notice = Readonly<{ key: string; label: string }>;

function taskProjectionNotices(value: unknown, projectionId: string, plugin: InteractivePlugin): Notice[] {
  if (typeof value !== "object" || value === null) return [];
  const wire = value as Record<string, unknown>;
  if (wire.projection_id !== projectionId || typeof wire.effect_id !== "string" || !/^[a-f0-9]{64}$/u.test(wire.effect_id) ||
      !Array.isArray(wire.notices) || wire.notices.length > 8) return [];
  return wire.notices.flatMap((item: unknown) => {
    if (typeof item !== "object" || item === null) return [];
    const row = item as Record<string, unknown>;
    return row.plugin_id === plugin.plugin_id && row.package_digest === plugin.package_digest && typeof row.hook_id === "string"
      && /^[a-z][a-z0-9_.-]{0,127}$/u.test(row.hook_id) && typeof row.label === "string" && [...row.label].length <= 160 && !/[<>\p{C}]/u.test(row.label)
      ? [{ key: `${wire.effect_id}:${row.hook_id}`, label: row.label }]
      : [];
  });
}

class ProjectionError extends Component<Readonly<{ children: ReactNode }>, Readonly<{ failed: boolean }>> {
  state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  render() { return this.state.failed ? <p role="alert">组件无法显示。</p> : this.props.children; }
}

export function PluginComponentSurface({ plugin, runtime, pageId, workspaceId, instanceId = null, resolveRenderer = resolveComponentRenderer }: Readonly<{
  plugin: InteractivePlugin; runtime: Runtime; pageId: string; workspaceId: string | null; instanceId?: string | null;
  resolveRenderer?: typeof resolveComponentRenderer;
}>) {
  const [projection, setProjection] = useState<InteractiveComponentProjection | null>(null);
  const ownedProjection = useRef<InteractiveComponentProjection | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [missingInstance, setMissingInstance] = useState(false);
  const [openingPrimary, setOpeningPrimary] = useState(false);
  const openingPrimaryRef = useRef(false);
  const [openedInstance, setOpenedInstance] = useState<string | null>(null);
  const requestedInstance = instanceId ?? openedInstance;
  const [notices, setNotices] = useState<Notice[]>([]);
  const dockSlot = useRef<HTMLDivElement>(null);
  const dock = useComponentWorkbenchDock();
  const attachDock = dock?.attach;
  const openInspiration = dock?.openInspiration;
  const supported = plugin.pages?.some((page) => page.page_id === pageId && page.component_id === "yichen.inspiration_generator") === true;
  const mountGeneration = useRef(0);
  useEffect(() => {
    let active = true;
    let owned: string | null = null;
    mountGeneration.current += 1;
    ownedProjection.current = null;
    setProjection(null);
    setError(null);
    setMissingInstance(false);
    void Promise.resolve().then(async () => {
      if (!active) return;
      const entry = await runtime.open(plugin, pageId, requestedInstance);
      if (!active) { void runtime.close(entry.projectionId).catch(() => {}); return; }
      owned = entry.projectionId;
      ownedProjection.current = entry;
      setProjection(entry);
    }).catch((cause: unknown) => {
      if (!active) return;
      if (supported && requestedInstance === null && cause instanceof DesktopRuntimeError &&
          cause.code === "conversation.framework.plugin_component_instance_unavailable") setMissingInstance(true);
      else setError("没有可用的组件实例，或当前权限已变化。请核对桌面已打开的实例。");
    });
    return () => { active = false; ownedProjection.current = null; mountGeneration.current += 1; if (owned !== null) void runtime.close(owned).catch(() => {}); };
  }, [runtime, plugin.plugin_id, plugin.package_digest, pageId, requestedInstance, supported]);
  async function openPrimary() {
    if (!openInspiration || openingPrimaryRef.current) return;
    const generation = mountGeneration.current;
    openingPrimaryRef.current = true;
    setOpeningPrimary(true);
    setError(null);
    try {
      const actual = await openInspiration();
      if (mountGeneration.current === generation) {
        setOpeningPrimary(false);
        setOpenedInstance(actual);
      }
    } catch {
      if (mountGeneration.current === generation) setError("无法打开桌面灵感组件。请确认组件仍可用。");
    } finally {
      openingPrimaryRef.current = false;
      if (mountGeneration.current === generation) setOpeningPrimary(false);
    }
  }
  const requireCurrent = useCallback(async () => {
    if (projection === null || ownedProjection.current !== projection) throw new Error("inspiration_projection_unavailable");
    let receipt: string;
    try { receipt = await runtime.current(plugin, pageId, requestedInstance, projection.projectionId); }
    catch (cause) { if (ownedProjection.current === projection) setError("组件页面已停用或权限已变化。"); throw cause; }
    if (ownedProjection.current !== projection) throw new Error("inspiration_projection_unavailable");
    return receipt;
  }, [runtime, plugin.plugin_id, plugin.package_digest, pageId, requestedInstance, projection]);
  useEffect(() => {
    if (error !== null || projection === null || dockSlot.current === null) return;
    return attachDock?.({ instanceId: projection.instanceId, element: dockSlot.current });
  }, [attachDock, error, projection]);
  useEffect(() => {
    if (projection === null || error !== null) return;
    let inFlight = false;
    let active = true;
    const timer = globalThis.setInterval(() => {
      if (!active || inFlight) return;
      inFlight = true;
      void runtime.observe(plugin, pageId, requestedInstance, projection.projectionId)
        .catch(() => { if (active && ownedProjection.current === projection) setError("组件页面已停用或权限已变化。"); })
        .finally(() => { inFlight = false; });
    }, 4_000);
    return () => { active = false; globalThis.clearInterval(timer); };
  }, [projection, error, runtime, plugin.plugin_id, plugin.package_digest, pageId, requestedInstance]);
  useEffect(() => {
    setNotices([]);
    if (projection === null || error !== null) return;
    let live = true;
    let stop: (() => void) | undefined;
    const seen = new Set<string>();
    if ("__TAURI_INTERNALS__" in globalThis) {
      void listen<unknown>("component:plugin-task-notice", (event) => {
        if (!live) return;
        const rows = taskProjectionNotices(event.payload, projection.projectionId, plugin)
          .filter((notice) => !seen.has(notice.key));
        for (const row of rows) seen.add(row.key);
        while (seen.size > 128) seen.delete(seen.values().next().value!);
        if (rows.length > 0) setNotices((current) => [...current, ...rows].slice(-8));
      }).then((unlisten) => { if (live) stop = unlisten; else unlisten(); }).catch(() => {});
    }
    return () => { live = false; stop?.(); };
  }, [projection, error, plugin.plugin_id, plugin.package_digest]);
  if (missingInstance) return <div className="plugin-component-opening">
    {error ? <p role="alert">{error}</p> : <p>当前没有可用的灵感实例。</p>}
    {openInspiration ? <button type="button" disabled={openingPrimary} onClick={() => void openPrimary()}>
      <PanelsTopLeft size={16} aria-hidden="true" />{openingPrimary ? "正在打开桌面组件" : "打开桌面灵感组件"}
    </button> : null}
  </div>;
  if (error) return <p role="alert">{error}</p>;
  if (projection === null) return <p role="status">正在打开组件</p>;
  const target = resolveRenderer(projection.rendererId);
  if (target === null || target.metadata.featureId !== projection.componentId) return <p role="alert">此组件不支持工作台呈现。</p>;
  return <div className="plugin-component-projections">
    <div ref={dockSlot} className="plugin-component-desktop-slot" aria-label="同一实例的桌面视窗" />
    <section aria-label="工作台组件" className="plugin-component-surface">
      {notices.length > 0 ? <ul className="plugin-component-notices" aria-label="任务插件通知" aria-live="polite">
        {notices.map((notice) => <li key={notice.key}>{notice.label}</li>)}
      </ul> : null}
      <ProjectionError key={projection.projectionId}><Suspense fallback={<p role="status">正在载入组件</p>}>
      <target.Renderer instanceId={projection.instanceId} viewportStyleId={projection.styleId} workspaceId={workspaceId}
        businessObjectRef={null} presentation={fullPage} onActivitySelectionChange={() => {}}
        auxiliaryProjection={{ id: projection.projectionId, requireCurrent }} />
      </Suspense></ProjectionError>
    </section>
  </div>;
}
