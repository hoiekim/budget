// The server's Rust copy of the account, holding and investment-performance
// calculations against the app's own (scripts/portfolio-conformance.ts): the
// same random cases through both, which must give the same figures to the
// last bit.
//
// The Rust side is an example binary (src/server/examples/portfolio_calc.rs),
// built before this runs: `cargo build --example portfolio_calc`
// (PORTFOLIO_CALC_BIN, default target/debug/examples/portfolio_calc). Both
// sides read dates in the time zone of this process (TZ), which the binary
// inherits. CI runs it in UTC and in America/Los_Angeles.

import { afterAll, expect, setSystemTime, test } from "bun:test";
import path from "node:path";
import { firstDifference } from "./conformance-difference";
import { makeCase, run, type Case } from "./portfolio-conformance";

const ROOT = path.resolve(import.meta.dir, "..");
const BINARY = process.env.PORTFOLIO_CALC_BIN
  ? path.resolve(process.env.PORTFOLIO_CALC_BIN)
  : path.join(ROOT, "target", "debug", "examples", "portfolio_calc");

/** Enough cases to reach the rare branches (a plan statement's derived positions, a cash-shaped holding, a deleted snapshot) many times over. */
const CASES = 300;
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

afterAll(() => {
  setSystemTime();
});

test(`the Rust portfolio calculations match the app's on ${CASES} random cases (TZ=${process.env.TZ ?? "local"})`, async () => {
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
}, 120_000);

test("the cases reach the branches they are made for", () => {
  const cases = Array.from({ length: CASES }, (_, i) => makeCase(FIRST_SEED + i));
  const results = cases.map((c) => {
    setSystemTime(new Date(c.now));
    return run(c);
  });
  setSystemTime();
  const count = (predicate: (c: Case, i: number) => boolean) => cases.filter(predicate).length;
  const derived = count((_, i) => results[i].holdingSnapshots.some(([id]) => String(id).startsWith("derived-holding-")));
  const deleted = count((c) => c.rows.snapshots.some((s) => (s.snapshot as Record<string, unknown>).is_deleted === true));
  const cash = count((_, i) => results[i].holdings.some(([, months]) => (months as unknown[][]).some((m) => m[8] === true)));
  const inferred = count((_, i) => results[i].holdings.some(([, months]) => (months as unknown[][]).some((m) => m[7] === true)));
  const performances = results.flatMap((r) => r.performance).filter((p) => p !== null) as unknown[][];
  const withBenchmark = performances.filter((p) => p[9] !== null).length;
  const solved = performances.filter((p) => (p[6] as unknown[])[0] === true).length;
  const divergent = performances.filter((p) => ((p[16] as unknown[])[0] as number) > 0 || ((p[17] as unknown[])[0] as number) > 0).length;
  expect(derived).toBeGreaterThan(CASES / 10);
  expect(deleted).toBeGreaterThan(CASES / 4);
  expect(cash).toBeGreaterThan(CASES / 10);
  expect(inferred).toBeGreaterThan(CASES / 20);
  expect(performances.length).toBeGreaterThan(CASES);
  expect(withBenchmark).toBeGreaterThan(CASES / 2);
  expect(solved).toBeGreaterThan(CASES / 2);
  expect(divergent).toBeGreaterThan(CASES / 4);
});
