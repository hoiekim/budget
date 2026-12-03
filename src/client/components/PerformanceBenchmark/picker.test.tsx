import { afterEach, describe, expect, it, mock } from "bun:test";
import { cleanup, fireEvent, waitFor } from "@testing-library/react";
import { InvestmentTransactionSubtype, InvestmentTransactionType } from "client/common/lib/plaid-enums";
import { BENCHMARK_TICKERS, BenchmarkTicker } from "client/common/constants";
import {
  Account,
  Calculations,
  Data,
  HoldingSnapshot,
  InvestmentTransaction,
  SecuritySnapshot,
} from "client";
import { buildContext, renderWithContext, resetDom } from "test-render";
import { restoreFetch } from "test-helpers";
import { PerformanceBenchmark } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const ACCOUNT_ID = "acc-1";
const SECURITY_ID = "sec-1";
const START = "2024-07-01";
const END = "2026-01-30";

/** How much each benchmark's price rises over the window, so a row shows which one it used. */
const BENCHMARK_RISE: Record<BenchmarkTicker, number> = { VOO: 1.2, SPY: 1.3, QQQ: 1.5, VTI: 1.25, AGG: 1.05 };

/**
 * Ten shares held from START to END. Every benchmark is priced on both days
 * from the server's snapshots, unless `benchmarkSnapshots` is false, which
 * leaves the committed price histories as the benchmarks' only prices.
 */
const buildWorld = ({ benchmarkSnapshots = true } = {}) => {
  const data = new Data();
  const account = new Account({ account_id: ACCOUNT_ID, item_id: "item-1", name: "Brokerage", type: "investment" } as never);
  data.accounts.set(ACCOUNT_ID, account);
  const buy = new InvestmentTransaction({
    investment_transaction_id: "tx-buy",
    account_id: ACCOUNT_ID,
    security_id: SECURITY_ID,
    date: START,
    type: InvestmentTransactionType.Buy,
    subtype: InvestmentTransactionSubtype.Buy,
    quantity: 10,
    price: 10,
    amount: 100,
    name: "Buy",
  } as never);
  data.investmentTransactions.set(buy.id, buy);
  const prices: [string, string, string, number][] = [
    [SECURITY_ID, "ABCD", START, 10],
    [SECURITY_ID, "ABCD", END, 11],
  ];
  if (benchmarkSnapshots) {
    for (const ticker of BENCHMARK_TICKERS) {
      prices.push([`bench-${ticker}`, ticker, START, 100], [`bench-${ticker}`, ticker, END, 100 * BENCHMARK_RISE[ticker]]);
    }
  }
  for (const [securityId, ticker, date, price] of prices) {
    const id = `ss_${securityId}_${date}`;
    data.securitySnapshots.set(
      id,
      new SecuritySnapshot({
        snapshot: { snapshot_id: id, date },
        security: { security_id: securityId, ticker_symbol: ticker, close_price: price, close_price_as_of: date },
      } as never),
    );
  }
  const calculations = new Calculations();
  for (const [date, price] of [
    [START, 10],
    [END, 11],
  ] as const) {
    const id = `hs_${SECURITY_ID}_${date}`;
    calculations.holdingSnapshots.set(
      id,
      new HoldingSnapshot({
        snapshot: { snapshot_id: id, date },
        holding: {
          account_id: ACCOUNT_ID,
          security_id: SECURITY_ID,
          quantity: 10,
          institution_price: price,
          institution_value: 10 * price,
          cost_basis: 100,
          institution_price_as_of: date,
          iso_currency_code: "USD",
          unofficial_currency_code: null,
        },
      } as never),
    );
  }
  return { account, context: { ...buildContext({ data }), calculations } };
};

const render = (
  props: { benchmark?: BenchmarkTicker; onChangeBenchmark?: (t: BenchmarkTicker) => void },
  world: { benchmarkSnapshots?: boolean } = {},
) => {
  const { account, context } = buildWorld(world);
  const view = renderWithContext(<PerformanceBenchmark accounts={[account]} {...props} />, context);
  fireEvent.click(view.getByRole("button", { name: "All" }));
  return view;
};

/** The benchmark row's total, once its prices have loaded. */
const benchmarkTotal = async (view: ReturnType<typeof render>, ticker: string) => {
  const label = await waitFor(() => view.getByText(`${ticker} benchmark`));
  return await waitFor(() => {
    const total = label.parentElement!.querySelector(".cum")?.textContent;
    if (!total) throw new Error("benchmark row still loading");
    return total;
  });
};

describe("PerformanceBenchmark benchmark picker", () => {
  it("offers every benchmark, marks the account's, and saves a different pick", () => {
    const onChangeBenchmark = mock((_: BenchmarkTicker) => {});
    const view = render({ benchmark: "QQQ", onChangeBenchmark });

    const picker = view.getByRole("group", { name: "Benchmark" });
    const buttons = [...picker.querySelectorAll("button")];
    expect(buttons.map((b) => b.textContent)).toEqual([...BENCHMARK_TICKERS]);
    expect(buttons.filter((b) => b.getAttribute("aria-pressed") === "true").map((b) => b.textContent)).toEqual(["QQQ"]);

    fireEvent.click(view.getByRole("button", { name: "AGG" }));
    expect(onChangeBenchmark).toHaveBeenCalledTimes(1);
    expect(onChangeBenchmark).toHaveBeenCalledWith("AGG");
  });

  it("has no picker when nothing can save a pick", () => {
    const view = render({});
    expect(view.queryByRole("group", { name: "Benchmark" })).toBeNull();
  });

  it("compares against the account's benchmark, by its own prices", async () => {
    // Each benchmark rose by a different amount over the window, so its row's
    // total names the prices it was computed from.
    for (const ticker of BENCHMARK_TICKERS) {
      const view = render({ benchmark: ticker });
      const rise = ((BENCHMARK_RISE[ticker] - 1) * 100).toFixed(2);
      expect(await benchmarkTotal(view, ticker)).toBe(`+${rise}%`);
      cleanup();
    }
  });

  it("falls back to VOO when the account hasn't picked one", async () => {
    const view = render({});
    expect(await benchmarkTotal(view, "VOO")).toBe("+20.00%");
  });
});

describe("PerformanceBenchmark benchmark history", () => {
  afterEach(restoreFetch);

  it("prices the picked benchmark from that fund's own history file", async () => {
    // Each fund's file rises by its own amount, so the row's total names the file it came from.
    const requested: string[] = [];
    globalThis.fetch = mock(async (input: string | URL | Request) => {
      const url = String(input);
      requested.push(url);
      const ticker = BENCHMARK_TICKERS.find((t) => url.endsWith(`/${t.toLowerCase()}_price_history.csv`));
      if (!ticker) return new Response("", { status: 404 });
      const csv = `date,close,close_adjusted\n${START},100,100\n${END},${100 * BENCHMARK_RISE[ticker]},0\n`;
      return new Response(csv, { status: 200 });
    }) as unknown as typeof fetch;

    const view = render({ benchmark: "QQQ" }, { benchmarkSnapshots: false });
    expect(await benchmarkTotal(view, "QQQ")).toBe("+50.00%");
    expect(requested).toContain("/static-data/qqq_price_history.csv");
    expect(requested).not.toContain("/static-data/voo_price_history.csv");
  });
});
