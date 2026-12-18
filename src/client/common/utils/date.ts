import { Interval, isDate, isString, isUndefined } from "client/common";

export const ONE_DAY = 1000 * 60 * 60 * 24;
export const THIRTY_DAYS = 1000 * 60 * 60 * 24 * 30;

/**
 * This class is designed to determine certain logics with given date.
 * For example: `new IsDate().within("month").from(new Date("2022-08-14"))`
 */
export class IsDate {
  private interval?: Interval;
  private now: Date;

  constructor(date?: Date) {
    const now = date || new Date();
    this.now = now;

    let dayNumber = now.getDay() - 1;
    if (dayNumber === -1) dayNumber = 6;
  }

  public within = (interval: Interval) => {
    this.interval = interval;
    return { from: this.from };
  };

  private from = (date: Date) => {
    const { now, interval } = this;

    const thisYear = now.getFullYear();
    const compareYear = date.getFullYear();
    if (thisYear !== compareYear) return false;
    if (interval === "year") return true;

    const thisMonth = now.getMonth();
    const compareMonth = date.getMonth();
    if (thisMonth !== compareMonth) return false;
    if (interval === "month") return true;

    return false;
  };
}

/**
 * The periods the view-date picker offers: a month, a year, or all time.
 * Budget capacities only ever use `Interval`; "all" is a view, not a rate.
 */
export type ViewInterval = Interval | "all";

const startOfMonth = (date: Date) => new Date(date.getFullYear(), date.getMonth(), 1);

/**
 * The period every page renders against. A month or a year steps with
 * `previous` / `next`. All time runs from the first day of the earliest
 * transaction's month through the end of the current month: it has no
 * neighbors, so stepping it does nothing, and a chart over it steps by year
 * (`getStepInterval`).
 */
export class ViewDate {
  protected date: Date;
  protected interval: ViewInterval;
  /** All time only: where it begins. */
  protected start?: Date;

  /**
   * `start` only matters for all time: the date of the earliest transaction.
   * Without it all time is just the current month. All time always ends at
   * the end of the current month, whatever `date` says.
   */
  constructor(interval: ViewInterval, date?: Date, start?: Date) {
    this.interval = interval;
    this.date = interval === "all" ? new Date() : (date ?? new Date());
    if (start) this.start = startOfMonth(start);
    this.current();
  }

  getEndDate = () => this.date;

  getStartDate = () => {
    if (this.interval === "all") {
      const currentMonth = startOfMonth(this.date);
      return this.start && this.start < currentMonth ? this.start : currentMonth;
    }
    const clone = this.clone().previous();
    const date = new Date(clone.getEndDate());
    date.setMilliseconds(date.getMilliseconds() + 1);
    return date;
  };

  /**
   * Where a "from last <period>" change starts: the end of the period
   * before this one, or for all time the moment before it begins.
   */
  getPreviousEndDate = () => {
    if (this.interval === "all") return new Date(this.getStartDate().getTime() - 1);
    return this.clone().previous().getEndDate();
  };

  isAllTime = () => this.interval === "all";

  /** The interval a chart over this period steps by: all time steps by year. */
  getStepInterval = (): Interval => (this.interval === "all" ? "year" : this.interval);

  /**
   * The period a point-in-time figure reads, such as a budget's capacity
   * beside today's balances: this one, or for all time the current month,
   * where all time ends.
   */
  toPointInTime = (): ViewDate => (this.interval === "all" ? new ViewDate("month") : this);

  setInterval = (interval: ViewInterval) => {
    this.interval = interval;
    if (interval === "all") this.date = new Date();
    this.current();

    // When switching from year to month, the stored year-end date (Dec 31)
    // causes current() to land on December. If that's in the future,
    // clamp to the current month instead.
    if (interval === "month" && this.date > new Date()) {
      this.date = new Date();
      this.current();
    }

    return this;
  };

  getInterval = () => this.interval;

  getComponents = () => {
    return getDateComponents(this.date);
  };

  current = () => {
    const { interval } = this;
    const { year, month, date } = this.getComponents();
    const newDate = new Date(year, month, date);

    switch (interval) {
      case "year":
        newDate.setDate(1);
        newDate.setMonth(0);
        newDate.setFullYear(year + 1);
        break;
      case "month":
      case "all":
        newDate.setDate(1);
        newDate.setMonth(month + 1);
        break;
    }
    newDate.setMilliseconds(-1);

    this.date = newDate;

    return this;
  };

  /** Steps forward `n` periods. All time has no next period: a no-op. */
  next = (n = 1) => {
    const N = Math.round(n) + 1;
    const { interval } = this;
    if (interval === "all") return this;
    const { year, month, date } = this.getComponents();
    const newDate = new Date(year, month, date);

    switch (interval) {
      case "year":
        newDate.setDate(1);
        newDate.setMonth(0);
        newDate.setFullYear(year + N);
        break;
      case "month":
        newDate.setDate(1);
        newDate.setMonth(month + N);
        break;
    }
    newDate.setMilliseconds(-1);

    this.date = newDate;

    return this;
  };

  /** Steps back `n` periods. All time has no previous period: a no-op. */
  previous = (n = 1) => {
    const N = Math.round(n) - 1;
    const { interval } = this;
    if (interval === "all") return this;
    const { year, month, date } = this.getComponents();
    const newDate = new Date(year, month, date);

    switch (interval) {
      case "year":
        newDate.setDate(1);
        newDate.setMonth(0);
        newDate.setFullYear(year - N);
        break;
      case "month":
        newDate.setDate(1);
        newDate.setMonth(month - N);
        break;
    }
    newDate.setMilliseconds(-1);

    this.date = newDate;

    return this;
  };

  clone = () => new ViewDate(this.interval, this.date, this.start);

  toString = (options?: Intl.DateTimeFormatOptions & { week?: "long" | "short" }) => {
    const { date, interval } = this;
    let defaultOptions = {};
    let finalOptions = {};
    switch (interval) {
      case "all":
        return "All Time";
      case "year":
        defaultOptions = { year: "numeric" };
        finalOptions = options || defaultOptions;
        return date.toLocaleString("en-US", finalOptions);
      case "month":
        defaultOptions = { year: "numeric" };
        finalOptions = options || { year: "numeric", month: "short" };
        return date.toLocaleString("en-US", finalOptions);
      default:
        return "";
    }
  };

  has = (date: Date) => {
    const { interval } = this;
    if (interval === "all") return this.getStartDate() <= date && date <= this.date;
    const isDate = new IsDate(this.date);
    return isDate.within(interval).from(date);
  };

  /** Periods from `date` to this one, counted by `getStepInterval`. */
  getSpanFrom = (date: Date) => {
    const { date: thisDate } = this;

    switch (this.getStepInterval()) {
      case "year":
        return thisDate.getFullYear() - date.getFullYear();
      case "month":
      default: {
        const yearDistance = thisDate.getFullYear() - date.getFullYear();
        return yearDistance * 12 + (thisDate.getMonth() - date.getMonth());
      }
    }
  };
}

/**
 * Same as `Date` but interprets date string without time part as local timezone.
 */
export class LocalDate extends Date {
  constructor(date?: string | number | Date) {
    if (isString(date) && /^\d{4}-\d{2}-\d{2}$/.test(date)) super(date + "T00:00:00");
    else if (!isUndefined(date)) super(date);
    else super();
  }
}

const getDateComponents = (dateObject: Date) => {
  const year = dateObject.getFullYear();
  const month = dateObject.getMonth();
  const date = dateObject.getDate();
  const day = dateObject.getDay();
  return { year, month, date, day };
};

const to2DString = (n: number) => {
  if (n < 10) return "0" + n;
  else return n.toString();
};

/**
 * @param dateObject Date
 * @returns YYYY-MM-DD
 */
export const getDateString = (dateObject = new Date()) => {
  const { year, month, date } = getDateComponents(dateObject);
  const formattedMonth = to2DString(month + 1);
  const formattedDate = to2DString(date);
  return `${year}-${formattedMonth}-${formattedDate}`;
};

/**
 * Render a stored ISO date as a local `YYYY-MM-DD` for a date input.
 * An unparseable value falls back to its first ten characters — the
 * `YYYY-MM-DD` the caller already had — and an empty one to `""`.
 */
export const dateInputValue = (raw: string | null | undefined): string => {
  if (!raw) return "";
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? raw.slice(0, 10) : getDateString(d);
};

/**
 * The inverse of the snapshot-id derivation: the calendar day a snapshot
 * id encodes.
 *
 * This — not the stored timestamp — is what a row must show and edit
 * against. The id is the snapshot's identity (one per account per day, per
 * security for holding snapshots) and both writers derive it the same way,
 * from the SERVER's local components: `post-snapshot.ts` for user edits
 * and `create-snapshots.ts` for the sync. Rendering the timestamp instead
 * reads it in the BROWSER's zone, so a row can display, and compare
 * against, a different day than it actually occupies.
 *
 * Returns null when the id is not the expected `<...>-<YYYYMMDD>` shape,
 * so the caller can fall back rather than render garbage.
 */
export const dateFromSnapshotId = (id: string): string | null => {
  const match = /-(\d{4})(\d{2})(\d{2})$/.exec(id);
  return match ? `${match[1]}-${match[2]}-${match[3]}` : null;
};

/**
 * @param dateObject Date
 * @returns YYYYMMDD
 */
export const getSquashedDateString = (dateObject = new Date()) => {
  const { year, month, date } = getDateComponents(dateObject);
  const formattedMonth = to2DString(month + 1);
  const formattedDate = to2DString(date);
  return `${year}${formattedMonth}${formattedDate}`;
};

/**
 * @param dateOrString If string, YYYY-MM-DD
 * @returns YYYY-MM-DDT00:00:00
 */
export const getDateTimeString = (dateOrString: Date | string = getDateString()) => {
  const dateString = isDate(dateOrString) ? getDateString(dateOrString) : dateOrString;
  if (dateString.includes("T")) return dateString;
  return dateString + "T00:00:00";
};

/**
 * @param dateObject Date
 * @returns YYYY-MM
 */
export const getYearMonthString = (dateObject = new Date()) => {
  const { year, month } = getDateComponents(dateObject);
  const formattedMonth = to2DString(month + 1);
  return `${year}-${formattedMonth}`;
};

export const getLocaleDateString = (date: Date) => {
  return date.toLocaleDateString("en-US", {
    year: "numeric",
    month: "short",
    day: "numeric",
  });
};

/**
 * Format an ISO timestamp the way the detail panels do ("Jan 19, 2026").
 * One shared call so the panels can't drift apart again; `fallback` covers a
 * missing or unparseable value. Takes the stored string (not a Date) because
 * that is what the detail panels hold — the parse goes through LocalDate, as
 * the sibling panels' inline calls do, so a bare YYYY-MM-DD stays on the
 * local day instead of rendering as the previous day in US timezones
 * (#1031, #1035).
 */
export const formatDate = (iso?: string | null, fallback = "Unknown") => {
  if (!iso) return fallback;
  const date = new LocalDate(iso);
  return Number.isNaN(date.getTime()) ? fallback : getLocaleDateString(date);
};

/**
 * @param yearMonthString YYYY-MM
 * @returns Date
 */
export const parseYearMonthString = (yearMonthString: string) => {
  const year = parseInt(yearMonthString.substring(0, 4));
  const month = parseInt(yearMonthString.substring(5, 7));
  if (!year || !month) return null;
  return new Date(year, month - 1);
};

/**
 * Whether `value` is a `YYYY-MM-DD` day that exists on the calendar
 * (`2026-02-30` and `2026-13-01` aren't). Never throws, unlike parsing an
 * impossible date and formatting it back.
 */
export const isCalendarDate = (value: unknown): value is string => {
  if (typeof value !== "string") return false;
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (!match) return false;
  const [year, month, day] = match.slice(1).map(Number);
  const date = new Date(Date.UTC(year, month - 1, day));
  return date.getUTCFullYear() === year && date.getUTCMonth() === month - 1 && date.getUTCDate() === day;
};
