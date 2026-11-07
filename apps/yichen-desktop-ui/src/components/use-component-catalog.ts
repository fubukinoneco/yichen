import { useCallback, useEffect, useRef, useState } from "react";

import type { WorkspacePageDeclaration } from "../../../../.tmp/yichen-contracts/index.js";
import { componentRuntime } from "../platform/component-runtime.js";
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
      const [catalog, listed] = await Promise.all([
        componentRuntime.catalog(),
        componentRuntime.list(),
      ]);
      if (requestSequence.current !== requestId) return;
      setState({
        phase: "ready",
        items: projectComponentCatalog(
          catalog,
          workspacePage,
          listed.instances,
        ),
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
