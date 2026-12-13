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
 * answers a push that holds an event whose threshold reads as `">0"` (`">00"`
 * does) with a 503 asking the source to post its alarms itself, and any
 * other push with a 429; both carry a `Retry-After`, which can run to the
 * end of the day. The fake gives both the rate limit's words.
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
const THRESHOLD_OVER_MAX = 100_000;
const WINDOW_UNIT_MS = new Map([
  ["s", 1_000],
  ["m", 60_000],
  ["h", 3_600_000],
  ["d", 86_400_000],
]);
const WINDOW_MAX_MS = 7 * 86_400_000;
/** The monitor's 400 for a push with an event that has a `notify`. */
export const NOTIFY_REFUSED = `notify is no longer read: send threshold "${EVERY_EVENT}" to alarm on every event`;
/** Why the monitor refuses a push over its rate limit (2 events a second), as it says it. */
export const OVER_THE_RATE = "over the rate limit of 120 events a minute";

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

/**
 * A `threshold` as the monitor reads it: whether it alarms on every event
 * (`">0"`, however many zeros), or why the monitor refuses it, in its words.
 */
const readThreshold = (text: string): { alarmsAlone: boolean } | { error: string } => {
  const shape = { error: `threshold must be "${EVERY_EVENT}", or ">N/<window>" such as ">20/1h"` };
  if (!text.startsWith(">")) return shape;
  const rest = text.slice(1);
  const slash = rest.indexOf("/");
  const [overText, window] = slash < 0 ? [rest, undefined] : [rest.slice(0, slash), rest.slice(slash + 1)];
  const digits = (part: string) => /^[0-9]{1,7}$/.test(part);
  if (!digits(overText)) return shape;
  const over = Number(overText);
  if (over > THRESHOLD_OVER_MAX) return { error: `a threshold's N is at most ${THRESHOLD_OVER_MAX}` };
  if (window === undefined) {
    if (over === 0) return { alarmsAlone: true };
    return { error: `a threshold over 0 needs a window: ">${over}/1h" alarms once more than ${over} come within an hour` };
  }
  const unitMs = WINDOW_UNIT_MS.get(window.slice(-1));
  const length = window.slice(0, -1);
  if (unitMs === undefined || !digits(length)) return shape;
  const ms = Number(length) * unitMs;
  if (ms < 1_000 || ms > WINDOW_MAX_MS) return { error: "a threshold's window is 1s to 7d" };
  return { alarmsAlone: false };
};

/**
 * Why the monitor cannot read one event, in its words, or `undefined`. The
 * fields are checked in the order the monitor reads them, so an event wrong
 * in two ways is refused for the one the monitor names.
 */
const eventError = (value: unknown): string | undefined => {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return "an event is a JSON object";
  const event = value as Record<string, unknown>;
  // Missing or null is none; anything else that isn't a string is refused when the monitor reads it.
  const notText = (name: string) => event[name] != null && typeof event[name] !== "string";
  const { kind, severity, title, threshold, id, fields } = event;
  if (notText("kind")) return "kind must be a string";
  if (typeof kind !== "string") return "kind is required";
  if (!/^[a-z0-9][a-z0-9_.-]{0,63}$/.test(kind)) return "kind must be 1-64 of a-z, 0-9, _ . - starting with a letter or digit";
  if (notText("severity")) return "severity must be a string";
  if (typeof severity !== "string") return "severity is required";
  if (!SEVERITIES.includes(severity)) return "severity must be info, warning or error";
  if (notText("title")) return "title must be a string";
  if (typeof title !== "string" || title.trim() === "") return "title is required";
  for (const name of ["detail", "key"]) if (notText(name)) return `${name} must be a string`;
  if (Object.hasOwn(event, "notify")) return NOTIFY_REFUSED;
  if (notText("threshold")) return "threshold must be a string";
  if (typeof threshold === "string") {
    const read = readThreshold(threshold);
    if ("error" in read) return read.error;
  }
  if (notText("id")) return "id must be a string";
  if (typeof id === "string" && (id === "" || Buffer.byteLength(id) > 128)) return "id must be 1-128 bytes";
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

/** Whether the monitor alarms on every event like this one: its threshold reads as `">0"`, as an error's does when it has none. */
const alarmsOnEveryEvent = (event: MonitorEvent): boolean => {
  if (typeof event.threshold !== "string") return event.severity === "error";
  const read = readThreshold(event.threshold);
  return "alarmsAlone" in read && read.alarmsAlone;
};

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
        return jsonResponse(503, { error: `${OVER_THE_RATE}: post its alarms yourself` }, retryAfter);
      }
      if (this.limited || this.status === 429) {
        return jsonResponse(429, { error: OVER_THE_RATE }, retryAfter);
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
