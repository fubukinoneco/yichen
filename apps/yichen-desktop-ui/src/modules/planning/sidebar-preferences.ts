export const PLANNING_SIDEBAR_DEFAULT_DAYS = 5;
export function planningSidebarDays(value: number): number {
  return Number.isInteger(value) && value >= 1 && value <= 90
    ? value
    : PLANNING_SIDEBAR_DEFAULT_DAYS;
}
export function readPlanningSidebarDays(scope: string): number {
  try {
    return planningSidebarDays(
      Number(
        localStorage.getItem(`yichen.planning.sidebar-days:${scope}`) ??
          PLANNING_SIDEBAR_DEFAULT_DAYS,
      ),
    );
  } catch {
    return PLANNING_SIDEBAR_DEFAULT_DAYS;
  }
}
export function writePlanningSidebarDays(scope: string, value: number): void {
  try {
    localStorage.setItem(
      `yichen.planning.sidebar-days:${scope}`,
      String(planningSidebarDays(value)),
    );
  } catch {
    // Optional view preferences must not block planning facts.
  }
}
