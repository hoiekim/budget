// The one-off rescue of the recurrings "Mark as Non-Recurring" dismissed
// whole (scripts/rescue-dismissed-recurrings.ts).
//
// It runs against a hoie-database (TEST_DATABASE_URL, the administrator's
// URL) whose schema the server binary makes (`budget-server migrate`;
// BUDGET_SERVER_BIN, default target/debug/budget-server). Without the URL
// those tests are skipped. The database they make has a name of its own,
// and is dropped after.

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { CalendarDate, Client, Insert, now, Query, Timestamp, Uuid } from "@hoie/database-client";
import { existsSync } from "node:fs";
import path from "node:path";
import { main, parse, type Output } from "./rescue-dismissed-recurrings";

const ROOT = path.resolve(import.meta.dir, "..");
const SERVER = process.env.BUDGET_SERVER_BIN ? path.resolve(process.env.BUDGET_SERVER_BIN) : path.join(ROOT, "target", "debug", "budget-server");
const ADMIN_URL = process.env.TEST_DATABASE_URL;

const quiet = (): Output & { lines: string[]; errors: string[] } => {
  const lines: string[] = [];
  const errors: string[] = [];
  return { lines, errors, out: (l) => lines.push(l), err: (l) => errors.push(l) };
};

const REC_A = "aaaaaaaa-0000-4000-8000-000000000001";
const REC_B = "bbbbbbbb-0000-4000-8000-000000000002";

describe("refuses to start", () => {
  test("without DATABASE_URL", async () => {
    const output = quiet();
    expect(await main([], undefined, output)).toBe(2);
    expect(output.errors[0]).toBe("DATABASE_URL is not set");
  });

  test("with arguments it can't use", async () => {
    for (const [argv, message] of [
      [["--commit"], "unknown argument --commit"],
      [["--recurring"], "--recurring needs a value"],
      [["--recurring", "--apply"], "--recurring needs a value"],
      [["--recurring", "nope"], "--recurring nope is not a recurring id (a UUID)"],
      [["--apply"], "--apply needs the recurrings to rescue, each named with --recurring"],
      [["--non-recurring", "tx-1"], "--non-recurring needs the recurrings to rescue, each named with --recurring"],
    ] as const) {
      const output = quiet();
      expect([argv, await main([...argv], "database://budget:secret@localhost:5454", output)]).toEqual([argv, 2]);
      expect([argv, output.errors[0]]).toEqual([argv, message]);
    }
  });

  test("reads repeated names once", () => {
    expect(parse(["--recurring", REC_A, "--non-recurring", "t", "--recurring", REC_A, "--non-recurring", "t", "--apply"])).toEqual({
      apply: true,
      recurringIds: [REC_A],
      nonRecurring: ["t"],
    });
  });

  test("reads a recurring id in capitals as the database writes it", () => {
    expect(parse(["--recurring", REC_A.toUpperCase(), "--recurring", REC_A])).toEqual({ apply: false, recurringIds: [REC_A], nonRecurring: [] });
  });
});

const at = (iso: string) => Timestamp.fromDate(new Date(iso));

describe.skipIf(!ADMIN_URL)("against hoie-database", () => {
  const suffix = `${Date.now().toString(36)}${Math.floor(Math.random() * 1e6).toString(36)}`;
  const NAME = `rescue_recurrings_test_${suffix}`;
  const PASSWORD = `pw_${suffix}`;
  const URL_ = `database://${NAME}:${PASSWORD}@${new URL(ADMIN_URL ?? "database://localhost").host}`;

  let admin: Client;
  let db: Client;
  const ANN = Uuid.parse(crypto.randomUUID());
  const BOB = Uuid.parse(crypto.randomUUID());
  const BUDGET = Uuid.parse(crypto.randomUUID());

  // Ann's gym membership: confirmed, then dismissed whole by the button
  // pressed on g3. g2 was later put in another recurring by hand, g0 is
  // deleted.
  const GYM = REC_A;
  // Ann's streaming suggestion, dismissed on purpose: left alone.
  const SUGGESTION = REC_B;
  const RENT = "cccccccc-0000-4000-8000-000000000003";
  const OTHER = "dddddddd-0000-4000-8000-000000000004";
  const BOBS = "eeeeeeee-0000-4000-8000-000000000005";
  const GONE = "ffffffff-0000-4000-8000-000000000006";
  const EMPTY = "99999999-0000-4000-8000-000000000007";

  const recurring = async (recurring_id: string) => {
    const row = (await db.get("recurrings", [Uuid.parse(recurring_id)]))!;
    const get = (c: string) => row.get(c);
    return {
      status: get("status"),
      transaction_ids: get("transaction_ids"),
      excluded_transaction_ids: get("excluded_transaction_ids"),
      is_deleted: get("is_deleted"),
      updated: (get("updated") as Timestamp).micros,
    };
  };
  const all = async () => {
    const rows = await db.query(Query.table("recurrings").whole().columns(["recurring_id"]));
    return Object.fromEntries(await Promise.all([...rows].map(async (r) => [String(r.get("recurring_id")), await recurring(String(r.get("recurring_id")))])));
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

    await db.insert(Insert.into("users").columns(["user_id", "username"]).values([ANN, "ann"]).values([BOB, "bob"]));
    let txns = Insert.into("transactions").columns(["transaction_id", "user_id", "account_id", "amount", "date", "is_deleted"]);
    for (const [id, owner, deleted] of [
      ["g0", ANN, true],
      ["g1", ANN, false],
      ["g2", ANN, false],
      ["g3", ANN, false],
      ["g4", ANN, false],
      ["s1", ANN, false],
      ["s2", ANN, false],
      ["s3", ANN, false],
      ["r1", ANN, false],
      ["o1", ANN, false],
      ["b1", BOB, false],
      ["d1", ANN, true],
      ["e1", ANN, false],
    ] as const) {
      txns = txns.values([id, owner, "acc", 50, CalendarDate.parse("2026-10-01"), deleted]);
    }
    await db.insert(txns);

    const columns = ["recurring_id", "user_id", "merchant_key", "merchant_name", "cadence", "is_income", "status", "transaction_ids", "label_budget_id", "updated", "is_deleted"];
    let recurrings = Insert.into("recurrings").columns(columns);
    for (const row of [
      [GYM, ANN, "gym", "Gym", "monthly", false, "dismissed", ["g0", "g1", "g2", "g3", "g4"], BUDGET, at("2026-12-10T12:00:00Z"), false],
      [SUGGESTION, ANN, "streamly", "Streamly", "monthly", false, "dismissed", ["s1", "s2", "s3"], null, at("2026-11-01T12:00:00Z"), false],
      [RENT, ANN, "rent", "Rent", "monthly", false, "confirmed", ["r1"], BUDGET, at("2026-12-01T12:00:00Z"), false],
      [OTHER, ANN, "gym class", "Gym Class", "monthly", false, "confirmed", ["o1", "g2"], null, at("2026-12-11T12:00:00Z"), false],
      [BOBS, BOB, "gym", "Gym", "weekly", false, "dismissed", ["b1"], null, at("2026-12-09T12:00:00Z"), false],
      [GONE, ANN, "deleted", "Deleted", "monthly", false, "dismissed", ["d1"], null, at("2026-12-12T12:00:00Z"), true],
      [EMPTY, ANN, "empty", "Empty", "monthly", false, "dismissed", ["d1", "e1"], null, at("2026-12-08T12:00:00Z"), false],
    ]) {
      recurrings = recurrings.values(row as never);
    }
    await db.insert(recurrings);
  }, 120_000);

  afterAll(async () => {
    db?.close();
    await admin?.admin.dropDatabaseIfExists(NAME).catch(() => {});
    admin?.close();
  });

  test("lists every live dismissed recurring, most recently dismissed first, and writes nothing", async () => {
    const before = await all();
    const output = quiet();
    expect(await main([], URL_, output)).toBe(0);
    expect(output.errors).toEqual([]);
    expect(output.lines).toEqual([
      "Step 0 — dismissed recurrings, most recently dismissed first: 4 rows",
      `  ${GYM}  ann  Gym  monthly expense  dismissed 2026-12-10T12:00:00.000Z  members 4 live of 5  held elsewhere 1  default label  0 default splits`,
      `  ${BOBS}  bob  Gym  weekly expense  dismissed 2026-12-09T12:00:00.000Z  members 1 live of 1  held elsewhere 0  no default label  0 default splits`,
      `  ${EMPTY}  ann  Empty  monthly expense  dismissed 2026-12-08T12:00:00.000Z  members 1 live of 2  held elsewhere 0  no default label  0 default splits`,
      `  ${SUGGESTION}  ann  Streamly  monthly expense  dismissed 2026-11-01T12:00:00.000Z  members 3 live of 3  held elsewhere 0  no default label  0 default splits`,
      'Name the ones "Mark as Non-Recurring" dismissed with --recurring <recurring_id> to preview their rescue; nothing was written.',
    ]);
    expect(await all()).toEqual(before);
  });

  test("refuses, writing nothing, a recurring that is deleted or missing, a stray --non-recurring, and one left with no live member", async () => {
    const before = await all();
    for (const [argv, message] of [
      [["--recurring", GONE], `recurring ${GONE} is missing or deleted: nothing to rescue`],
      [["--recurring", "12345678-0000-4000-8000-000000000000"], "recurring 12345678-0000-4000-8000-000000000000 is missing or deleted: nothing to rescue"],
      [["--recurring", GYM, "--non-recurring", "s1"], "--non-recurring s1 is in none of the recurrings named"],
      [["--recurring", GYM, "--recurring", EMPTY, "--non-recurring", "e1", "--apply"], `recurring ${EMPTY} (Empty) would keep no live member: nothing to rescue: rolled back, nothing written`],
    ] as const) {
      const output = quiet();
      expect([argv, await main([...argv], URL_, output)]).toEqual([argv, 1]);
      expect([argv, output.errors]).toEqual([argv, [message]]);
    }
    expect(await all()).toEqual(before);
  });

  test("previews the rescue of the named recurrings, and writes nothing", async () => {
    const before = await all();
    const output = quiet();
    // An id typed in capitals finds its row all the same.
    expect(await main(["--recurring", GYM.toUpperCase(), "--recurring", RENT, "--non-recurring", "g3"], URL_, output)).toBe(0);
    expect(output.errors).toEqual([]);
    expect(output.lines).toEqual([
      "Step 1 — the recurrings to bring back as confirmed: 1 row",
      `  ${GYM}  ann  Gym  monthly expense  dismissed 2026-12-10T12:00:00.000Z  members 4 live of 5  held elsewhere 1  default label  0 default splits`,
      "    keeps g0, g1, g4",
      "    leaves to the recurrings now holding them g2",
      "    takes out as non-recurring g3",
      `  ${RENT}  left alone: it is confirmed, not dismissed`,
      "Preview only: nothing was written. Run again with --apply to bring the recurrings above back.",
    ]);
    expect(await all()).toEqual(before);
  });

  test("--apply brings them back confirmed, so the next delta sync returns them to every client", async () => {
    const before = await all();
    const cursor = (await db.queryOne(Query.row().select("now", now()))).get("now") as Timestamp;
    const output = quiet();
    expect(await main(["--recurring", GYM, "--recurring", BOBS, "--non-recurring", "g3", "--apply"], URL_, output)).toBe(0);
    expect(output.errors).toEqual([]);
    expect(output.lines.filter((l) => l.startsWith("Step"))).toEqual([
      "Step 1 — the recurrings to bring back as confirmed: 2 rows",
      "Step 2 — brought back 2 recurrings",
      "Step 3 — checked: each reads back confirmed with the members above, none of them in another active recurring",
    ]);

    const after = await all();
    const { updated: gymUpdated, ...gym } = after[GYM]!;
    expect(gym).toEqual({ status: "confirmed", transaction_ids: ["g0", "g1", "g4"], excluded_transaction_ids: ["g3"], is_deleted: false });
    const { updated: bobsUpdated, ...bobs } = after[BOBS]!;
    expect(bobs).toEqual({ status: "confirmed", transaction_ids: ["b1"], excluded_transaction_ids: [], is_deleted: false });
    expect(gymUpdated >= cursor.micros && bobsUpdated >= cursor.micros).toBe(true);
    for (const id of [SUGGESTION, RENT, OTHER, GONE, EMPTY]) expect(after[id]).toEqual(before[id]);
  });

  test("running it again writes nothing", async () => {
    const before = await all();
    const output = quiet();
    expect(await main(["--recurring", GYM, "--recurring", BOBS, "--non-recurring", "g3", "--apply"], URL_, output)).toBe(0);
    expect(output.errors).toEqual([]);
    expect(output.lines).toEqual([
      "Step 1 — the recurrings to bring back as confirmed: 0 rows",
      `  ${GYM}  left alone: it is confirmed, not dismissed`,
      `  ${BOBS}  left alone: it is confirmed, not dismissed`,
      "Step 2 — brought back 0 recurrings",
      "Step 3 — checked: each reads back confirmed with the members above, none of them in another active recurring",
    ]);
    expect(await all()).toEqual(before);
  });

  test("refuses to run before the fix adds its column", async () => {
    const OLD = `${NAME}_old`;
    await admin.admin.createDatabase(OLD, PASSWORD);
    try {
      const old = Client.lazy(`database://${OLD}:${PASSWORD}@${new URL(ADMIN_URL!).host}`);
      await old.createTable({ name: "recurrings", columns: [{ name: "recurring_id", type: { kind: "uuid" }, nullable: false, default: null, autoIncrement: false }], primaryKey: ["recurring_id"], indexes: [], foreignKeys: [], checks: [], volatile: false });
      old.close();
      const output = quiet();
      expect(await main([], `database://${OLD}:${PASSWORD}@${new URL(ADMIN_URL!).host}`, output)).toBe(2);
      expect(output.errors).toEqual(["recurrings has no excluded_transaction_ids column: deploy the fix first (the server's start adds it)"]);
    } finally {
      await admin.admin.dropDatabaseIfExists(OLD);
    }
  });

  test("run as a command, it reads DATABASE_URL", async () => {
    const child = Bun.spawn({
      cmd: [process.execPath, path.join(ROOT, "scripts", "rescue-dismissed-recurrings.ts")],
      cwd: ROOT,
      env: { PATH: process.env.PATH ?? "", DATABASE_URL: URL_ },
      stdout: "pipe",
      stderr: "pipe",
    });
    const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    expect([code, stderr]).toEqual([0, ""]);
    expect(stdout.split("\n")[0]).toBe("Step 0 — dismissed recurrings, most recently dismissed first: 2 rows");
  });
});
