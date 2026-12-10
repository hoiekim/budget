/**
 * The monitor the servers push their alarms to as events
 * (`MONITOR_EVENTS_URL`, `MONITOR_EVENTS_TOKEN`). A stack does not push to
 * it unless a test sets those two (`MONITOR_ENV`).
 *
 * The monitor's contract for `POST /events` (`monitorContract`, checked
 * before anything else answers): the token it knows the source by
 * (`Authorization: Bearer <token>`, else 401), a body of at most 64 KiB (else
 * 413), and one event or a list of 1 to 50, each one it can read: `kind` 1
 * to 64 of `a-z`, `0-9`, `_ . -` starting with a letter or digit; `severity`
 * one of `info`, `warning` and `error`; a `title` that is not blank;
 * `detail`, `key` and `id` strings, the id 1 to 128 bytes; a `threshold`
 * (below); `fields` an object of at most 20 names of 1 to 64 characters,
 * each a string, number, boolean or null. A push it cannot read gets its
 * 400, naming the field. It reads no `Content-Type`. It no longer reads
 * `notify`: a push with an event that has one is refused whole, with a 400
 * saying to send the threshold `">0"` instead.
 *
 * An event's `threshold` says when the monitor alarms on the events of its
 * source and `key`: `">0"` on every one; `">N/<window>"` (N 0 to 100,000,
 * the window a whole number of `s`, `m`, `h` or `d` from 1s to 7d) once more
 * than N came within the window. `">N"` with N over 0 needs the window. With
 * none, an error's is `">0"`, and a warning or info is kept, never alarmed.
 *
 * Over its rate limit or a source's daily cap (`limited`), the monitor
 * answers a push that holds an event whose threshold is `">0"` with a 503
 * asking the source to post its alarms itself, and any other push with a
 * 429; both carry a `Retry-After`, which can run to the end of the day.
 */
import { jsonResponse, type Refusal, type UpstreamHub, type UpstreamRequest } from "./hub";

export const MONITOR_HOST = "monitor.example.test";
export const MONITOR_EVENTS_PATH = "/events";
export const MONITOR_EVENTS_URL = `https://${MONITOR_HOST}${MONITOR_EVENTS_PATH}`;
/** The token the monitor knows the server by: 32 characters or more, as it requires. */
export const MONITOR_EVENTS_TOKEN = "conformance-monitor-events-token-0123456789";
/** The environment that has a stack push its alarms to the monitor. */
export const MONITOR_ENV = { MONITOR_EVENTS_URL, MONITOR_EVENTS_TOKEN };

const BODY_MAX = 64 * 1024;
const BATCH_MAX = 50;
const SEVERITIES = ["info", "warning", "error"];
/** The threshold that alarms on every event. */
const EVERY_EVENT = ">0";
const THRESHOLD = /^>(\d{1,7})(?:\/(\d{1,7})([smhd]))?$/;
const THRESHOLD_COUNT_MAX = 100_000;
const WINDOW_UNIT_SECONDS: Record<string, number> = { s: 1, m: 60, h: 3_600, d: 86_400 };
const WINDOW_MAX_SECONDS = 7 * 86_400;
/** The monitor's 400 for a push with an event that has a `notify`. */
export const NOTIFY_REFUSED = `notify is no longer read: send threshold "${EVERY_EVENT}" to alarm on every event`;

export interface MonitorEvent {
  id?: string;
  kind: string;
  severity: string;
  title: string;
  detail?: string;
  key?: string;
  fields?: Record<string, string | number | boolean | null>;
  threshold?: string;
}

/** Why the monitor cannot read a `threshold`, or `undefined`. */
const thresholdError = (threshold: string): string | undefined => {
  const shape = `threshold must be "${EVERY_EVENT}" or ">N/<window>", such as ">20/1h"`;
  const match = THRESHOLD.exec(threshold);
  if (!match) return shape;
  const [, count, length, unit] = match;
  if (Number(count) > THRESHOLD_COUNT_MAX) return `a threshold's N must be 0 to ${THRESHOLD_COUNT_MAX}`;
  if (length === undefined) return Number(count) === 0 ? undefined : shape;
  const seconds = Number(length) * WINDOW_UNIT_SECONDS[unit];
  if (seconds < 1 || seconds > WINDOW_MAX_SECONDS) return "a threshold's window must be 1s to 7d";
  return undefined;
};

/** Why the monitor cannot read one event, in its words, or `undefined`. */
const eventError = (value: unknown): string | undefined => {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return "an event is a JSON object";
  const event = value as Record<string, unknown>;
  for (const name of ["kind", "severity", "title", "detail", "key", "id", "threshold"]) {
    if (event[name] !== undefined && event[name] !== null && typeof event[name] !== "string") return `${name} must be a string`;
  }
  const { kind, severity, title, id, threshold, fields } = event;
  if (typeof kind !== "string") return "kind is required";
  if (!/^[a-z0-9][a-z0-9_.-]{0,63}$/.test(kind)) return "kind must be 1-64 of a-z, 0-9, _ . - starting with a letter or digit";
  if (typeof severity !== "string") return "severity is required";
  if (!SEVERITIES.includes(severity)) return "severity must be info, warning or error";
  if (typeof title !== "string" || title.trim() === "") return "title is required";
  if (typeof id === "string" && (id === "" || Buffer.byteLength(id) > 128)) return "id must be 1-128 bytes";
  if (typeof threshold === "string") {
    const problem = thresholdError(threshold);
    if (problem) return problem;
  }
  if (fields !== undefined && fields !== null) {
    if (typeof fields !== "object" || Array.isArray(fields)) return "fields must be an object";
    const entries = Object.entries(fields);
    if (entries.length > 20) return "fields may hold at most 20 values";
    for (const [name, field] of entries) {
      if (name === "" || name.length > 64) return "a field's name must be 1-64 characters";
      if (field !== null && !["string", "number", "boolean"].includes(typeof field)) {
        return `fields.${name} must be a string, number, boolean or null`;
      }
    }
  }
  return undefined;
};

/** Whether an event carries `notify`, which the monitor refuses (see the note above). */
const hasNotify = (event: unknown): boolean =>
  typeof event === "object" && event !== null && !Array.isArray(event) && Object.hasOwn(event, "notify");

/** What the monitor refuses on `POST /events` (see the note above). */
export const monitorContract = (request: UpstreamRequest): Refusal | undefined => {
  if (request.method !== "POST" || request.path !== MONITOR_EVENTS_PATH) return undefined;
  if (request.headers.authorization !== `Bearer ${MONITOR_EVENTS_TOKEN}`) {
    return { rule: "a push carries its source's token", answer: jsonResponse(401, { error: "Unauthorized" }) };
  }
  if (Buffer.byteLength(request.body) > BODY_MAX) {
    return { rule: "a push is at most 64 KiB", answer: jsonResponse(413, { error: "the body is over 64 KiB" }) };
  }
  const body = request.json;
  const events = Array.isArray(body) ? body : [body];
  let error: string | undefined;
  if (body === undefined) error = "the body is not JSON";
  else if (Array.isArray(body) && body.length === 0) error = "the list holds no event";
  else if (Array.isArray(body) && body.length > BATCH_MAX) error = `a push holds at most ${BATCH_MAX} events`;
  else if (events.some(hasNotify)) error = NOTIFY_REFUSED;
  else {
    for (const [index, event] of events.entries()) {
      const problem = eventError(event);
      if (problem) {
        error = events.length > 1 ? `event ${index}: ${problem}` : problem;
        break;
      }
    }
  }
  return error === undefined ? undefined : { rule: `a push the monitor can read: ${error}`, answer: jsonResponse(400, { error }) };
};

/** Whether the monitor alarms on every event like this one: its threshold is `">0"`, as an error's is when it has none. */
const alarmsOnEveryEvent = (event: MonitorEvent): boolean =>
  (event.threshold ?? (event.severity === "error" ? EVERY_EVENT : "")) === EVERY_EVENT;

export class FakeMonitor {
  /**
   * The status a push is answered with; the monitor takes one with 202. A 429,
   * which the monitor sends only for a push with no event whose threshold is
   * `">0"`, carries `retryAfter`.
   */
  status = 202;
  /** Whether the monitor is over its rate limit or the source's daily cap (see the note above). */
  limited = false;
  /** The `Retry-After` a 429 or 503 carries, in seconds, as the monitor sends it. */
  retryAfter = "1";
  private readonly taken = new Set<string>();

  constructor(private readonly hub: UpstreamHub) {
    hub.contract(MONITOR_HOST, monitorContract);
    hub.on(MONITOR_HOST, (request) => {
      if (request.method !== "POST" || request.path !== MONITOR_EVENTS_PATH) return undefined;
      const events = (Array.isArray(request.json) ? request.json : [request.json]) as MonitorEvent[];
      const retryAfter = { "Retry-After": this.retryAfter };
      if (this.limited && events.some(alarmsOnEveryEvent)) {
        return jsonResponse(503, { error: "over the rate limit of 2 events a second: post its alarms yourself" }, retryAfter);
      }
      if (this.limited || this.status === 429) {
        return jsonResponse(429, { error: "over the rate limit of 2 events a second" }, retryAfter);
      }
      if (this.status === 202) {
        const fresh = events.filter((event) => event.id === undefined || !this.taken.has(event.id));
        for (const event of fresh) if (event.id !== undefined) this.taken.add(event.id);
        return jsonResponse(202, { accepted: fresh.length, duplicates: events.length - fresh.length });
      }
      return jsonResponse(this.status, { error: this.status === 404 ? "Not found" : "conformance: refused" });
    });
  }

  /** Every push received, answered or not, oldest first. */
  pushes(): UpstreamRequest[] {
    return this.hub.seen(MONITOR_HOST, MONITOR_EVENTS_PATH).filter((request) => request.method === "POST");
  }

  /** The event of every push received, oldest first: the server pushes one event at a time. */
  events(): MonitorEvent[] {
    return this.pushes().map((push) => push.json as MonitorEvent);
  }
}
