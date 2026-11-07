import { listen } from "@tauri-apps/api/event";
import type { ComponentLlmWorkbenchScope, ComponentWorkbenchReadiness } from "./component-llm-workbench-runtime.js";

export type LlmWorkbenchReadinessEdge = Readonly<{
  schema_version: 1;
  person_id: string;
  manager_instance_ref: string;
  revision: number;
  generation: number;
  available: boolean;
}>;

export function parseLlmWorkbenchReadinessEdge(value: unknown): LlmWorkbenchReadinessEdge | null {
  if (typeof value !== "object" || value === null) return null;
  const edge = value as Record<string, unknown>;
  if (edge.schema_version !== 1 || typeof edge.person_id !== "string"
    || !/^[a-f0-9]{64}$/.test(edge.person_id) || typeof edge.manager_instance_ref !== "string"
    || !/^[a-f0-9]{32}$/.test(edge.manager_instance_ref) || typeof edge.available !== "boolean"
    || !Number.isSafeInteger(edge.revision) || Number(edge.revision) < 1
    || !Number.isSafeInteger(edge.generation) || Number(edge.generation) < 0) return null;
  return { schema_version: 1, person_id: edge.person_id, manager_instance_ref: edge.manager_instance_ref,
    revision: Number(edge.revision), generation: Number(edge.generation), available: edge.available };
}

export function subscribeLlmWorkbenchReadiness(
  listener: (edge: LlmWorkbenchReadinessEdge) => void,
): Promise<() => void> {
  return listen<unknown>("llm-workbench:readiness-changed", ({ payload }) => {
    const edge = parseLlmWorkbenchReadinessEdge(payload);
    if (edge !== null) listener(edge);
  });
}

type ReadinessOwner = Readonly<{ instance: Readonly<{
  owner_kind: string; owner_id: string; instance_id: string; person_id: string;
}> }>;

export function createComponentWorkbenchReadinessSubscription(
  readOwner: (instanceId: string) => Promise<ReadinessOwner>,
  subscribe = subscribeLlmWorkbenchReadiness,
) {
  return async (scope: ComponentLlmWorkbenchScope,
    listener: (edge: ComponentWorkbenchReadiness) => void): Promise<() => void> => {
    let personId = scope.sourcePersonId;
    if (personId === undefined) {
      const owner = await readOwner(scope.instanceId);
      if (owner.instance.owner_kind !== "component" || owner.instance.owner_id !== scope.componentId
        || owner.instance.instance_id !== scope.instanceId) {
        throw new Error("component.workbench_readiness_source_changed");
      }
      personId = owner.instance.person_id;
    }
    return subscribe((edge) => listener({
      revision: edge.revision, generation: edge.generation, available: edge.available,
      sourceCurrent: edge.person_id === personId,
    }));
  };
}
