import { useCallback, useEffect, useRef, useState } from "react";

import type { WorkspacePageDeclaration } from "../../../../.tmp/yichen-contracts/index.js";
import { componentRuntime } from "../platform/component-runtime.js";
import { remoteComponentRuntime } from "../platform/remote-component-runtime.js";
import {
  type ComponentCatalogItem,
  projectComponentCatalog,
} from "./component-catalog-model.js";

export type ComponentCatalogViewState =
  | Readonly<{
      phase: "idle" | "loading";
      items: ReadonlyArray<ComponentCatalogItem>;
    }>
  | Readonly<{ phase: "ready"; items: ReadonlyArray<ComponentCatalogItem> }>
  | Readonly<{
      phase: "failed";
      items: ReadonlyArray<ComponentCatalogItem>;
      message: string;
    }>;

export function useComponentCatalog(
  workspacePage: WorkspacePageDeclaration,
  enabled: boolean,
): Readonly<{
  state: ComponentCatalogViewState;
  refresh: () => Promise<void>;
}> {
  const [state, setState] = useState<ComponentCatalogViewState>({
    phase: "idle",
    items: [],
  });
  const requestSequence = useRef(0);
  const projectedWorkspaceId = useRef(workspacePage.workspace_id);
  const refresh = useCallback(async () => {
    const requestId = requestSequence.current + 1;
    requestSequence.current = requestId;
    const workspaceChanged =
      projectedWorkspaceId.current !== workspacePage.workspace_id;
    projectedWorkspaceId.current = workspacePage.workspace_id;
    setState((current) => ({
      phase: "loading",
      items: workspaceChanged ? [] : current.items,
    }));
    try {
      const [catalog, listed, activation] = await Promise.all([
        componentRuntime.catalog(),
        componentRuntime.list(),
        workspacePage.kind === "local_personal" && !remoteComponentRuntime.active
          ? componentRuntime.activation().catch(() => false as const)
          : Promise.resolve(null),
      ]);
      if (requestSequence.current !== requestId) return;
      const applies = activation !== null && activation !== false &&
        activation.catalog.generation === catalog.catalog.generation &&
        activation.catalog.catalog_hash === catalog.catalog.catalog_hash;
      const effective = new Map(applies ? activation.components.map((entry) =>
        [entry.component_id, entry.effective_enabled] as const) : []);
      const projected = activation === null ? catalog : {
        ...catalog,
        components: catalog.components.map((registration) => ({
          ...registration,
          enabled: applies && effective.get(registration.component_id) === true,
        })),
      };
      const items = projectComponentCatalog(projected, workspacePage, listed.instances);
      setState({
        ...(activation !== null && !applies
          ? { phase: "failed" as const, message: "组件启用状态暂时无法确认。" }
          : { phase: "ready" as const }),
        items,
      });
    } catch {
      if (requestSequence.current !== requestId) return;
      setState((current) => ({
        phase: "failed",
        items: current.items,
        message: "组件目录暂时无法读取，请稍后重试。",
      }));
    }
  }, [workspacePage]);

  useEffect(() => {
    if (!enabled) return;
    void refresh();
    return () => {
      requestSequence.current += 1;
    };
  }, [enabled, refresh]);

  return {
    state:
      enabled && state.phase === "idle"
        ? { phase: "loading", items: [] }
        : state,
    refresh,
  };
}
