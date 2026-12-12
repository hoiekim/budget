/**
 * The two refresh jobs every server start runs, and the hourly sync after it:
 * stored CPI history from BLS, and a current price snapshot for every held
 * security and every benchmark. They have no route; a test sets the fakes up,
 * starts or restarts the server, and reads what the job stored and logged.
 */
import { afterAll, describe, expect, test } from "bun:test";
import { createUser, hours, now as databaseNow, oneOf, startStack, type Stack } from "../harness";
import { blsAnswer, type BlsObservation } from "../harness/upstreams/bls";
import { polygonAnswer } from "../harness/upstreams/polygon";
import { seedSnapshot } from "../harness/seed/snapshots";

const SERIES = "CUUR0000SA0";

const stacks: Stack[] = [];
afterAll(async () => {
  await Promise.all(stacks.map((stack) => stack.stop()));
});

const start = async (options: Parameters<typeof startStack>[0] = {}): Promise<Stack> => {
  const stack = await startStack(options);
  stacks.push(stack);
  return stack;
};

const pad = (n: number) => String(n).padStart(2, "0");
/** `YYYY-MM-DD` of the local day `days` from today, as the servers compute it. */
const localDay = (days: number): string => {
  const date = new Date();
  date.setDate(date.getDate() + days);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
};

const now = new Date();
const currentYear = now.getFullYear();
const firstYear = currentYear - 15 - 1;

/**
 * Every month of `years` up to last month (the newest BLS can have published),
 * plus annual averages. Each month's index counts back from last month, so
 * the rate `/inflation` reads off them is the same on any day the suite runs.
 */
const monthsThroughLastMonth = (years: number[]): BlsObservation[] => {
  const newest = currentYear * 12 + now.getMonth() - 1;
  const observations: BlsObservation[] = [];
  for (const year of years) {
    for (let month = 1; month <= 12; month++) {
      const index = year * 12 + month - 1;
      if (index > newest) break;
      observations.push({ year, month, value: 300 - (newest - index) / 2 });
    }
    observations.push({ year, month: 13, value: 999 });
  }
  return observations;
};

const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => from + i);

/** The stored CPI months by date: each date as `YYYY-MM-DD`, each index as its decimal text. */
const storedCpi = async (stack: Stack) =>
  (await stack.db.rows<{ cpi_snapshot_id: string; snapshot_date: Date; index_value: string }>("cpi_snapshots", {}, "snapshot_date")).map(
    ({ cpi_snapshot_id, snapshot_date, index_value }) => ({ cpi_snapshot_id, snapshot_date: snapshot_date.toISOString().slice(0, 10), index_value }),
  );

/** The latest stored CPI month's date. */
const latestCpiDate = async (stack: Stack): Promise<Date> => (await stack.db.one<{ snapshot_date: Date }>("cpi_snapshots", {}, "snapshot_date DESC"))!.snapshot_date;

/** A security's price snapshots by date: each id and close, the close as its decimal text. */
const securitySnapshots = async (stack: Stack, security_id: string) =>
  (await stack.db.rows<{ snapshot_id: string; close_price: string }>("snapshots", { security_id, snapshot_type: "security" }, "snapshot_date")).map(
    ({ snapshot_id, close_price }) => ({ snapshot_id, close_price }),
  );

describe("the CPI refresh", () => {
  test("backfills an empty table in one run, ten years a keyless request, and skips annual averages and unpublished months", async () => {
    const stack = await start({
      beforeStart: (s) => {
        s.upstream.bls.setSeries(SERIES, [
          ...monthsThroughLastMonth(range(firstYear, currentYear)),
          { year: firstYear + 3, month: 6, value: "-" },
        ]);
      },
    });
    const requests = stack.upstream.bls.seen();
    expect(requests.map((r) => r.path)).toEqual(["/publicAPI/v1/timeseries/data/", "/publicAPI/v1/timeseries/data/"]);
    expect(requests.map((r) => r.json)).toEqual([
      { seriesid: [SERIES], startyear: String(firstYear), endyear: String(firstYear + 9) },
      { seriesid: [SERIES], startyear: String(firstYear + 10), endyear: String(currentYear) },
    ]);
    const rows = await storedCpi(stack);
    const expectedMonths = monthsThroughLastMonth(range(firstYear, currentYear)).filter((o) => o.month <= 12);
    expect(rows.map((r) => r.snapshot_date)).toEqual(expectedMonths.map((o) => `${o.year}-${pad(o.month)}-01`));
    expect(rows[0].cpi_snapshot_id).toBe(`${SERIES}-${firstYear}-01`);
    expect(stack.loggedContext("Refreshed CPI snapshots")).toEqual({
      requests: 2,
      upserted: expectedMonths.length,
      fresh: false,
      gated: false,
      deferred: 0,
      errors: 0,
    });

    // The next start finds the series current and asks BLS nothing.
    stack.upstream.hub.clearSeen();
    await stack.restart();
    expect(stack.upstream.bls.seen()).toEqual([]);
    expect(stack.loggedContext("Refreshed CPI snapshots")).toEqual({
      requests: 0,
      upserted: 0,
      fresh: true,
      gated: false,
      deferred: 0,
      errors: 0,
    });

    // GET /inflation now has a rate to answer.
    const inflation = await (await stack.login()).get<Record<string, unknown>>("/inflation");
    expect(inflation.json.status).toBe("success");
    expect(inflation.body).not.toBeNull();
  });

  test("with a registration key, asks the v2 endpoint for up to twenty years at once", async () => {
    const stack = await start({
      env: { BLS_API_KEY: "conformance-bls-key" },
      beforeStart: (s) => {
        s.upstream.bls.setRegistrationKeys(["conformance-bls-key"]);
        s.upstream.bls.setSeries(SERIES, monthsThroughLastMonth(range(firstYear, currentYear)));
      },
    });
    const requests = stack.upstream.bls.seen();
    expect(requests.map((r) => r.path)).toEqual(["/publicAPI/v2/timeseries/data/"]);
    expect(requests[0].json).toEqual({
      seriesid: [SERIES],
      startyear: String(firstYear),
      endyear: String(currentYear),
      registrationkey: "conformance-bls-key",
    });
    expect(stack.loggedContext("Refreshed CPI snapshots")).toMatchObject({ requests: 1, errors: 0, deferred: 0 });
  });

  test("refreshes a series that is behind only once the skip window has passed", async () => {
    const stack = await start({
      beforeStart: (s) => s.upstream.bls.setSeries(SERIES, monthsThroughLastMonth(range(firstYear, currentYear))),
    });
    // Drop the newest stored month: the series is now behind.
    await stack.db.remove("cpi_snapshots", { snapshot_date: await latestCpiDate(stack) });

    stack.upstream.hub.clearSeen();
    await stack.restart();
    expect(stack.upstream.bls.seen()).toEqual([]);
    expect(stack.loggedContext("Refreshed CPI snapshots")).toMatchObject({ requests: 0, fresh: false, gated: true });

    await stack.db.update("cpi_snapshots", {}, { updated: databaseNow().sub(hours(23)) });
    const latestYear = (await latestCpiDate(stack)).getUTCFullYear();
    stack.upstream.hub.clearSeen();
    await stack.restart();
    expect(stack.upstream.bls.seen().map((r) => r.json)).toEqual([
      { seriesid: [SERIES], startyear: String(latestYear), endyear: String(currentYear) },
    ]);
    expect(stack.loggedContext("Refreshed CPI snapshots")).toMatchObject({ requests: 1, fresh: false, gated: false, errors: 0 });
  });

  test("skips past a span with no data, stops at an API error, and defers what is left", async () => {
    const stack = await start({
      beforeStart: (s) => {
        s.upstream.bls.respond({ times: 1 }, blsAnswer.status(503));
      },
    });
    // The first span failed with a server error: the run stopped and deferred the second.
    expect(stack.upstream.bls.seen()).toHaveLength(1);
    expect(stack.loggedContext("Refreshed CPI snapshots")).toEqual({
      requests: 1,
      upserted: 0,
      fresh: false,
      gated: false,
      deferred: 1,
      errors: 1,
    });
    // With no series at all, each span answers no data and the run carries on through all of them.
    stack.upstream.hub.clearSeen();
    await stack.restart();
    expect(stack.upstream.bls.seen()).toHaveLength(2);
    expect(stack.loggedContext("Refreshed CPI snapshots")).toEqual({
      requests: 2,
      upserted: 0,
      fresh: false,
      gated: false,
      deferred: 0,
      errors: 2,
    });
  });

  test("stops for the day when BLS says its daily threshold is reached", async () => {
    const stack = await start({
      beforeStart: (s) => {
        s.upstream.bls.setSeries(SERIES, monthsThroughLastMonth(range(firstYear, currentYear)));
        s.upstream.bls.setDailyLimit(1);
      },
    });
    expect(stack.upstream.bls.seen()).toHaveLength(2);
    expect(stack.loggedContext("Refreshed CPI snapshots")).toMatchObject({ requests: 2, deferred: 1, errors: 0 });
    expect(stack.logCount("refreshCpiSnapshots: daily BLS budget reached, deferring")).toBe(1);
  });
});

describe("the security price refresh", () => {
  /** Daily bars for the last `days` local days, newest last. */
  const recentBars = (days: number, base: number) =>
    range(1, days)
      .reverse()
      .map((ago, i) => ({ date: localDay(-ago + 1), close: base + i }));

  /** The index funds an account can compare against, with the names their rows are written with. */
  const BENCHMARKS = [
    ["VOO", "Vanguard S&P 500 ETF"],
    ["SPY", "SPDR S&P 500 ETF Trust"],
    ["QQQ", "Invesco QQQ Trust"],
    ["VTI", "Vanguard Total Stock Market ETF"],
    ["AGG", "iShares Core U.S. Aggregate Bond ETF"],
  ] as const;
  /** Gives every benchmark but `except` ordinary recent bars, so it refreshes without a story of its own. */
  const priceBenchmarks = (stack: Stack, except?: string) => {
    for (const [ticker] of BENCHMARKS) if (ticker !== except) stack.upstream.polygon.setTicker(ticker, { bars: recentBars(60, 500) });
  };

  test("writes every benchmark's settled days since its static history, and its row when nobody holds it", async () => {
    const stack = await start({
      beforeStart: (s) => {
        for (const [ticker, name] of BENCHMARKS) s.upstream.polygon.setTicker(ticker, { detail: { name }, bars: recentBars(60, 500) });
      },
    });
    for (const [ticker, name] of BENCHMARKS) {
      const security_id = `benchmark-${ticker}`;
      const security = await stack.db.one("securities", { security_id });
      expect(security && { security_id: security.security_id, ticker_symbol: security.ticker_symbol, name: security.name, type: security.type }).toEqual({
        security_id,
        ticker_symbol: ticker,
        name,
        type: "etf",
      });
      const snapshots = await stack.db.rows<{ snapshot_id: string }>("snapshots", { security_id, snapshot_type: "security" }, "snapshot_id");
      expect(snapshots.length).toBeGreaterThan(0);
      for (const { snapshot_id } of snapshots) expect(snapshot_id).toMatch(new RegExp(`^${security_id}-\\d{8}$`));
    }
    expect(stack.loggedContext("Refreshed active security snapshots")).toEqual({
      refreshed: BENCHMARKS.length,
      fresh: 0,
      cash: 0,
      empty: 0,
      errors: 0,
      anomalous: 0,
    });

    // The next start is inside the skip window and asks nothing.
    stack.upstream.hub.clearSeen();
    await stack.restart();
    expect(stack.upstream.polygon.seen()).toEqual([]);
    expect(stack.loggedContext("Refreshed active security snapshots")).toEqual({
      refreshed: 0,
      fresh: BENCHMARKS.length,
      cash: 0,
      empty: 0,
      errors: 0,
      anomalous: 0,
    });
  });

  test("prices every held security, skips cash and tickerless ones, falls back to Yahoo, and counts what failed", async () => {
    // The job runs at every start: start, seed what it should find, start again.
    const stack = await start();
    const s = stack;
    const owner = await createUser(s, `holder-${Date.now()}`);
    const securities = [
      { security_id: "sec-aapl", ticker_symbol: "AAPL", type: "equity" },
      { security_id: "sec-fund", ticker_symbol: "VFIAX", type: "mutual fund" },
      { security_id: "sec-gone", ticker_symbol: "GONE", type: "equity" },
      { security_id: "sec-down", ticker_symbol: "DOWN", type: "equity" },
      { security_id: "sec-cash", ticker_symbol: "CASHX", type: "cash" },
      { security_id: "sec-cur", ticker_symbol: "CUR:USD", type: "equity" },
      { security_id: "sec-none", ticker_symbol: null, type: "equity" },
    ];
    for (const security of securities) {
      await s.db.insert("securities", security);
      await s.db.insert("holdings", {
        holding_id: `h-${security.security_id}`,
        user_id: owner.user_id,
        account_id: "acct-1",
        security_id: security.security_id,
        quantity: 1,
      });
    }
    // A deleted holding does not count.
    await s.db.insert("securities", { security_id: "sec-sold", ticker_symbol: "SOLD", type: "equity" });
    await s.db.insert("holdings", { holding_id: "h-sold", user_id: owner.user_id, account_id: "acct-1", security_id: "sec-sold", is_deleted: true });

    s.upstream.polygon.setTicker("AAPL", { bars: recentBars(5, 190) });
    priceBenchmarks(s);
    s.upstream.polygon.respond({ ticker: "DOWN" }, polygonAnswer.status(503));
    s.upstream.yahoo.setTicker("VFIAX", { bars: recentBars(5, 450).map((bar) => ({ ...bar, adjclose: bar.close })) });
    s.upstream.hub.clearSeen();
    await s.restart();

    // AAPL, VFIAX (from Yahoo) and the benchmarks.
    expect(stack.loggedContext("Refreshed active security snapshots")).toEqual({
      refreshed: 2 + BENCHMARKS.length,
      fresh: 0,
      cash: 2,
      empty: 1,
      errors: 1,
      anomalous: 0,
    });
    const priced = await stack.db.rows<{ security_id: string }>("snapshots", {
      snapshot_type: "security",
      security_id: oneOf(["sec-aapl", "sec-fund", "sec-gone", "sec-down", "sec-sold"]),
    });
    expect([...new Set(priced.map((row) => row.security_id))].sort()).toEqual(["sec-aapl", "sec-fund"]);
    // A held equity is asked for only its latest close; nothing is asked for cash, tickerless or sold securities.
    for (const ticker of ["CASHX", "CUR:USD", "SOLD"]) expect(stack.upstream.polygon.about(ticker)).toEqual([]);
    // DOWN's server error was retried before it counted as an error.
    expect(stack.upstream.polygon.about("DOWN", "aggs").length).toBeGreaterThan(1);
  });

  test("rejects a close more than 20x from a recent stored close, or of zero or less, and lets an old close age out", async () => {
    const stack = await start();
    const s = stack;
    const owner = await createUser(s, `gated-${Date.now()}`);
    for (const [security_id, ticker_symbol] of [
      ["sec-jump", "JUMP"],
      ["sec-zero", "ZERO"],
      ["sec-steady", "STDY"],
      ["sec-stale", "OLDS"],
    ]) {
      await s.db.insert("securities", { security_id, ticker_symbol, type: "equity" });
      await s.db.insert("holdings", { holding_id: `h-${security_id}`, user_id: owner.user_id, account_id: "acct-1", security_id, quantity: 1 });
    }
    // Stored closes from outside the 22-hour skip window, so each security is priced.
    const updated = new Date(Date.now() - 3 * 86_400_000).toISOString();
    const stored = async (security_id: string, day: number, close_price: number) =>
      seedSnapshot(s, {
        snapshot_id: `${security_id}-stored`,
        snapshot_type: "security",
        snapshot_date: `${localDay(day)}T12:00:00Z`,
        security_id,
        close_price,
        updated,
      });
    await stored("sec-jump", -2, 10);
    await stored("sec-steady", -2, 100);
    // Older than the five-day seed window: it judges nothing.
    await stored("sec-stale", -30, 2);

    s.upstream.polygon.setTicker("JUMP", { bars: recentBars(5, 500) });
    s.upstream.polygon.setTicker("ZERO", { bars: recentBars(5, 0).map((bar) => ({ ...bar, close: 0 })) });
    s.upstream.polygon.setTicker("STDY", { bars: recentBars(5, 101) });
    s.upstream.polygon.setTicker("OLDS", { bars: recentBars(5, 50) });
    priceBenchmarks(s);
    await s.restart();

    // STDY, OLDS and the benchmarks.
    expect(stack.loggedContext("Refreshed active security snapshots")).toEqual({
      refreshed: 2 + BENCHMARKS.length,
      fresh: 0,
      cash: 0,
      empty: 0,
      errors: 0,
      anomalous: 2,
    });
    const snapshotsOf = (security_id: string) => securitySnapshots(stack, security_id);
    // Rejected closes write nothing.
    expect(await snapshotsOf("sec-jump")).toEqual([{ snapshot_id: "sec-jump-stored", close_price: "10.000000" }]);
    expect(await snapshotsOf("sec-zero")).toEqual([]);
    // In range of its stored close, and past an old one: written.
    expect((await snapshotsOf("sec-steady")).map((row) => row.snapshot_id)).toEqual(["sec-steady-stored", expect.stringMatching(/^sec-steady-\d{8}$/)]);
    expect((await snapshotsOf("sec-stale")).map((row) => row.snapshot_id)).toEqual(["sec-stale-stored", expect.stringMatching(/^sec-stale-\d{8}$/)]);

    await stack.waitForLog('refreshActiveSecuritySnapshots: anomalous close rejected {"security_id":"sec-jump","polygon_ticker":"JUMP","tradingDate":');
    await stack.waitForLog('"previousClose":10}');
    await stack.waitForLog('refreshActiveSecuritySnapshots: anomalous close rejected {"security_id":"sec-zero","polygon_ticker":"ZERO","tradingDate":');
    await stack.waitForLog('"fetchedClose":0,"previousClose":null}');
  });

  test("judges each close against the last close kept, not only the stored one", async () => {
    // The first start creates the benchmarks' rows; Polygon has nothing for them yet.
    const stack = await start();
    await seedSnapshot(stack, {
      snapshot_id: "benchmark-VOO-seed",
      snapshot_type: "security",
      snapshot_date: `${localDay(-3)}T12:00:00Z`,
      security_id: "benchmark-VOO",
      close_price: 1,
      updated: new Date(Date.now() - 3 * 86_400_000).toISOString(),
    });
    // 15 is 15x the stored 1; 300 is exactly 20x the 15 kept before it, but 300x the stored close.
    stack.upstream.polygon.setTicker("VOO", {
      bars: [
        { date: localDay(-2), close: 15 },
        { date: localDay(-1), close: 300 },
      ],
    });
    priceBenchmarks(stack, "VOO");
    await stack.restart();

    expect(stack.loggedContext("Refreshed active security snapshots")).toEqual({
      refreshed: BENCHMARKS.length,
      fresh: 0,
      cash: 0,
      empty: 0,
      errors: 0,
      anomalous: 0,
    });
    const closes = await securitySnapshots(stack, "benchmark-VOO");
    expect(closes.map((row) => Number(row.close_price))).toEqual([1, 15, 300]);
  });

  test("lets a wrong benchmark close age out, though the benchmark's range always starts the day after it", async () => {
    const stack = await start();
    // Eight days old: outside the five-day seed window counted from today.
    await seedSnapshot(stack, {
      snapshot_id: "benchmark-VOO-wrong",
      snapshot_type: "security",
      snapshot_date: `${localDay(-8)}T12:00:00Z`,
      security_id: "benchmark-VOO",
      close_price: 1,
      updated: new Date(Date.now() - 8 * 86_400_000).toISOString(),
    });
    // Its range runs from the day after it to yesterday: seven settled days, all about 400x the wrong close.
    stack.upstream.polygon.setTicker("VOO", { bars: range(1, 7).reverse().map((ago, i) => ({ date: localDay(-ago), close: 400 + i })) });
    priceBenchmarks(stack, "VOO");
    await stack.restart();

    expect(stack.loggedContext("Refreshed active security snapshots")).toEqual({
      refreshed: BENCHMARKS.length,
      fresh: 0,
      cash: 0,
      empty: 0,
      errors: 0,
      anomalous: 0,
    });
    const closes = await securitySnapshots(stack, "benchmark-VOO");
    expect(closes.map((row) => Number(row.close_price))).toEqual([1, 400, 401, 402, 403, 404, 405, 406]);
  });
});
