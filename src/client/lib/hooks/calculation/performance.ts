import { BENCHMARK_TICKER } from "client/common/constants";
import { getDateString } from "client/common";
import { HoldingSnapshotDictionary, InvestmentTransactionDictionary, SecuritySnapshotDictionary } from "../../models/Data";
import {
  extractCashFlows,
  computeMWR,
  computeTWR,
  computeBenchmarkTWR,
  computeBenchmarkEndValue,
  valueAt,
  computeQtyDivergence,
  buildPriceIndex,
  buildBenchmarkPriceAt,
  earliestDataDate,
  computeEffectiveWindowStart,
  PriceRow,
} from "./benchmark";

export type PerformanceWindow = "1Y" | "3Y" | "All";

/**
 * The investment-performance widget's figures: the accounts' money- and
 * time-weighted returns over the window, against the benchmark, and the
 * holdings the transactions can't explain. Pure, so the server's Rust copy
 * (src/server/src/calculation/benchmark.rs, `performance`) can be checked
 * against it in CI.
 *
 * The window ends at `viewEnd` (the end of the period the user is looking
 * at), capped at `today` since there is no future data. `vooHistory` is
 * null while the benchmark history is still loading.
 */
export const computePerformance = (params: {
  accountIds: string[];
  holdingSnapshots: HoldingSnapshotDictionary;
  investmentTransactions: InvestmentTransactionDictionary;
  securitySnapshots: SecuritySnapshotDictionary;
  vooHistory: PriceRow[] | null;
  benchmarkTicker?: string;
  windowKey: PerformanceWindow;
  viewEnd: Date;
  today: Date;
}) => {
  const {
    accountIds,
    holdingSnapshots,
    investmentTransactions,
    securitySnapshots,
    vooHistory,
    benchmarkTicker = BENCHMARK_TICKER,
    windowKey,
    viewEnd,
    today,
  } = params;
  const ids = accountIds.filter(Boolean).sort();
  // "Earliest available data" is min across all accounts.
  let earliest: string | null = null;
  for (const id of ids) {
    const e = earliestDataDate({ accountId: id, holdingSnapshots, investmentTransactions });
    if (e && (!earliest || e < earliest)) earliest = e;
  }
  if (!earliest) return null;

  // windowEnd follows viewDate (end of the period the user is looking at),
  // capped at today since we have no future data. Same convention as
  // HoldingsComposition's `viewEndDate`.
  const effectiveEnd = viewEnd > today ? today : viewEnd;
  const windowEnd = getDateString(effectiveEnd);
  const clampStart = (target: Date): { value: string; clamped: boolean } => {
    const t = getDateString(target);
    return t < earliest! ? { value: earliest!, clamped: true } : { value: t, clamped: false };
  };

  let requestedWindowStart: string;
  let isClamped = false;
  if (windowKey === "All") {
    requestedWindowStart = earliest;
  } else {
    const years = windowKey === "1Y" ? 1 : 3;
    const target = new Date(effectiveEnd);
    target.setFullYear(target.getFullYear() - years);
    const r = clampStart(target);
    requestedWindowStart = r.value;
    isClamped = r.clamped;
  }

  if (windowEnd <= requestedWindowStart) return null;

  // User-MWR price index — merges security_snapshots (daily institutional
  // close from Plaid) with the user's own investment_transactions.
  // On a day with both, the trade's price is the one used. Txn fills the
  // long historical tail predating Plaid's sync. `buildPriceIndex`
  // additionally exposes `priceEntryAt` + `earliestOnOrAfter` for the
  // window-anchor honesty computation below.
  const priceIndex = buildPriceIndex(securitySnapshots, investmentTransactions);
  const priceAt = priceIndex.priceAt;

  // Window-anchor honesty: TWR telescopes to `priceAt(windowEnd) /
  // priceAt(windowStart)`. If `priceAt(requestedWindowStart)` falls back
  // (stale-forward to an older prior txn, or pre-history to `arr[0]`),
  // the account's effective TWR starts from the fallback's actual source
  // date but the label + benchmark still use the requested date — a
  // directional drift proportional to how much the market moved between
  // the fallback source date and the requested date. Shift forward to
  // the earliest exact-match date so the label, valueAt, and benchmark
  // all reference the same date the calc CAN price honestly.
  const windowStart = computeEffectiveWindowStart({
    requestedWindowStart,
    accountIds: ids,
    holdingSnapshots,
    investmentTransactions,
    priceIndex,
  });
  if (windowEnd <= windowStart) return null;
  // Aggregate asset value across all in-scope accounts at an arbitrary
  // date — the shared primitive behind the window boundaries (vStart/vEnd)
  // and every TWR sub-period boundary. windowStart anchors the txn-derived
  // qty walk consistently for all dates. Each `valueAt` re-derives the
  // per-account cash-security set + txn qty walk, so memoize per date: the
  // window boundaries are queried by both vStart/vEnd and computeTWR, and a
  // heavy-trader account can have many flow boundaries.
  const valueCache = new Map<string, number>();
  const valueAtAll = (date: string) => {
    const cached = valueCache.get(date);
    if (cached !== undefined) return cached;
    const total = ids.reduce(
      (sum, id) =>
        sum +
        valueAt({ date, windowStart, accountId: id, holdingSnapshots, investmentTransactions, priceAt }),
      0,
    );
    valueCache.set(date, total);
    return total;
  };
  const vStart = valueAtAll(windowStart);
  const vEnd = valueAtAll(windowEnd);

  const flowsByDate = new Map<string, number>();
  for (const id of ids) {
    for (const f of extractCashFlows(investmentTransactions, holdingSnapshots, id)) {
      flowsByDate.set(f.date, (flowsByDate.get(f.date) ?? 0) + f.amount);
    }
  }
  const allFlows = Array.from(flowsByDate.entries())
    .map(([date, amount]) => ({ date, amount }))
    .sort((a, b) => (a.date < b.date ? -1 : 1));
  const flows = allFlows.filter((f) => f.date > windowStart && f.date <= windowEnd);

  const mwr = computeMWR({ flows, vStart, vEnd, windowStart, windowEnd });

  // Time-weighted return over the same window — timing-neutral by
  // construction, so it isolates *selection* (did the holdings beat the
  // index?) from *timing* (did contribution timing help?). Uses the same
  // asset-side flows + valuations as the MWR (see computeTWR).
  const twr = computeTWR({ flows, valueAt: valueAtAll, windowStart, windowEnd });

  // Benchmark TWR from security_snapshots and the static CSV, whichever close is dated nearer.
  // Until the CSV loads it shows as loading, not as a snapshot-only figure that changes on arrival.
  const benchmarkPriceAt = vooHistory
    ? buildBenchmarkPriceAt(securitySnapshots, vooHistory, benchmarkTicker)
    : () => null;
  let benchmark: ReturnType<typeof computeBenchmarkTWR> | null = null;
  const benchPriceStart = benchmarkPriceAt(windowStart);
  const benchPriceEnd = benchmarkPriceAt(windowEnd);
  if (benchPriceStart && benchPriceEnd) {
    benchmark = computeBenchmarkTWR({
      priceStart: benchPriceStart,
      priceEnd: benchPriceEnd,
      windowStart,
      windowEnd,
    });
  }

  const yearsInWindow =
    (new Date(windowEnd).getTime() - new Date(windowStart).getTime()) / (1000 * 60 * 60 * 24 * 365);
  const suppressAnnualized = yearsInWindow < 0.5;

  // Raw dollar counterparts to the percentage returns. Simple accounting:
  // `netContributed = vStart + Σ flows` is money the user put in over the
  // window (vStart is the position at window-open, treated as a
  // windowStart-dated contribution). `gain = vEnd − netContributed` is
  // what the portfolio ADDED beyond contributions — the raw counterpart
  // to MWR's cumulative %. Same shape for the VOO counterfactual and the
  // diff between them.
  const sumFlows = flows.reduce((s, f) => s + f.amount, 0);
  const netContributed = vStart + sumFlows;
  const mwrGain = mwr.status === "ok" ? vEnd - netContributed : null;

  const vooEndValue = computeBenchmarkEndValue({
    vStart,
    flows,
    benchmarkPriceAt,
    windowStart,
    windowEnd,
  });
  const benchmarkGain = vooEndValue !== null ? vooEndValue - netContributed : null;

  const gapPct =
    mwr.cumulative !== null && benchmark ? mwr.cumulative - benchmark.cumulative : null;
  const gapPctAnnualized =
    mwr.annualized !== null && benchmark ? mwr.annualized - benchmark.annualized : null;
  const gapDollars =
    mwrGain !== null && benchmarkGain !== null ? mwrGain - benchmarkGain : null;

  // Holdings-vs-transactions reconciliation: shares the user owns per the
  // latest holdings snapshot but that the txn stream can't explain are
  // excluded from valueAt/the MWR (the phantom-holding guard). Surface the
  // count so a low/odd return on an incomplete-txn account is explained
  // rather than silently reported off a partial position.
  let divergentSecurityCount = 0;
  let excludedValue = 0;
  let txnExcessSecurityCount = 0;
  let txnExcessValue = 0;
  const divergentSecurities: { security_id: string; deltaQty: number; deltaValue: number }[] = [];
  const txnExcessSecurities: { security_id: string; deltaQty: number; deltaValue: number }[] = [];
  for (const id of ids) {
    const d = computeQtyDivergence({
      date: windowEnd,
      windowStart,
      accountId: id,
      holdingSnapshots,
      investmentTransactions,
      priceAt,
    });
    divergentSecurityCount += d.divergentSecurityCount;
    excludedValue += d.excludedValue;
    txnExcessSecurityCount += d.txnExcessSecurityCount;
    txnExcessValue += d.txnExcessValue;
    divergentSecurities.push(...d.divergentSecurities);
    txnExcessSecurities.push(...d.txnExcessSecurities);
  }
  // Aggregate re-sort in case multiple accounts contributed.
  divergentSecurities.sort((a, b) => b.deltaValue - a.deltaValue);
  txnExcessSecurities.sort((a, b) => b.deltaValue - a.deltaValue);

  return {
    windowStart,
    windowEnd,
    vStart,
    vEnd,
    flowCount: flows.length,
    yearsInWindow,
    mwr,
    mwrGain,
    twr,
    benchmark,
    benchmarkGain,
    gapPct,
    gapPctAnnualized,
    gapDollars,
    suppressAnnualized,
    isClamped,
    divergentSecurityCount,
    excludedValue,
    divergentSecurities,
    txnExcessSecurityCount,
    txnExcessValue,
    txnExcessSecurities,
  };
};

export type Performance = NonNullable<ReturnType<typeof computePerformance>>;
