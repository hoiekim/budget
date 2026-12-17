// The server's Rust copy of the budget calculations against the app's own
// (scripts/calculation-conformance.ts): the same random cases through both,
// which must give the same figures to the last bit.
//
// The Rust side is an example binary (src/server/examples/budget_calc.rs),
// built before this runs: `cargo build --example budget_calc`
// (BUDGET_CALC_BIN, default target/debug/examples/budget_calc). Both sides
// read dates in the time zone of this process (TZ), which the binary
// inherits. CI runs it in UTC and in America/Los_Angeles.

import { afterAll, expect, setSystemTime, test } from "bun:test";
import path from "node:path";
import { makeCase, run, type Case } from "./calculation-conformance";

const ROOT = path.resolve(import.meta.dir, "..");
const BINARY = process.env.BUDGET_CALC_BIN
  ? path.resolve(process.env.BUDGET_CALC_BIN)
  : path.join(ROOT, "target", "debug", "examples", "budget_calc");

/** Enough cases to reach the rare branches (a limitless synced child, an orphaned split, a rollover starting next year) many times over. */
const CASES = 400;
/** Moved on a change that should keep both sides equal, to try new cases. */
const FIRST_SEED = 1;

const runRust = async (cases: Case[]): Promise<unknown[]> => {
  const child = Bun.spawn({ cmd: [BINARY], stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  child.stdin.write(JSON.stringify(cases));
  await child.stdin.end();
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  if (code !== 0) throw new Error(`${BINARY} exited with ${code}: ${err}`);
  return JSON.parse(out) as unknown[];
};

/** Where two JSON values first differ, as a path. */
const firstDifference = (a: unknown, b: unknown, at = "$"): string | undefined => {
  if (JSON.stringify(a) === JSON.stringify(b)) return undefined;
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return `${at}: ${a.length} items, ${b.length} items`;
    for (let i = 0; i < a.length; i++) {
      const found = firstDifference(a[i], b[i], `${at}[${i}]`);
      if (found) return found;
    }
  }
  if (a && b && typeof a === "object" && typeof b === "object" && !Array.isArray(a) && !Array.isArray(b)) {
    for (const key of new Set([...Object.keys(a), ...Object.keys(b)])) {
      const found = firstDifference((a as Record<string, unknown>)[key], (b as Record<string, unknown>)[key], `${at}.${key}`);
      if (found) return found;
    }
  }
  return `${at}: ${JSON.stringify(a)} (TypeScript), ${JSON.stringify(b)} (Rust)`;
};

afterAll(() => {
  setSystemTime();
});

test(`the Rust budget calculations match the app's on ${CASES} random cases (TZ=${process.env.TZ ?? "local"})`, async () => {
  const cases = Array.from({ length: CASES }, (_, i) => makeCase(FIRST_SEED + i));
  const rust = await runRust(cases);
  expect(rust.length).toBe(CASES);

  let compared = 0;
  cases.forEach((testCase, i) => {
    setSystemTime(new Date(testCase.now));
    // Through JSON as the Rust side's is, so -0 and 0 read alike.
    const typescript = JSON.parse(JSON.stringify(run(testCase)));
    const difference = firstDifference(typescript, rust[i]);
    if (difference) throw new Error(`Seed ${FIRST_SEED + i} differs at ${difference}`);
    compared += 1;
  });
  expect(compared).toBe(CASES);
});

test("the cases reach the branches they are made for", () => {
  const cases = Array.from({ length: CASES }, (_, i) => makeCase(FIRST_SEED + i));
  const rows = cases.flatMap((c) => c.rows.transactions);
  const confirmedTransfers = cases.filter((c) => c.rows.transfers.some((p) => p.status === "confirmed")).length;
  const splitsOfKnownParents = cases.filter((c) =>
    c.rows.split_transactions.some((s) => c.rows.transactions.some((t) => t.transaction_id === s.transaction_id)),
  ).length;
  expect(rows.length).toBeGreaterThan(CASES * 20);
  expect(confirmedTransfers).toBeGreaterThan(CASES / 2);
  expect(splitsOfKnownParents).toBeGreaterThan(CASES / 2);

  type Capacityish = { month?: unknown; is_synced?: unknown; active_from?: unknown };
  const capacitiesOf = (row: Record<string, unknown>): Capacityish[] => (Array.isArray(row.capacities) ? (row.capacities as Capacityish[]) : []);
  const limitless = (row: Record<string, unknown>) => capacitiesOf(row).some((c) => Math.abs(Number(c.month)) === 3.402823567e38);
  // A synced section whose category has no limit, which turns the sum limitless.
  const limitlessSyncedChild = cases.filter((c) =>
    c.rows.sections.some(
      (section) =>
        capacitiesOf(section).some((capacity) => capacity.is_synced) &&
        c.rows.categories.some((category) => category.section_id === section.section_id && limitless(category)),
    ),
  ).length;
  const hasOrphanedSplit = (c: (typeof cases)[number]) =>
    c.rows.split_transactions.some((s) => !c.rows.transactions.some((t) => t.transaction_id === s.transaction_id));
  const orphanedSplits = cases.filter(hasOrphanedSplit).length;
  // An orphaned split takes the default account, "Unknown", and today's date.
  const orphansOnDefaultAccount = cases.filter(
    (c) => hasOrphanedSplit(c) && c.rows.accounts.some((a) => a.account_id === "Unknown"),
  ).length;
  const storedDates = cases.filter((c) =>
    [...c.rows.budgets, ...c.rows.sections, ...c.rows.categories].some((row) =>
      capacitiesOf(row).some((capacity) => typeof capacity.active_from === "string" && capacity.active_from.includes("T")),
    ),
  ).length;
  expect(limitlessSyncedChild).toBeGreaterThan(CASES / 20);
  expect(orphanedSplits).toBeGreaterThan(CASES / 10);
  expect(orphansOnDefaultAccount).toBeGreaterThan(CASES / 20);
  expect(storedDates).toBeGreaterThan(CASES / 2);
});
