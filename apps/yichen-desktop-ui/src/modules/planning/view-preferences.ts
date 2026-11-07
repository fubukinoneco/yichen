import type { PlanningCalendarView } from "./calendar/dates.js";

export type PlanningViewPreferences = Readonly<{
  view: PlanningCalendarView;
  showCompleted: boolean;
  showUnscheduled: boolean;
}>;

const DEFAULTS: PlanningViewPreferences = Object.freeze({
  view: "month",
  showCompleted: false,
  showUnscheduled: false,
});

export function readPlanningViewPreferences(
  scope: string,
): PlanningViewPreferences {
  try {
    const raw: unknown = JSON.parse(
      localStorage.getItem(`yichen.planning.view:${scope}`) ?? "null",
    );
    if (raw === null || typeof raw !== "object") return DEFAULTS;
    return {
      view:
        "view" in raw &&
        (raw.view === "day" || raw.view === "week" || raw.view === "month")
          ? raw.view
          : DEFAULTS.view,
      showCompleted: "showCompleted" in raw && raw.showCompleted === true,
      showUnscheduled: "showUnscheduled" in raw && raw.showUnscheduled === true,
    };
  } catch {
    return DEFAULTS;
  }
}

export function writePlanningViewPreferences(
  scope: string,
  value: PlanningViewPreferences,
): void {
  try {
    localStorage.setItem(
      `yichen.planning.view:${scope}`,
      JSON.stringify(value),
    );
  } catch {
    // View preferences are optional, never a prerequisite for saving a fact.
  }
}
