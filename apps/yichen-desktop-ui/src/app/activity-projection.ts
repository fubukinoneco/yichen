import type {
  ActivityAuthorizedObject,
  ActivityContextEnvelope,
  ActivityContextField,
  ActivityObjectRef,
  IdentityAuthStatus,
  RuntimeModeCapabilities,
  RuntimeModeStatus,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { ActivityContext } from "./activity-context.js";

const capabilityNames = {
  desktop_workspace: "workspace.desktop",
  personal_workspace: "workspace.personal",
  workspace_client: "workspace.client",
  personal_device_service: "workspace.personal_device_service",
  personal_browser: "browser.personal",
  personal_beichen: "beichen.personal",
  circle_service: "circle.service",
  member_registration: "member.registration",
  server_forum: "forum.server",
  service_gateway: "service.gateway",
} as const satisfies Record<keyof RuntimeModeCapabilities, string>;

export function buildActivityContextEnvelope(
  context: ActivityContext,
  auth: IdentityAuthStatus,
  modeStatus: RuntimeModeStatus,
  authorizedObjects: ReadonlyArray<ActivityAuthorizedObject> = [],
  selection: ActivityObjectRef | null = null,
  activeWorkspace: Pick<
    WorkspacePageDeclaration,
    "workspace_id" | "display_name"
  > | null = null,
  desktopWindowTitles: ReadonlyArray<string> | null = null,
): ActivityContextEnvelope {
  const workspaceId =
    activeWorkspace?.workspace_id ?? auth.personal_workspace_id;
  const modeField: ActivityContextField = {
    key: "runtime.mode",
    value: { type: "string", value: modeStatus.mode },
    source: "committed",
    committed_revision: modeStatus.revision,
  };
  const activityFields: ReadonlyArray<ActivityContextField> = [
    {
      key: "activity.scope",
      value: { type: "string", value: context.scope },
      source: "system",
      committed_revision: null,
    },
    {
      key: "activity.module",
      value: { type: "string", value: context.moduleId },
      source: "system",
      committed_revision: null,
    },
  ];
  return {
    projection: {
      schema_version: 1,
      surface: {
        kind: context.surfaceKind,
        surface_id: context.surfaceId,
        title: context.title,
      },
      workspace:
        workspaceId === null || workspaceId === undefined
          ? null
          : {
              workspace_id: workspaceId,
              display_name: activeWorkspace?.display_name ?? "本机个人工作区",
            },
      component: context.component,
      selection,
      available_capabilities: visibleCapabilities(
        modeStatus.capability_policy,
        context.scope,
        selection !== null,
      ),
      fields: [modeField, ...activityFields, ...(desktopWindowTitles === null ? [] : [{
        key: "activity.windows",
        value: { type: "string" as const, value: summarizeDesktopWindows(desktopWindowTitles) },
        source: "system" as const,
        committed_revision: null,
      }])],
    },
    authorized_objects: [...authorizedObjects],
  };
}

function summarizeDesktopWindows(titles: ReadonlyArray<string>): string {
  const names = titles.slice(0, 8).map((title) => {
    const normalized = title.replace(/[\u0000-\u001f\u007f-\u009f]/g, " ").replace(/\s+/g, " ").trim();
    const characters = Array.from(normalized);
    return JSON.stringify(characters.slice(0, 20).join("") + (characters.length > 20 ? "…" : ""));
  });
  return `可见窗口共 ${titles.length} 个${names.length ? `：${names.join("、")}` : ""}${titles.length > 8 ? "（仅列前 8 个）" : ""}`;
}

function visibleCapabilities(
  policy: RuntimeModeCapabilities,
  scope: ActivityContext["scope"],
  selectionPresent: boolean,
): Array<string> {
  const capabilities = new Set<string>(
    Object.entries(capabilityNames).flatMap(([key, name]) =>
      policy[key as keyof RuntimeModeCapabilities] ? [name] : [],
    ),
  );
  capabilities.add(scopeCapability(scope));
  if (selectionPresent) capabilities.add("activity.selection_reference");
  return [...capabilities].sort();
}

function scopeCapability(scope: ActivityContext["scope"]): string {
  switch (scope) {
    case "desktop":
      return "desktop.read_summary";
    case "component":
      return "component.read_summary";
    case "resource":
      return "resource.read_metadata";
    case "forum":
      return "forum.read_summary";
    case "mod_store":
      return "mod_store.read_summary";
    case "settings":
      return "settings.read_summary";
    case "system":
      return "system.read_summary";
  }
}
