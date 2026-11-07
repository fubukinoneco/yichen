import type { ActivityComponentRef } from "../../../../.tmp/yichen-contracts/index.js";
import {
  activeDesktopWindows,
  type DesktopWindowRecord,
  type WindowManagerState,
} from "../windows/window-state.js";
import type {
  FullPageTarget,
  SettingsSection,
  SystemToolTarget,
} from "./app-state.js";

export type ActivitySurfaceKind =
  | "full_page"
  | "window"
  | "system_surface"
  | "desktop";

export type ActivityScope =
  | "desktop"
  | "component"
  | "resource"
  | "forum"
  | "mod_store"
  | "settings"
  | "system";

export type ActivityContext = Readonly<{
  surfaceKind: ActivitySurfaceKind;
  surfaceId: string;
  title: string;
  component: ActivityComponentRef | null;
  scope: ActivityScope;
  moduleId: string;
}>;

export function resolveActivityContext({
  activeSubpage,
  activeSettingsSection,
  activeSystemTool,
  windowManager,
  activeWorkspace,
}: Readonly<{
  activeSubpage: FullPageTarget | null;
  activeSettingsSection: SettingsSection;
  activeSystemTool: SystemToolTarget;
  windowManager: WindowManagerState;
  activeWorkspace?: Readonly<{ workspaceId: string; displayName: string }>;
}>): ActivityContext {
  if (activeSubpage !== null) {
    const moduleId =
      activeSubpage === "settings"
        ? `system.settings.${activeSettingsSection}`
        : systemModuleId(activeSubpage);
    return {
      surfaceKind: "full_page",
      surfaceId:
        activeSubpage === "settings"
          ? `subpage:${activeSubpage}:${activeSettingsSection}`
          : `subpage:${activeSubpage}`,
      title: fullPageTitle(activeSubpage, activeSettingsSection),
      component: null,
      scope: activityScopeForModuleId(moduleId),
      moduleId,
    };
  }

  const topWindow = activeDesktopWindows(windowManager).reduce<
    WindowManagerState["windows"][number] | null
  >(
    (top, candidate) =>
      top === null || candidate.zIndex > top.zIndex ? candidate : top,
    null,
  );
  if (topWindow !== null) {
    return activityContextForWindow(topWindow, "window");
  }

  if (activeSystemTool !== "ai") {
    const moduleId = systemModuleId(activeSystemTool);
    return {
      surfaceKind: "system_surface",
      surfaceId: `system:${activeSystemTool}`,
      title: systemSurfaceTitle(activeSystemTool),
      component: null,
      scope: activityScopeForModuleId(moduleId),
      moduleId,
    };
  }

  return {
    surfaceKind: "desktop",
    surfaceId: `desktop:${activeWorkspace?.workspaceId ?? "personal"}`,
    title: activeWorkspace?.displayName ?? "个人桌面",
    component: null,
    scope: "desktop",
    moduleId: "system.desktop",
  };
}

export function activityContextForWindow(
  window: DesktopWindowRecord,
  surfaceKind: Extract<ActivitySurfaceKind, "window" | "full_page">,
): ActivityContext {
  const component =
    window.kind === "component_view"
      ? {
          component_id: window.componentId,
          instance_id: window.instanceId,
          view_id: window.viewId,
        }
      : null;
  const moduleId =
    window.kind === "component_view"
      ? window.componentId
      : window.kind === "browser"
        ? "system.browser"
        : window.kind === "workspace_summary"
          ? "system.workspaces"
          : window.kind === "server_forum"
            ? "server.forum"
            : window.kind === "ai_conversation"
              ? "system.desktop"
              : window.kind === "fixed_module"
                ? window.contextRef
                : "system.window";
  return {
    surfaceKind,
    surfaceId: `window:${window.id}`,
    title: window.title,
    component,
    scope:
      window.kind === "component_view"
        ? activityScopeForModuleId(moduleId)
        : window.kind === "server_forum"
          ? "forum"
          : window.kind === "fixed_module"
            ? activityScopeForModuleId(moduleId)
            : moduleId === "system.desktop"
              ? "desktop"
              : "system",
    moduleId,
  };
}

export function activityScopeForModuleId(moduleId: string): ActivityScope {
  if (moduleId === "server.forum") return "forum";
  if (
    moduleId === "system.resource_manager" ||
    moduleId === "system.knowledge_tables" ||
    moduleId === "system.resource_explorer"
  ) {
    return "resource";
  }
  if (moduleId === "system.mod_store" || moduleId === "server.repository") {
    return "mod_store";
  }
  if (moduleId.startsWith("system.settings.")) return "settings";
  if (moduleId === "system.desktop") return "desktop";
  if (
    moduleId === "system.component_catalog" ||
    moduleId.startsWith("yichen.")
  ) {
    return "component";
  }
  return "system";
}

function fullPageTitle(
  target: FullPageTarget,
  _settingsSection: SettingsSection,
): string {
  if (target !== "settings") return systemSurfaceTitle(target);
  return "易辰设置";
}

function systemModuleId(target: Exclude<SystemToolTarget, "ai">): string {
  switch (target) {
    case "components":
      return "system.component_catalog";
    case "resource_manager":
      return "system.resource_manager";
    case "workspaces":
      return "system.workspaces";
    case "server_control":
      return "system.server_control";
    case "profile":
      return "system.profile";
    case "planner":
      return "system.planner";
    case "notebook":
      return "system.notebook";
    case "multimedia":
      return "system.multimedia";
    case "pixel_room":
      return "system.pixel_room";
    case "browser":
      return "system.browser";
    case "jobs":
      return "system.job_center";
    case "downloads":
      return "system.download_center";
    case "local_files":
      return "system.local_file_manager";
    case "mods":
      return "system.modules";
    case "forum":
      return "server.forum";
    case "mod_store":
      return "system.mod_store";
    case "llm_jobs":
      return "system.job_center";
    case "live2d":
      return "system.ai_avatar";
    case "notifications":
      return "system.job_center";
    case "settings":
      return "system.settings.general";
    case "vision_control":
      return "system.vision_control";
  }
}

function systemSurfaceTitle(target: Exclude<SystemToolTarget, "ai">): string {
  switch (target) {
    case "profile":
      return "个人信息";
    case "planner":
      return "日历与任务规划";
    case "notebook":
      return "笔记本";
    case "multimedia":
      return "多媒体";
    case "pixel_room":
      return "像素房间";
    case "workspaces":
      return "工作区";
    case "server_control":
      return "服务器控制";
    case "browser":
      return "浏览器";
    case "vision_control":
      return "视觉模块";
    case "components":
      return "组件";
    case "resource_manager":
      return "资源管理器";
    case "jobs":
      return "系统作业状态";
    case "live2d":
      return "AI 形象设置";
    case "notifications":
      return "系统作业状态";
    case "downloads":
      return "上传与下载";
    case "local_files":
      return "文件";
    case "mods":
      return "模组";
    case "forum":
      return "论坛";
    case "mod_store":
      return "仓库";
    case "llm_jobs":
      return "系统作业状态";
    case "settings":
      return "易辰设置";
  }
}
