/**
 * The TypeScript side of the check that the server's Rust copy of the
 * account, holding and investment-performance calculations
 * (src/server/src/calculation/{portfolio,accounts,holdings,benchmark}.rs)
 * gives the figures the app's own do. `portfolio-conformance.test.ts` makes
 * random cases here, runs them through both, and fails on any difference.
 *
 * A case's rows are shaped as the API gives them to the app, snapshots in
 * one mixed list as `/api/snapshots` sends them. What each side prints, as
 * `run` below builds it:
 *
 * - `holdingSnapshots`: the stored holding snapshots plus the positions
 *   derived from transactions (`withDerivedHoldingSnapshots`), as the app's
 *   calculations use them;
 * - `balances`: every account's months (`getBalanceData`) and its range;
 * - `holdings`: every holding's months (`getHoldingsValueData`);
 * - `earnings`: `getEarningsForPeriod` for each of the case's periods;
 * - `performance`: `computePerformance` for each of the case's views.
 */
import { readFileSync } from "node:fs";
import path from "node:path";
import { LocalDate, PLAN_STATEMENT_ID_PREFIX, ViewDate } from "client/common";
import type { JSONSnapshotData } from "client/common";
import { getBalanceData } from "client/lib/hooks/calculation/accounts";
import { parsePriceHistory, type PriceRow } from "client/lib/hooks/calculation/benchmark";
import { withDerivedHoldingSnapshots } from "client/lib/hooks/calculation/derived-holdings";
import { getEarningsForPeriod, getHoldingsValueData } from "client/lib/hooks/calculation/holdings";
import { computePerformance, type PerformanceWindow } from "client/lib/hooks/calculation/performance";
import { Account } from "client/lib/models/Account";
import {
  AccountDictionary,
  InvestmentTransactionDictionary,
  SecurityDictionary,
  TransactionDictionary,
} from "client/lib/models/Data";
import { InvestmentTransaction } from "client/lib/models/InvestmentTransaction";
import { Security } from "client/lib/models/miscellaneous";
import { readSnapshots } from "client/lib/models/read-snapshots";
import { Transaction } from "client/lib/models/Transaction";

type Row = Record<string, unknown>;

export interface Rows {
  accounts: Row[];
  transactions: Row[];
  investment_transactions: Row[];
  snapshots: Row[];
  securities: Row[];
}

export interface PerformanceView {
  /** Empty for every account. */
  accountIds: string[];
  window: PerformanceWindow;
  /** Milliseconds: the end of the period looked at. */
  viewEnd: number;
  /** Whether the benchmark's history has loaded. */
  benchmark: boolean;
}

export interface Case {
  /** Milliseconds: the moment both sides take as now. */
  now: number;
  rows: Rows;
  /** Each a start and end, in milliseconds. */
  periods: [number, number][];
  views: PerformanceView[];
}

/** mulberry32: a small seeded generator, so a failing case can be made again from its seed. */
const generator = (seed: number) => {
  let state = seed >>> 0;
  const next = () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const int = (min: number, max: number) => min + Math.floor(next() * (max - min + 1));
  const chance = (p: number) => next() < p;
  const pick = <T>(list: readonly T[]): T => list[int(0, list.length - 1)];
  return { next, int, chance, pick };
};

const pad = (n: number) => String(n).padStart(2, "0");
/** `YYYY-MM-DD` of the local day `months` months and some days from `from`. */
const dayAround = (from: Date, months: number, day: number) => {
  const date = new Date(from.getFullYear(), from.getMonth() + months, day);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
};

const CASH_SUBTYPES = ["deposit", "dividend", "interest", "withdrawal", "contribution", "qualified dividend", "transfer"];
const FEE_SUBTYPES = ["account fee", "management fee", "tax withheld", "fund fee", "miscellaneous fee"];
const OTHER_SUBTYPES = ["dividend reinvestment", "split", "merger", "adjustment", "send", "pending credit", "pending debit"];

/**
 * One random case: a few accounts with snapshots of every kind, trades and
 * cash movements in a handful of securities over about five years (some
 * from a plan statement, whose positions are derived), and the gaps the
 * models fill in: missing balances, null prices, cash-shaped holdings,
 * deleted snapshots, unknown accounts and securities.
 */
export const makeCase = (seed: number): Case => {
  const { next, int, chance, pick } = generator(seed);
  const now = new Date(int(2024, 2027), int(0, 11), int(1, 28), pick([0, 9, 12, 23]), int(0, 59), int(0, 59), int(0, 999));
  const someDay = (spread: number) => dayAround(now, int(-spread, Math.min(spread, 1)), int(1, 31));
  const money = () => (chance(0.1) ? 0 : Math.round((next() * 2000 - 1000) * 100) / 100);
  const positive = (max: number) => Math.round(next() * max * 100) / 100 + 0.01;
  const stamped = (day: string) => pick([day, day, `${day}T12:00:00.000Z`, `${day}T00:00:00`, `${day}T05:30:00.000Z`]);

  const accountIds = Array.from({ length: int(1, 4) }, (_, i) => `a${i}`);
  const accounts = accountIds.map((account_id) => {
    const row: Row = { account_id, name: account_id, type: pick(["investment", "depository", "credit"]) };
    switch (int(0, 4)) {
      case 0:
        break;
      case 1:
        row.balances = { available: money() };
        break;
      case 2:
        row.balances = { current: null };
        break;
      default:
        row.balances = { current: money(), available: null };
    }
    if (chance(0.7)) {
      const options: Row = {};
      for (const key of ["useSnapshots", "useHoldingSnapshots", "useTransactions"]) {
        if (chance(0.7)) options[key] = pick([true, true, false, null, 0, 1]);
      }
      row.graphOptions = options;
    }
    return row;
  });
  const someAccount = () => (chance(0.08) ? "a-missing" : pick(accountIds));

  const securityIds = Array.from({ length: int(1, 5) }, (_, i) => `s${i}`);
  const tickers = ["VOO", "AAPL", "CUR:USD", "QACDS", "VTI", null];
  const securities: Row[] = securityIds.map((security_id) => {
    const row: Row = { security_id, name: security_id, ticker_symbol: pick(tickers) };
    if (chance(0.8)) row.type = pick(["equity", "etf", "cash", "mutual fund", null]);
    if (chance(0.5)) row.is_cash_equivalent = pick([true, false, null]);
    return row;
  });
  if (chance(0.3)) securities.push({ name: "no id", ticker_symbol: "XYZ" });
  // A second VOO row, so the benchmark has to pick the preferred one.
  if (chance(0.5)) securities.push({ security_id: "voo-2", name: "VOO", ticker_symbol: "VOO", type: "etf" });
  const allSecurityIds = securities.map((s) => s.security_id).filter((id): id is string => typeof id === "string");
  const someSecurity = () => (chance(0.06) ? pick([null, "s-missing"]) : pick(allSecurityIds));

  // Holdings whose positions a plan statement's transactions derive.
  const planHoldings = new Set<string>();
  if (chance(0.5)) planHoldings.add(`${pick(accountIds)}\0${pick(allSecurityIds)}`);

  const spread = int(6, 60);
  let planIndex = 0;
  const investment_transactions = Array.from({ length: int(0, 40) }, (_, i) => {
    const account_id = someAccount();
    const security_id = someSecurity();
    const fromPlan = planHoldings.has(`${account_id}\0${security_id}`) && chance(0.8);
    const id = fromPlan ? `${PLAN_STATEMENT_ID_PREFIX}${String(planIndex++).padStart(32, "0")}` : `it${i}`;
    const row: Row = { investment_transaction_id: id, account_id, date: stamped(someDay(spread)) };
    if (security_id !== null || chance(0.5)) row.security_id = security_id;
    let type: string;
    let subtype: string;
    switch (int(0, 9)) {
      case 0:
      case 1:
      case 2:
        [type, subtype] = ["buy", pick(["buy", "buy", "dividend reinvestment", "contribution"])];
        break;
      case 3:
      case 4:
        [type, subtype] = ["sell", pick(["sell", "sell", "sell short"])];
        break;
      case 5:
      case 6:
        [type, subtype] = ["cash", pick(CASH_SUBTYPES)];
        break;
      case 7:
        [type, subtype] = ["fee", pick(FEE_SUBTYPES)];
        break;
      case 8:
        [type, subtype] = [pick(["transfer", "cancel"]), pick(["transfer", ...OTHER_SUBTYPES])];
        break;
      default:
        [type, subtype] = [pick(["buy", "sell", "cash", "fee", "transfer"]), pick(OTHER_SUBTYPES)];
    }
    if (!chance(0.05)) row.type = type;
    if (!chance(0.05)) row.subtype = subtype;
    const quantity = Math.round(next() * 50 * 1000) / 1000;
    if (!chance(0.05)) row.quantity = type === "sell" && chance(0.7) ? -quantity : chance(0.1) ? 0 : quantity;
    const price = pick([positive(500), positive(500), positive(500), 0, null, 1]);
    if (!chance(0.05)) row.price = price;
    const amount = typeof price === "number" ? Math.round(price * quantity * 100) / 100 : money();
    if (!chance(0.05)) row.amount = type === "sell" ? -amount : chance(0.2) ? -amount : amount;
    if (chance(0.3)) row.fees = pick([0, positive(10), null]);
    return row;
  });

  const transactions = Array.from({ length: int(0, 25) }, (_, i) => {
    const row: Row = { transaction_id: `t${i}`, account_id: someAccount(), date: someDay(spread), amount: money() };
    if (chance(0.3)) row.authorized_date = pick([someDay(spread), null, ""]);
    return row;
  });

  let snapshotIndex = 0;
  const snapshot = (day: string): Row => {
    const row: Row = { snapshot_id: `snap-${snapshotIndex++}`, date: stamped(day) };
    if (chance(0.06)) row.is_deleted = true;
    else if (chance(0.2)) row.is_deleted = false;
    return row;
  };
  const snapshots: Row[] = [];
  for (let i = int(0, 12); i > 0; i--) {
    const account: Row = { account_id: someAccount() };
    switch (int(0, 4)) {
      case 0:
        break;
      case 1:
        account.balances = { current: null, available: money() };
        break;
      case 2:
        account.balances = { available: money() };
        break;
      default:
        account.balances = { current: money() };
    }
    snapshots.push({ snapshot: snapshot(someDay(spread)), account });
  }
  for (let i = int(0, 25); i > 0; i--) {
    const security_id = pick(allSecurityIds);
    const quantity = chance(0.1) ? 0 : Math.round(next() * 80 * 1000) / 1000;
    const institution_price = pick([positive(400), positive(400), 1, 0, null]);
    const holding: Row = { account_id: someAccount(), security_id };
    if (!chance(0.05)) holding.quantity = quantity;
    if (!chance(0.05)) holding.institution_price = institution_price;
    if (!chance(0.1)) holding.institution_value = typeof institution_price === "number" ? institution_price * quantity : null;
    if (!chance(0.1)) holding.cost_basis = pick([positive(5000), positive(5000), 0, null]);
    if (chance(0.15)) holding.holding_id = pick(["", null, `h-${security_id}`]);
    snapshots.push({ snapshot: snapshot(someDay(spread)), holding });
  }
  for (let i = int(0, 30); i > 0; i--) {
    const security_id = pick(allSecurityIds);
    const ticker = securities.find((s) => s.security_id === security_id)?.ticker_symbol ?? null;
    const security: Row = { security_id, ticker_symbol: chance(0.9) ? ticker : pick(tickers) };
    if (!chance(0.05)) security.close_price = pick([positive(500), positive(500), null, 0]);
    snapshots.push({ snapshot: snapshot(someDay(spread)), security });
  }
  // Shuffle, as the API orders them by date across kinds.
  for (let i = snapshots.length - 1; i > 0; i--) {
    const j = int(0, i);
    [snapshots[i], snapshots[j]] = [snapshots[j], snapshots[i]];
  }

  const localTime = (day: string) => new LocalDate(day).getTime();
  const periods: [number, number][] = [
    [localTime(dayAround(now, -12, 1)), now.getTime()],
    [localTime(dayAround(now, -1, 15)), now.getTime()],
    [localTime(someDay(spread)), localTime(someDay(spread))],
  ];

  const views: PerformanceView[] = [];
  const monthEnd = (months: number) => new ViewDate("month", new LocalDate(dayAround(now, months, 15))).getEndDate().getTime();
  for (const window of ["1Y", "3Y", "All"] as const) {
    views.push({ accountIds, window, viewEnd: monthEnd(0), benchmark: true });
    views.push({ accountIds: [pick(accountIds)], window, viewEnd: monthEnd(pick([-24, -6, -1, 0, 1])), benchmark: chance(0.85) });
  }
  if (chance(0.3)) views.push({ accountIds: ["a-missing", ""], window: "All", viewEnd: monthEnd(0), benchmark: true });

  return {
    now: now.getTime(),
    rows: { accounts, transactions, investment_transactions, snapshots, securities },
    periods,
    views,
  };
};

const ROOT = path.resolve(import.meta.dir, "..");
let history: PriceRow[] | undefined;
/** The benchmark's committed daily closes, as the app loads them. */
export const benchmarkHistory = (): PriceRow[] =>
  (history ??= parsePriceHistory(readFileSync(path.join(ROOT, "src/client/public/static-data/voo_price_history.csv"), "utf8")));

const dictionary = <D extends Map<string, T>, T>(Ctor: new () => D, list: T[], key: (value: T) => string): D => {
  const result = new Ctor();
  list.forEach((value) => result.set(key(value), value));
  return result;
};

/**
 * What the app's calculations give for `testCase`. The caller sets the
 * clock to `testCase.now` first (`setSystemTime`): some of the app's
 * calculations read it from `new Date()`.
 */
export const run = (testCase: Case) => {
  const { rows } = testCase;
  const today = new Date(testCase.now);
  // Copies: the readers write into the rows they read.
  const copy = <T>(value: T): T => JSON.parse(JSON.stringify(value));
  const accounts = dictionary(AccountDictionary, copy(rows.accounts).map((r) => new Account(r as never)), (a) => a.id);
  const transactions = dictionary(TransactionDictionary, copy(rows.transactions).map((r) => new Transaction(r as never)), (t) => t.id);
  const investmentTransactions = dictionary(
    InvestmentTransactionDictionary,
    copy(rows.investment_transactions).map((r) => new InvestmentTransaction(r as never)),
    (t) => t.investment_transaction_id,
  );
  const securities = new SecurityDictionary();
  copy(rows.securities).forEach((s) => {
    if (s.security_id) securities.set(s.security_id as string, new Security(s as never));
  });
  const { accountSnapshots, holdingSnapshots: stored, securitySnapshots } = readSnapshots(
    copy(rows.snapshots) as unknown as JSONSnapshotData[],
    accounts,
  );
  const holdingSnapshots = withDerivedHoldingSnapshots(stored, investmentTransactions, today);

  const holdingSnapshotList = Array.from(holdingSnapshots.values()).map(({ snapshot, holding }) => [
    snapshot.snapshot_id,
    snapshot.date,
    holding.account_id,
    holding.security_id,
    holding.holding_id,
    holding.quantity,
    holding.cost_basis,
    holding.institution_price,
    holding.institution_value,
  ]);

  const balanceData = getBalanceData(accounts, accountSnapshots, holdingSnapshots, transactions, investmentTransactions);
  const balances = balanceData.getEntries().map(([id, history]) => [
    id,
    Object.entries(history.getData()),
    history.getRange()?.map((date) => date.getTime()) ?? null,
  ]);

  const holdingsValueData = getHoldingsValueData({ holdingSnapshots, securitySnapshots, securities, investmentTransactions });
  const holdings = holdingsValueData.getEntries().map(([id, history]) => [
    id,
    Object.entries(history.getData()).map(([month, s]) => [
      month,
      s.value,
      s.costBasis,
      s.quantity,
      s.price,
      s.security_id,
      s.account_id,
      s.costBasisInferred,
      s.isCash,
    ]),
  ]);

  const earnings = testCase.periods.map(([start, end]) => {
    const e = getEarningsForPeriod(holdingsValueData, new Date(start), new Date(end));
    return [
      e.holdings.map((h) => [
        h.holding_id,
        h.security_id,
        h.account_id,
        h.startValue,
        h.endValue,
        h.costBasis,
        h.costBasisInferred,
        h.unrealizedGain,
        h.periodReturn,
      ]),
      e.totalStartValue,
      e.totalEndValue,
      e.totalCostBasis,
      e.totalUnrealizedGain,
      e.totalPeriodReturn,
    ];
  });

  const performance = testCase.views.map((view) => {
    const p = computePerformance({
      accountIds: view.accountIds,
      holdingSnapshots,
      investmentTransactions,
      securitySnapshots,
      vooHistory: view.benchmark ? benchmarkHistory() : null,
      windowKey: view.window,
      viewEnd: new Date(view.viewEnd),
      today,
    });
    if (!p) return null;
    const divergent = (list: { security_id: string; deltaQty: number; deltaValue: number }[]) =>
      list.map((d) => [d.security_id, d.deltaQty, d.deltaValue]);
    return [
      p.windowStart,
      p.windowEnd,
      p.vStart,
      p.vEnd,
      p.flowCount,
      p.yearsInWindow,
      [p.mwr.status === "ok", p.mwr.annualized, p.mwr.cumulative],
      p.mwrGain,
      [p.twr.status === "ok", p.twr.annualized, p.twr.cumulative],
      p.benchmark ? [p.benchmark.cumulative, p.benchmark.annualized] : null,
      p.benchmarkGain,
      p.gapPct,
      p.gapPctAnnualized,
      p.gapDollars,
      p.suppressAnnualized,
      p.isClamped,
      [p.divergentSecurityCount, p.excludedValue, divergent(p.divergentSecurities)],
      [p.txnExcessSecurityCount, p.txnExcessValue, divergent(p.txnExcessSecurities)],
    ];
  });

  return {
    holdingSnapshots: holdingSnapshotList,
    balances,
    holdings,
    earnings,
    performance,
  };
};
