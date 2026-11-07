export const AI_DESKTOP_WINDOW_ID = "system-window:ai-conversation";

export type AiDesktopPointerIntent = "none" | "open_standard_window";

export function aiDesktopPointerIntent(button: number): AiDesktopPointerIntent {
  return button === 2 ? "open_standard_window" : "none";
}

export type FrameworkDesktopAiActivityContext = Readonly<{
  surfaceKind: "desktop";
  surfaceId: string;
  title: string;
  component: null;
  scope: "desktop";
  moduleId: "system.desktop";
}>;

export function frameworkDesktopAiActivityContext(
  workspaceId: string,
): FrameworkDesktopAiActivityContext {
  return {
    surfaceKind: "desktop",
    surfaceId: `desktop:${workspaceId}`,
    title: "易辰框架桌面",
    component: null,
    scope: "desktop",
    moduleId: "system.desktop",
  };
}

export function shouldShowContextualAiFloat(
  expandedWindow: string | null,
  authenticated: boolean,
): boolean {
  return (
    authenticated &&
    expandedWindow !== null &&
    expandedWindow !== AI_DESKTOP_WINDOW_ID
  );
}
