import assert from "node:assert/strict";
import test from "node:test";
import {
  addPlanningDays,
  createPlanningDateFormatter,
  navigatePlanningDate,
  planningVisibleRange,
} from "../src/modules/planning/calendar/dates.js";

test("calendar date navigation is date-only across leap days and year boundaries", () => {
  assert.equal(addPlanningDays("2024-02-28", 1), "2024-02-29");
  assert.equal(addPlanningDays("2026-02-28", 1), "2026-03-01");
  assert.equal(addPlanningDays("2026-12-31", 1), "2027-01-01");
  assert.equal(addPlanningDays("0001-01-01", 1), "0001-01-02");
  assert.throws(
    () => addPlanningDays("2026-02-29", 1),
    /planning.date_invalid/,
  );
  assert.throws(
    () => addPlanningDays("2026-13-01", 1),
    /planning.date_invalid/,
  );
});

test("visible day week and month projections have bounded exclusive ranges", () => {
  const day = planningVisibleRange("2026-10-01", "day");
  assert.deepEqual(day, {
    startDate: "2026-10-01",
    endDate: "2026-10-02",
    dates: ["2026-10-01"],
  });
  const week = planningVisibleRange("2026-10-01", "week");
  assert.equal(week.startDate, "2026-09-28");
  assert.equal(week.endDate, "2026-10-05");
  assert.equal(week.dates.length, 7);
  const month = planningVisibleRange("2026-10-01", "month");
  assert.equal(month.startDate, "2026-09-28");
  assert.equal(month.endDate, "2026-11-09");
  assert.equal(month.dates.length, 42);
  assert.equal(new Set(month.dates).size, 42);
});

test("month navigation clamps the selected day without carrying into another month", () => {
  assert.equal(navigatePlanningDate("2026-01-31", "month", 1), "2026-02-28");
  assert.equal(navigatePlanningDate("2024-01-31", "month", 1), "2024-02-29");
  assert.equal(navigatePlanningDate("2026-03-31", "month", -1), "2026-02-28");
  assert.equal(navigatePlanningDate("2026-12-15", "month", 1), "2027-01-15");
});

test("timed calendar projection follows IANA timezone and DST through Intl", () => {
  const hongKong = createPlanningDateFormatter("Asia/Hong_Kong");
  assert.deepEqual(hongKong(Date.parse("2026-09-30T16:00:00Z")), {
    date: "2026-10-01",
    time: "00:00",
  });
  const newYork = createPlanningDateFormatter("America/New_York");
  assert.deepEqual(newYork(Date.parse("2026-03-08T06:30:00Z")), {
    date: "2026-03-08",
    time: "01:30",
  });
  assert.deepEqual(newYork(Date.parse("2026-03-08T07:30:00Z")), {
    date: "2026-03-08",
    time: "03:30",
  });
});
