import { useMemo, useState } from "react";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";
import {
  Account,
  useAppContext,
  useVooHistory,
  PropertyLabel,
  Property,
} from "client";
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
  guardImplausibleReturn,
  describeLastSync,
  IMPLAUSIBLE_ANNUALIZED_RETURN,
} from "client/lib/hooks/calculation/benchmark";
import { BENCHMARK_TICKER } from "client/common/constants";
import { getDateString } from "client/common";
import "./index.css";

interface Props {
  accounts: Account[];
}

type WindowKey = "1Y" | "3Y" | "All";
const WINDOW_OPTIONS: WindowKey[] = ["1Y", "3Y", "All"];

const formatPct = (n: number | null): string => {
  if (n === null || !Number.isFinite(n)) return "—";
  return `${n >= 0 ? "+" : ""}${(n * 100).toFixed(2)}%`;
};

const formatSignedDollars = (n: number | null): string => {
  if (n === null || !Number.isFinite(n)) return "—";
  const sign = n >= 0 ? "+" : "−";
  const abs = Math.abs(Math.round(n));
  return `${sign}$${abs.toLocaleString("en-US")}`;
};

export const PerformanceBenchmark = ({ accounts }: Props) => {
  const accountIds = accounts.map((a) => a.account_id);
  // Stable string key for memo deps so array identity doesn't matter.
  const accountIdsKey = accountIds.slice().sort().join(",");
  const { data, viewDate, calculations } = useAppContext();
  const { investmentTransactions, securitySnapshots, items } = data;
  const { holdingSnapshots } = calculations;

  const [windowKey, setWindowKey] = useState<WindowKey>("1Y");
  const [displayMode, setDisplayMode] = useState<"pct" | "dollar">("pct");
  const toggleDisplayMode = () =>
    setDisplayMode((m) => (m === "pct" ? "dollar" : "pct"));
  // Space would otherwise scroll the page as well as toggle.
  const handleToggleKey = (e: ReactKeyboardEvent) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      toggleDisplayMode();
    }
  };
  const vooHistory = useVooHistory();

  const computed = useMemo(() => {
    const ids = accountIdsKey.split(",").filter(Boolean);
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
    const today = new Date();
    const viewEnd = viewDate.getEndDate();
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
    // Snapshot wins for boundary dates that have one. Txn fills the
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
      ? buildBenchmarkPriceAt(securitySnapshots, vooHistory, BENCHMARK_TICKER)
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

    // Figures as displayed: an implausible annualized rate is capped, and the
    // diff is taken from the capped MWR so the rows agree with each other.
    const mwrShown = guardImplausibleReturn(mwr, yearsInWindow, !suppressAnnualized);
    const twrShown = guardImplausibleReturn(twr, yearsInWindow, !suppressAnnualized);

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
      mwrShown.cumulative !== null && benchmark ? mwrShown.cumulative - benchmark.cumulative : null;
    const gapPctAnnualized =
      mwrShown.annualized !== null && benchmark ? mwrShown.annualized - benchmark.annualized : null;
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
      mwrShown,
      mwrGain,
      twr,
      twrShown,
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
  }, [
    accountIdsKey,
    investmentTransactions,
    holdingSnapshots,
    securitySnapshots,
    windowKey,
    viewDate,
    vooHistory,
  ]);

  if (!computed) return null;
  const {
    windowStart,
    windowEnd,
    yearsInWindow,
    mwrShown,
    mwrGain,
    twr,
    twrShown,
    benchmark,
    benchmarkGain,
    gapPct,
    gapPctAnnualized,
    gapDollars,
    suppressAnnualized,
    isClamped,
    divergentSecurityCount,
    txnExcessSecurityCount,
  } = computed;

  const implausible = mwrShown.capped || (twr.status === "ok" && twrShown.capped);
  const lastSync = implausible
    ? describeLastSync(
        accounts.map((a) => items.get(a.item_id)?.last_sync_at),
        new Date(),
      )
    : null;

  // Every value cell renders the same shape: a "total" line on top and, if
  // annualization isn't suppressed for short windows, a per-year line under
  // it in smaller grey. `renderValues` emits both. The diff row passes
  // `colorBySign` so the total goes green/red; MWR + benchmark stay neutral.
  // A capped figure carries a trailing "+": the real number is at least that.
  const renderValues = (
    cumulative: number | null,
    perYear: number | null,
    fallback: string,
    formatter: (n: number | null) => string,
    colorBySign?: number | null,
    capped = false,
  ): JSX.Element => {
    if (cumulative === null && perYear === null) {
      return <span className="no-data">{fallback}</span>;
    }
    const cumCls =
      colorBySign == null ? "cum" : `cum ${colorBySign >= 0 ? "positive" : "negative"}`;
    return (
      <>
        {cumulative !== null && (
          <span className={cumCls}>
            {formatter(cumulative)}
            {capped && "+"}
          </span>
        )}
        {!suppressAnnualized && perYear !== null && (
          <span className="ann">
            {formatter(perYear)}
            {capped && "+"}/yr
          </span>
        )}
      </>
    );
  };

  const perYear = (total: number | null): number | null =>
    total !== null && yearsInWindow > 0 ? total / yearsInWindow : null;

  return (
    <>
      <PropertyLabel>Investment&nbsp;Performance</PropertyLabel>
      <Property className="performanceBenchmark">
        <div className="performanceWindowPicker">
          {WINDOW_OPTIONS.map((opt) => (
            <button
              key={opt}
              type="button"
              className={opt === windowKey ? "active" : ""}
              onClick={() => setWindowKey(opt)}
            >
              {opt}
            </button>
          ))}
        </div>

        <div className="performanceRow">
          <span className="performanceLabel">Your asset return (MWR)</span>
          <span
            className="performanceValues clickable"
            onClick={toggleDisplayMode}
            role="button"
            tabIndex={0}
            onKeyDown={handleToggleKey}
          >
            {displayMode === "pct"
              ? renderValues(mwrShown.cumulative, mwrShown.annualized, "—", formatPct, null, mwrShown.capped)
              : renderValues(mwrGain, perYear(mwrGain), "—", formatSignedDollars)}
          </span>
        </div>

        <div className="performanceRow">
          <span className="performanceLabel">Your asset return (TWR)</span>
          {/* TWR is a pure rate — the actual dollars earned ARE the MWR gain,
              so there's no honest dollar counterpart. The row always renders %
              and doesn't participate in the $ ↔ % toggle. */}
          <span className="performanceValues">
            {twr.status === "ok"
              ? renderValues(twrShown.cumulative, twrShown.annualized, "—", formatPct, null, twrShown.capped)
              : <span className="no-data">—</span>}
          </span>
        </div>

        <div className="performanceRow">
          <span className="performanceLabel">{BENCHMARK_TICKER} benchmark</span>
          <span
            className="performanceValues clickable"
            onClick={toggleDisplayMode}
            role="button"
            tabIndex={0}
            onKeyDown={handleToggleKey}
          >
            {displayMode === "pct"
              ? benchmark
                ? renderValues(benchmark.cumulative, benchmark.annualized, "—", formatPct)
                : <span className="no-data">{vooHistory ? "no price data" : "loading…"}</span>
              : renderValues(
                  benchmarkGain,
                  perYear(benchmarkGain),
                  vooHistory ? "no price data" : "loading…",
                  formatSignedDollars,
                )}
          </span>
        </div>

        {(gapPct !== null || gapDollars !== null) && (
          <div
            className="performanceRow gap"
            title="Difference between your portfolio and the same money invested in the benchmark. Click to toggle % ↔ $"
          >
            <span className="performanceLabel">Diff</span>
            <span
              className="performanceValues clickable"
              onClick={toggleDisplayMode}
              role="button"
              tabIndex={0}
              onKeyDown={handleToggleKey}
            >
              {displayMode === "pct"
                ? renderValues(gapPct, gapPctAnnualized, "—", formatPct, gapPct, mwrShown.capped)
                : renderValues(
                    gapDollars,
                    perYear(gapDollars),
                    "—",
                    formatSignedDollars,
                    gapDollars,
                  )}
            </span>
          </div>
        )}

        <div className="performanceFootnote">
          Showing {windowStart} → {windowEnd} · asset positions only (cash excluded)
          {isClamped && " · clamped to earliest data"}
          {suppressAnnualized && " · annualized hidden (window <6mo)"}
          {implausible && (
            <span className="performanceDivergence">
              {` · returns above ${IMPLAUSIBLE_ANNUALIZED_RETURN * 100}%/yr shown capped: data may be stale, ${
                lastSync ?? "last sync time unknown"
              }`}
            </span>
          )}
          {/* Aggregate flag only — per-security detail lives on the
              HoldingsComposition table (red dot on affected rows) and the
              holding detail page's "Add transaction for N missing units"
              button. No tooltip; mobile-first, hover doesn't exist on touch. */}
          {divergentSecurityCount > 0 && (
            <span className="performanceDivergence">
              {` · ${divergentSecurityCount} holding${
                divergentSecurityCount > 1 ? "s" : ""
              } excluded from return — see the red-flagged rows above`}
            </span>
          )}
          {txnExcessSecurityCount > 0 && (
            <span className="performanceDivergence">
              {` · ${txnExcessSecurityCount} securit${
                txnExcessSecurityCount > 1 ? "ies" : "y"
              } in transactions but not holdings`}
            </span>
          )}
        </div>
      </Property>
    </>
  );
};
