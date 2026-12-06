import type {
  ComponentCatalogSnapshot,
  ComponentConfirmationPolicy,
  ComponentInstanceControlAction,
  ComponentInstanceRecord,
  ComponentInstanceState,
  ComponentSummary,
  ConfirmationBinding,
  WorkspaceComponentSlot,
  WorkspacePageDeclaration,
  YichenToolConfirmationRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { formatComponentInstanceCapacityErrorText } from "../core/runtime-error-text.js";

export type ComponentCatalogItem = Readonly<{
  componentId: string;
  displayName: string;
  summary: string;
  iconRef: string;
  availability: WorkspaceComponentSlot["availability"];
  registration: ComponentSummary | null;
  defaultViewId: string;
  defaultViewportStyleId: string | null;
  instances: ReadonlyArray<ComponentInstanceRecord>;
  mayCreateInstance: boolean;
}>;

export type ComponentCatalogOpenResult =
  | Readonly<{ status: "opened"; instanceId?: string }>
  | Readonly<{ status: "retained_unprojected"; instanceId: string }>
  | Readonly<{ status: "failed"; message?: string }>;

export type ComponentInstanceMenuAction = Readonly<{
  action: "activate" | ComponentInstanceControlAction;
  label: string;
  dangerous: boolean;
}>;

export type ComponentInstanceDestroyConfirmation = Readonly<{
  instanceId: string;
  expectedRevision: number;
  request: YichenToolConfirmationRequest;
  busy: boolean;
  error: string | null;
}>;

export type ComponentInstanceControlPort = (
  instanceId: string,
  expectedRevision: number,
  action: ComponentInstanceControlAction,
) => Promise<boolean>;

const REUSABLE_STATES: ReadonlySet<ComponentInstanceState> = new Set([
  "active",
  "suspended",
]);

export function projectComponentCatalog(
  catalog: ComponentCatalogSnapshot,
  workspacePage: WorkspacePageDeclaration,
  allInstances: ReadonlyArray<ComponentInstanceRecord>,
): ReadonlyArray<ComponentCatalogItem> {
  const registrations = new Map(
    catalog.components.map((component) => [component.component_id, component]),
  );
  const declared = workspacePage.components.map((slot) => {
    const registration = registrations.get(slot.component_id) ?? null;
    const matchingInstances = allInstances.filter(
      (instance) =>
        instance.component_id === slot.component_id &&
        instance.workspace_id === workspacePage.workspace_id,
    );
    const instances = matchingInstances
      .filter(
        (instance) =>
          instance.state !== "destroyed" &&
          instance.state !== "pending_destroy",
      )
      .sort(
        (left, right) => right.created_at_unix_ms - left.created_at_unix_ms,
      );
    return {
      componentId: slot.component_id,
      displayName: registration?.display_name ?? slot.display_name,
      summary: registration?.summary ?? "组件尚未注册或当前不可用。",
      iconRef: registration?.icon_ref ?? "icon.component",
      availability: slot.availability,
      registration,
      defaultViewId: registration?.default_view_id ?? slot.default_view_id,
      defaultViewportStyleId: registration?.default_viewport_style_id ?? null,
      instances,
      mayCreateInstance: mayCreateInstance(
        registration,
        slot,
        matchingInstances.filter((instance) => instance.state !== "destroyed")
          .length,
      ),
    };
  });
  const declaredIds = new Set(declared.map((item) => item.componentId));
  const missing = workspacePage.missing_components
    .filter((entry) => !declaredIds.has(entry.component_id))
    .map((entry): ComponentCatalogItem => {
      const registration = registrations.get(entry.component_id) ?? null;
      return {
        componentId: entry.component_id,
        displayName: registration?.display_name ?? entry.component_id,
        summary: entry.reason,
        iconRef: registration?.icon_ref ?? "icon.component",
        availability: "missing",
        registration,
        defaultViewId: registration?.default_view_id ?? "",
        defaultViewportStyleId: registration?.default_viewport_style_id ?? null,
        instances: [],
        mayCreateInstance: false,
      };
    });
  return [...declared, ...missing];
}

export function preferredComponentInstance(
  item: ComponentCatalogItem,
): ComponentInstanceRecord | null {
  return (
    item.instances.find((instance) => instance.state === "active") ??
    item.instances.find((instance) => instance.state === "suspended") ??
    null
  );
}

export function componentInstanceCapacityMessage(
  item: Pick<
    ComponentCatalogItem,
    "availability" | "registration" | "mayCreateInstance"
  >,
): string | null {
  if (
    item.mayCreateInstance ||
    item.registration === null ||
    !item.registration.enabled ||
    item.availability !== "available"
  ) {
    return null;
  }
  const policy = item.registration.instance_policy;
  switch (policy.kind) {
    case "singleton":
      return formatComponentInstanceCapacityErrorText(1);
    case "limited":
      return formatComponentInstanceCapacityErrorText(policy.max_instances);
    case "multi":
      return null;
  }
}

export function componentInstanceLabel(
  item: Pick<ComponentCatalogItem, "displayName">,
  instance: ComponentInstanceRecord,
): string {
  return instance.instance_label?.trim() || item.displayName;
}

export function componentWindowViewportStyles(
  item: ComponentCatalogItem,
): ReadonlyArray<
  NonNullable<ComponentCatalogItem["registration"]>["viewport_styles"][number]
> {
  return (
    item.registration?.viewport_styles.filter((style) =>
      style.supported_view_ids.includes(item.defaultViewId),
    ) ?? []
  );
}

export function resolveComponentWindowViewportStyle(
  registration: Pick<
    ComponentSummary,
    "default_viewport_style_id" | "viewport_styles"
  >,
  viewId: string,
  requestedViewportStyleId: string | null,
  currentViewportStyleId: string | null,
): ComponentSummary["viewport_styles"][number] | null {
  const viewportStyleId =
    requestedViewportStyleId ??
    currentViewportStyleId ??
    registration.default_viewport_style_id;
  return (
    registration.viewport_styles.find(
      (style) =>
        style.viewport_style_id === viewportStyleId &&
        style.supported_view_ids.includes(viewId),
    ) ?? null
  );
}

export function componentInstanceMenuActions(
  instance: ComponentInstanceRecord,
): ReadonlyArray<ComponentInstanceMenuAction> {
  const actions: ComponentInstanceMenuAction[] = [];
  if (REUSABLE_STATES.has(instance.state)) {
    actions.push({
      action: "activate",
      label: instance.state === "suspended" ? "恢复并打开" : "打开或激活",
      dangerous: false,
    });
  }
  if (
    instance.state === "active" &&
    !instance.instance_id.startsWith("network-instance-")
  ) {
    actions.push({ action: "suspend", label: "挂起", dangerous: false });
  }
  if (instance.state === "suspended") {
    actions.push({ action: "resume", label: "恢复", dangerous: false });
  }
  if (instance.state !== "destroyed" && instance.state !== "pending_destroy") {
    actions.push({
      action: "destroy",
      label: "销毁（不可撤销）",
      dangerous: true,
    });
  }
  return actions;
}

export function componentInstanceControlConfirmationPolicy(
  action: ComponentInstanceControlAction,
): ComponentConfirmationPolicy {
  return action === "destroy" ? "before_execution" : "not_required";
}

export function createComponentInstanceDestroyConfirmation(
  item: Pick<ComponentCatalogItem, "componentId" | "displayName">,
  instance: ComponentInstanceRecord,
): ComponentInstanceDestroyConfirmation {
  return {
    instanceId: instance.instance_id,
    expectedRevision: instance.revision,
    request: {
      risk: "destructive",
      title: `销毁“${item.displayName}”实例？`,
      summary: "此实例及其中尚未导出的内容将被销毁，此操作不可撤销。",
      details: [
        `组件：${item.displayName}`,
        `实例：${instance.instance_id}`,
        `当前状态：${componentInstanceStateLabel(instance.state)}`,
      ],
      binding: {
        plan_id: `component.instance.destroy:${instance.instance_id}:${instance.revision}`,
        plan_version: 1,
        target_type: "component.instance",
        target_id: instance.instance_id,
        expected_revision: instance.revision,
      },
    },
    busy: false,
    error: null,
  };
}

export function beginComponentInstanceDestroyConfirmation(
  confirmation: ComponentInstanceDestroyConfirmation,
  binding: ConfirmationBinding,
): ComponentInstanceDestroyConfirmation {
  assertComponentDestroyBinding(confirmation, binding);
  return { ...confirmation, busy: true, error: null };
}

export function failComponentInstanceDestroyConfirmation(
  confirmation: ComponentInstanceDestroyConfirmation,
  error: string,
): ComponentInstanceDestroyConfirmation {
  return { ...confirmation, busy: false, error };
}

export function cancelComponentInstanceDestroyConfirmation(
  confirmation: ComponentInstanceDestroyConfirmation,
): ComponentInstanceDestroyConfirmation | null {
  return confirmation.busy ? confirmation : null;
}

export async function executeComponentInstanceDestroyConfirmation(
  confirmation: ComponentInstanceDestroyConfirmation,
  binding: ConfirmationBinding,
  control: ComponentInstanceControlPort,
): Promise<boolean> {
  assertComponentDestroyBinding(confirmation, binding);
  return control(
    confirmation.instanceId,
    confirmation.expectedRevision,
    "destroy",
  );
}

export type ComponentInstanceDestroyExecutionResult = Readonly<{
  destroyed: boolean;
  appearanceCleanupFailed: boolean;
}>;

export async function executeComponentInstanceDestroyWithCleanup(
  confirmation: ComponentInstanceDestroyConfirmation,
  binding: ConfirmationBinding,
  control: ComponentInstanceControlPort,
  cleanupAppearance: (instanceId: string) => Promise<void>,
): Promise<ComponentInstanceDestroyExecutionResult> {
  const destroyed = await executeComponentInstanceDestroyConfirmation(
    confirmation,
    binding,
    control,
  );
  if (!destroyed) return { destroyed: false, appearanceCleanupFailed: false };
  try {
    await cleanupAppearance(confirmation.instanceId);
    return { destroyed: true, appearanceCleanupFailed: false };
  } catch {
    return { destroyed: true, appearanceCleanupFailed: true };
  }
}

export function componentInstanceStateLabel(
  state: ComponentInstanceState,
): string {
  switch (state) {
    case "active":
      return "运行中";
    case "suspended":
      return "已挂起";
    case "blocked_dependency":
      return "依赖阻塞";
    case "disabled_component":
      return "组件已停用";
    case "pending_destroy":
      return "正在销毁";
    case "destroyed":
      return "已销毁";
  }
}

function mayCreateInstance(
  registration: ComponentSummary | null,
  slot: WorkspaceComponentSlot,
  currentCount: number,
): boolean {
  if (
    registration === null ||
    !registration.enabled ||
    slot.availability !== "available"
  ) {
    return false;
  }
  switch (registration.instance_policy.kind) {
    case "singleton":
      return currentCount === 0;
    case "multi":
      return true;
    case "limited":
      return currentCount < registration.instance_policy.max_instances;
  }
}

function assertComponentDestroyBinding(
  confirmation: ComponentInstanceDestroyConfirmation,
  binding: ConfirmationBinding,
): void {
  const expected = confirmation.request.binding;
  if (
    binding.plan_id !== expected.plan_id ||
    binding.plan_version !== expected.plan_version ||
    binding.target_type !== expected.target_type ||
    binding.target_id !== expected.target_id ||
    binding.expected_revision !== expected.expected_revision
  ) {
    throw new Error("component.destroy_confirmation_binding_mismatch");
  }
}
