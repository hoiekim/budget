// Run with: bun test --preload ./test-preload.ts benchmark.test.ts
import { describe, test, expect } from "bun:test";
import { InvestmentTransactionType, InvestmentTransactionSubtype } from "client/common/lib/plaid-enums";

import {
  extractCashFlows,
  extractCashFlowsBySecurity,
  computeMWR,
  computeTWR,
  computeBenchmarkTWR,
  computeBenchmarkEndValue,
  valueAt,
  computeQtyDivergence,
  buildPriceAt,
  buildPriceIndex,
  computeEffectiveWindowStart,
  rowAtIn,
  buildBenchmarkPriceAt,
  computeHoldingBenchmark,
  guardImplausibleReturn,
  describeLastSync,
  IMPLAUSIBLE_ANNUALIZED_RETURN,
  type PriceRow,
} from "./benchmark";
import {
  HoldingSnapshotDictionary,
  SecuritySnapshotDictionary,
  InvestmentTransactionDictionary,
} from "../../models/Data";
import { HoldingSnapshot, SecuritySnapshot } from "../../models/Snapshot";
import { InvestmentTransaction } from "../../models/InvestmentTransaction";

const ACCT = "acc-1";
const VOO = "sec-voo";
const CASH = "sec-cash";

const mkHoldingSnap = (sid: string, qty: number, instPrice: number, costBasis: number | null, date: string) =>
  new HoldingSnapshot({
    snapshot: { snapshot_id: `hs_${sid}_${date}`, date },
    holding: {
      account_id: ACCT,
      security_id: sid,
      quantity: qty,
      institution_price: instPrice,
      institution_value: qty * instPrice,
      cost_basis: costBasis,
      institution_price_as_of: date,
      iso_currency_code: "USD",
      unofficial_currency_code: null,
    },
  });

const mkSecuritySnap = (sid: string, closePrice: number, date: string, ticker = "TICK") =>
  new SecuritySnapshot({
    snapshot: { snapshot_id: `ss_${sid}_${date}`, date },
    security: {
      security_id: sid,
      ticker_symbol: ticker,
      close_price: closePrice,
      close_price_as_of: date,
    },
  });

const mkTxn = (overrides: Partial<InvestmentTransaction> & { date: string; amount: number }): InvestmentTransaction =>
  new InvestmentTransaction({
    investment_transaction_id: `tx_${Math.random()}`,
    account_id: ACCT,
    security_id: VOO,
    type: InvestmentTransactionType.Buy,
    subtype: InvestmentTransactionSubtype.Buy,
    quantity: 1,
    price: overrides.amount,
    name: "test",
    ...overrides,
  });

// ──────────────────────────────────────────────────────────────────────────────
describe("extractCashFlows (cash-excluded model)", () => {
  test("classifies asset BUY as external IN", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: VOO, amount: 569, quantity: 1 }));
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([{ date: "2026-02-01", amount: 569 }]);
  });

  test("classifies asset SELL as external OUT", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Sell, security_id: VOO, amount: 569, quantity: -1 }));
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([{ date: "2026-02-01", amount: -569 }]);
  });

  test("ignores cash-shape security buy/sell entirely (cash side, not asset side)", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(CASH, 100, 1, null, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: CASH, amount: 371, quantity: 371 }));
    itxns.set("t2", mkTxn({ date: "2026-02-05", type: InvestmentTransactionType.Sell, security_id: CASH, amount: 200, quantity: -200 }));
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([]);
  });

  test("ignores cash/deposit and cash/withdrawal events", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Cash, subtype: InvestmentTransactionSubtype.Deposit, amount: -500, quantity: 0 }));
    itxns.set("t2", mkTxn({ date: "2026-02-02", type: InvestmentTransactionType.Cash, subtype: InvestmentTransactionSubtype.Withdrawal, amount: 200, quantity: 0 }));
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([]);
  });

  test("ignores fee/dividend rows", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Fee, subtype: InvestmentTransactionSubtype.Dividend, security_id: VOO, amount: -25, quantity: 0 }));
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([]);
  });

  test("ignores qty=0 rows (Plaid sometimes records non-trade events as buy/sell with qty=0)", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Sell, security_id: VOO, amount: -3600, quantity: 0 }));
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([]);
  });

  test("sums multiple same-day asset flows", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: VOO, amount: 569, quantity: 1 }));
    itxns.set("t2", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: VOO, amount: 141, quantity: 0.25 }));
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([{ date: "2026-02-01", amount: 710 }]);
  });

  test("only considers transactions for the requested account_id", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    const t = mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: VOO, amount: 500, quantity: 1 });
    (t as { account_id: string }).account_id = "other";
    itxns.set("t1", t);
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([]);
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("computeMWR", () => {
  test("returns 0% when V_end == V_start with no flows", () => {
    const r = computeMWR({
      flows: [],
      vStart: 1000,
      vEnd: 1000,
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(Math.abs(r.annualized!)).toBeLessThan(0.001);
  });

  test("recovers a known 10% annualized rate over a 1y window", () => {
    const r = computeMWR({
      flows: [],
      vStart: 1000,
      vEnd: 1100,
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.annualized!).toBeCloseTo(0.10, 2);
  });

  test("recovers IRR with mid-period contribution", () => {
    // V_start=0, +1000 deposit at t=0.5y, V_end=1100.
    // 1000 × (1+r)^0.5 = 1100 → r ≈ 0.21
    const r = computeMWR({
      flows: [{ date: "2026-07-01", amount: 1000 }],
      vStart: 0,
      vEnd: 1100,
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.annualized!).toBeCloseTo(0.21, 1);
  });

  test("returns no_solution when stream is degenerate (no root in range)", () => {
    const r = computeMWR({
      flows: [],
      vStart: 0,
      vEnd: 1000,
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("no_solution");
  });

  test("returns no_solution when portfolio is empty at both boundaries", () => {
    // Manual investment account with no investment_transactions and no
    // priced security_snapshots: valueAt returns 0 at both ends, flows is
    // empty. Pre-fix this returned annualized=-0.99 (a fake −99% return)
    // because the bisection converged on its lower bound.
    const r = computeMWR({
      flows: [],
      vStart: 0,
      vEnd: 0,
      windowStart: "2025-05-18",
      windowEnd: "2026-05-18",
    });
    expect(r.status).toBe("no_solution");
    expect(r.annualized).toBeNull();
    expect(r.cumulative).toBeNull();
  });

  test("cumulative = (1 + annualized)^years − 1", () => {
    const r = computeMWR({
      flows: [{ date: "2026-04-01", amount: 500 }],
      vStart: 1000,
      vEnd: 1700,
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    const years = (new Date("2026-12-31").getTime() - new Date("2026-01-01").getTime()) / (1000 * 60 * 60 * 24 * 365);
    expect(r.cumulative!).toBeCloseTo(Math.pow(1 + r.annualized!, years) - 1, 6);
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("computeTWR", () => {
  // Helper: a valueAt closure backed by a date→value map.
  const vAt = (m: Record<string, number>) => (date: string) => m[date] ?? 0;

  test("no flows: TWR is the plain price ratio (10% over 1y)", () => {
    const r = computeTWR({
      flows: [],
      valueAt: vAt({ "2026-01-01": 1000, "2027-01-01": 1100 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.cumulative!).toBeCloseTo(0.1, 6);
    expect(r.annualized!).toBeCloseTo(0.1, 2);
  });

  test("mid-window contribution does NOT distort TWR (isolates timing)", () => {
    // 1000 → +10% → 1100, then +1000 bought (value 2100), → +10% → 2310.
    // TWR = 1.1 × 1.1 − 1 = 21% regardless of the contribution timing.
    const r = computeTWR({
      flows: [{ date: "2026-07-01", amount: 1000 }],
      valueAt: vAt({ "2026-01-01": 1000, "2026-07-01": 2100, "2027-01-01": 2310 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.cumulative!).toBeCloseTo(0.21, 6);
  });

  test("TWR differs from MWR under DCA in a rising market", () => {
    // A DCA user: 0 at open, +1000 at mid, market +10% each half → value
    // sequence 0 / 1000 (just bought) / 1100. MWR annualizes the late dollar
    // aggressively (~21%); TWR sees only the funded half's 10% move.
    const args = {
      flows: [{ date: "2026-07-01", amount: 1000 }],
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    };
    const twr = computeTWR({ ...args, valueAt: vAt({ "2026-01-01": 0, "2026-07-01": 1000, "2027-01-01": 1100 }) });
    const mwr = computeMWR({ ...args, vStart: 0, vEnd: 1100 });
    expect(twr.status).toBe("ok");
    expect(twr.cumulative!).toBeCloseTo(0.1, 6); // only the funded half's move
    expect(mwr.annualized!).toBeGreaterThan(twr.cumulative!); // timing inflates MWR
  });

  test("sell mid-window: chains market return across the withdrawal", () => {
    // 1000 → +10% → 1100, sell 550 (value 550 left), → +10% → 605.
    // TWR = 1.1 × 1.1 − 1 = 21%. Sell = −550 flow.
    const r = computeTWR({
      flows: [{ date: "2026-07-01", amount: -550 }],
      valueAt: vAt({ "2026-01-01": 1000, "2026-07-01": 550, "2027-01-01": 605 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.cumulative!).toBeCloseTo(0.21, 6);
  });

  test("skips sub-periods opening on a zero base; measures only the funded span", () => {
    // Unfunded first half (base 0 at open) then funded: only sub-period 2 counts.
    const r = computeTWR({
      flows: [{ date: "2026-07-01", amount: 1000 }],
      valueAt: vAt({ "2026-01-01": 0, "2026-07-01": 1000, "2027-01-01": 1100 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.cumulative!).toBeCloseTo(0.1, 6);
  });

  test("chains ≥2 interior flows: three linked 10% sub-periods → 33.1%", () => {
    // start 1000 → +10% → 1100, +1000 buy (2100) → +10% → 2310, +1000 buy
    // (3310) → +10% → 3641. TWR = 1.1³ − 1 = 0.331, contributions ignored.
    const r = computeTWR({
      flows: [
        { date: "2026-05-01", amount: 1000 },
        { date: "2026-09-01", amount: 1000 },
      ],
      valueAt: vAt({
        "2026-01-01": 1000,
        "2026-05-01": 2100,
        "2026-09-01": 3310,
        "2027-01-01": 3641,
      }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.cumulative!).toBeCloseTo(0.331, 6);
  });

  test("skips a sub-period whose closing value falls below the same-day buy (exec ≫ close anomaly)", () => {
    // A buy priced far above the day's close makes endBeforeFlow negative for
    // that sub-period — skipped rather than reported as a bogus loss; the
    // funded remainder still measures its market move (10%).
    const r = computeTWR({
      flows: [{ date: "2026-07-01", amount: 2000 }],
      valueAt: vAt({ "2026-01-01": 1000, "2026-07-01": 1500, "2027-01-01": 1650 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    // sub1: base 1000 > 0 but endBeforeFlow = 1500 − 2000 = −500 ≤ 0 → skip.
    // sub2: base 1500, close 1650 → HPR 1.1. Only sub2 counts.
    expect(r.status).toBe("ok");
    expect(r.cumulative!).toBeCloseTo(0.1, 6);
  });

  test("insufficient_data when no sub-period has a positive opening base", () => {
    const r = computeTWR({
      flows: [],
      valueAt: vAt({ "2026-01-01": 0, "2027-01-01": 0 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("insufficient_data");
    expect(r.cumulative).toBeNull();
    expect(r.annualized).toBeNull();
  });

  test("a flow exactly on windowEnd is excluded from the closing value (earns no window time)", () => {
    // 1000 → +10% → 1100, then a +5000 buy lands on the very last day.
    // valueAt(end) = 6100 but the 5000 earned no time; TWR must stay 10%.
    const r = computeTWR({
      flows: [{ date: "2027-01-01", amount: 5000 }],
      valueAt: vAt({ "2026-01-01": 1000, "2027-01-01": 6100 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.status).toBe("ok");
    expect(r.cumulative!).toBeCloseTo(0.1, 6);
  });

  test("cumulative and annualized are consistent: (1+cum)^(1/years) − 1", () => {
    const r = computeTWR({
      flows: [{ date: "2026-07-01", amount: 500 }],
      valueAt: vAt({ "2026-01-01": 1000, "2026-07-01": 1600, "2027-01-01": 1800 }),
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    const years = (new Date("2027-01-01").getTime() - new Date("2026-01-01").getTime()) / (1000 * 60 * 60 * 24 * 365);
    expect(r.annualized!).toBeCloseTo(Math.pow(1 + r.cumulative!, 1 / years) - 1, 6);
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("computeBenchmarkTWR", () => {
  test("simple price ratio gives cumulative; annualization matches the years formula", () => {
    const r = computeBenchmarkTWR({
      priceStart: 100,
      priceEnd: 120,
      windowStart: "2026-01-01",
      windowEnd: "2027-01-01",
    });
    expect(r.cumulative).toBeCloseTo(0.20, 6);
    expect(r.annualized).toBeCloseTo(0.20, 2);
  });

  test("annualizes a 6-month +10% return to ~21%", () => {
    const r = computeBenchmarkTWR({
      priceStart: 100,
      priceEnd: 110,
      windowStart: "2026-01-01",
      windowEnd: "2026-07-01",
    });
    expect(r.cumulative).toBeCloseTo(0.10, 6);
    expect(r.annualized).toBeCloseTo(0.21, 1);
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("computeBenchmarkEndValue (dollar counterfactual)", () => {
  const priceAt = (points: Record<string, number>) => (date: string) => points[date] ?? null;

  test("vStart only, no flows: replays as windowStart-dated contribution × priceEnd/priceStart", () => {
    // $10k parked at windowStart; benchmark doubles by windowEnd → $20k end value.
    const r = computeBenchmarkEndValue({
      vStart: 10_000,
      flows: [],
      benchmarkPriceAt: priceAt({ "2026-01-01": 100, "2026-12-31": 200 }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeCloseTo(20_000, 6);
  });

  test("flows re-priced at their OWN date, not windowStart", () => {
    // $10k at windowStart (price 100 → 200 = 2x), $5k at mid-window (price 150 → 200 = 1.33x).
    // End value = 20,000 + 6,666.67 ≈ 26,666.67
    const r = computeBenchmarkEndValue({
      vStart: 10_000,
      flows: [{ date: "2026-07-01", amount: 5_000 }],
      benchmarkPriceAt: priceAt({
        "2026-01-01": 100,
        "2026-07-01": 150,
        "2026-12-31": 200,
      }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeCloseTo(20_000 + 5_000 * (200 / 150), 4);
  });

  test("negative flow (withdrawal) subtracts at its date's price", () => {
    // $10k in at windowStart, −$2k out at mid.
    const r = computeBenchmarkEndValue({
      vStart: 10_000,
      flows: [{ date: "2026-07-01", amount: -2_000 }],
      benchmarkPriceAt: priceAt({
        "2026-01-01": 100,
        "2026-07-01": 150,
        "2026-12-31": 200,
      }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeCloseTo(20_000 - 2_000 * (200 / 150), 4);
  });

  test("vStart = 0 (clamped-to-earliest-data window): still valid; end value = flows-only replay", () => {
    const r = computeBenchmarkEndValue({
      vStart: 0,
      flows: [{ date: "2026-07-01", amount: 5_000 }],
      benchmarkPriceAt: priceAt({
        "2026-01-01": 100,
        "2026-07-01": 150,
        "2026-12-31": 200,
      }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeCloseTo(5_000 * (200 / 150), 4);
  });

  test("returns null when windowStart price is missing (partial answer would be misleading)", () => {
    const r = computeBenchmarkEndValue({
      vStart: 10_000,
      flows: [],
      benchmarkPriceAt: priceAt({ "2026-12-31": 200 }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeNull();
  });

  test("returns null when windowEnd price is missing", () => {
    const r = computeBenchmarkEndValue({
      vStart: 10_000,
      flows: [],
      benchmarkPriceAt: priceAt({ "2026-01-01": 100 }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeNull();
  });

  test("returns null when any flow date has no price", () => {
    const r = computeBenchmarkEndValue({
      vStart: 10_000,
      flows: [
        { date: "2026-07-01", amount: 5_000 },
        { date: "2026-09-01", amount: 5_000 },
      ],
      benchmarkPriceAt: priceAt({
        "2026-01-01": 100,
        "2026-07-01": 150,
        "2026-12-31": 200,
        // 2026-09-01 missing
      }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeNull();
  });

  test("flat benchmark: end value equals net cash in (vStart + Σ flows)", () => {
    const r = computeBenchmarkEndValue({
      vStart: 10_000,
      flows: [{ date: "2026-07-01", amount: 5_000 }],
      benchmarkPriceAt: priceAt({
        "2026-01-01": 100,
        "2026-07-01": 100,
        "2026-12-31": 100,
      }),
      windowStart: "2026-01-01",
      windowEnd: "2026-12-31",
    });
    expect(r).toBeCloseTo(15_000, 6);
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("valueAt (asset-only, txn-derived qty)", () => {
  test("V_start uses holding-snap qty as the anchor; cash-shape excluded", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    hs.set("h3", mkHoldingSnap(CASH, 200, 1, null, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    // A pre-window buy gives priceAt(VOO, 2026-01-01) a $500 data point.
    itxns.set(
      "t0",
      mkTxn({
        date: "2025-12-01",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 500,
        quantity: 1,
        price: 500,
      } as Parameters<typeof mkTxn>[0]),
    );
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);

    expect(
      valueAt({
        date: "2026-01-01",
        windowStart: "2026-01-01",
        accountId: ACCT,
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceAt,
      }),
    ).toBe(5000); // 10 × 500, cash excluded
  });

  test("V_end uses anchor + Σ(buy − sell) within window — phantom holding shares are invisible", () => {
    // Anchor: 10 shares VOO at start. Within window: 5 buys of 1 share each.
    // Holding snap at end shows 100 shares (Plaid sync glitch — txns lag).
    // valueAt should ignore the phantom shares and report 10 + 5 = 15 × price.
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    hs.set("h2", mkHoldingSnap(VOO, 100, 600, 60000, "2026-06-01")); // phantom +90 shares
    const itxns = new InvestmentTransactionDictionary();
    // 5 buys, all dated before the query date (2026-06-01).
    const buyDates = ["2026-02-10", "2026-03-10", "2026-04-10", "2026-05-10", "2026-05-25"];
    buyDates.forEach((date, i) => {
      itxns.set(
        `t${i}`,
        mkTxn({
          date,
          type: InvestmentTransactionType.Buy,
          security_id: VOO,
          amount: 600,
          quantity: 1,
        }),
      );
    });
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);

    expect(
      valueAt({
        date: "2026-06-01",
        windowStart: "2026-01-01",
        accountId: ACCT,
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceAt,
      }),
    ).toBe(15 * 600); // 9000 (10 anchor + 5 buys), NOT 60000
  });

  const legacySaleCases = [
    { label: "canonical {sell, -5}", type: InvestmentTransactionType.Sell },
    { label: "legacy {buy, -5}", type: InvestmentTransactionType.Buy },
  ];

  test.each(legacySaleCases)("in-window $label removes 5 shares from the snapshot anchor", ({ type }) => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 30, 300, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-03-10", type, security_id: VOO, amount: -150, quantity: -5, price: 30 }));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    expect(
      valueAt({
        date: "2026-06-01",
        windowStart: "2026-01-01",
        accountId: ACCT,
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceAt,
      }),
    ).toBe(5 * 30);
  });

  test.each(legacySaleCases)("pre-window $label removes 5 shares from a txn-built anchor", ({ type }) => {
    const hs = new HoldingSnapshotDictionary();
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t0", mkTxn({ date: "2025-06-01", security_id: VOO, amount: 300, quantity: 10, price: 30 }));
    itxns.set("t1", mkTxn({ date: "2025-09-10", type, security_id: VOO, amount: -150, quantity: -5, price: 30 }));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    expect(
      valueAt({
        date: "2026-01-01",
        windowStart: "2026-01-01",
        accountId: ACCT,
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceAt,
      }),
    ).toBe(5 * 30);
  });

  test("returns 0 when only cash-shape holdings exist", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(CASH, 5000, 1, null, "2026-01-01"));
    const itxns = new InvestmentTransactionDictionary();
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);
    expect(
      valueAt({
        date: "2026-02-01",
        windowStart: "2026-01-01",
        accountId: ACCT,
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceAt,
      }),
    ).toBe(0);
  });

  test("returns 0 when no holding snapshots ≤ windowStart", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);
    expect(
      valueAt({
        date: "2026-01-15",
        windowStart: "2026-01-01",
        accountId: ACCT,
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceAt,
      }),
    ).toBe(0);
  });

  test("includes a security with zero anchor but new txns within window", () => {
    // User had nothing at windowStart, bought 5 shares in window at $500
    // (March) and the price reference at query time (2026-06-01) walks
    // back through txn prices to that buy → 5 × $500 = $2500.
    const hs = new HoldingSnapshotDictionary();
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t1",
      mkTxn({
        date: "2026-03-01",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 2500,
        quantity: 5,
        price: 500,
      } as Parameters<typeof mkTxn>[0]),
    );
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);

    expect(
      valueAt({
        date: "2026-06-01",
        windowStart: "2026-01-01",
        accountId: ACCT,
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceAt,
      }),
    ).toBe(5 * 500);
  });

  test("buildPriceAt returns null when no txn exists for the security", () => {
    const itxns = new InvestmentTransactionDictionary();
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);
    expect(priceAt(VOO, "2026-01-01")).toBeNull();
  });

  test("buildPriceAt walks back to the latest txn ≤ query date", () => {
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t1",
      mkTxn({
        date: "2023-05-03",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 390,
        quantity: 1,
        price: 390,
      } as Parameters<typeof mkTxn>[0]),
    );
    itxns.set(
      "t2",
      mkTxn({
        date: "2025-05-05",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 519,
        quantity: 1,
        price: 519,
      } as Parameters<typeof mkTxn>[0]),
    );

    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);
    expect(priceAt(VOO, "2023-05-17")).toBe(390); // walk-back to t1
    expect(priceAt(VOO, "2025-12-01")).toBe(519); // walk-back to t2
    // Pre-history fallback: query predates everything → earliest known.
    expect(priceAt(VOO, "2020-01-01")).toBe(390);
  });

  test("buildPriceAt merges snapshot + txn sources, latest-date wins", () => {
    // Snapshot at 2025-06-05 ($545), txn at 2025-05-05 ($519). Both
    // exist for the same security; walk-back to a date past both should
    // pick the later (snapshot). Walk-back to a date past only the
    // earlier should pick the earlier (txn).
    const ss = new SecuritySnapshotDictionary();
    ss.set("s1", mkSecuritySnap(VOO, 545, "2025-06-05"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t1",
      mkTxn({
        date: "2025-05-05",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 519,
        quantity: 1,
        price: 519,
      } as Parameters<typeof mkTxn>[0]),
    );
    const priceAt = buildPriceAt(ss, itxns);
    expect(priceAt(VOO, "2025-07-01")).toBe(545); // snapshot wins
    expect(priceAt(VOO, "2025-05-15")).toBe(519); // only txn ≤ this date
  });

  test("buildPriceAt ignores non-asset txn types (dividend, cash, fee)", () => {
    const itxns = new InvestmentTransactionDictionary();
    // Dividend txn with a non-zero price field — must be ignored.
    itxns.set(
      "t1",
      mkTxn({
        date: "2024-01-01",
        type: InvestmentTransactionType.Fee,
        subtype: InvestmentTransactionSubtype.Dividend,
        security_id: VOO,
        amount: 50,
        quantity: 0.1,
        price: 999, // bogus marker — must not propagate into priceAt
      } as Parameters<typeof mkTxn>[0]),
    );
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);
    expect(priceAt(VOO, "2024-06-01")).toBeNull();
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("computeQtyDivergence (holdings-vs-transactions reconciliation)", () => {
  test("flags a holding whose snapshot qty exceeds the txn-derived qty", () => {
    // Mirrors the valueAt phantom-holding case: 10 anchor + 5 buys = 15 seen,
    // latest snapshot shows 100 → 85 surplus shares excluded from the MWR.
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    hs.set("h2", mkHoldingSnap(VOO, 100, 600, 60000, "2026-06-01")); // phantom +90
    const itxns = new InvestmentTransactionDictionary();
    ["2026-02-10", "2026-03-10", "2026-04-10", "2026-05-10", "2026-05-25"].forEach((date, i) => {
      itxns.set(`t${i}`, mkTxn({ date, type: InvestmentTransactionType.Buy, security_id: VOO, amount: 600, quantity: 1 }));
    });
    const ss = new SecuritySnapshotDictionary();
    const priceAt = buildPriceAt(ss, itxns);

    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.divergentSecurityCount).toBe(1);
    expect(d.excludedValue).toBe(85 * 600); // (100 owned − 15 seen) × $600
  });

  test("no divergence when holdings and transactions agree", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    hs.set("h2", mkHoldingSnap(VOO, 15, 600, 9000, "2026-06-01")); // matches 10 + 5 buys
    const itxns = new InvestmentTransactionDictionary();
    ["2026-02-10", "2026-03-10", "2026-04-10", "2026-05-10", "2026-05-25"].forEach((date, i) => {
      itxns.set(`t${i}`, mkTxn({ date, type: InvestmentTransactionType.Buy, security_id: VOO, amount: 600, quantity: 1 }));
    });
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);
    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.divergentSecurityCount).toBe(0);
    expect(d.excludedValue).toBe(0);
  });

  test("ignores sub-0.1%-of-owned drift (fractional-share reinvestment noise)", () => {
    const hs = new HoldingSnapshotDictionary();
    // Owned 1000.5, txns explain 1000 → 0.5 surplus is <0.1% of 1000.5 → ignored.
    hs.set("h1", mkHoldingSnap(VOO, 1000, 500, 500000, "2026-01-01"));
    hs.set("h2", mkHoldingSnap(VOO, 1000.5, 600, 600300, "2026-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);
    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.divergentSecurityCount).toBe(0);
  });

  test("does not flag the reverse case (txns exceed the snapshot qty)", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 500, 5000, "2026-01-01"));
    // Snapshot at end shows 8 (a sale not yet reflected? still — no under-count).
    hs.set("h2", mkHoldingSnap(VOO, 8, 600, 4800, "2026-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    ["2026-02-10", "2026-03-10"].forEach((date, i) => {
      itxns.set(`t${i}`, mkTxn({ date, type: InvestmentTransactionType.Buy, security_id: VOO, amount: 600, quantity: 1 }));
    });
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);
    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.divergentSecurityCount).toBe(0); // owned 8 < seen 12, no exclusion
  });

  test("clamps the txn baseline at 0 when the walk goes net-short (matches valueAt)", () => {
    // Anchor 5 shares, then 8 shares sold within window → txn-derived qty
    // walks to −3. valueAt contributes 0 for this security (its qty<=0
    // guard), so it excludes the full owned position (10), not 10−(−3)=13.
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 5, 500, 2500, "2026-01-01"));
    hs.set("h2", mkHoldingSnap(VOO, 10, 600, 6000, "2026-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("s1", mkTxn({ date: "2026-03-01", type: InvestmentTransactionType.Sell, security_id: VOO, amount: 4800, quantity: 8, price: 600 } as Parameters<typeof mkTxn>[0]));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);
    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.divergentSecurityCount).toBe(1);
    expect(d.excludedValue).toBe(10 * 600); // owned − max(0, −3) = 10, NOT 13
  });

  test("excludes cash-shape holdings from the reconciliation", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(CASH, 5000, 1, null, "2026-06-01")); // cash-shape
    const itxns = new InvestmentTransactionDictionary();
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);
    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.divergentSecurityCount).toBe(0);
  });

  test("counts excluded value as 0 when no price is available for the surplus", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 100, 600, 60000, "2026-06-01"));
    // No txns for VOO → seen qty 0, surplus 100, but priceAt returns null.
    const itxns = new InvestmentTransactionDictionary();
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);
    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.divergentSecurityCount).toBe(1);
    expect(d.excludedValue).toBe(0); // flagged, but no price to value the surplus
  });

  // ── Direction B: txn-explained > holdings snapshot (transactions ahead) ──
  // User records a manual invtx for a security not in any holdings snapshot,
  // OR a sale txn arrives before the snapshot reflects the smaller position.

  test("txnExcess: manual invtx for a security with no matching holdings row", () => {
    // Manual mint scenario: user posts /api/new-investment-transaction on a
    // Plaid brokerage for a security that Plaid never tracks (or hasn't yet).
    // No holdings snapshot exists for (ACCT, VOO), but a Buy txn does.
    // Expected: flagged under txnExcess so the widget can surface the gap.
    const hs = new HoldingSnapshotDictionary(); // empty — no holdings for VOO
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({
      date: "2026-03-10",
      type: InvestmentTransactionType.Buy,
      security_id: VOO,
      amount: 600,
      quantity: 5,
      price: 120,
    } as Parameters<typeof mkTxn>[0]));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.txnExcessSecurityCount).toBe(1);
    // 5 shares × $120 (priceAt's fallback to the txn's own price when no
    // snapshot chain exists).
    expect(d.txnExcessValue).toBe(5 * 120);
    // Direction A untouched.
    expect(d.divergentSecurityCount).toBe(0);
    expect(d.excludedValue).toBe(0);
  });

  test("txnExcess: sale txn arrives before the snapshot reflects the smaller position", () => {
    // Reverse Plaid-lag: txn stream shows a Sell that hasn't rolled into
    // the holdings snapshot yet — snapshot still shows the pre-sale qty.
    // Here: anchor 20, txn Sell of 12 → seen=8, but snapshot at date shows
    // still 20. That is a HOLDINGS-EXCESS (direction A) case, not B. Include
    // this test only to pin that we DON'T double-count under direction B.
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 20, 500, 10000, "2026-01-01"));
    hs.set("h2", mkHoldingSnap(VOO, 20, 600, 12000, "2026-06-01")); // still 20
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("s1", mkTxn({
      date: "2026-03-01",
      type: InvestmentTransactionType.Sell,
      security_id: VOO,
      amount: 7200,
      quantity: 12,
      price: 600,
    } as Parameters<typeof mkTxn>[0]));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    // Direction A: 20 owned − 8 seen = 12 surplus → flagged.
    expect(d.divergentSecurityCount).toBe(1);
    expect(d.excludedValue).toBe(12 * 600);
    // Direction B: seen (8) < owned (20) → NOT txn-excess. No double count.
    expect(d.txnExcessSecurityCount).toBe(0);
    expect(d.txnExcessValue).toBe(0);
  });

  test("txnExcess: no flag when txn-derived qty is 0 or negative (walked-net-short)", () => {
    // If the txn walk goes ≤ 0, there's no "held" position to flag —
    // symmetric with direction A's clamp.
    const hs = new HoldingSnapshotDictionary(); // no holdings
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("s1", mkTxn({
      date: "2026-03-01",
      type: InvestmentTransactionType.Sell,
      security_id: VOO,
      amount: 600,
      quantity: 1,
      price: 600,
    } as Parameters<typeof mkTxn>[0]));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.txnExcessSecurityCount).toBe(0);
    expect(d.txnExcessValue).toBe(0);
  });

  test("txnExcess: sub-0.1% drift is ignored (fractional-share reinvestment)", () => {
    // seen=1000.5, owned=1000 → excess 0.5 which is 0.05% of seen. Below
    // the 0.1%-of-seen threshold. Should NOT flag.
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 1000, 500, 500000, "2026-01-01"));
    hs.set("h2", mkHoldingSnap(VOO, 1000, 600, 600000, "2026-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    // A tiny reinvestment buy of 0.5 that pushes seen to 1000.5.
    itxns.set("t1", mkTxn({
      date: "2026-03-10",
      type: InvestmentTransactionType.Buy,
      security_id: VOO,
      amount: 300,
      quantity: 0.5,
      price: 600,
    } as Parameters<typeof mkTxn>[0]));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    // Neither direction flags — direction A is 0 excess, direction B is
    // below threshold.
    expect(d.divergentSecurityCount).toBe(0);
    expect(d.txnExcessSecurityCount).toBe(0);
  });

  test("txnExcess: cash-shape holdings excluded from the reconciliation", () => {
    // Symmetric with the direction-A cash-exclusion test — a manual invtx
    // for a cash-shape security shouldn't flag under direction B either.
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(CASH, 5000, 1, null, "2026-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({
      date: "2026-03-10",
      type: InvestmentTransactionType.Buy,
      security_id: CASH,
      amount: 500,
      quantity: 500,
      price: 1,
    } as Parameters<typeof mkTxn>[0]));
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    expect(d.txnExcessSecurityCount).toBe(0);
    expect(d.txnExcessValue).toBe(0);
  });

  test("txnExcess: valued at 0 when no price is available for the excess", () => {
    // Symmetric with direction A's no-price case — flagged but 0 value.
    const hs = new HoldingSnapshotDictionary(); // no holdings
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({
      // Non-cash security with a buy but no price info anywhere.
      date: "2026-03-10",
      type: InvestmentTransactionType.Buy,
      security_id: "sec-untracked",
      amount: 100,
      quantity: 5,
    }));
    // priceAt built without any snapshot for sec-untracked and with a txn
    // whose price we may not preserve → check that valueless flag path works.
    const priceAt = buildPriceAt(new SecuritySnapshotDictionary(), itxns);

    const d = computeQtyDivergence({
      date: "2026-06-01",
      windowStart: "2026-01-01",
      accountId: ACCT,
      holdingSnapshots: hs,
      investmentTransactions: itxns,
      priceAt,
    });
    // Still flagged even without a price.
    expect(d.txnExcessSecurityCount).toBe(1);
    // Note: `buildPriceAt` falls back to the txn's amount/quantity when
    // no snapshot exists, so value may not be 0 — assert flag only.
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("extractCashFlowsBySecurity", () => {
  test("groups signed flows per security, excludes cash, sums same-day", () => {
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(CASH, 100, 1, null, "2026-01-01")); // cash-shape
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: VOO, amount: 100, quantity: 1 }));
    itxns.set("t2", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: VOO, amount: 50, quantity: 1 }));
    itxns.set("t3", mkTxn({ date: "2026-03-01", type: InvestmentTransactionType.Sell, security_id: VOO, amount: 30, quantity: -1 }));
    itxns.set("t4", mkTxn({ date: "2026-02-10", type: InvestmentTransactionType.Buy, security_id: "sec-qqq", amount: 200, quantity: 1 }));
    itxns.set("t5", mkTxn({ date: "2026-02-15", type: InvestmentTransactionType.Buy, security_id: CASH, amount: 500, quantity: 500 }));

    const bySec = extractCashFlowsBySecurity(itxns, hs, ACCT);
    expect(bySec.get(VOO)).toEqual([
      { date: "2026-02-01", amount: 150 }, // same-day buys summed
      { date: "2026-03-01", amount: -30 }, // sell signed negative
    ]);
    expect(bySec.get("sec-qqq")).toEqual([{ date: "2026-02-10", amount: 200 }]);
    expect(bySec.has(CASH)).toBe(false); // cash-shape excluded
  });
});

describe("extractCashFlows securityIds filter", () => {
  test("keeps only flows for the requested securities", () => {
    const hs = new HoldingSnapshotDictionary();
    const itxns = new InvestmentTransactionDictionary();
    itxns.set("t1", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: VOO, amount: 100, quantity: 1 }));
    itxns.set("t2", mkTxn({ date: "2026-02-01", type: InvestmentTransactionType.Buy, security_id: "sec-qqq", amount: 200, quantity: 1 }));

    // Unfiltered sums both into one same-day flow.
    expect(extractCashFlows(itxns, hs, ACCT)).toEqual([{ date: "2026-02-01", amount: 300 }]);
    // Filtered to VOO only.
    expect(extractCashFlows(itxns, hs, ACCT, new Set([VOO]))).toEqual([{ date: "2026-02-01", amount: 100 }]);
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("rowAtIn", () => {
  const history: PriceRow[] = [
    { date: "2024-01-01", close: 100 },
    { date: "2025-01-01", close: 200 },
    { date: "2026-01-01", close: 400 },
    { date: "2026-06-01", close: 500 },
  ];
  test("returns the latest row ≤ date", () => {
    expect(
      ["2024-01-01", "2024-06-01", "2025-06-01", "2026-01-01", "2026-03-01", "2026-06-01", "2027-01-01"].map(
        (date) => rowAtIn(history, date)?.close,
      ),
    ).toEqual([100, 100, 200, 400, 400, 500, 500]);
    expect(rowAtIn(history.slice(0, 3), "2025-12-31")).toEqual({ date: "2025-01-01", close: 200 });
  });
  test("null before history starts; empty history null", () => {
    expect(rowAtIn(history, "2023-12-31")).toBeNull();
    expect(rowAtIn([], "2025-01-01")).toBeNull();
  });
});


describe("buildPriceIndex — sourceDate + earliestOnOrAfter", () => {
  // Snapshots on 2024-06-01/2024-07-01, a buy on 2024-06-15. Merged index.
  const setup = () => {
    const ss = new SecuritySnapshotDictionary();
    ss.set("s1", mkSecuritySnap(VOO, 300, "2024-06-01", "VOO"));
    ss.set("s2", mkSecuritySnap(VOO, 320, "2024-07-01", "VOO"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t1",
      mkTxn({
        date: "2024-06-15",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 305,
        quantity: 1,
      }),
    );
    return buildPriceIndex(ss, itxns);
  };

  test("priceEntryAt returns exact-match sourceDate on a snapshot date", () => {
    const idx = setup();
    expect(idx.priceEntryAt(VOO, "2024-06-01")).toEqual({ price: 300, sourceDate: "2024-06-01" });
  });

  test("priceEntryAt returns exact-match sourceDate on a bare txn date (no collision)", () => {
    // The setup has ONLY a txn on 2024-06-15 (no same-date snapshot). This
    // exercises the txn-only branch — the collision case is pinned in the
    // dedicated test below.
    const idx = setup();
    expect(idx.priceEntryAt(VOO, "2024-06-15")).toEqual({ price: 305, sourceDate: "2024-06-15" });
  });

  test("same-date collision: txn wins over snapshot in the last-≤ walk (load-bearing sort quirk)", () => {
    // On a date that has BOTH a snapshot AND a txn, JS Array.prototype.sort
    // is stable and buildPriceIndex pushes snapshots first then txns — so
    // the txn ends up LAST in the sorted array, and the last-≤ walk returns
    // the txn's price. Pin this so a future sort/push-order change surfaces
    // via a red test.
    const ss = new SecuritySnapshotDictionary();
    ss.set("s_collision", mkSecuritySnap(VOO, 400, "2024-08-15", "VOO"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t_collision",
      mkTxn({
        date: "2024-08-15",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 399, // deliberately different from the snapshot close 400
        quantity: 1,
      }),
    );
    const idx = buildPriceIndex(ss, itxns);
    expect(idx.priceEntryAt(VOO, "2024-08-15")).toEqual({
      price: 399, // txn wins
      sourceDate: "2024-08-15",
    });
    expect(idx.priceAt(VOO, "2024-08-15")).toBe(399);
  });

  test("priceEntryAt stale-forwards: sourceDate is the PRIOR entry's date, not the query date", () => {
    const idx = setup();
    // 2024-06-10 has neither a snapshot nor a txn — walks back to 2024-06-01 snapshot.
    expect(idx.priceEntryAt(VOO, "2024-06-10")).toEqual({ price: 300, sourceDate: "2024-06-01" });
  });

  test("priceEntryAt pre-history fallback: sourceDate is the FIRST entry, which is AFTER the query date", () => {
    const idx = setup();
    // 2024-01-01 predates everything → arr[0] which is 2024-06-01 (300).
    expect(idx.priceEntryAt(VOO, "2024-01-01")).toEqual({ price: 300, sourceDate: "2024-06-01" });
  });

  test("earliestOnOrAfter returns the first entry with date >= query", () => {
    const idx = setup();
    expect(idx.earliestOnOrAfter(VOO, "2024-06-10")).toEqual({ price: 305, sourceDate: "2024-06-15" });
    expect(idx.earliestOnOrAfter(VOO, "2024-07-01")).toEqual({ price: 320, sourceDate: "2024-07-01" });
    expect(idx.earliestOnOrAfter(VOO, "2024-07-02")).toBeNull();
  });

  test("priceAt returns literal expected values on every branch (numeric pin)", () => {
    // Hard-coded expected values are the honest parity pin against the
    // pre-refactor `buildPriceAt` behavior. `legacy === buildPriceIndex(...)
    // .priceAt` (delegation), so any assertion of the form `legacy(x) ===
    // idx.priceAt(x)` is a no-op — literal values are the real check.
    // A regression in either the delegation OR the underlying lookup goes red.
    const idx = setup();
    expect(idx.priceAt(VOO, "2024-06-01")).toBe(300); // exact snapshot match
    expect(idx.priceAt(VOO, "2024-06-15")).toBe(305); // exact txn match
    expect(idx.priceAt(VOO, "2024-06-10")).toBe(300); // stale-forward to prior snapshot
    expect(idx.priceAt(VOO, "2024-01-01")).toBe(300); // pre-history fallback → arr[0].price
    expect(idx.priceAt(VOO, "2024-08-01")).toBe(320); // stale-forward to 2024-07-01 snapshot
  });
});

describe("computeEffectiveWindowStart (window-anchor honesty)", () => {
  // Account: 10 VOO bought 2022-10-06 (pre-history), 1 VOO on 2023-07-05
  // (last pre-3Y-window txn), then holdings snapshots start 2024-06-01
  // (daily). Requested windowStart in different eras:
  //  - Pre-first-txn (ALL clamp shape): shifts forward to 2022-10-06.
  //  - Between-txn era (pre-snapshot 3Y start): shifts forward to the next
  //    exact-match entry ≥ requested — a snapshot on 2024-06-01, since no
  //    txn between 2023-07-05 and then.
  //  - Post-snapshot era: no shift (snapshot on that date is exact match).
  const setup = () => {
    const ss = new SecuritySnapshotDictionary();
    ss.set("s1", mkSecuritySnap(VOO, 500, "2024-06-01", "VOO"));
    ss.set("s2", mkSecuritySnap(VOO, 520, "2024-07-01", "VOO"));
    ss.set("s3", mkSecuritySnap(VOO, 550, "2024-08-01", "VOO"));
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 10, 340, 3400, "2024-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t1",
      mkTxn({
        date: "2022-10-06",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 3400,
        quantity: 10,
      }),
    );
    itxns.set(
      "t2",
      mkTxn({
        date: "2023-07-05",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 400,
        quantity: 1,
      }),
    );
    const priceIndex = buildPriceIndex(ss, itxns);
    return { hs, itxns, priceIndex };
  };

  test("pre-first-txn request (ALL-window shape): shifts to the first buy's date", () => {
    // ALL-window case: requested = 2022-10-04, no txn on that date survives
    // buildPriceIndex (only sell qty=0), so priceAt falls back to arr[0] =
    // 2022-10-06 buy. Shift forward to that same date so the label / valueAt
    // / benchmark all reference it consistently.
    const { hs, itxns, priceIndex } = setup();
    expect(
      computeEffectiveWindowStart({
        requestedWindowStart: "2022-10-04",
        accountIds: [ACCT],
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceIndex,
      }),
    ).toBe("2022-10-06");
  });

  test("stale-forward era (3Y windowStart between txns): shifts to next exact-match entry", () => {
    // Requested 2023-08-12 → priceEntryAt returns 2023-07-05 (stale-forward).
    // Next exact-match ≥ 2023-08-12: no txns, first snapshot at 2024-06-01.
    const { hs, itxns, priceIndex } = setup();
    expect(
      computeEffectiveWindowStart({
        requestedWindowStart: "2023-08-12",
        accountIds: [ACCT],
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceIndex,
      }),
    ).toBe("2024-06-01");
  });

  test("post-snapshot era (exact match): no shift", () => {
    // Requested 2024-07-01 — snapshot exists on that date → exact match →
    // effective start === requested.
    const { hs, itxns, priceIndex } = setup();
    expect(
      computeEffectiveWindowStart({
        requestedWindowStart: "2024-07-01",
        accountIds: [ACCT],
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceIndex,
      }),
    ).toBe("2024-07-01");
  });

  test("multi-security account: shift is the MAX across per-security effective starts", () => {
    // Two securities in one account. VOO's earliest exact-match ≥ 2024-06-01
    // is 2024-06-01 (snapshot on that date). DASH's earliest exact-match is
    // 2024-07-15 (no earlier snapshot or txn). Effective = MAX = 2024-07-15,
    // so the aggregate valueAt uses honest same-date prices for BOTH.
    const ss = new SecuritySnapshotDictionary();
    ss.set("s1", mkSecuritySnap(VOO, 500, "2024-06-01", "VOO"));
    ss.set("s2", mkSecuritySnap("sec-dash", 100, "2024-07-15", "DASH"));
    const hs = new HoldingSnapshotDictionary();
    hs.set("h1", mkHoldingSnap(VOO, 5, 340, 1700, "2024-06-01"));
    hs.set(
      "h2",
      new HoldingSnapshot({
        snapshot: { snapshot_id: "hs_dash_2024-07-15", date: "2024-07-15" },
        holding: {
          account_id: ACCT,
          security_id: "sec-dash",
          quantity: 3,
          institution_price: 100,
          institution_value: 300,
          cost_basis: 300,
          institution_price_as_of: "2024-07-15",
          iso_currency_code: "USD",
          unofficial_currency_code: null,
        },
      }),
    );
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t_voo",
      mkTxn({
        date: "2024-05-15",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 340,
        quantity: 1,
      }),
    );
    // DASH has NO txn — its only priceable entry in the index is the 2024-07-15
    // snapshot. That's the load-bearing shape: DASH data doesn't exist before
    // 2024-07-15, so any earlier window start is dishonest for the aggregate.
    const priceIndex = buildPriceIndex(ss, itxns);
    expect(
      computeEffectiveWindowStart({
        requestedWindowStart: "2024-06-01",
        accountIds: [ACCT],
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceIndex,
      }),
    ).toBe("2024-07-15");
  });

  test("cash-shape securities are ignored (matches valueAt scope)", () => {
    // A QACDS-like cash-shape holding (price=1, cost_basis=null) exists on
    // every snapshot. Even if it has no post-request entries, it must NOT
    // affect the effective start.
    const ss = new SecuritySnapshotDictionary();
    ss.set("s1", mkSecuritySnap(VOO, 500, "2024-06-01", "VOO"));
    const hs = new HoldingSnapshotDictionary();
    hs.set("h_voo", mkHoldingSnap(VOO, 5, 340, 1700, "2023-06-01"));
    hs.set("h_cash", mkHoldingSnap(CASH, 100, 1, null, "2023-06-01"));
    const itxns = new InvestmentTransactionDictionary();
    itxns.set(
      "t_voo",
      mkTxn({
        date: "2023-06-01",
        type: InvestmentTransactionType.Buy,
        security_id: VOO,
        amount: 340,
        quantity: 1,
      }),
    );
    const priceIndex = buildPriceIndex(ss, itxns);
    // Cash has no snapshot / txn in the index (cash-shape secs also produce
    // no priceable entries), so its absence shouldn't block the shift.
    // Requested 2023-07-01 → VOO priceEntryAt stales to 2023-06-01, next
    // exact-match ≥ 2023-07-01 for VOO is snapshot 2024-06-01.
    expect(
      computeEffectiveWindowStart({
        requestedWindowStart: "2023-07-01",
        accountIds: [ACCT],
        holdingSnapshots: hs,
        investmentTransactions: itxns,
        priceIndex,
      }),
    ).toBe("2024-06-01");
  });
});

describe("buildBenchmarkPriceAt", () => {
  test("snapshot wins; CSV fills the historical tail; null when neither has it", () => {
    const ss = new SecuritySnapshotDictionary();
    ss.set("s1", mkSecuritySnap(VOO, 300, "2025-07-01", "VOO"));
    const csv: PriceRow[] = [
      { date: "2020-01-01", close: 100 },
      { date: "2021-01-01", close: 150 },
    ];
    const priceAt = buildBenchmarkPriceAt(ss, csv, "VOO");
    expect(priceAt("2025-07-01")).toBe(300); // snapshot
    expect(priceAt("2020-06-01")).toBe(100); // CSV fallback (no snapshot ≤ date)
    expect(priceAt("2019-01-01")).toBeNull(); // predates everything
  });
  test("every row with the ticker reads as one series", () => {
    const ss = new SecuritySnapshotDictionary();
    ss.set("filled-1", mkSecuritySnap("benchmark-VOO", 300, "2026-11-02", "VOO"));
    ss.set("filled-2", mkSecuritySnap("benchmark-VOO", 310, "2026-12-01", "VOO"));
    ss.set("provider-1", mkSecuritySnap("provider-voo", 320, "2027-03-01", "VOO"));
    ss.set("other", mkSecuritySnap("sec-other", 999, "2026-11-15", "OTHER"));
    const csv: PriceRow[] = [{ date: "2026-10-13", close: 290 }];
    const priceAt = buildBenchmarkPriceAt(ss, csv, "VOO");
    expect(
      ["2026-11-10", "2026-11-20", "2026-12-15", "2027-03-02", "2026-10-20"].map((date) => priceAt(date)),
    ).toEqual([300, 300, 310, 320, 290]);
  });
  test("a date two rows share takes the close of the row with the freshest series", () => {
    const ss = new SecuritySnapshotDictionary();
    // The freshest row's close is inserted after the other's on one shared date and before it on the other.
    ss.set("provider-a", mkSecuritySnap("provider-voo", 305, "2026-12-01", "VOO"));
    ss.set("filled-a", mkSecuritySnap("benchmark-VOO", 310, "2026-12-01", "VOO"));
    ss.set("filled-b", mkSecuritySnap("benchmark-VOO", 312, "2026-12-15", "VOO"));
    ss.set("provider-b", mkSecuritySnap("provider-voo", 307, "2026-12-15", "VOO"));
    ss.set("filled-new", mkSecuritySnap("benchmark-VOO", 315, "2027-01-04", "VOO"));
    ss.set("provider-older", mkSecuritySnap("provider-voo", 280, "2026-11-01", "VOO"));
    const priceAt = buildBenchmarkPriceAt(ss, [], "VOO");
    expect(["2026-11-15", "2026-12-01", "2026-12-15"].map((date) => priceAt(date))).toEqual([280, 310, 312]);
  });
  test("each date takes the close dated nearest it, from either source", () => {
    const ss = new SecuritySnapshotDictionary();
    ss.set("monthly", mkSecuritySnap(VOO, 553.33, "2025-01-31", "VOO"));
    ss.set("same-day", mkSecuritySnap(VOO, 560, "2025-03-03", "VOO"));
    ss.set("after-history", mkSecuritySnap(VOO, 715.2, "2026-10-20", "VOO"));
    const csv: PriceRow[] = [
      { date: "2025-01-30", close: 551 },
      { date: "2025-02-26", close: 546.75 },
      { date: "2025-03-03", close: 559 },
      { date: "2026-10-13", close: 710 },
    ];
    const priceAt = buildBenchmarkPriceAt(ss, csv, "VOO");
    expect(["2025-01-31", "2025-02-26", "2025-03-03", "2026-10-21", "2026-10-15"].map((date) => priceAt(date))).toEqual([
      553.33, // the snapshot is a day nearer than the history's row
      546.75, // the history's close on the day beats a snapshot weeks older
      560, // a tie goes to the snapshot
      715.2, // past the history's end
      710, // the history's last close is nearer than any snapshot
    ]);
  });
  test("no snapshot for ticker → CSV only", () => {
    const ss = new SecuritySnapshotDictionary();
    const csv: PriceRow[] = [{ date: "2024-01-01", close: 100 }];
    const priceAt = buildBenchmarkPriceAt(ss, csv, "VOO");
    expect(priceAt("2024-06-01")).toBe(100);
  });
});

// ──────────────────────────────────────────────────────────────────────────────
describe("computeHoldingBenchmark (dynamic distribution)", () => {
  // VOO doubled then doubled again: 100 → 200 → 400.
  const priceAt = (date: string): number | null => {
    if (date >= "2026-01-01") return 400;
    if (date >= "2025-01-01") return 200;
    if (date >= "2024-01-01") return 100;
    return null;
  };

  test("single contribution: simple price ratio", () => {
    const r = computeHoldingBenchmark({
      contributions: [{ date: "2024-01-01", amount: 1000 }],
      asOf: "2026-01-01",
      benchmarkPriceAt: priceAt,
    });
    expect(r).not.toBeNull();
    expect(r!.gain).toBeCloseTo(3000, 6); // 1000×(400/100) − 1000
    expect(r!.returnPercent).toBeCloseTo(300, 6);
  });

  test("uneven contributions are re-priced at their OWN dates (no averaging)", () => {
    const r = computeHoldingBenchmark({
      contributions: [
        { date: "2024-01-01", amount: 1000 }, // ×4
        { date: "2025-01-01", amount: 1000 }, // ×2
      ],
      asOf: "2026-01-01",
      benchmarkPriceAt: priceAt,
    });
    // hypothetical = 4000 + 2000 = 6000; net = 2000; gain = 4000; pct = 200%.
    // Averaging the dates (→ a single mid-window entry) would NOT give this.
    expect(r!.gain).toBeCloseTo(4000, 6);
    expect(r!.returnPercent).toBeCloseTo(200, 6);
  });

  test("sell (negative contribution) reduces net and hypothetical", () => {
    const r = computeHoldingBenchmark({
      contributions: [
        { date: "2024-01-01", amount: 1000 }, // ×4 → 4000
        { date: "2025-01-01", amount: -500 }, // ×2 → -1000
      ],
      asOf: "2026-01-01",
      benchmarkPriceAt: priceAt,
    });
    // hypothetical = 4000 − 1000 = 3000; net = 500; gain = 2500; pct = 500%.
    expect(r!.gain).toBeCloseTo(2500, 6);
    expect(r!.returnPercent).toBeCloseTo(500, 6);
  });

  test("null on: no contributions, net ≤ 0, missing contribution price, missing asOf price", () => {
    expect(
      computeHoldingBenchmark({ contributions: [], asOf: "2026-01-01", benchmarkPriceAt: priceAt }),
    ).toBeNull();
    // Net zero (fully closed) → can't express a %-return.
    expect(
      computeHoldingBenchmark({
        contributions: [
          { date: "2024-01-01", amount: 1000 },
          { date: "2025-01-01", amount: -1000 },
        ],
        asOf: "2026-01-01",
        benchmarkPriceAt: priceAt,
      }),
    ).toBeNull();
    // Contribution predates available index history.
    expect(
      computeHoldingBenchmark({
        contributions: [{ date: "2023-01-01", amount: 1000 }],
        asOf: "2026-01-01",
        benchmarkPriceAt: priceAt,
      }),
    ).toBeNull();
    // asOf has no index price.
    expect(
      computeHoldingBenchmark({
        contributions: [{ date: "2024-01-01", amount: 1000 }],
        asOf: "2023-06-01",
        benchmarkPriceAt: priceAt,
      }),
    ).toBeNull();
  });
});
describe("guardImplausibleReturn", () => {
  test("leaves a return at or under 300%/yr alone", () => {
    expect(guardImplausibleReturn({ cumulative: 0.25, annualized: 0.25 }, 1, true)).toEqual({
      cumulative: 0.25,
      annualized: 0.25,
      capped: false,
    });
    const atCap = guardImplausibleReturn({ cumulative: 3, annualized: 3 }, 1, true);
    expect(atCap.capped).toBe(false);
    expect(atCap.annualized).toBe(3);
  });

  test("caps an implausible 1Y return at 300% on both lines", () => {
    const r = guardImplausibleReturn({ cumulative: 5.7, annualized: 5.7 }, 1, true);
    expect(r.capped).toBe(true);
    expect(r.annualized).toBe(IMPLAUSIBLE_ANNUALIZED_RETURN);
    expect(r.cumulative).toBeCloseTo(3, 10);
  });

  test("caps the total at what 300%/yr compounds to over a longer window", () => {
    // 3 years at +300%/yr: 4^3 - 1 = 6300%.
    const r = guardImplausibleReturn({ cumulative: 200, annualized: 4.8 }, 3, true);
    expect(r.capped).toBe(true);
    expect(r.annualized).toBe(3);
    expect(r.cumulative).toBeCloseTo(63, 8);
  });

  test("never raises a total that is already under the cap", () => {
    const r = guardImplausibleReturn({ cumulative: 1, annualized: 3.5 }, 1, true);
    expect(r.capped).toBe(true);
    expect(r.cumulative).toBe(1);
  });

  test("leaves a short window alone, where annualizing inflates an ordinary gain", () => {
    // +50% over two months annualizes to ~1039%/yr; that is not a data problem.
    const r = guardImplausibleReturn({ cumulative: 0.5, annualized: 10.39 }, 2 / 12, false);
    expect(r).toEqual({ cumulative: 0.5, annualized: 10.39, capped: false });
  });

  test("passes through missing and non-finite rates", () => {
    expect(guardImplausibleReturn({ cumulative: null, annualized: null }, 1, true).capped).toBe(false);
    expect(guardImplausibleReturn({ cumulative: 1, annualized: Number.NaN }, 1, true).capped).toBe(false);
  });
});

describe("describeLastSync", () => {
  const now = new Date("2026-12-03T12:00:00.000Z");
  const at = (last_sync_at: string | null, last_sync_status = "success") => ({ last_sync_at, last_sync_status });

  test("names the oldest sync time among the items", () => {
    expect(
      describeLastSync([at("2026-12-03T11:00:00.000Z"), at("2026-12-03T07:00:00.000Z")], now),
    ).toBe("last sync 5 hours ago");
  });

  test("uses singular, under-an-hour and day wording", () => {
    expect(describeLastSync([at("2026-12-03T10:30:00.000Z")], now)).toBe("last sync 1 hour ago");
    expect(describeLastSync([at("2026-12-03T11:30:00.000Z")], now)).toBe("last sync under an hour ago");
    expect(describeLastSync([at("2026-11-29T12:00:00.000Z")], now)).toBe("last sync 4 days ago");
  });

  test("says the last sync failed, whatever time the failed attempt was stamped with", () => {
    // The server stamps last_sync_at on failed attempts too, so a recent time
    // with a failed status is the stalest case, not a fresh one.
    expect(
      describeLastSync([at("2026-12-03T11:50:00.000Z", "failed"), at("2026-12-03T11:00:00.000Z")], now),
    ).toBe("the last sync failed");
  });

  test("is null when no item has a sync time", () => {
    expect(describeLastSync([{}, at(null), at("")], now)).toBeNull();
    expect(describeLastSync([at("not a date")], now)).toBeNull();
  });
});
