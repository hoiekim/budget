import { describe, it, expect } from "bun:test";
import { readFileSync } from "fs";
import path from "path";
import { REPO_ROOT } from "../../../scripts/env-scan";
import { BENCHMARK_HISTORY_THROUGH, BENCHMARK_TICKER, BENCHMARK_TICKERS } from "./constants";

/**
 * The server's daily refresh fetches each benchmark's closes from the day after
 * BENCHMARK_HISTORY_THROUGH, so a history file that stops earlier leaves a gap
 * nothing fills, and the server reads its own copy of these constants.
 */
describe("benchmark price histories", () => {
  it.each([...BENCHMARK_TICKERS])("%s's file ends on BENCHMARK_HISTORY_THROUGH", (ticker) => {
    const file = path.join(REPO_ROOT, "src/client/public/static-data", `${ticker.toLowerCase()}_price_history.csv`);
    const rows = readFileSync(file, "utf8").trim().split("\n");
    expect(rows[0]).toBe("date,close,close_adjusted");
    expect(rows[rows.length - 1].split(",")[0]).toBe(BENCHMARK_HISTORY_THROUGH);
  });

  it("names the same benchmarks and end date as the server's constants", () => {
    const rust = readFileSync(path.join(REPO_ROOT, "src/server/src/common/constants.rs"), "utf8");
    const constant = (name: string) => rust.match(new RegExp(`pub const ${name}: [^=]+= ([^;]+);`))?.[1];
    expect(constant("BENCHMARK_TICKER")).toBe(JSON.stringify(BENCHMARK_TICKER));
    expect(constant("BENCHMARK_HISTORY_THROUGH")).toBe(JSON.stringify(BENCHMARK_HISTORY_THROUGH));
    expect(constant("BENCHMARK_TICKERS")).toBe(JSON.stringify(BENCHMARK_TICKERS).replace(/,/g, ", "));
  });
});
