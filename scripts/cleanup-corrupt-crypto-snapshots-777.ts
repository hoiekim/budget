// cleanup-corrupt-crypto-snapshots-777.ts
//
// One-off cleanup for hoiekim/budget#777 (closes #777).
// Soft-deletes the corrupt crypto security snapshots left behind by #771 so
// both the server and warm clients stop serving them.
//
// Background
// ----------
// Before #775, every Polygon price lookup passed a security's bare
// `ticker_symbol` to the US-equity aggregates endpoint. A crypto security
// with `type = 'cryptocurrency'` and `ticker_symbol = 'BTC'` therefore
// resolved to the US-listed stock trading under the ticker BTC, and its
// closes (~$26-$34) were written into `snapshots` under the Bitcoin
// security's own `security_id` from 2026-06-09 through the #775 merge
// (2026-09-05). The Performance widget's TWR for the affected account
// still reads about -99.97% because
// `src/server/src/server/compute_tools/refresh_security_snapshots.rs` only
// writes the latest trading day for non-benchmark securities and
// `src/server/src/server/compute_tools/backfill_snapshots.rs` skips any
// month already present in `have_month`, so the corrupt rows are never
// overwritten. See #771 for the full evidence.
//
// What this script deletes
// ------------------------
// `snapshot_type = 'security'` rows for `securities.type =
// 'cryptocurrency'` whose `close_price` is more than 20x outside the
// plausible band implied by that security's own institution-sourced
// history (holding snapshots' `institution_price` in the same calendar
// year), within the corruption window 2026-06-09 .. 2026-09-06. The 20x
// ratio matches the merged write-time sanity gate from #778
// (`MAX_SINGLE_STEP_RATIO = 20.0` in `refresh_security_snapshots.rs`):
// real volatility, splits handled upstream, and thin instruments never trip
// it. Securities with no institution history in 2026 are left untouched
// (no evidence either way), as are rows outside the window.
//
// Why soft-delete every row (not a hard delete)
// ---------------------------------------------
// Clients cache security snapshots (in memory and IndexedDB) and evict a
// cached row only when it arrives on the delta sync as an `is_deleted`
// tombstone. A hard-deleted row never arrives, so a warm client would keep
// the corrupt close indefinitely until a forced cold sync. Every candidate
// is therefore SOFT-deleted (`is_deleted = true, updated = now()`, the same
// shape as `Table::bulk_soft_delete`), so every corrupt row reaches every
// warm client as a tombstone on its next delta sync.
//
// Once the corrupt rows are evicted, `buildPriceIndex` / `priceAt` falls
// back to valid surrounding prices. Scheduled refresh writes only the
// latest trading day, and `backfill_monthly_security_snapshots_forward` is
// not invoked on a schedule (and skips any month with a surviving live row
// in `have_month`). If historical monthly repopulation at tombstoned
// `${security_id}-YYYYMM15` ids is ever needed later, clearing
// `is_deleted = false` in `upsert_snapshots`'s security branch belongs in a
// separate application change.
//
// How to run (the maintainer runs this on prod; never run blind)
// --------------------------------------------------------------
// DATABASE_URL is budget's own, as the server is given it.
// 1. Preview without writing, and eyeball every row it lists (ticker, date,
//    stored close, and the institution band it was judged against). If any
//    row surprises you, stop.
//      DATABASE_URL=database://<database>:<password>@<host>:5454 \
//        bun scripts/cleanup-corrupt-crypto-snapshots-777.ts
// 2. Run it with `--apply`: in one transaction, the database's only writer
//    while it runs, it lists the rows again, soft-deletes them, checks that
//    none is left (and rolls everything back if one is), then lists the
//    diagnostic below.
// 3. Check the output: `remaining` must be 0. Step 3 lists any live
//    crypto security snapshots outside the window that also fail the 20x
//    test — if it lists rows, the window missed corrupt writes; do not
//    widen the window silently, file a follow-up.
//
// Idempotency: running it again touches 0 rows because soft-deleted rows
// no longer match, and `remaining` stays 0. So it is also safe after the
// Postgres version of this cleanup ran before the move to hoie-database:
// the move copied its tombstones, and this finds nothing left. No
// application code is added or changed by this script; it follows the
// bulk-data-recovery pattern (no temporary cleanup code in the app).
//
// It exits 0 when it is done (or, without `--apply`, has listed the rows);
// 1 when rows remain after the update, which is then rolled back; 2 when it
// can't start (settings, arguments).

import { all, any, Bound, Client, col, type Db, Decimal, KeyRange, max, min, now, Query, type ReadValue, Timestamp, Update, val } from "@hoie/database-client";

const utc = (date: string) => Timestamp.fromDate(new Date(`${date}T00:00:00Z`));

// The corruption window: from the first corrupt write to one day past the
// #775 merge, for deploy lag.
export const WINDOW_START = utc("2026-06-09");
export const WINDOW_END = utc("2026-09-07"); // exclusive
// The year whose holding snapshots give each security its institution band.
export const BAND_START = utc("2026-01-01");
export const BAND_END = utc("2027-01-01"); // exclusive
// How far outside its band a close must be to count as corrupt.
export const RATIO = 20;

export const USAGE = "usage: DATABASE_URL=database://<database>:<password>@<host>:5454 bun scripts/cleanup-corrupt-crypto-snapshots-777.ts [--apply]";

export interface Output {
  out(line: string): void;
  err(line: string): void;
}

/** A crypto security with institution history in the band's year. */
export interface Banded {
  securityId: string;
  ticker: string | null;
  name: string | null;
  min: Decimal;
  max: Decimal;
}

/** A live crypto security snapshot whose close fails the band test. */
export interface Corrupt {
  snapshotId: string;
  securityId: string;
  ticker: string | null;
  name: string | null;
  date: Timestamp;
  close: Decimal;
  institutionMin: Decimal;
  institutionMax: Decimal;
}

const live = () => col("is_deleted").isNotTrue();

const text = (value: ReadValue): string | null => (value === null ? null : String(value));

/**
 * Each crypto security's institution band: the least and the greatest
 * positive `institution_price` of its live holding snapshots dated in the
 * band's year. A crypto security without one is not listed.
 */
export async function bands(db: Db): Promise<Banded[]> {
  const crypto = new Map<string, { ticker: string | null; name: string | null }>();
  for (const row of await db.query(Query.table("securities").whole().filter(col("type").eq("cryptocurrency")).columns(["security_id", "ticker_symbol", "name"]))) {
    crypto.set(String(row.get("security_id")), { ticker: text(row.get("ticker_symbol")), name: text(row.get("name")) });
  }
  if (crypto.size === 0) return [];
  const rows = await db.query(
    Query.table("snapshots")
      .index("idx_snapshots_snapshot_type", KeyRange.eq(["holding"]))
      .filter(
        all([
          col("holding_security_id").inList([...crypto.keys()]),
          col("institution_price").gt(Decimal.parse("0")),
          col("snapshot_date").ge(BAND_START),
          col("snapshot_date").lt(BAND_END),
          live(),
        ]),
      )
      .groupBy([col("holding_security_id")])
      .select("security_id", col("holding_security_id"))
      .select("min_price", min(col("institution_price")))
      .select("max_price", max(col("institution_price"))),
  );
  return [...rows].map((row) => {
    const securityId = String(row.get("security_id"));
    return { securityId, ...crypto.get(securityId)!, min: row.get("min_price") as Decimal, max: row.get("max_price") as Decimal };
  });
}

/**
 * The live security snapshots of the banded securities whose close is more
 * than RATIO times outside the band: inside the window, or with `outside`,
 * outside it. In ticker order (no ticker last), then by date.
 */
export async function corrupt(db: Db, banded: Banded[], outside = false): Promise<Corrupt[]> {
  if (banded.length === 0) return [];
  const bySecurity = new Map(banded.map((b) => [b.securityId, b]));
  // close < min / RATIO or close > max * RATIO, said without a division.
  const outOfBand = any(
    banded.map((b) =>
      col("security_id")
        .eq(b.securityId)
        .and(any([col("close_price").mul(RATIO).lt(b.min), col("close_price").gt(val(b.max).mul(RATIO))])),
    ),
  );
  const inWindow = all([col("snapshot_date").ge(WINDOW_START), col("snapshot_date").lt(WINDOW_END)]);
  const query = outside
    ? Query.table("snapshots").indexRanges(
        "idx_snapshots_security_id",
        banded.map((b) => KeyRange.eq([b.securityId])),
      )
    : Query.table("snapshots").index("idx_snapshots_snapshot_date", KeyRange.of(Bound.included([WINDOW_START]), Bound.excluded([WINDOW_END])));
  const rows = await db.query(
    query
      .filter(all([col("snapshot_type").eq("security"), live(), col("close_price").isNotNull(), outOfBand]))
      .filter(outside ? inWindow.not() : inWindow)
      .columns(["snapshot_id", "security_id", "snapshot_date", "close_price"]),
  );
  const found = [...rows].map((row) => {
    const b = bySecurity.get(String(row.get("security_id")))!;
    return {
      snapshotId: String(row.get("snapshot_id")),
      securityId: b.securityId,
      ticker: b.ticker,
      name: b.name,
      date: row.get("snapshot_date") as Timestamp,
      close: row.get("close_price") as Decimal,
      institutionMin: b.min,
      institutionMax: b.max,
    };
  });
  const byTicker = (a: Corrupt, b: Corrupt) => (a.ticker === b.ticker ? 0 : a.ticker === null ? 1 : b.ticker === null ? -1 : a.ticker < b.ticker ? -1 : 1);
  const byDate = (a: Corrupt, b: Corrupt) => (a.date.micros < b.date.micros ? -1 : a.date.micros > b.date.micros ? 1 : 0);
  return found.sort((a, b) => byTicker(a, b) || byDate(a, b) || (a.snapshotId < b.snapshotId ? -1 : 1));
}

/** Soft-deletes the snapshots, as `Table::bulk_soft_delete` does: answers how many. */
export async function softDelete(db: Db, snapshotIds: string[]): Promise<number> {
  if (snapshotIds.length === 0) return 0;
  const rows = Query.table("snapshots")
    .keys(snapshotIds.map((id) => [id]))
    .filter(live());
  return (await db.update(Update.rows(rows).set("is_deleted", true).set("updated", now()))).affected;
}

const line = (c: Corrupt) =>
  `  ${c.snapshotId}  ${c.ticker ?? "-"}  ${c.name ?? "-"}  ${c.date.toDate().toISOString()}  close ${c.close}  institution ${c.institutionMin} .. ${c.institutionMax}`;

function list(output: Output, heading: string, rows: Corrupt[]) {
  output.out(`${heading}: ${rows.length} row${rows.length === 1 ? "" : "s"}`);
  for (const row of rows) output.out(line(row));
}

export interface Report {
  preview: Corrupt[];
  deleted: number;
  remaining: number;
  outside: Corrupt[];
}

/**
 * Lists the corrupt rows and, with `apply`, soft-deletes them, all in one
 * transaction; rows remaining after the update roll it back. Answers the
 * exit code.
 */
export async function cleanup(client: Client, apply: boolean, output: Output): Promise<number> {
  class Remaining extends Error {
    constructor(readonly report: Report) {
      super("rows remain after the update");
    }
  }
  const run = async (tx: Db): Promise<Report> => {
    const banded = await bands(tx);
    const preview = await corrupt(tx, banded);
    if (!apply) return { preview, deleted: 0, remaining: preview.length, outside: await corrupt(tx, banded, true) };
    const deleted = await softDelete(
      tx,
      preview.map((c) => c.snapshotId),
    );
    const remaining = (await corrupt(tx, banded)).length;
    const report = { preview, deleted, remaining, outside: await corrupt(tx, banded, true) };
    if (remaining !== 0) throw new Remaining(report);
    return report;
  };

  let report: Report;
  let rolledBack = false;
  try {
    report = apply ? await client.exclusive(run) : await client.read(run);
  } catch (e) {
    if (!(e instanceof Remaining)) throw e;
    report = e.report;
    rolledBack = true;
  }

  list(output, "Step 0 — preview: the rows to soft-delete", report.preview);
  if (apply) {
    output.out(`Step 1 — soft-deleted ${report.deleted} row${report.deleted === 1 ? "" : "s"}`);
    output.out(`Step 2 — remaining: ${report.remaining}`);
  }
  list(output, "Step 3 — outside the window, also failing the 20x test (expect 0)", report.outside);
  if (rolledBack) {
    output.err(`${report.remaining} row${report.remaining === 1 ? "" : "s"} remained after the update: rolled back, nothing written`);
    return 1;
  }
  if (!apply) output.out("Preview only: nothing was written. Run again with --apply to soft-delete the rows above.");
  return 0;
}

/** The script, given its arguments and DATABASE_URL: answers the exit code. */
export async function main(argv: string[], url: string | undefined, output: Output = { out: console.log, err: console.error }): Promise<number> {
  const unknown = argv.filter((a) => a !== "--apply");
  if (unknown.length > 0) {
    output.err(`unknown argument ${unknown[0]}`);
    output.err(USAGE);
    return 2;
  }
  if (!url) {
    output.err("DATABASE_URL is not set");
    output.err(USAGE);
    return 2;
  }
  let client: Client;
  try {
    client = await Client.connect(url);
  } catch (e) {
    output.err(`can't connect to DATABASE_URL: ${e instanceof Error ? e.message : String(e)}`);
    return 2;
  }
  try {
    return await cleanup(client, argv.includes("--apply"), output);
  } finally {
    client.close();
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2), process.env.DATABASE_URL));
