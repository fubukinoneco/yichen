import type {
  ComponentCatalogSnapshot,
  ComponentInstanceControlResult,
  ComponentInstanceRecord,
  ComponentViewBinding,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  type PendingComponentProjection,
  type WindowManagerState,
  withoutPendingComponentProjection,
} from "../windows/window-state.js";
import { ComponentProjectionHandoffError } from "./component-projection-handoff.js";

export type ComponentLayoutPermanentReason =
  | "instance_missing"
  | "instance_owner_mismatch"
  | "component_missing"
  | "view_missing"
  | "view_not_window"
  | "style_missing"
  | "style_ambiguous";

export type ComponentLayoutDeferredReason =
  | "dependency_blocked"
  | "instance_suspended"
  | "instance_unavailable"
  | "resume_failed"
  | "handoff_failed"
  | "activate_failed"
  | "binding_mismatch"
  | "binding_compensation_failed";

export type ComponentLayoutRestoreResult = Readonly<{
  restored: ReadonlyArray<
    Readonly<{
      projection: PendingComponentProjection;
      binding: ComponentViewBinding;
    }>
  >;
  permanent: ReadonlyArray<
    Readonly<{
      projection: PendingComponentProjection;
      reason: ComponentLayoutPermanentReason;
    }>
  >;
  deferred: ReadonlyArray<
    Readonly<{
      projection: PendingComponentProjection;
      reason: ComponentLayoutDeferredReason;
      orphanedBinding?: Readonly<{
        bindingId: string;
        expectedRevision: number;
      }>;
    }>
  >;
}>;

export type ComponentLayoutPermanentFailure = Readonly<{
  projection: PendingComponentProjection;
  reason: ComponentLayoutPermanentReason;
}>;

export type ComponentLayoutRestorationPorts = Readonly<{
  catalog: () => Promise<ComponentCatalogSnapshot>;
  listInstances: () => Promise<ReadonlyArray<ComponentInstanceRecord>>;
  controlInstance: (
    instanceId: string,
    expectedRevision: number,
    action: "resume",
  ) => Promise<ComponentInstanceControlResult>;
  activate: (
    instanceId: string,
    expectedRevision: number,
    viewId: string,
    logicalDesktopId: string,
    viewportStyleId: string,
  ) => Promise<ComponentViewBinding>;
  release: (
    bindingId: string,
    expectedBindingRevision: number,
  ) => Promise<unknown>;
  transition?: <T>(
    componentId: string,
    instanceId: string,
    operation: () => Promise<T>,
  ) => Promise<T>;
}>;

type ResolvedProjection = Readonly<{
  projection: PendingComponentProjection;
  viewportStyleId: string;
}>;

/**
 * Validates dormant projections without activating component code. This is
 * used to remove stale hidden or inactive-desktop layout entries safely.
 */
export function validateDormantComponentLayoutProjections(
  projections: ReadonlyArray<PendingComponentProjection>,
  catalog: ComponentCatalogSnapshot,
  listed: ReadonlyArray<ComponentInstanceRecord>,
): ReadonlyArray<ComponentLayoutPermanentFailure> {
  const instances = new Map(
    listed.map((instance) => [instance.instance_id, instance]),
  );
  return projections.flatMap((projection) => {
    const instance = instances.get(projection.instanceId);
    if (instance === undefined) {
      return [{ projection, reason: "instance_missing" as const }];
    }
    const resolution = resolveProjection(projection, instance, catalog);
    return "reason" in resolution
      ? [{ projection, reason: resolution.reason }]
      : [];
  });
}

export type ComponentProjectionCleanupResult =
  | Readonly<{ disposition: "already_absent"; manager: WindowManagerState }>
  | Readonly<{ disposition: "deferred"; manager: WindowManagerState }>
  | Readonly<{
      disposition: "committed";
      manager: WindowManagerState;
      revision: number;
    }>;

export async function commitPendingComponentProjectionRemoval(
  manager: WindowManagerState,
  projection: Readonly<{ desktopId: string; windowId: string }>,
  saveLayout: (next: WindowManagerState) => Promise<number | null>,
): Promise<ComponentProjectionCleanupResult> {
  const next = withoutPendingComponentProjection(
    manager,
    projection.desktopId,
    projection.windowId,
  );
  if (next === manager) return { disposition: "already_absent", manager };
  const revision = await saveLayout(next);
  if (revision === null) return { disposition: "deferred", manager };
  return {
    disposition: "committed",
    manager: { ...next, layoutRevision: revision },
    revision,
  };
}

/**
 * Restores exact persisted instance projections. Different instances may load
 * in parallel, while projections of one instance remain serialized.
 */
export async function restoreComponentLayoutProjections(
  projections: ReadonlyArray<PendingComponentProjection>,
  ports: ComponentLayoutRestorationPorts,
  options: Readonly<{ resumeSuspended?: boolean }> = {},
): Promise<ComponentLayoutRestoreResult> {
  if (projections.length === 0) {
    return { restored: [], permanent: [], deferred: [] };
  }
  // Catalog discovery is the cheap, identity-independent header pass. Only
  // after it succeeds may instance listing trigger lazy identity metadata.
  const catalog = await ports.catalog();
  const listed = await ports.listInstances();
  const instances = new Map(
    listed.map((instance) => [instance.instance_id, instance]),
  );
  const groups = new Map<string, PendingComponentProjection[]>();
  for (const projection of projections) {
    const group = groups.get(projection.instanceId) ?? [];
    group.push(projection);
    groups.set(projection.instanceId, group);
  }
  const results = await Promise.all(
    [...groups.values()].map((group) =>
      restoreInstanceGroup(
        group,
        catalog,
        instances,
        ports,
        options.resumeSuspended === true,
      ),
    ),
  );
  return {
    restored: results.flatMap((result) => result.restored),
    permanent: results.flatMap((result) => result.permanent),
    deferred: results.flatMap((result) => result.deferred),
  };
}

async function restoreInstanceGroup(
  projections: ReadonlyArray<PendingComponentProjection>,
  catalog: ComponentCatalogSnapshot,
  instances: Map<string, ComponentInstanceRecord>,
  ports: ComponentLayoutRestorationPorts,
  resumeSuspended = false,
): Promise<ComponentLayoutRestoreResult> {
  const restored: Array<{
    projection: PendingComponentProjection;
    binding: ComponentViewBinding;
  }> = [];
  const permanent: Array<{
    projection: PendingComponentProjection;
    reason: ComponentLayoutPermanentReason;
  }> = [];
  const deferred: Array<{
    projection: PendingComponentProjection;
    reason: ComponentLayoutDeferredReason;
    orphanedBinding?: Readonly<{
      bindingId: string;
      expectedRevision: number;
    }>;
  }> = [];
  const ordered = [...projections].sort((left, right) =>
    `${left.desktopId}\0${left.windowId}`.localeCompare(
      `${right.desktopId}\0${right.windowId}`,
    ),
  );
  let instance = instances.get(ordered[0]?.instanceId ?? "");
  if (instance === undefined) {
    return {
      restored,
      permanent: ordered.map((projection) => ({
        projection,
        reason: "instance_missing" as const,
      })),
      deferred,
    };
  }
  if (instance.state === "suspended") {
    if (!resumeSuspended) {
      return {
        restored,
        permanent,
        deferred: ordered.map((projection) => ({
          projection,
          reason: "instance_suspended" as const,
        })),
      };
    }
    try {
      const resumed = (
        await ports.controlInstance(
          instance.instance_id,
          instance.revision,
          "resume",
        )
      ).instance;
      if (
        resumed.instance_id !== instance.instance_id ||
        resumed.component_id !== instance.component_id ||
        resumed.person_id !== instance.person_id ||
        resumed.workspace_id !== instance.workspace_id
      ) {
        return {
          restored,
          permanent,
          deferred: ordered.map((projection) => ({
            projection,
            reason: "resume_failed" as const,
          })),
        };
      }
      instance = resumed;
      instances.set(instance.instance_id, instance);
    } catch {
      return {
        restored,
        permanent,
        deferred: ordered.map((projection) => ({
          projection,
          reason: "resume_failed" as const,
        })),
      };
    }
  }
  if (instance.state !== "active") {
    const reason: ComponentLayoutDeferredReason =
      instance.state === "blocked_dependency"
        ? "dependency_blocked"
        : "instance_unavailable";
    return {
      restored,
      permanent,
      deferred: ordered.map((projection) => ({ projection, reason })),
    };
  }

  for (const projection of ordered) {
    const resolution = resolveProjection(projection, instance, catalog);
    if ("reason" in resolution) {
      permanent.push({ projection, reason: resolution.reason });
      continue;
    }
    try {
      const resolvedProjection = resolution.projection;
      const activate = () =>
        ports.activate(
          instance.instance_id,
          instance.revision,
          resolvedProjection.viewId,
          resolvedProjection.desktopId,
          resolution.viewportStyleId,
        );
      const binding =
        ports.transition === undefined
          ? await activate()
          : await ports.transition(
              projection.componentId,
              projection.instanceId,
              activate,
            );
      if (
        !bindingMatches(binding, resolvedProjection, resolution.viewportStyleId)
      ) {
        try {
          await ports.release(binding.binding_id, binding.revision);
          deferred.push({
            projection: resolvedProjection,
            reason: "binding_mismatch",
          });
        } catch {
          deferred.push({
            projection: resolvedProjection,
            reason: "binding_compensation_failed",
            orphanedBinding: {
              bindingId: binding.binding_id,
              expectedRevision: binding.revision,
            },
          });
        }
        continue;
      }
      restored.push({ projection: resolvedProjection, binding });
    } catch (error) {
      deferred.push({
        projection: resolution.projection,
        reason:
          error instanceof ComponentProjectionHandoffError
            ? "handoff_failed"
            : "activate_failed",
      });
    }
  }
  return { restored, permanent, deferred };
}

function resolveProjection(
  projection: PendingComponentProjection,
  instance: ComponentInstanceRecord,
  catalog: ComponentCatalogSnapshot,
): ResolvedProjection | Readonly<{ reason: ComponentLayoutPermanentReason }> {
  if (instance.component_id !== projection.componentId) {
    return { reason: "instance_owner_mismatch" };
  }
  const component = catalog.components.find(
    (candidate) => candidate.component_id === projection.componentId,
  );
  if (component === undefined || !component.enabled) {
    return { reason: "component_missing" };
  }
  const view = component.views.find(
    (candidate) => candidate.view_id === projection.viewId,
  );
  if (view === undefined) return { reason: "view_missing" };
  if (view.kind !== "window") return { reason: "view_not_window" };
  const styles = component.viewport_styles.filter(
    (style) =>
      style.style_profile_ref === projection.styleProfileRef &&
      style.supported_view_ids.includes(projection.viewId),
  );
  if (styles.length === 0) return { reason: "style_missing" };
  if (styles.length !== 1) return { reason: "style_ambiguous" };
  const style = styles[0];
  if (style === undefined) return { reason: "style_missing" };
  return {
    projection,
    viewportStyleId: style.viewport_style_id,
  };
}

function bindingMatches(
  binding: ComponentViewBinding,
  projection: PendingComponentProjection,
  viewportStyleId: string,
): boolean {
  return (
    binding.state === "active" &&
    binding.view_kind === "window" &&
    binding.instance_id === projection.instanceId &&
    binding.component_id === projection.componentId &&
    binding.logical_desktop_id === projection.desktopId &&
    binding.view_id === projection.viewId &&
    binding.viewport_style_id === viewportStyleId &&
    binding.style_profile_ref === projection.styleProfileRef
  );
}
