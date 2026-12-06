export type PlanningCalendarView = "day" | "week" | "month";

export type PlanningVisibleRange = Readonly<{
  startDate: string;
  endDate: string;
  dates: ReadonlyArray<string>;
}>;

function dateValue(value: string): Date {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (match === null)
    throw Object.assign(new Error("planning.date_invalid"), {
      code: "planning.date_invalid",
    });
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const date = new Date(0);
  date.setUTCHours(12, 0, 0, 0);
  date.setUTCFullYear(year, month - 1, day);
  if (
    !Number.isFinite(date.getTime()) ||
    date.getUTCFullYear() !== year ||
    date.getUTCMonth() !== month - 1 ||
    date.getUTCDate() !== day
  ) {
    throw Object.assign(new Error("planning.date_invalid"), {
      code: "planning.date_invalid",
    });
  }
  return date;
}

function dateKey(value: Date): string {
  return `${String(value.getUTCFullYear()).padStart(4, "0")}-${String(value.getUTCMonth() + 1).padStart(2, "0")}-${String(value.getUTCDate()).padStart(2, "0")}`;
}

export function addPlanningDays(value: string, days: number): string {
  const date = dateValue(value);
  date.setUTCDate(date.getUTCDate() + days);
  return dateKey(date);
}

export function planningDaysBetween(from: string, to: string): number {
  return Math.round(
    (dateValue(to).getTime() - dateValue(from).getTime()) / 86_400_000,
  );
}

export function planningVisibleRange(
  anchor: string,
  view: PlanningCalendarView,
): PlanningVisibleRange {
  const date = dateValue(anchor);
  if (view === "month") date.setUTCDate(1);
  const offset = view === "day" ? 0 : (date.getUTCDay() + 6) % 7;
  date.setUTCDate(date.getUTCDate() - offset);
  const startDate = dateKey(date);
  const days = view === "day" ? 1 : view === "week" ? 7 : 42;
  return {
    startDate,
    endDate: addPlanningDays(startDate, days),
    dates: Array.from({ length: days }, (_, index) =>
      addPlanningDays(startDate, index),
    ),
  };
}

export function navigatePlanningDate(
  anchor: string,
  view: PlanningCalendarView,
  direction: -1 | 1,
): string {
  if (view !== "month")
    return addPlanningDays(anchor, direction * (view === "week" ? 7 : 1));
  const date = dateValue(anchor);
  const day = date.getUTCDate();
  date.setUTCDate(1);
  date.setUTCMonth(date.getUTCMonth() + direction);
  const last = new Date(date);
  last.setUTCMonth(last.getUTCMonth() + 1, 0);
  date.setUTCDate(Math.min(day, last.getUTCDate()));
  return dateKey(date);
}

const dateTitleFormatter = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric",
  month: "long",
  day: "numeric",
  timeZone: "UTC",
});
const monthTitleFormatter = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric",
  month: "long",
  timeZone: "UTC",
});
const weekdayFormatter = new Intl.DateTimeFormat("zh-CN", {
  weekday: "short",
  timeZone: "UTC",
});
const shortDateFormatter = new Intl.DateTimeFormat("zh-CN", {
  month: "numeric",
  day: "numeric",
  timeZone: "UTC",
});

export function planningDateTitle(date: string): string {
  return dateTitleFormatter.format(dateValue(date));
}

export function createPlanningLunarFormatter(
  create: (locale: string, options: Intl.DateTimeFormatOptions) => Intl.DateTimeFormat =
    (locale, options) => new Intl.DateTimeFormat(locale, options),
): (date: string) => string | null {
  try {
    const formatter = create("zh-CN", { calendar: "chinese", month: "long", day: "numeric", timeZone: "UTC" });
    if (formatter.resolvedOptions().calendar !== "chinese") return () => null;
    return date => {
      const parts = formatter.formatToParts(dateValue(date));
      const month = parts.find(part => part.type === "month")?.value;
      const day = parts.find(part => part.type === "day")?.value;
      return month === undefined || day === undefined ? null : `${month}${day}日`;
    };
  } catch { return () => null; }
}

export const planningLunarDateLabel = createPlanningLunarFormatter();

export function planningRangeTitle(
  anchor: string,
  view: PlanningCalendarView,
): string {
  if (view === "month") return monthTitleFormatter.format(dateValue(anchor));
  if (view === "day") return planningDateTitle(anchor);
  const range = planningVisibleRange(anchor, view);
  return `${planningDateTitle(range.startDate)} - ${shortDateFormatter.format(dateValue(addPlanningDays(range.endDate, -1)))}`;
}

export function planningDayLabel(
  date: string,
): Readonly<{ weekday: string; date: string; day: number }> {
  const value = dateValue(date);
  return {
    weekday: weekdayFormatter.format(value),
    date: shortDateFormatter.format(value),
    day: value.getUTCDate(),
  };
}

export function createPlanningDateFormatter(timeZone: string) {
  const formatter = new Intl.DateTimeFormat("en-CA", {
    timeZone,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
  return (instant: number): Readonly<{ date: string; time: string }> => {
    if (!Number.isFinite(instant)) throw new Error("planning.time_invalid");
    const parts = formatter.formatToParts(instant);
    const part = (type: Intl.DateTimeFormatPartTypes): string =>
      parts.find((value) => value.type === type)?.value ?? "";
    return {
      date: `${part("year").padStart(4, "0")}-${part("month")}-${part("day")}`,
      time: `${part("hour")}:${part("minute")}`,
    };
  };
}

export function planningSystemTimeZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone;
}
