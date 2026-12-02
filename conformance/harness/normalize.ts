/**
 * Turns what a test file recorded into its transcript as stored: the form
 * the fixtures hold and runs are compared in.
 *
 * Values a run generates are masked as the old Bun-against-Rust comparison
 * masked them: ids, timestamps, tokens, ports, epoch times near the moment of
 * the request. So is the one value that depends on the machine, the address
 * the server reads for the test process. Arrays of objects are sorted, since
 * rows keyed by random ids come back in a different order on each run (tests
 * assert order where it matters).
 *
 * Dates are not masked. A run's dates mix ones the tests wrote literally
 * (`2026-01-01`) with ones derived from the day the run happens (yesterday,
 * the 15th of three months ago, January ten years ago), in the same fields
 * and even the same URL, so no rule on the value alone can tell which is
 * which. They are kept as they are, with the day they were recorded on
 * (`day`), and `fixtures.ts` compares them knowing both days.
 */
import type { HttpRecord, TranscriptRecord, UpstreamRecord } from "./transcript";

const DAY = 86_400_000;

/** The day a record was made on, in the run's time zone and in UTC. */
export interface Day {
  local: string;
  utc: string;
}

/** One exchange with the server: what was asked, and everything it answered but the headers no client reads. */
export interface Exchange {
  /** Which started server of the test file answered, in start order. */
  server: number;
  request: string;
  status: number;
  headers: Record<string, unknown>;
  body: unknown;
  /** Set when it was recorded on another day than the transcript's `day`. */
  day?: Day;
}

/** One call the server made to an upstream. */
export interface UpstreamCall {
  call: string;
  search: string;
  body: unknown;
  /** Set when it was recorded on another day than the transcript's `day`. */
  day?: Day;
}

export interface Transcript {
  /** The day its dates were recorded on; absent when it holds nothing. */
  day?: Day;
  requests: Exchange[];
  /** Calls per started server and host, as `server N → host`, each list in arrival order. */
  upstream: Record<string, UpstreamCall[]>;
}

/**
 * The date-like parts of a string, as `fixtures.ts` reads them against the
 * day: `<epoch-s:day N>` (as masked below), `2026-12-02`, `20261202`,
 * `2026-12`, and a bare year.
 */
export const DATE_TOKEN =
  /<epoch-s:day (\d+)>|(?<!\d)(\d{4})-(\d{2})-(\d{2})(?!\d)|(?<!\d)((?:19|20)\d{2})(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])(?!\d)|(?<!\d)(\d{4})-(0[1-9]|1[0-2])(?![\d-])|(?<![\d.])((?:19|20)\d{2})(?!\d)/g;

/** `text` with its dates as `<date>`: what two runs on different days have in common. */
export const withoutDates = (text: string): string => text.replace(DATE_TOKEN, "<date>");

const pad = (n: number) => String(n).padStart(2, "0");
const localDay = (at: number): string => {
  const date = new Date(at);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
};
export const dayOf = (at: number): Day => ({ local: localDay(at), utc: new Date(at).toISOString().slice(0, 10) });
const sameDay = (a: Day | undefined, b: Day | undefined) => a?.local === b?.local && a?.utc === b?.utc;

const maskString = (text: string, now: number): string =>
  text
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi, "<uuid>")
    .replace(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z/g, "<timestamp>")
    // An API key and the prefix the API shows of one count only as a whole run of token characters:
    // a random token (a sign-in's nonce, a login cookie) can hold `bk_` anywhere, and is left whole
    // for the `<token>` rule below, or the rest of it would be compared as is.
    .replace(/(?<![A-Za-z0-9_-])bk_[A-Za-z0-9_-]{43}(?![A-Za-z0-9_-])/g, "<api-key>")
    .replace(/(?<![A-Za-z0-9_-])bk_[A-Za-z0-9_-]{8}(?![A-Za-z0-9_-])/g, "<api-key-prefix>")
    .replace(/[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}/g, "<jwt>")
    .replace(/[A-Za-z0-9_-]{40,}/g, "<token>")
    .replace(/(127\.0\.0\.1|localhost):\d{2,5}/g, "$1:<port>")
    // The address the server reads for this process's connections depends on whether the host
    // has IPv6 (`harness/address.ts`).
    .replace(/^(?:::ffff:)?127\.0\.0\.1$/, "<loopback>")
    .replace(/\b\d{13}\b/g, (digits) => (Math.abs(Number(digits) - now) < 3 * DAY ? "<epoch-ms>" : digits))
    .replace(/\b1\d{9}\b/g, (digits) => `<epoch-s:day ${Math.round(Number(digits) / 86_400)}>`);

/**
 * The order arrays of objects are kept in: by their JSON with the dates left
 * out first, so rows that differ only in a date derived from the day keep
 * their places when the day moves, then by the whole JSON.
 */
export const byContent = (a: unknown, b: unknown): number => {
  const [x, y] = [JSON.stringify(a), JSON.stringify(b)];
  const [dx, dy] = [withoutDates(x), withoutDates(y)];
  if (dx !== dy) return dx < dy ? -1 : 1;
  return x < y ? -1 : x > y ? 1 : 0;
};

/** `value` with every generated value masked, object keys sorted, and arrays of objects sorted. */
const canonical = (value: unknown, now: number): unknown => {
  if (typeof value === "string") return maskString(value, now);
  if (typeof value === "number") return Math.abs(value - now) < 3 * DAY ? "<epoch-ms>" : value;
  if (Array.isArray(value)) {
    const items = value.map((item) => canonical(item, now));
    const allObjects = items.length > 1 && items.every((item) => typeof item === "object" && item !== null);
    return allObjects ? [...items].sort(byContent) : items;
  }
  if (typeof value === "object" && value !== null) {
    const sorted: Record<string, unknown> = {};
    for (const key of Object.keys(value).sort()) sorted[maskString(key, now)] = canonical((value as Record<string, unknown>)[key], now);
    return sorted;
  }
  return value;
};

const exchangeOf = (r: HttpRecord): Exchange => {
  const { status, headers, body } = canonical({ status: r.status, headers: r.headers, body: r.body }, r.at) as Omit<Exchange, "server" | "request">;
  return { server: r.stack, request: `${r.method} ${maskString(r.path, r.at)}`, status, headers, body };
};

const callOf = (r: UpstreamRecord): UpstreamCall => canonical({ call: `${r.method} ${r.path}`, search: r.search, body: r.body }, r.at) as UpstreamCall;

export const normalizeTranscript = (records: TranscriptRecord[]): Transcript => {
  const http = records.filter((r): r is HttpRecord => r.kind === "http").sort((a, b) => a.seq - b.seq);
  const first = http[0] ?? records[0];
  const day = first ? dayOf(first.at) : undefined;
  // Only a record made after midnight of a run that crossed it carries a day of its own.
  const dated = <T extends Exchange | UpstreamCall>(entry: T, at: number): T => {
    const own = dayOf(at);
    return sameDay(own, day) ? entry : { ...entry, day: own };
  };

  const requests = http.map((r) => dated(exchangeOf(r), r.at));

  const groups = new Map<string, UpstreamRecord[]>();
  for (const r of records) {
    if (r.kind !== "upstream") continue;
    const key = `server ${r.stack} → ${r.host}`;
    groups.set(key, [...(groups.get(key) ?? []), r]);
  }
  const upstream: Record<string, UpstreamCall[]> = {};
  for (const key of [...groups.keys()].sort()) {
    const list = groups.get(key)!;
    const calls = list.map((r) => dated(callOf(r), r.at));
    // The calls of one `unordered` window arrive in no fixed order: they are kept sorted.
    for (let start = 0; start < list.length; ) {
      let end = start + 1;
      const window = list[start].unordered;
      if (window !== undefined) while (end < list.length && list[end].unordered === window) end++;
      if (end - start > 1) calls.splice(start, end - start, ...calls.slice(start, end).sort(byContent));
      start = end;
    }
    upstream[key] = calls;
  }
  return day ? { day, requests, upstream } : { requests, upstream };
};
