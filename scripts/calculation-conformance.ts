/**
 * The TypeScript side of the check that the server's Rust copy of the
 * budget calculations (src/server/src/calculation/) gives the figures the
 * app's own (src/client/lib/hooks/calculation/budgets.ts) does.
 * `calculation-conformance.test.ts` makes random cases here, runs them
 * through both, and fails on any difference.
 *
 * A case's rows are shaped as the API gives them to the app. What each side
 * prints, as `run` below builds it:
 *
 * - `histories`: every budget-like's months as `getBudgetData` leaves them,
 *   in the order they were made (sums depend on it);
 * - `capacities`: each budget and section capacity's children totals
 *   (`getCapacityData`), by the capacity's place;
 * - `views`: for each view date, every budget-like's capacity,
 *   `getSummary` figures and `getBarFigures` (the bar's left, over and
 *   rolled line), as the budget bars read them.
 */
import { LocalDate, MAX_FLOAT, ViewDate, type TransferPair } from "client/common";
import { getBarFigures } from "client/lib/hooks/calculation/bar";
import { getBudgetData, getCapacityData } from "client/lib/hooks/calculation/budgets";
import { Account } from "client/lib/models/Account";
import { Budget } from "client/lib/models/Budget";
import { Category } from "client/lib/models/Category";
import {
  AccountDictionary,
  BudgetDictionary,
  CategoryDictionary,
  SectionDictionary,
  SplitTransactionDictionary,
  TransactionDictionary,
  TransferDictionary,
  globalData,
} from "client/lib/models/Data";
import { Section } from "client/lib/models/Section";
import { SplitTransaction } from "client/lib/models/SplitTransaction";
import { Transaction } from "client/lib/models/Transaction";

type Row = Record<string, unknown>;

export interface Rows {
  transactions: Row[];
  split_transactions: Row[];
  accounts: Row[];
  budgets: Row[];
  sections: Row[];
  categories: Row[];
  transfers: Row[];
}

export interface View {
  interval: "month" | "year";
  date: string;
}

export interface Case {
  /** Milliseconds: the moment both sides take as now. */
  now: number;
  rows: Rows;
  views: View[];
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

/** One random case: a few budgets, an account or two hidden or unlabeled, and a mix of sorted, unsorted, split and transfer transactions over two years. */
export const makeCase = (seed: number): Case => {
  const { next, int, chance, pick } = generator(seed);
  const now = new Date(int(2024, 2027), int(0, 11), int(1, 28), pick([0, 9, 12, 23]), int(0, 59), int(0, 59), int(0, 999));
  const someDay = (spread: number) => dayAround(now, int(-spread, spread), int(1, 31));
  const amount = () => (chance(0.1) ? 0 : Math.round((next() * 1000 - 500) * 100) / 100);

  let capacityIndex = 0;
  const capacities = () => {
    if (chance(0.1)) return pick([null, undefined, []]);
    return Array.from({ length: int(1, 3) }, () => {
      const capacity: Row = {
        month: pick([amount(), amount(), amount(), 0, MAX_FLOAT, -MAX_FLOAT]),
        is_synced: chance(0.3),
      };
      if (!chance(0.1)) capacity.capacity_id = `cap-${capacityIndex++}`;
      const from = int(0, 3);
      if (from === 1) capacity.active_from = null;
      // As the app and the connector store it, or as a bare day.
      else if (from >= 2) capacity.active_from = chance(0.5) ? `${someDay(30)}T00:00:00` : someDay(30);
      return capacity;
    });
  };
  const budgetLike = (row: Row): Row => {
    const capacityList = capacities();
    if (capacityList !== undefined) row.capacities = capacityList;
    if (chance(0.6)) row.roll_over = true;
    else if (chance(0.5)) row.roll_over = false;
    if (chance(0.75)) row.roll_over_start_date = someDay(30);
    return row;
  };

  const budgetIds = Array.from({ length: int(1, 3) }, (_, i) => `b${i}`);
  const budgets = budgetIds.map((budget_id) => budgetLike({ budget_id, name: budget_id }));
  const sections: Row[] = [];
  const categories: Row[] = [];
  for (const budget_id of [...budgetIds, "b-missing"]) {
    for (let i = int(0, 3); i > 0; i--) {
      const section_id = `s${sections.length}`;
      sections.push(budgetLike({ section_id, budget_id, name: section_id }));
      for (let j = int(0, 3); j > 0; j--) {
        const category_id = `c${categories.length}`;
        categories.push(budgetLike({ category_id, section_id, name: category_id }));
      }
    }
  }
  if (chance(0.3)) categories.push(budgetLike({ category_id: "c-orphan", section_id: "s-missing" }));
  const categoryIds = [...categories.map((c) => c.category_id as string), "c-missing"];

  const accounts: Row[] = [
    { account_id: "a0", hide: false, label: { budget_id: pick(budgetIds) } },
    { account_id: "a1", hide: true, label: { budget_id: pick(budgetIds) } },
    { account_id: "a2", hide: false, label: { budget_id: null } },
    { account_id: "a3", hide: null, label: { budget_id: pick([...budgetIds, "b-missing"]) } },
  ];
  // A split whose transaction is gone takes the default account, "Unknown",
  // and today as its date.
  if (chance(0.5)) accounts.push({ account_id: "Unknown", hide: false, label: { budget_id: pick(budgetIds) } });

  const label = (): Row => {
    switch (int(0, 6)) {
      case 0:
        return {};
      case 1:
      case 2:
        return { category_id: pick(categoryIds), category_confidence: 1, budget_id: chance(0.3) ? pick(budgetIds) : null };
      case 3:
        return { category_id: pick(categoryIds), category_confidence: pick([0.5, 0.9, 0]) };
      case 4:
        return { category_id: null, category_confidence: 1 };
      case 5:
        return { budget_id: pick([...budgetIds, "b-missing", ""]) };
      default:
        return { category_id: pick(categoryIds), category_confidence: null, budget_id: pick(budgetIds) };
    }
  };

  const transactions = Array.from({ length: int(0, 60) }, (_, i) => {
    const row: Row = {
      transaction_id: `t${i}`,
      account_id: pick(["a0", "a0", "a1", "a2", "a3", "a-missing"]),
      date: someDay(24),
      amount: amount(),
      source: chance(0.15) ? "manual" : "plaid",
      label: label(),
    };
    if (chance(0.3)) row.authorized_date = pick([someDay(24), null, ""]);
    return row;
  });
  const transactionIds = transactions.map((t) => t.transaction_id as string);
  const someTransaction = () => (transactionIds.length && !chance(0.15) ? pick(transactionIds) : "t-missing");

  const split_transactions = Array.from({ length: int(0, 15) }, (_, i) => ({
    split_transaction_id: `st${i}`,
    transaction_id: someTransaction(),
    account_id: "a0",
    amount: amount(),
    label: label(),
  }));

  const transfers = Array.from({ length: int(0, 5) }, (_, i) => ({
    pair_id: `p${i}`,
    status: pick(["confirmed", "confirmed", "suggested"]),
    transactions: [{ transaction_id: someTransaction() }, { transaction_id: someTransaction() }],
  }));

  const views: View[] = [];
  for (const months of [-13, -2, -1, 0, 1, 2, 3, 7, 14]) {
    if (months === 0 || months === 1 || chance(0.6)) views.push({ interval: "month", date: dayAround(now, months, 15) });
  }
  for (const years of [-1, 0, 1]) views.push({ interval: "year", date: dayAround(now, years * 12, 15) });

  return {
    now: now.getTime(),
    rows: { transactions, split_transactions, accounts, budgets, sections, categories, transfers },
    views,
  };
};

const dictionary = <D extends Map<string, T>, T>(Ctor: new () => D, list: T[], key: (value: T) => string): D => {
  const result = new Ctor();
  list.forEach((value) => result.set(key(value), value));
  return result;
};

/**
 * What the app's calculations give for `testCase`. The caller sets the
 * clock to `testCase.now` first (`setSystemTime`): the app reads it from
 * `new Date()`.
 */
export const run = (testCase: Case) => {
  const { rows } = testCase;
  const transactions = dictionary(TransactionDictionary, rows.transactions.map((r) => new Transaction(r as never)), (t) => t.id);
  const splitTransactions = dictionary(
    SplitTransactionDictionary,
    rows.split_transactions.map((r) => new SplitTransaction(r as never)),
    (s) => s.id,
  );
  const accounts = dictionary(AccountDictionary, rows.accounts.map((r) => new Account(r as never)), (a) => a.id);
  const budgets = dictionary(BudgetDictionary, rows.budgets.map((r) => new Budget(r as never)), (b) => b.id);
  const sections = dictionary(SectionDictionary, rows.sections.map((r) => new Section(r as never)), (s) => s.id);
  const categories = dictionary(CategoryDictionary, rows.categories.map((r) => new Category(r as never)), (c) => c.id);
  const transfers = new TransferDictionary(rows.transfers.map((p) => [(p as unknown as TransferPair).pair_id, p as unknown as TransferPair]));

  // Splits read their parent, and budget-likes their children, from here.
  globalData.transactions = transactions;
  globalData.sections = sections;
  globalData.categories = categories;

  const { budgetData } = getBudgetData(transactions, splitTransactions, accounts, budgets, sections, categories, transfers);
  const histories = budgetData.getEntries().map(([id, history]) => [
    id,
    Object.entries(history.getData()).map(([key, s]) => [
      key,
      s.sorted_amount,
      s.unsorted_amount,
      s.number_of_unsorted_items,
      s.rolled_over_amount,
    ]),
  ]);

  const capacityData = getCapacityData(budgets, sections, categories);
  const capacities = [...budgets.values(), ...sections.values()].map((family) => [
    family.id,
    family.capacities.map((capacity) => {
      const summary = capacityData.get(capacity.id);
      return [summary.children_total, summary.grand_children_total];
    }),
  ]);

  const families = [...budgets.values(), ...sections.values(), ...categories.values()];
  const views = testCase.views.map(({ interval, date }) => {
    const viewDate = new ViewDate(interval, new LocalDate(date));
    const figures = families.map((family) => {
      const capacity = family.getActiveAmount(viewDate.getEndDate(), interval);
      const s = budgetData.getSummary(family, viewDate);
      const bar = getBarFigures(family, viewDate, s);
      return [
        family.id,
        capacity,
        s.sorted_amount,
        s.unsorted_amount,
        s.number_of_unsorted_items,
        s.rolled_over_amount,
        [bar.capacity, bar.isInfinite, bar.isIncome, bar.total, bar.leftover, bar.isOver, bar.rolled ?? null],
      ];
    });
    return [interval, date, figures];
  });

  return { histories, capacities, views };
};
