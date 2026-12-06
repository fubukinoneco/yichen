import { useEffect, useMemo, useRef, useState } from "react";
import { AppWindow, X } from "lucide-react";
import type { WorkspaceComponentSlot } from "../../../../.tmp/yichen-contracts/index.js";
import { ComponentViewSession, componentRequestKey, type ComponentViewState } from "./component-view-session.js";
import type { CanonicalMediaLaunch } from "./files-canonical-media.js";
import { native, errorText, type ComponentLayout, type ComponentOpenRequest, type Selection } from "./native.js";

type Props = Readonly<{
  selection: Selection;
  components: WorkspaceComponentSlot[];
  visible: boolean;
  cleanupPending: boolean;
  cleanupFailed: (portId: string, error: unknown) => void;
  canonicalLaunch?: CanonicalMediaLaunch;
}>;

export function ComponentView({ selection, components, visible, cleanupPending, cleanupFailed, canonicalLaunch }: Props) {
  const [componentId, setComponentId] = useState(components[0]?.component_id ?? "");
  const [request, setRequest] = useState<ComponentOpenRequest>();
  const current = components.find((component) => component.component_id === componentId);
  const available = current?.availability === "available" && current.service_mode === "workspace_service";
  const requestKey = request ? componentRequestKey(request) : "";
  const consumedCanonicalLaunch = useRef<CanonicalMediaLaunch | undefined>(undefined);
  useEffect(() => {
    if (!canonicalLaunch || cleanupPending || consumedCanonicalLaunch.current === canonicalLaunch) return;
    const component = components.find((slot) => slot.component_id === canonicalLaunch.component.component_id && slot.required_version === canonicalLaunch.component.required_version
      && slot.availability === "available" && slot.service_mode === "workspace_service");
    if (!component) return;
    consumedCanonicalLaunch.current = canonicalLaunch;
    setComponentId(component.component_id);
    setRequest({ component_id: component.component_id, component_version: component.required_version, view_id: component.default_view_id,
      viewport_style_id: null, canonical_file_media_seed: canonicalLaunch.seed });
  }, [canonicalLaunch, cleanupPending, components]);
  const selectionKey = `${selection.scope_epoch}:${selection.workspace_id}:${selection.source_revision}`;
  const session = useMemo(() => request ? new ComponentViewSession({
    open: native.componentOpen, layout: native.componentLayout, detach: native.componentDetach,
  }, selection, request, cleanupFailed) : undefined, [requestKey, selectionKey, cleanupFailed]);
  const [state, setState] = useState<ComponentViewState>({ phase: "idle" });
  const surface = useRef<HTMLDivElement>(null);
  const latestVisible = useRef(visible);
  latestVisible.current = visible;
  const inViewport = useRef(false);
  const layout = useRef<ComponentLayout>({ x: 0, y: 0, width: 1, height: 1, visible: false });

  useEffect(() => {
    setState({ phase: "idle" });
    if (!session) return;
    const unsubscribe = session.subscribe(setState);
    return () => { unsubscribe(); session.close(); };
  }, [session]);

  useEffect(() => {
    const element = surface.current;
    if (!element || !session) return;
    const measure = () => {
      const bounds = element.getBoundingClientRect();
      const x = Math.max(0, bounds.x);
      const y = Math.max(0, bounds.y);
      const width = Math.max(0, Math.min(window.innerWidth, bounds.right) - x);
      const height = Math.max(0, Math.min(window.innerHeight, bounds.bottom) - y);
      inViewport.current = width > 0 && height > 0;
      if (width > 0 && height > 0) layout.current = {
        x, y, width, height, visible: latestVisible.current,
      };
      layout.current = { ...layout.current, visible: latestVisible.current && inViewport.current };
      session.setLayout(layout.current);
    };
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    window.addEventListener("resize", measure);
    window.addEventListener("scroll", measure, true);
    measure();
    void session.open(layout.current);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", measure);
      window.removeEventListener("scroll", measure, true);
    };
  }, [session]);

  useEffect(() => { session?.setLayout({ ...layout.current, visible: visible && inViewport.current }); }, [session, visible]);

  const open = () => {
    if (!current || !available) return;
    if (session) void session.open({ ...layout.current, visible: visible && inViewport.current });
    else setRequest({ component_id: current.component_id, component_version: current.required_version,
      view_id: current.default_view_id, viewport_style_id: null });
  };
  return <div className="component-workspace" hidden={!visible}>
    <div className="component-toolbar">
      <label>组件<select value={componentId} disabled={Boolean(request)} onChange={(event) => setComponentId(event.target.value)}>
        {components.map((component) => <option key={component.component_id} value={component.component_id}>{component.display_name}</option>)}
      </select></label>
      {!request || ["idle", "failed"].includes(state.phase) ? <button type="button" onClick={open} disabled={!available || cleanupPending}>
        <AppWindow size={16} />打开</button> : null}
      {request && <button type="button" aria-label="关闭组件视图" title="关闭组件视图" onClick={() => setRequest(undefined)}><X size={16} /></button>}
    </div>
    {state.error ? <div className="app-error" role="alert">{state.phase === "unknown"
      ? "原组件操作结果待确认，暂不再次创建实例。" : errorText(state.error)}</div> : null}
    <div className="component-native-surface" ref={surface}>
      {state.phase === "opening" ? <p role="status">正在打开原来源组件</p>
        : !request ? <p>{components.length === 0 ? "此来源尚未开放组件。" : !available ? "当前组件暂不可用。" : ""}</p> : null}
    </div>
  </div>;
}
