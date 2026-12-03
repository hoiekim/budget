import { useMemo, useState } from "react";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";
import {
  Account,
  useAppContext,
  useBenchmarkHistory,
  PropertyLabel,
  Property,
} from "client";
import { computePerformance, PerformanceWindow } from "client/lib/hooks/calculation/performance";
import {
  guardImplausibleReturn,
  describeLastSync,
  IMPLAUSIBLE_ANNUALIZED_RETURN,
} from "client/lib/hooks/calculation/benchmark";
import { BENCHMARK_TICKER, BENCHMARK_TICKERS, BenchmarkTicker } from "client/common/constants";
import "./index.css";

interface Props {
  accounts: Account[];
  /** The index fund to compare against; `BENCHMARK_TICKER` when not given. */
  benchmark?: BenchmarkTicker;
  /** Saves a newly picked benchmark. The picker is shown only when this is given. */
  onChangeBenchmark?: (benchmark: BenchmarkTicker) => void;
}

type WindowKey = PerformanceWindow;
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

export const PerformanceBenchmark = ({
  accounts,
  benchmark: benchmarkTicker = BENCHMARK_TICKER,
  onChangeBenchmark,
}: Props) => {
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
  const benchmarkHistory = useBenchmarkHistory(benchmarkTicker);

  const computed = useMemo(
    () =>
      computePerformance({
        accountIds: accountIdsKey.split(","),
        holdingSnapshots,
        investmentTransactions,
        securitySnapshots,
        vooHistory: benchmarkHistory,
        benchmarkTicker,
        windowKey,
        viewEnd: viewDate.getEndDate(),
        today: new Date(),
      }),
    [
      accountIdsKey,
      investmentTransactions,
      holdingSnapshots,
      securitySnapshots,
      windowKey,
      viewDate,
      benchmarkHistory,
      benchmarkTicker,
    ],
  );

  if (!computed) return null;
  const {
    windowStart,
    windowEnd,
    yearsInWindow,
    mwr,
    mwrGain,
    twr,
    benchmark,
    benchmarkGain,
    gapDollars,
    suppressAnnualized,
    isClamped,
    divergentSecurityCount,
    txnExcessSecurityCount,
  } = computed;

  // Figures as displayed: an implausible annualized rate is capped, and the
  // diff is taken from the capped MWR so the rows agree with each other.
  const mwrShown = guardImplausibleReturn(mwr, yearsInWindow, !suppressAnnualized);
  const twrShown = guardImplausibleReturn(twr, yearsInWindow, !suppressAnnualized);
  const gapPct =
    mwrShown.cumulative !== null && benchmark ? mwrShown.cumulative - benchmark.cumulative : null;
  const gapPctAnnualized =
    mwrShown.annualized !== null && benchmark ? mwrShown.annualized - benchmark.annualized : null;

  const implausible = mwrShown.capped || (twr.status === "ok" && twrShown.capped);
  const lastSync = implausible
    ? describeLastSync(
        accounts.map((a) => items.get(a.item_id) ?? {}),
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

        {onChangeBenchmark && (
          <div className="performanceWindowPicker" role="group" aria-label="Benchmark">
            {BENCHMARK_TICKERS.map((ticker) => (
              <button
                key={ticker}
                type="button"
                className={ticker === benchmarkTicker ? "active" : ""}
                aria-pressed={ticker === benchmarkTicker}
                onClick={() => onChangeBenchmark(ticker)}
              >
                {ticker}
              </button>
            ))}
          </div>
        )}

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
          <span className="performanceLabel">{benchmarkTicker} benchmark</span>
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
                : <span className="no-data">{benchmarkHistory ? "no price data" : "loading…"}</span>
              : renderValues(
                  benchmarkGain,
                  perYear(benchmarkGain),
                  benchmarkHistory ? "no price data" : "loading…",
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
