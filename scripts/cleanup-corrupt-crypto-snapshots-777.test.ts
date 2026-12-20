// The one-off cleanup of #777 (scripts/cleanup-corrupt-crypto-snapshots-777.ts),
// on rows like those its Postgres version was dry-run on (#1080): Bitcoin's
// institution closes about 66 thousand to 118 thousand, the corrupt closes
// $25.95-$34.17, and the edge cases around them.
//
// It runs against a hoie-database (TEST_DATABASE_URL, the administrator's
// URL) whose schema the server binary makes (`budget-server migrate`;
// BUDGET_SERVER_BIN, default target/debug/budget-server). Without the URL
// those tests are skipped. The database they make has a name of its own,
// and is dropped after.

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { Client, col, Decimal, Insert, now, Query, Timestamp, Uuid, type Value } from "@hoie/database-client";
import { existsSync } from "node:fs";
import path from "node:path";
import { main, type Output } from "./cleanup-corrupt-crypto-snapshots-777";

const ROOT = path.resolve(import.meta.dir, "..");
const SERVER = process.env.BUDGET_SERVER_BIN ? path.resolve(process.env.BUDGET_SERVER_BIN) : path.join(ROOT, "target", "debug", "budget-server");
const ADMIN_URL = process.env.TEST_DATABASE_URL;

const quiet = (): Output & { lines: string[]; errors: string[] } => {
  const lines: string[] = [];
  const errors: string[] = [];
  return { lines, errors, out: (l) => lines.push(l), err: (l) => errors.push(l) };
};

describe("refuses to start", () => {
  test("without DATABASE_URL", async () => {
    const output = quiet();
    expect(await main([], undefined, output)).toBe(2);
    expect(output.errors[0]).toBe("DATABASE_URL is not set");
  });

  test("with an argument it doesn't know", async () => {
    const output = quiet();
    expect(await main(["--commit"], "database://budget:secret@localhost:5454", output)).toBe(2);
    expect(output.errors[0]).toBe("unknown argument --commit");
  });
});

const at = (iso: string) => Timestamp.fromDate(new Date(iso));
const dec = (text: string) => Decimal.parse(text);

const USER = Uuid.parse(crypto.randomUUID());

const SECURITIES: [string, string, string, string][] = [
  ["sec-btc", "BTC", "Bitcoin", "cryptocurrency"],
  ["sec-usdt", "USDT", "Tether", "cryptocurrency"],
  ["sec-doge", "DOGE", "Dogecoin", "cryptocurrency"],
  ["sec-voo", "VOO", "Vanguard S&P 500 ETF", "etf"],
];

// [snapshot_id, holding_security_id, institution_price, snapshot_date, is_deleted]
const HOLDINGS: [string, string, Decimal, Timestamp, boolean | null][] = [
  ["h-btc-1", "sec-btc", dec("66226.65"), at("2026-02-01T00:00:00Z"), false],
  ["h-btc-2", "sec-btc", dec("118000.00"), at("2026-11-01T00:00:00Z"), false],
  ["h-btc-3", "sec-btc", dec("90000.00"), at("2026-07-01T00:00:00Z"), null],
  // Neither widens the band: one is deleted, the other of another year.
  ["h-btc-deleted", "sec-btc", dec("5.00"), at("2026-07-02T00:00:00Z"), true],
  ["h-btc-2025", "sec-btc", dec("1.00"), at("2025-12-31T23:59:59Z"), false],
  ["h-usdt-1", "sec-usdt", dec("0.999"), at("2026-03-01T00:00:00Z"), false],
  ["h-usdt-2", "sec-usdt", dec("1.001"), at("2026-08-01T00:00:00Z"), false],
  ["h-voo", "sec-voo", dec("500.00"), at("2026-05-01T00:00:00Z"), false],
];

// [snapshot_id, security_id, close_price, snapshot_date, is_deleted]
const CORRUPT: [string, string, Decimal | null, Timestamp, boolean | null][] = [
  ["s-btc-0610", "sec-btc", dec("26.40"), at("2026-06-10T00:00:00Z"), false],
  ["sec-btc-20260615", "sec-btc", dec("25.95"), at("2026-06-15T00:00:00Z"), false],
  ["sec-btc-20260715", "sec-btc", dec("31.20"), at("2026-07-15T00:00:00Z"), false],
  ["s-btc-0720", "sec-btc", dec("29.80"), at("2026-07-20T00:00:00Z"), null],
  ["s-btc-high", "sec-btc", dec("2400000.00"), at("2026-08-01T00:00:00Z"), false],
  ["sec-btc-20260815", "sec-btc", dec("34.17"), at("2026-08-15T00:00:00Z"), false],
  ["s-btc-0906", "sec-btc", dec("30.10"), at("2026-09-06T23:00:00Z"), false],
];

const SURVIVORS: [string, string, Decimal | null, Timestamp, boolean | null][] = [
  ["s-btc-0601", "sec-btc", dec("67000.00"), at("2026-06-01T00:00:00Z"), false],
  ["s-btc-0908", "sec-btc", dec("110000.00"), at("2026-09-08T00:00:00Z"), false],
  // Exactly 20x outside the band is not more than 20x.
  ["s-btc-edge-low", "sec-btc", dec("3311.3325"), at("2026-07-05T00:00:00Z"), false],
  ["s-btc-edge-high", "sec-btc", dec("2360000.00"), at("2026-07-06T00:00:00Z"), false],
  ["s-btc-null", "sec-btc", null, at("2026-07-10T00:00:00Z"), false],
  ["s-usdt-0701", "sec-usdt", dec("1.00"), at("2026-07-01T00:00:00Z"), false],
  ["s-doge-0701", "sec-doge", dec("0.06"), at("2026-07-01T00:00:00Z"), false],
  ["s-voo-0701", "sec-voo", dec("5.00"), at("2026-07-01T00:00:00Z"), false],
  // Outside the window: only Step 3 lists it.
  ["s-btc-0515", "sec-btc", dec("28.00"), at("2026-05-15T00:00:00Z"), false],
  // Deleted already: nothing lists it.
  ["s-btc-0510", "sec-btc", dec("28.00"), at("2026-05-10T00:00:00Z"), true],
];

const CORRUPT_IDS = CORRUPT.map(([id]) => id);

describe.skipIf(!ADMIN_URL)("against hoie-database", () => {
  const suffix = `${Date.now().toString(36)}${Math.floor(Math.random() * 1e6).toString(36)}`;
  const NAME = `cleanup_777_test_${suffix}`;
  const PASSWORD = `pw_${suffix}`;
  const URL_ = `database://${NAME}:${PASSWORD}@${new URL(ADMIN_URL ?? "database://localhost").host}`;

  let admin: Client;
  let db: Client;

  const snapshots = async () => {
    const rows = await db.query(Query.table("snapshots").whole().columns(["snapshot_id", "is_deleted", "updated"]));
    return new Map([...rows].map((row) => [String(row.get("snapshot_id")), { deleted: row.get("is_deleted"), updated: (row.get("updated") as Timestamp).micros }]));
  };

  beforeAll(async () => {
    if (!existsSync(SERVER)) throw new Error(`no server binary at ${SERVER}: build it first (cargo build -p budget-server)`);
    admin = Client.lazy(ADMIN_URL!);
    await admin.admin.createDatabase(NAME, PASSWORD);
    const child = Bun.spawn({ cmd: [SERVER, "migrate"], cwd: ROOT, env: { PATH: process.env.PATH ?? "", DATABASE_URL: URL_ }, stdout: "pipe", stderr: "pipe" });
    const [stderr, code] = await Promise.all([new Response(child.stderr).text(), child.exited]);
    expect(stderr).toBe("");
    expect(code).toBe(0);
    db = Client.lazy(URL_);

    let securities = Insert.into("securities").columns(["security_id", "ticker_symbol", "name", "type"]);
    for (const row of SECURITIES) securities = securities.values(row);
    await db.insert(securities);

    let holdings = Insert.into("snapshots").columns(["snapshot_id", "user_id", "snapshot_type", "holding_security_id", "institution_price", "snapshot_date", "is_deleted"]);
    for (const [id, security, price, date, deleted] of HOLDINGS) holdings = holdings.values([id, USER, "holding", security, price, date, deleted]);
    await db.insert(holdings);

    let closes = Insert.into("snapshots").columns(["snapshot_id", "user_id", "snapshot_type", "security_id", "close_price", "snapshot_date", "is_deleted"]);
    for (const [id, security, close, date, deleted] of [...CORRUPT, ...SURVIVORS]) {
      closes = closes.values([id, USER, "security", security, close as Value, date, deleted]);
    }
    await db.insert(closes);
  }, 120_000);

  afterAll(async () => {
    db?.close();
    await admin?.admin.dropDatabaseIfExists(NAME).catch(() => {});
    admin?.close();
  });

  // Decimals come back at the column's scale, as Postgres gave them.
  const BAND = "institution 66226.650000 .. 118000.000000";

  test("the preview lists the corrupt rows, and writes nothing", async () => {
    const before = await snapshots();
    const output = quiet();
    expect(await main([], URL_, output)).toBe(0);
    expect(output.errors).toEqual([]);
    expect(output.lines[0]).toBe("Step 0 — preview: the rows to soft-delete: 7 rows");
    // In ticker order, then by date.
    expect(output.lines.slice(1, 8).map((l) => l.trim().split(/\s+/)[0])).toEqual(CORRUPT_IDS);
    expect(output.lines[1]).toBe(`  s-btc-0610  BTC  Bitcoin  2026-06-10T00:00:00.000Z  close 26.400000  ${BAND}`);
    expect(output.lines.slice(1, 8).every((l) => l.endsWith(BAND))).toBe(true);
    expect(output.lines[8]).toBe("Step 3 — outside the window, also failing the 20x test (expect 0): 1 row");
    expect(output.lines[9]!.trim().split(/\s+/)[0]).toBe("s-btc-0515");
    expect(output.lines.at(-1)).toBe("Preview only: nothing was written. Run again with --apply to soft-delete the rows above.");
    expect(await snapshots()).toEqual(before);
  });

  test("--apply soft-deletes them, so each reaches a warm client as a tombstone", async () => {
    const before = await snapshots();
    const cursor = (await db.queryOne(Query.row().select("now", now()))).get("now") as Timestamp;
    const output = quiet();
    expect(await main(["--apply"], URL_, output)).toBe(0);
    expect(output.errors).toEqual([]);
    expect(output.lines.filter((l) => l.startsWith("Step"))).toEqual([
      "Step 0 — preview: the rows to soft-delete: 7 rows",
      "Step 1 — soft-deleted 7 rows",
      "Step 2 — remaining: 0",
      "Step 3 — outside the window, also failing the 20x test (expect 0): 1 row",
    ]);

    const after = await snapshots();
    for (const [id, row] of after) {
      if (CORRUPT_IDS.includes(id)) {
        expect(row.deleted).toBe(true);
        expect(row.updated >= cursor.micros).toBe(true);
      } else {
        expect(row).toEqual(before.get(id)!);
      }
    }
    // What a warm client's delta sync reads: changed since its cursor, deleted rows included.
    const delta = await db.query(Query.table("snapshots").whole().filter(col("updated").ge(cursor)).columns(["snapshot_id", "is_deleted"]));
    expect([...delta].map((r) => [String(r.get("snapshot_id")), r.get("is_deleted")]).sort()).toEqual(CORRUPT_IDS.map((id) => [id, true]).sort());
  });

  test("running it again touches nothing", async () => {
    const before = await snapshots();
    const output = quiet();
    expect(await main(["--apply"], URL_, output)).toBe(0);
    expect(output.lines.filter((l) => l.startsWith("Step"))).toEqual([
      "Step 0 — preview: the rows to soft-delete: 0 rows",
      "Step 1 — soft-deleted 0 rows",
      "Step 2 — remaining: 0",
      "Step 3 — outside the window, also failing the 20x test (expect 0): 1 row",
    ]);
    expect(await snapshots()).toEqual(before);
  });

  test("run as a command, it reads DATABASE_URL", async () => {
    const child = Bun.spawn({
      cmd: [process.execPath, path.join(ROOT, "scripts", "cleanup-corrupt-crypto-snapshots-777.ts")],
      cwd: ROOT,
      env: { PATH: process.env.PATH ?? "", DATABASE_URL: URL_ },
      stdout: "pipe",
      stderr: "pipe",
    });
    const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    expect(stderr).toBe("");
    expect(code).toBe(0);
    expect(stdout.split("\n")[0]).toBe("Step 0 — preview: the rows to soft-delete: 0 rows");
  });
});
