import { useCallback, useEffect, useMemo, useState } from "react";
import { createPlanningDateFormatter } from "./calendar/dates.js";

export function planningNextDayBoundary(now: number, timeZone: string): number {
  const format = createPlanningDateFormatter(timeZone);
  const current = format(now).date;
  let low = now;
  let high = now + 48 * 60 * 60 * 1_000;
  // Search the next local date boundary instead of assuming every day is 24 hours.
  while (high - low > 1) {
    const middle = Math.floor((low + high) / 2);
    if (format(middle).date === current) low = middle;
    else high = middle;
  }
  return high;
}

export function usePlanningToday(timeZone: string) {
  const formatter = useMemo(
    () => createPlanningDateFormatter(timeZone),
    [timeZone],
  );
  const [today, setToday] = useState(() => formatter(Date.now()).date);
  const refresh = useCallback(
    () => setToday(formatter(Date.now()).date),
    [formatter],
  );
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>;
    const update = () => {
      clearTimeout(timer);
      refresh();
      const now = Date.now();
      timer = setTimeout(
        update,
        planningNextDayBoundary(now, timeZone) - now + 1,
      );
    };
    update();
    const visible = () => {
      if (document.visibilityState === "visible") update();
    };
    document.addEventListener("visibilitychange", visible);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [refresh, timeZone]);
  return { today, refresh };
}
