import { describe, expect, it } from "bun:test";
import { resolve } from "path";
import {
  formatDate,
  getDateString,
  dateInputValue,
  dateFromSnapshotId,
  getSquashedDateString,
  getDateTimeString,
  getYearMonthString,
  getLocaleDateString,
  LocalDate,
  ViewDate,
  IsDate,
  isCalendarDate,
} from "./date";

const REPO_ROOT = resolve(import.meta.dir, "..", "..", "..", "..");

describe("getDateString", () => {
  it("should format date as YYYY-MM-DD", () => {
    const date = new Date(2024, 5, 15); // June 15, 2024
    expect(getDateString(date)).toBe("2024-06-15");
  });

  it("should pad single-digit months", () => {
    const date = new Date(2024, 0, 1); // January 1, 2024
    expect(getDateString(date)).toBe("2024-01-01");
  });

  it("should pad single-digit days", () => {
    const date = new Date(2024, 11, 5); // December 5, 2024
    expect(getDateString(date)).toBe("2024-12-05");
  });

  it("reads the LOCAL calendar day in the evening in a western zone", () => {
    // getDateString builds from local components; toISOString reads UTC.
    // A midday fixture passes under both, so the fixture is 18:00 on the
    // last day of a month — UTC already reads the next day (and the next
    // month). Pin the zone in a child process: process.env.TZ in-process
    // leaks into every suite that runs after this one.
    const script = [
      'import { getDateString } from "./src/client/common/utils/date";',
      "const d = new Date(2026, 8, 30, 18, 0, 0);",
      "console.log(JSON.stringify({ local: getDateString(d), utc: d.toISOString().slice(0, 10) }));",
    ].join("\n");

    const { stdout, stderr, exitCode } = Bun.spawnSync({
      cmd: ["bun", "-e", script],
      cwd: REPO_ROOT,
      env: { ...process.env, TZ: "America/Los_Angeles" },
    });
    expect(exitCode, stderr.toString()).toBe(0);

    const { local, utc } = JSON.parse(stdout.toString());
    // The fixture only proves anything if the two readings really do differ.
    expect(utc).toBe("2026-10-01");
    expect(local).toBe("2026-09-30");
  });
});

describe("dateInputValue", () => {
  it("reads the LOCAL calendar day, not the UTC one", () => {
    // Same evening-of-the-last-day shape as getDateString above, for a
    // stored ISO instant with an explicit offset: 18:00 PDT is 01:00 UTC
    // the next day.
    const script = [
      'import { dateInputValue } from "./src/client/common/utils/date";',
      'const raw = "2026-09-30T18:00:00-07:00";',
      "console.log(JSON.stringify({ rendered: dateInputValue(raw), utc: new Date(raw).toISOString().slice(0, 10) }));",
    ].join("\n");

    const { stdout, stderr, exitCode } = Bun.spawnSync({
      cmd: ["bun", "-e", script],
      cwd: REPO_ROOT,
      env: { ...process.env, TZ: "America/Los_Angeles" },
    });
    expect(exitCode, stderr.toString()).toBe(0);

    const { rendered, utc } = JSON.parse(stdout.toString());
    expect(utc).toBe("2026-10-01");
    expect(rendered).toBe("2026-09-30");
  });

  it("returns '' for an empty, null, or undefined value", () => {
    expect(dateInputValue("")).toBe("");
    expect(dateInputValue(null)).toBe("");
    expect(dateInputValue(undefined)).toBe("");
  });

  it("falls back to the first 10 chars when the value is not a real date", () => {
    expect(dateInputValue("2026-09-30-garbage")).toBe("2026-09-30");
  });
});

describe("dateFromSnapshotId", () => {
  it("reads back the day the id encodes", () => {
    expect(dateFromSnapshotId("a-20260710")).toBe("2026-07-10");
    expect(dateFromSnapshotId("holding-acct-A-sec-1-20260701")).toBe("2026-07-01");
    expect(dateFromSnapshotId("acct-99-20260710")).toBe("2026-07-10");
  });

  it("returns null for an id that is not the expected shape", () => {
    expect(dateFromSnapshotId("acct-1")).toBe(null);
    expect(dateFromSnapshotId("")).toBe(null);
    expect(dateFromSnapshotId("a-2026071")).toBe(null);
  });

  it("is the day a holding row must show when its stored timestamp renders a day early", () => {
    // A holding snapshot dated 2026-07-01 reaches the browser as the
    // midnight-UTC carrier `2026-07-01T00:00:00.000Z`, which renders as
    // 2026-06-30 in America/Los_Angeles — while its id says 2026-07-01.
    // Pin the zone in a child process (never `process.env.TZ` in-process).
    const script = [
      'import { dateInputValue, dateFromSnapshotId } from "./src/client/common/utils/date";',
      'const id = "holding-acct-A-sec-1-20260701";',
      'const stored = "2026-07-01T00:00:00.000Z";',
      "console.log(JSON.stringify({",
      "  fromId: dateFromSnapshotId(id) ?? dateInputValue(stored),",
      "  fromTimestamp: dateInputValue(stored),",
      "}));",
    ].join("\n");

    const { stdout, stderr, exitCode } = Bun.spawnSync({
      cmd: ["bun", "-e", script],
      cwd: REPO_ROOT,
      env: { ...process.env, TZ: "America/Los_Angeles" },
    });
    expect(exitCode, stderr.toString()).toBe(0);

    const { fromId, fromTimestamp } = JSON.parse(stdout.toString());
    // The fixture only proves anything if the two readings really do differ.
    expect(fromTimestamp).toBe("2026-06-30");
    expect(fromId).toBe("2026-07-01");
  });
});

describe("getSquashedDateString", () => {
  it("should format date as YYYYMMDD", () => {
    const date = new Date(2024, 5, 15);
    expect(getSquashedDateString(date)).toBe("20240615");
  });

  it("should pad single-digit months and days", () => {
    const date = new Date(2024, 0, 1);
    expect(getSquashedDateString(date)).toBe("20240101");
  });
});

describe("getDateTimeString", () => {
  it("should add T00:00:00 to date string", () => {
    expect(getDateTimeString("2024-06-15")).toBe("2024-06-15T00:00:00");
  });

  it("should not duplicate T if already present", () => {
    expect(getDateTimeString("2024-06-15T12:30:00")).toBe("2024-06-15T12:30:00");
  });

  it("should handle Date objects", () => {
    const date = new Date(2024, 5, 15);
    expect(getDateTimeString(date)).toBe("2024-06-15T00:00:00");
  });
});

describe("getYearMonthString", () => {
  it("should format date as YYYY-MM", () => {
    const date = new Date(2024, 5, 15);
    expect(getYearMonthString(date)).toBe("2024-06");
  });

  it("should pad single-digit months", () => {
    const date = new Date(2024, 0, 15);
    expect(getYearMonthString(date)).toBe("2024-01");
  });
});

describe("getLocaleDateString", () => {
  it("should format date in US locale", () => {
    const date = new Date(2024, 5, 15);
    const result = getLocaleDateString(date);
    expect(result).toContain("Jun");
    expect(result).toContain("15");
    expect(result).toContain("2024");
  });
});

describe("formatDate", () => {
  it("should format a date-only string the way the detail panels do", () => {
    // A bare YYYY-MM-DD reads as local midnight, so the day is exact in any timezone.
    expect(formatDate("2026-01-19")).toBe("Jan 19, 2026");
  });

  it("should format a full timestamp", () => {
    // The rendered day follows the runtime timezone for an offset timestamp,
    // so pin the month and year, not the day.
    const result = formatDate("2026-01-19T16:22:32.431-08:00");
    expect(result).toContain("Jan");
    expect(result).toContain("2026");
  });

  it("should fall back to Unknown for a missing value", () => {
    expect(formatDate(null)).toBe("Unknown");
    expect(formatDate(undefined)).toBe("Unknown");
    expect(formatDate("")).toBe("Unknown");
  });

  it("should fall back to Unknown, never Invalid Date, for an unparseable value", () => {
    expect(formatDate("garbage")).toBe("Unknown");
  });

  it("should use a caller-supplied fallback", () => {
    expect(formatDate(null, "Never")).toBe("Never");
    expect(formatDate("garbage", "Never")).toBe("Never");
  });
});

describe("LocalDate", () => {
  it("should interpret YYYY-MM-DD as local timezone", () => {
    const date = new LocalDate("2024-06-15");
    expect(date.getFullYear()).toBe(2024);
    expect(date.getMonth()).toBe(5); // June
    expect(date.getDate()).toBe(15);
  });

  it("should handle Date objects", () => {
    const original = new Date(2024, 5, 15);
    const local = new LocalDate(original);
    expect(local.getFullYear()).toBe(2024);
    expect(local.getMonth()).toBe(5);
    expect(local.getDate()).toBe(15);
  });

  it("should handle timestamps", () => {
    const timestamp = new Date(2024, 5, 15).getTime();
    const local = new LocalDate(timestamp);
    expect(local.getFullYear()).toBe(2024);
  });

  it("should default to current date", () => {
    const local = new LocalDate();
    const now = new Date();
    expect(local.getFullYear()).toBe(now.getFullYear());
  });

  // Timezone-specific tests
  describe("timezone handling", () => {
    it("should avoid off-by-one day issues that occur with regular Date parsing", () => {
      // Regular Date("YYYY-MM-DD") interprets as UTC midnight, which can shift
      // the local date backwards in negative UTC offset timezones (e.g., PST/PDT).
      // LocalDate should always give the expected local date.
      const dateString = "2024-01-15";
      const localDate = new LocalDate(dateString);

      // LocalDate should always return the date as written in the string
      expect(localDate.getDate()).toBe(15);
      expect(localDate.getMonth()).toBe(0); // January
      expect(localDate.getFullYear()).toBe(2024);
    });

    it("should preserve date components regardless of timezone offset", () => {
      // Test multiple dates throughout the year to catch DST edge cases
      const testDates = [
        "2024-01-01", // New Year's Day (standard time)
        "2024-03-10", // DST transition day (US)
        "2024-06-15", // Summer (daylight time)
        "2024-11-03", // DST fall-back day (US)
        "2024-12-31", // New Year's Eve
      ];

      for (const dateString of testDates) {
        const localDate = new LocalDate(dateString);
        const [year, month, day] = dateString.split("-").map(Number);

        expect(localDate.getFullYear()).toBe(year);
        expect(localDate.getMonth()).toBe(month - 1); // JS months are 0-indexed
        expect(localDate.getDate()).toBe(day);
      }
    });

    it("should handle ISO date strings with time component normally", () => {
      // When a time component is included, LocalDate should behave like regular Date
      const isoString = "2024-06-15T12:30:00";
      const localDate = new LocalDate(isoString);
      const regularDate = new Date(isoString);

      expect(localDate.getTime()).toBe(regularDate.getTime());
    });

    it("should have different internal time than regular Date for YYYY-MM-DD strings", () => {
      // This test demonstrates the core difference: LocalDate interprets the
      // date string as local midnight, while regular Date interprets it as UTC midnight
      const dateString = "2024-06-15";
      const localDate = new LocalDate(dateString);
      const regularDate = new Date(dateString);

      // They should represent the same calendar date in local time
      expect(localDate.getDate()).toBe(15);

      // But their internal timestamps differ by the timezone offset
      // (unless in UTC+0 timezone)
      const timezoneOffsetMs = localDate.getTimezoneOffset() * 60 * 1000;
      if (timezoneOffsetMs !== 0) {
        expect(localDate.getTime()).not.toBe(regularDate.getTime());
        expect(localDate.getTime() - regularDate.getTime()).toBe(timezoneOffsetMs);
      }
    });
  });
});

describe("ViewDate", () => {
  describe("month interval", () => {
    it("should get end of month", () => {
      const view = new ViewDate("month", new Date(2024, 5, 15)); // June 15
      const end = view.getEndDate();
      expect(end.getMonth()).toBe(5); // June
      expect(end.getDate()).toBe(30); // Last day of June
    });

    it("should get start of month", () => {
      const view = new ViewDate("month", new Date(2024, 5, 15));
      const start = view.getStartDate();
      expect(start.getMonth()).toBe(5);
      expect(start.getDate()).toBe(1);
    });

    it("should navigate to next month", () => {
      const view = new ViewDate("month", new Date(2024, 5, 15));
      view.next();
      const end = view.getEndDate();
      expect(end.getMonth()).toBe(6); // July
    });

    it("should navigate to previous month", () => {
      const view = new ViewDate("month", new Date(2024, 5, 15));
      view.previous();
      const end = view.getEndDate();
      expect(end.getMonth()).toBe(4); // May
    });
  });

  describe("year interval", () => {
    it("should get end of year", () => {
      const view = new ViewDate("year", new Date(2024, 5, 15));
      const end = view.getEndDate();
      expect(end.getFullYear()).toBe(2024);
      expect(end.getMonth()).toBe(11); // December
      expect(end.getDate()).toBe(31);
    });

    it("should get start of year", () => {
      const view = new ViewDate("year", new Date(2024, 5, 15));
      const start = view.getStartDate();
      expect(start.getFullYear()).toBe(2024);
      expect(start.getMonth()).toBe(0); // January
      expect(start.getDate()).toBe(1);
    });
  });

  it("should clone correctly", () => {
    const view = new ViewDate("month", new Date(2024, 5, 15));
    const clone = view.clone();
    clone.next();
    // Original should be unchanged
    expect(view.getEndDate().getMonth()).toBe(5);
    expect(clone.getEndDate().getMonth()).toBe(6);
  });

  it("should check if date is within interval", () => {
    const view = new ViewDate("month", new Date(2024, 5, 15));
    expect(view.has(new Date(2024, 5, 1))).toBe(true);
    expect(view.has(new Date(2024, 5, 30))).toBe(true);
    expect(view.has(new Date(2024, 6, 1))).toBe(false);
  });

  it("should calculate span from date", () => {
    const view = new ViewDate("month", new Date(2024, 5, 15)); // June
    expect(view.getSpanFrom(new Date(2024, 3, 1))).toBe(2); // April -> June = 2 months
    expect(view.getSpanFrom(new Date(2024, 5, 1))).toBe(0); // Same month
    expect(view.getSpanFrom(new Date(2024, 7, 1))).toBe(-2); // August -> June = -2 months
  });

  describe("setInterval", () => {
    it("should clamp to current month when switching from year to month for current/future year", () => {
      // Create a yearly view far in the future (guaranteed to be future)
      const futureYear = new Date().getFullYear() + 1;
      const view = new ViewDate("year", new Date(futureYear, 5, 15));
      // End date should be Dec 31 of futureYear
      expect(view.getEndDate().getFullYear()).toBe(futureYear);
      expect(view.getEndDate().getMonth()).toBe(11); // December

      // Switch to month — should clamp to current month since Dec futureYear is future
      view.setInterval("month");
      const now = new Date();
      expect(view.getEndDate().getMonth()).toBe(now.getMonth());
      expect(view.getEndDate().getFullYear()).toBe(now.getFullYear());
    });

    it("should keep December when switching from past year to month", () => {
      const view = new ViewDate("year", new Date(2020, 5, 15));
      expect(view.getEndDate().getFullYear()).toBe(2020);
      expect(view.getEndDate().getMonth()).toBe(11); // December

      // Switch to month — Dec 2020 is in the past, should stay
      view.setInterval("month");
      expect(view.getEndDate().getMonth()).toBe(11); // December
      expect(view.getEndDate().getFullYear()).toBe(2020);
    });
  });
});

describe("ViewDate all time", () => {
  const now = new Date();
  const thisMonthEnd = new ViewDate("month").getEndDate();
  const allTime = () => new ViewDate("all", undefined, new Date(2022, 2, 17)); // Mar 17 2022

  it("runs from the first day of the start's month through the end of this month", () => {
    const view = allTime();
    expect(view.getStartDate()).toEqual(new Date(2022, 2, 1));
    expect(view.getEndDate()).toEqual(thisMonthEnd);
  });

  it("ends this month whatever date it is given", () => {
    const view = new ViewDate("all", new Date(2020, 0, 1), new Date(2019, 0, 1));
    expect(view.getEndDate()).toEqual(thisMonthEnd);
  });

  it("without a start, or with a start after this month, is just this month", () => {
    const thisMonthStart = new Date(now.getFullYear(), now.getMonth(), 1);
    expect(new ViewDate("all").getStartDate()).toEqual(thisMonthStart);
    const later = new Date(now.getFullYear() + 1, 0, 1);
    expect(new ViewDate("all", undefined, later).getStartDate()).toEqual(thisMonthStart);
  });

  it("has every date from its start through its end, and none outside", () => {
    const view = allTime();
    expect(view.has(new Date(2022, 2, 1))).toBe(true);
    expect(view.has(new Date(2024, 6, 4))).toBe(true);
    expect(view.has(now)).toBe(true);
    expect(view.has(new Date(2022, 1, 28))).toBe(false);
    expect(view.has(new Date(now.getFullYear() + 1, 0, 1))).toBe(false);
  });

  it("does not step: it has no previous or next period", () => {
    const view = allTime();
    view.previous();
    view.next(3);
    expect(view.getStartDate()).toEqual(new Date(2022, 2, 1));
    expect(view.getEndDate()).toEqual(thisMonthEnd);
  });

  it("changes count from the moment before it begins", () => {
    expect(allTime().getPreviousEndDate()).toEqual(new Date(new Date(2022, 2, 1).getTime() - 1));
    const month = new ViewDate("month", new Date(2024, 5, 15));
    const may = new ViewDate("month", new Date(2024, 4, 1));
    expect(month.getPreviousEndDate()).toEqual(may.getEndDate());
  });

  it("charts over it step by year, and a point in time reads this month", () => {
    const view = allTime();
    expect(view.getStepInterval()).toBe("year");
    expect(view.getSpanFrom(new Date(now.getFullYear() - 2, 5, 1))).toBe(2);
    const point = view.toPointInTime();
    expect(point.getInterval()).toBe("month");
    expect(point.getEndDate()).toEqual(thisMonthEnd);
    expect(new ViewDate("year").toPointInTime().getInterval()).toBe("year");
  });

  it("reads All Time and keeps its start when cloned", () => {
    const view = allTime();
    expect(view.toString()).toBe("All Time");
    expect(view.clone().getStartDate()).toEqual(new Date(2022, 2, 1));
    expect(view.isAllTime()).toBe(true);
    expect(new ViewDate("month").isAllTime()).toBe(false);
  });

  it("switching to a month or a year lands on this one", () => {
    const toMonth = allTime().setInterval("month");
    expect(toMonth.getEndDate()).toEqual(thisMonthEnd);
    const toYear = allTime().setInterval("year");
    expect(toYear.getEndDate()).toEqual(new ViewDate("year").getEndDate());
    const fromYear = new ViewDate("year", new Date(2020, 5, 15)).setInterval("all");
    expect(fromYear.getEndDate()).toEqual(thisMonthEnd);
  });
});

describe("IsDate", () => {
  it("should check if within same month", () => {
    const checker = new IsDate(new Date(2024, 5, 15));
    expect(checker.within("month").from(new Date(2024, 5, 1))).toBe(true);
    expect(checker.within("month").from(new Date(2024, 5, 30))).toBe(true);
    expect(checker.within("month").from(new Date(2024, 6, 1))).toBe(false);
  });

  it("should check if within same year", () => {
    const checker = new IsDate(new Date(2024, 5, 15));
    expect(checker.within("year").from(new Date(2024, 0, 1))).toBe(true);
    expect(checker.within("year").from(new Date(2024, 11, 31))).toBe(true);
    expect(checker.within("year").from(new Date(2023, 5, 15))).toBe(false);
  });
});

describe("isCalendarDate", () => {
  it("accepts a day that exists, leap days included", () => {
    expect(["2026-03-02", "2024-02-29", "2026-12-31"].map(isCalendarDate)).toEqual([true, true, true]);
  });

  it("refuses impossible days and other shapes without throwing", () => {
    const bad = ["2026-02-30", "2025-02-29", "2026-13-01", "2026-00-10", "2026-03-32", "2026-3-2", "20260302", "", null, 20260302];
    expect(bad.map((v) => isCalendarDate(v))).toEqual(bad.map(() => false));
  });
});
