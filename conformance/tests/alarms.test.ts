import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import {
  MONITOR_ENV,
  MONITOR_EVENTS_TOKEN,
  MONITOR_EVENTS_URL,
  MONITOR_HOST,
  MONITOR_EVENTS_PATH,
  NOTIFY_REFUSED,
  OVER_THE_RATE,
  WRITE_REFUSED,
  monitorContract,
  startStack,
  type ApiClient,
  type Stack,
} from "../harness";
import { serverPort } from "../harness/ports";

const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const CLIENT_ERROR_TITLE = "🚨 Budget Server Error: Client JS Error";
const ON = "Alarms go to the monitor, and to the Discord webhook when it cannot take them";
const WEBHOOK_ONLY = "Alarms go to the Discord webhook only";
const FAILED = "Alarm push to the monitor failed; falling back to the Discord webhook";
const HELD_BACK = "Alarm not pushed: the monitor asked to slow down; posting it to the Discord webhook";
const WRONG_TOKEN = "a-token-the-monitor-does-not-know-0123456789";

let stack: Stack;
let admin: ApiClient;
beforeAll(async () => {
  stack = await startStack({ env: MONITOR_ENV });
  admin = await stack.login();
});
afterAll(() => stack.stop());
beforeEach(() => stack.upstream.hub.clearSeen());
afterEach(() => {
  stack.upstream.monitor.status = 202;
  stack.upstream.monitor.limited = false;
  stack.upstream.monitor.retryAfter = "1";
});

/** Reports a client error, which the server alarms on before it answers. */
const report = async (body: Record<string, string>, ip: string): Promise<void> => {
  const result = await admin.post("/client-error", body, { headers: { "X-Real-IP": ip } });
  expect(result.json).toEqual({ status: "success" });
};

/**
 * Starts the server again with `env` on top of the file's: the webhook's
 * cooldown and the monitor's back-off start over, so what reaches the webhook
 * is not hidden by an earlier test's alarm.
 */
const restart = async (env: Record<string, string | undefined> = {}): Promise<void> => {
  await stack.restart(env);
  admin = await stack.login();
};

const webhookAlarms = () => stack.upstream.discord.alarms().map((alarm) => [alarm.title, alarm.description]);

/**
 * Fails a route, which the server alarms on after it answers: the database
 * refuses the chart's update.
 */
const failRoute = async (): Promise<void> => {
  const chart_id = (await admin.get<{ chart_id: string }>("/new-chart")).body.chart_id;
  const refused = await stack.db.refuseWrites("charts", { chart_id }, () => admin.post("/chart", { chart_id, name: "Changed" }));
  expect(refused.status).toBe(500);
};
const ROUTE_ERROR = WRITE_REFUSED;

describe("an alarm, with the monitor set up", () => {
  test("is pushed with the source's token, and not posted to the webhook", async () => {
    expect(stack.loggedContext(ON)).toEqual({ url: MONITOR_EVENTS_URL });
    await report(
      { message: "TypeError: x is undefined", stack: "at render (app.js:1:2)\nat main (app.js:9:9)", url: "https://budget.example.test/accounts" },
      "10.7.0.1",
    );
    const pushes = stack.upstream.monitor.pushes();
    expect(pushes.map((push) => [push.method, push.headers.authorization, push.headers["content-type"]])).toEqual([
      ["POST", `Bearer ${MONITOR_EVENTS_TOKEN}`, "application/json"],
    ]);
    expect(pushes[0].json).toEqual({
      id: expect.stringMatching(UUID_V4),
      kind: "client.js_error",
      severity: "error",
      title: "Client JS Error",
      detail: "TypeError: x is undefined\nat render (app.js:1:2)\nat main (app.js:9:9)",
      key: expect.stringMatching(/^client-error:[0-9a-f-]+$/),
      fields: { url: "https://budget.example.test/accounts" },
      threshold: ">0",
    });
    expect(pushes[0].json).not.toHaveProperty("notify");
    expect(stack.upstream.discord.posts()).toHaveLength(0);
  });

  test("is pushed every time, though the webhook's cooldown would hold it back, each with an id of its own", async () => {
    await report({ message: "second" }, "10.7.0.2");
    await report({ message: "third" }, "10.7.0.2");
    const events = stack.upstream.monitor.events();
    expect(events.map((event) => [event.detail, event.key, event.fields])).toEqual([
      ["second", expect.stringMatching(/^client-error:[0-9a-f-]+$/), undefined],
      ["third", expect.stringMatching(/^client-error:[0-9a-f-]+$/), undefined],
    ]);
    expect(events[0].id).not.toBe(events[1].id);
    expect(stack.upstream.discord.posts()).toHaveLength(0);
  });

  test("of a failed route carries its method and path as fields, and its title as the key", async () => {
    await failRoute();
    await stack.waitFor(() => stack.upstream.monitor.events().length > 0, { what: "the route error event" });
    expect(stack.upstream.monitor.events()).toEqual([
      {
        id: expect.stringMatching(UUID_V4),
        kind: "route.error",
        severity: "error",
        title: "Route Error: POST /chart",
        detail: ROUTE_ERROR,
        key: "Route Error: POST /chart",
        fields: { method: "POST", path: "/chart" },
        threshold: ">0",
      },
    ]);
    expect(stack.upstream.discord.posts()).toHaveLength(0);
  });

  test("taken on the retry after a 5xx is not posted to the webhook", async () => {
    await restart();
    const failures = stack.logCount(FAILED);
    let refused = false;
    const remove = stack.upstream.hub.on(MONITOR_HOST, () => {
      if (refused) return undefined;
      refused = true;
      return new Response(null, { status: 502 });
    });
    try {
      await report({ message: "flaky" }, "10.7.0.3");
    } finally {
      remove();
    }
    const events = stack.upstream.monitor.events();
    expect(events).toHaveLength(2);
    expect(events[1]).toEqual(events[0]);
    expect(stack.upstream.discord.posts()).toHaveLength(0);
    expect(stack.logCount(FAILED)).toBe(failures);
  });
});

describe("an alarm the monitor cannot take goes to the webhook as before, and the log says why", () => {
  test("when the connection is refused, after one retry", async () => {
    const closed = await serverPort();
    await restart({ MONITOR_EVENTS_URL: `http://127.0.0.1:${closed}/events` });
    const started = Date.now();
    await report({ message: "refused" }, "10.7.1.1");
    expect(Date.now() - started).toBeGreaterThanOrEqual(1_000);
    expect(webhookAlarms()).toEqual([[CLIENT_ERROR_TITLE, "**Message:** refused"]]);
    expect(stack.loggedContext(FAILED)).toEqual({ kind: "client.js_error", reason: expect.stringContaining("Connection refused") });
  });

  test("on a 404, from a monitor that takes no events, without a retry", async () => {
    await restart(MONITOR_ENV);
    stack.upstream.monitor.status = 404;
    await report({ message: "no sources" }, "10.7.1.2");
    expect(stack.upstream.monitor.pushes()).toHaveLength(1);
    expect(webhookAlarms()).toEqual([[CLIENT_ERROR_TITLE, "**Message:** no sources"]]);
    expect(stack.loggedContext(FAILED)).toEqual({ kind: "client.js_error", reason: "status 404" });
  });

  test("on a 401, from a monitor that does not know the token, without a retry", async () => {
    await restart({ MONITOR_EVENTS_TOKEN: WRONG_TOKEN });
    // The server is given a token the monitor does not know, on purpose.
    stack.upstream.hub.expectViolation({ host: MONITOR_HOST, path: MONITOR_EVENTS_PATH, rule: "a push carries its source's token" });
    await report({ message: "wrong token" }, "10.7.1.3");
    expect(stack.upstream.monitor.pushes().map((push) => push.headers.authorization)).toEqual([`Bearer ${WRONG_TOKEN}`]);
    expect(webhookAlarms()).toEqual([[CLIENT_ERROR_TITLE, "**Message:** wrong token"]]);
    expect(stack.loggedContext(FAILED)).toEqual({ kind: "client.js_error", reason: "status 401" });
  });

  test("on a 5xx, after one retry a second later with the same id", async () => {
    await restart(MONITOR_ENV);
    stack.upstream.monitor.status = 500;
    await report({ message: "server down" }, "10.7.1.4");
    const pushes = stack.upstream.monitor.pushes();
    expect(pushes).toHaveLength(2);
    expect(pushes[1].json).toEqual(pushes[0].json);
    expect(pushes[1].at - pushes[0].at).toBeGreaterThanOrEqual(1_000);
    expect(webhookAlarms()).toEqual([[CLIENT_ERROR_TITLE, "**Message:** server down"]]);
    expect(stack.loggedContext(FAILED)).toEqual({ kind: "client.js_error", reason: "status 500" });
  });

  test("when the monitor will not post it (503), after one retry a second later, not after the 503's Retry-After", async () => {
    await restart(MONITOR_ENV);
    stack.upstream.monitor.limited = true;
    stack.upstream.monitor.retryAfter = "3600";
    await report({ message: "over the cap" }, "10.7.1.6");
    const pushes = stack.upstream.monitor.pushes();
    expect(pushes).toHaveLength(2);
    expect(pushes[1].json).toEqual(pushes[0].json);
    expect(pushes[1].at - pushes[0].at).toBeGreaterThanOrEqual(1_000);
    expect(pushes[1].at - pushes[0].at).toBeLessThan(5_000);
    expect(webhookAlarms()).toEqual([[CLIENT_ERROR_TITLE, "**Message:** over the cap"]]);
    expect(stack.loggedContext(FAILED)).toEqual({ kind: "client.js_error", reason: "status 503" });

    // A 503 holds nothing back: the next alarm is pushed at once.
    stack.upstream.monitor.limited = false;
    await report({ message: "under the cap" }, "10.7.1.6");
    expect(stack.upstream.monitor.events().map((event) => event.detail)).toEqual(["over the cap", "over the cap", "under the cap"]);
    expect(stack.upstream.discord.posts()).toHaveLength(1);
  });

  test("logged at most once a minute", async () => {
    await restart(MONITOR_ENV);
    stack.upstream.monitor.status = 404;
    const logged = stack.logCount(FAILED);
    await report({ message: "once" }, "10.7.1.5");
    await report({ message: "again" }, "10.7.1.5");
    await report({ message: "and again" }, "10.7.1.5");
    expect(stack.upstream.monitor.pushes()).toHaveLength(3);
    expect(stack.logCount(FAILED)).toBe(logged + 1);
  });
});

describe('after a 429, which the monitor sends only for a push with no event whose threshold is ">0"', () => {
  test('nothing is pushed until its Retry-After has passed, and alarms, whose threshold is ">0", go to the webhook meanwhile', async () => {
    await restart();
    stack.upstream.monitor.status = 429;
    stack.upstream.monitor.retryAfter = "3";
    await report({ message: "flood" }, "10.7.2.1");
    const answered = Date.now();
    expect(stack.loggedContext(HELD_BACK)).toEqual({ kind: "client.js_error", reason: "status 429, backing off for 3000 ms" });
    expect(webhookAlarms()).toEqual([[CLIENT_ERROR_TITLE, "**Message:** flood"]]);

    // The webhook's cooldown would hold back a second client error; a failed route has a cooldown of its own.
    stack.upstream.monitor.status = 202;
    await failRoute();
    await stack.waitFor(() => stack.upstream.discord.alarms().length === 2, { what: "the route error on the webhook" });
    expect(Date.now() - answered).toBeLessThan(3_000);
    expect(webhookAlarms()[1]).toEqual(["🚨 Budget Server Error: Route Error: POST /chart", `**Error:** ${ROUTE_ERROR}`]);
    expect(stack.upstream.monitor.events().map((event) => event.detail)).toEqual(["flood"]);

    await Bun.sleep(Math.max(0, answered + 3_000 - Date.now()));
    await report({ message: "after the wait" }, "10.7.2.1");
    expect(stack.upstream.monitor.events().map((event) => event.detail)).toEqual(["flood", "after the wait"]);
    expect(stack.upstream.discord.posts()).toHaveLength(2);
  });
});

describe("without the monitor set up, an alarm goes to the webhook only", () => {
  const cases: [string, Record<string, string | undefined>, string | undefined][] = [
    ["neither setting", { MONITOR_EVENTS_URL: undefined, MONITOR_EVENTS_TOKEN: undefined }, undefined],
    ["an empty token", { ...MONITOR_ENV, MONITOR_EVENTS_TOKEN: "" }, "MONITOR_EVENTS_TOKEN is not set"],
    ["no URL", { MONITOR_EVENTS_URL: undefined, MONITOR_EVENTS_TOKEN }, "MONITOR_EVENTS_URL is not set"],
    ["a URL that is not http or https", { ...MONITOR_ENV, MONITOR_EVENTS_URL: "ftp://monitor.example.test/events" }, "MONITOR_EVENTS_URL must be an http or https URL"],
  ];
  for (const [name, env, reason] of cases) {
    test(`with ${name}`, async () => {
      const [on, webhookOnly] = [stack.logCount(ON), stack.logCount(WEBHOOK_ONLY)];
      await restart(env);
      expect([stack.logCount(ON), stack.logCount(WEBHOOK_ONLY)]).toEqual([on, reason ? webhookOnly + 1 : webhookOnly]);
      if (reason) expect(stack.loggedContext(WEBHOOK_ONLY)).toEqual({ reason });
      await report({ message: name }, "10.7.3.1");
      expect(stack.upstream.monitor.pushes()).toHaveLength(0);
      expect(webhookAlarms()).toEqual([[CLIENT_ERROR_TITLE, `**Message:** ${name}`]]);
    });
  }
});

test("the fake monitor refuses an event with notify, and a threshold it cannot read, in the monitor's words and order", async () => {
  const event = (fields: Record<string, unknown>) => ({ kind: "client.js_error", severity: "error", title: "Client JS Error", ...fields });
  const answerTo = async (body: unknown) => {
    const refusal = monitorContract({
      host: MONITOR_HOST,
      method: "POST",
      path: MONITOR_EVENTS_PATH,
      search: "",
      query: {},
      headers: { authorization: `Bearer ${MONITOR_EVENTS_TOKEN}` },
      body: JSON.stringify(body),
      json: body,
      form: new URLSearchParams(),
      at: Date.now(),
    });
    return refusal && [refusal.answer.status, ((await refusal.answer.json()) as { error: string }).error];
  };
  const answer = (fields: Record<string, unknown>) => answerTo(event(fields));
  for (const notify of [true, false, null]) {
    expect(await answer({ notify })).toEqual([400, NOTIFY_REFUSED]);
    expect(await answer({ notify, threshold: ">0" })).toEqual([400, NOTIFY_REFUSED]);
  }
  // In a list, the event is named, as for any field the monitor refuses.
  expect(await answerTo([event({}), event({ notify: true })])).toEqual([400, `event 1: ${NOTIFY_REFUSED}`]);
  for (const threshold of [">0", ">00", ">20/1h", ">020/01h", ">0/1s", ">100000/7d", ">5/168h", ">1/10080m", ">1/604800s", null]) {
    expect(await answer({ threshold })).toBeUndefined();
  }
  const shape = 'threshold must be ">0", or ">N/<window>" such as ">20/1h"';
  const needsWindow = 'a threshold over 0 needs a window: ">20/1h" alarms once more than 20 come within an hour';
  const overMax = "a threshold's N is at most 100000";
  const window = "a threshold's window is 1s to 7d";
  const refused: [unknown, string][] = [
    [">20", needsWindow],
    [">020", needsWindow],
    [">100001", overMax],
    [">100001/1h", overMax],
    [">1/0s", window],
    [">1/8d", window],
    [">1/604801s", window],
    [">1/10081m", window],
    ["0", shape],
    [" >0", shape],
    [">", shape],
    [">-1", shape],
    [">12345678/1h", shape],
    [">0/1w", shape],
    [">1/", shape],
    [">1/h", shape],
    [">1/1/h", shape],
    [">1/1é", shape],
    [0, "threshold must be a string"],
  ];
  for (const [threshold, error] of refused) expect([threshold, await answer({ threshold })]).toEqual([threshold, [400, error]]);
  // An event wrong in two ways is refused for the one the monitor reads first:
  // kind, severity, title, detail, key, notify, threshold, id, fields.
  const twice: [Record<string, unknown>, string][] = [
    [{ kind: "Client", severity: 5 }, "kind must be 1-64 of a-z, 0-9, _ . - starting with a letter or digit"],
    [{ severity: "fatal", title: 5 }, "severity must be info, warning or error"],
    [{ title: " ", detail: 5 }, "title is required"],
    [{ key: 5, notify: true }, "key must be a string"],
    [{ notify: true, threshold: 1 }, NOTIFY_REFUSED],
    [{ notify: true, id: 5 }, NOTIFY_REFUSED],
    [{ threshold: ">20", id: "" }, needsWindow],
    [{ threshold: 5, id: 5 }, "threshold must be a string"],
    [{ id: "", fields: [] }, "id must be 1-128 bytes"],
  ];
  for (const [fields, error] of twice) expect([fields, await answer(fields)]).toEqual([fields, [400, error]]);
});

test('over its limits, the fake monitor answers 503 to a push with an event whose threshold reads as ">0", and 429 to any other', async () => {
  const push = async (body: unknown) => {
    const request = new Request(MONITOR_EVENTS_URL, {
      method: "POST",
      headers: { authorization: `Bearer ${MONITOR_EVENTS_TOKEN}` },
      body: JSON.stringify(body),
    });
    const answer = await stack.upstream.hub.answer(request, MONITOR_HOST);
    return [answer.status, ((await answer.json()) as { error: string }).error];
  };
  const event = (severity: string, threshold?: string | null) => ({ kind: "client.js_error", severity, title: "Client JS Error", threshold });
  const postItYourself = [503, `${OVER_THE_RATE}: post its alarms yourself`];
  const slowDown = [429, OVER_THE_RATE];
  stack.upstream.monitor.limited = true;
  const cases: [unknown, (string | number)[]][] = [
    [event("error"), postItYourself],
    [event("error", null), postItYourself],
    [event("warning", ">0"), postItYourself],
    [event("info", ">00"), postItYourself],
    [event("warning"), slowDown],
    [event("info", null), slowDown],
    [event("error", ">20/1h"), slowDown],
    [event("error", ">0/1h"), slowDown],
    [[event("warning"), event("error")], postItYourself],
    [[event("warning"), event("error", ">20/1h")], slowDown],
  ];
  for (const [body, answer] of cases) expect([body, await push(body)]).toEqual([body, answer]);
});

test("the token is never logged", () => {
  expect(stack.logs.filter((line) => line.includes(MONITOR_EVENTS_TOKEN) || line.includes(WRONG_TOKEN))).toEqual([]);
});
