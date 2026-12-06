export const DEFAULT_DESKTOP_ID = "desktop.main";
export const DEFAULT_DESKTOP_NAME = "默认桌面";

export function desktopPageDisplayName(desktopId: string, name: string): string {
  return desktopId === DEFAULT_DESKTOP_ID && (name === "Desktop 1" || name === "桌面 1") ? DEFAULT_DESKTOP_NAME : name;
}
