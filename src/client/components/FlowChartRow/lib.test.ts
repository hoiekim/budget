// Run with: bun test --preload ./scripts/test-preload.ts lib.test.ts
import { describe, test, expect } from "bun:test";
import { InvestmentTransactionType, InvestmentTransactionSubtype } from "client/common/lib/plaid-enums";

import { LocalDate, ViewDate } from "client/common";
import { getSankeyData, getVerticalLines, SankeyColumn } from "./lib";
import {
  BudgetDictionary,
  SectionDictionary,
  CategoryDictionary,
  TransactionDictionary,
  InvestmentTransactionDictionary,
  SplitTransactionDictionary,
  TransferDictionary,
  globalData,
} from "../../lib/models/Data";
import { Account } from "../../lib/models/Account";
import { Budget } from "../../lib/models/Budget";
import { Section } from "../../lib/models/Section";
import { Category } from "../../lib/models/Category";
import { Transaction } from "../../lib/models/Transaction";
import { InvestmentTransaction } from "../../lib/models/InvestmentTransaction";
import { SplitTransaction } from "../../lib/models/SplitTransaction";
import type { TransferPair } from "client/common";

// Fixed month so the viewDate span covers every fixture transaction.
const DATE = "2026-03-15";
const viewDate = new ViewDate("month", new LocalDate(DATE));

// Two independent budget→section→category trees so a split child can be
// re-labeled to a DIFFERENT budget than its parent.
const makeWorld = () => {
  const budgetA = new Budget({ name: "Budget A" });
  const sectionA = new Section({ budget_id: budgetA.id, name: "Section A" });
  const categoryA = new Category({ section_id: sectionA.id, name: "Category A" });
  const budgetB = new Budget({ name: "Budget B" });
  const sectionB = new Section({ budget_id: budgetB.id, name: "Section B" });
  const categoryB = new Category({ section_id: sectionB.id, name: "Category B" });
  const account = new Account({ account_id: "acc-1", label: { budget_id: budgetA.id } });

  const budgets = new BudgetDictionary();
  budgets.set(budgetA.id, budgetA);
  budgets.set(budgetB.id, budgetB);
  const sections = new SectionDictionary();
  sections.set(sectionA.id, sectionA);
  sections.set(sectionB.id, sectionB);
  const categories = new CategoryDictionary();
  categories.set(categoryA.id, categoryA);
  categories.set(categoryB.id, categoryB);

  return {
    budgetA, sectionA, categoryA,
    budgetB, sectionB, categoryB,
    account, budgets, sections, categories,
  };
};

const findBudget = (column: SankeyColumn, id: string) => column.find((row) => row.id === id);

const emptyInvestments = new InvestmentTransactionDictionary();
const noTransfers = new TransferDictionary();

const makeConfirmedPair = (transaction_ids: string[]): TransferDictionary => {
  const dict = new TransferDictionary();
  const pair: TransferPair = {
    pair_id: "test-pair",
    status: "confirmed",
    transactions: transaction_ids.map((id) => ({ transaction_id: id }) as never),
  };
  dict.set(pair.pair_id, pair);
  return dict;
};

describe("getSankeyData — split re-labeling", () => {
  test("split child re-labeled to a different budget is attributed to that budget, not the parent's", () => {
    const w = makeWorld();

    // Parent: 100 expense under Budget A's category, confirmed.
    const parent = new Transaction({
      account_id: w.account.id,
      transaction_id: "tx-parent",
      amount: 100,
      date: DATE,
      label: { budget_id: w.budgetA.id, category_id: w.categoryA.id, category_confidence: 1 },
    });
    const transactions = new TransactionDictionary();
    transactions.set(parent.id, parent);

    // Split child: 30 re-labeled to Budget B's category.
    const child = new SplitTransaction({
      split_transaction_id: "split-1",
      transaction_id: "tx-parent",
      account_id: w.account.id,
      amount: 30,
      label: { budget_id: w.budgetB.id, category_id: w.categoryB.id, category_confidence: 1 },
    });
    const splitTransactions = new SplitTransactionDictionary();
    splitTransactions.set(child.id, child);

    // SplitTransaction.toTransaction() resolves the parent from the module
    // `globalData` singleton, so the child leg only re-attributes when the
    // parent is present there.
    globalData.transactions.set(parent.id, parent);
    try {
      const { graphData, tableData } = getSankeyData(
        [w.account],
        transactions,
        emptyInvestments,
        splitTransactions,
        w.budgets,
        w.sections,
        w.categories,
        viewDate,
        noTransfers,
      );

      // graphData = [col1 incomeSections, col2 incomeBudgets, col3 total,
      //              col4 expenseBudgets, col5 expenseSections]
      const expenseBudgets = graphData[3];
      // Parent budget gets amount - children = 100 - 30 = 70 (was 100 before fix).
      expect(findBudget(expenseBudgets, w.budgetA.id)?.amount).toBe(70);
      // Child budget gets the re-labeled 30 (was absent before fix).
      expect(findBudget(expenseBudgets, w.budgetB.id)?.amount).toBe(30);
      // Grand total is unchanged — the money is counted once, just re-distributed.
      expect(tableData.expense).toBe(100);
    } finally {
      globalData.transactions = new TransactionDictionary();
    }
  });

  test("a plain transaction with no splits keeps its full amount on its own budget", () => {
    const w = makeWorld();
    const tx = new Transaction({
      account_id: w.account.id,
      transaction_id: "tx-1",
      amount: 80,
      date: DATE,
      label: { budget_id: w.budgetA.id, category_id: w.categoryA.id, category_confidence: 1 },
    });
    const transactions = new TransactionDictionary();
    transactions.set(tx.id, tx);

    const { graphData, tableData } = getSankeyData(
      [w.account],
      transactions,
      emptyInvestments,
      new SplitTransactionDictionary(),
      w.budgets,
      w.sections,
      w.categories,
      viewDate,
      noTransfers,
    );

    expect(findBudget(graphData[3], w.budgetA.id)?.amount).toBe(80);
    expect(tableData.expense).toBe(80);
  });

  test("a confirmed-transfer parent and its split children are both excluded", () => {
    const w = makeWorld();
    const parent = new Transaction({
      account_id: w.account.id,
      transaction_id: "tx-parent",
      amount: 100,
      date: DATE,
      label: { budget_id: w.budgetA.id, category_id: w.categoryA.id, category_confidence: 1 },
    });
    const transactions = new TransactionDictionary();
    transactions.set(parent.id, parent);

    const child = new SplitTransaction({
      split_transaction_id: "split-1",
      transaction_id: "tx-parent",
      account_id: w.account.id,
      amount: 30,
      label: { budget_id: w.budgetB.id, category_id: w.categoryB.id, category_confidence: 1 },
    });
    const splitTransactions = new SplitTransactionDictionary();
    splitTransactions.set(child.id, child);

    globalData.transactions.set(parent.id, parent);
    try {
      const { tableData } = getSankeyData(
        [w.account],
        transactions,
        emptyInvestments,
        splitTransactions,
        w.budgets,
        w.sections,
        w.categories,
        viewDate,
        makeConfirmedPair(["tx-parent"]),
      );
      // Whole family excluded: no income, no expense.
      expect(tableData.expense).toBe(0);
      expect(tableData.income).toBe(0);
    } finally {
      globalData.transactions = new TransactionDictionary();
    }
  });
});

describe("getSankeyData — a section links only to its own budget", () => {
  type Row = { labelBudget?: "A" | "B"; category?: "A" | "B"; confidence?: number; amount: number };
  const run = (rows: Row[]) => {
    const w = makeWorld();
    const transactions = new TransactionDictionary();
    rows.forEach(({ labelBudget, category = "A", confidence = 1, amount }, i) => {
      const tx = new Transaction({
        account_id: w.account.id,
        transaction_id: `tx-${i}`,
        amount,
        date: DATE,
        label: {
          budget_id: labelBudget && (labelBudget === "A" ? w.budgetA.id : w.budgetB.id),
          category_id: category === "A" ? w.categoryA.id : w.categoryB.id,
          category_confidence: confidence,
        },
      });
      transactions.set(tx.id, tx);
    });
    const { graphData } = getSankeyData(
      [w.account],
      transactions,
      emptyInvestments,
      new SplitTransactionDictionary(),
      w.budgets,
      w.sections,
      w.categories,
      viewDate,
      noTransfers,
    );
    return { w, graphData };
  };

  const linkedAmounts = (budgetColumn: SankeyColumn, sectionColumn: SankeyColumn) =>
    budgetColumn.map((budget) => ({
      id: budget.id,
      amount: budget.amount,
      linked: sectionColumn
        .filter((section) => section.next === budget.id)
        .reduce((sum, section) => sum + section.amount, 0),
    }));

  test("an expense labeled with another budget still flows through its category's budget", () => {
    const { w, graphData } = run([
      { labelBudget: "A", amount: 80 },
      { labelBudget: "B", amount: 20 },
    ]);
    expect(graphData[4].map(({ id, next, amount }) => ({ id, next, amount }))).toEqual([
      { id: w.sectionA.id, next: w.budgetA.id, amount: 100 },
    ]);
    expect(linkedAmounts(graphData[3], graphData[4])).toEqual([
      { id: w.budgetA.id, amount: 100, linked: 100 },
    ]);
  });

  test("an income labeled with another budget still flows through its category's budget", () => {
    const { w, graphData } = run([
      { labelBudget: "A", amount: -80 },
      { labelBudget: "B", amount: -20 },
    ]);
    expect(graphData[0].map(({ id, next, amount }) => ({ id, next, amount }))).toEqual([
      { id: w.sectionA.id, next: w.budgetA.id, amount: 100 },
    ]);
    expect(linkedAmounts(graphData[1], graphData[0])).toEqual([
      { id: w.budgetA.id, amount: 100, linked: 100 },
    ]);
  });

  test("an unconfirmed suggestion from another budget flows through the suggested section's budget", () => {
    // The account's fallback budget is A; the suggested category belongs to B.
    const { w, graphData } = run([{ category: "B", confidence: 0.99, amount: 50 }]);
    expect(graphData[4].map(({ id, next, amount }) => ({ id, next, amount }))).toEqual([
      { id: w.sectionB.id, next: w.budgetB.id, amount: 50 },
    ]);
    expect(linkedAmounts(graphData[3], graphData[4])).toEqual([
      { id: w.budgetB.id, amount: 50, linked: 50 },
    ]);
  });
});

const INV_ACCT = "inv-acc-1";
const invViewDate = new ViewDate("month", new LocalDate("2026-02-15")); // Feb 2026
const invAccount = new Account({ account_id: INV_ACCT, name: "Brokerage" });

// `quantity` is intentionally varied in sign across tests to prove the
// polarity is derived from `type`, not from the stored sign of quantity.
const mkInvestment = (
  type: InvestmentTransactionType,
  quantity: number,
  price: number,
): InvestmentTransaction =>
  new InvestmentTransaction({
    account_id: INV_ACCT,
    type,
    subtype: InvestmentTransactionSubtype.Buy,
    quantity,
    price,
    amount: price * quantity,
    date: "2026-02-15",
  });

const buildInvDicts = (itxns: InvestmentTransaction[], txns: Transaction[] = []) => {
  const investmentTransactions = new InvestmentTransactionDictionary();
  itxns.forEach((t) => investmentTransactions.set(t.id, t));
  const transactions = new TransactionDictionary();
  txns.forEach((t) => transactions.set(t.id, t));
  return {
    investmentTransactions,
    transactions,
    budgets: new BudgetDictionary(),
    sections: new SectionDictionary(),
    categories: new CategoryDictionary(),
  };
};

const runInv = (d: ReturnType<typeof buildInvDicts>) =>
  getSankeyData(
    [invAccount],
    d.transactions,
    d.investmentTransactions,
    new SplitTransactionDictionary(),
    d.budgets,
    d.sections,
    d.categories,
    invViewDate,
    noTransfers,
  );

describe("getSankeyData — investment transactions are skipped (internal moves)", () => {
  // Investment transactions are internal household moves between user-owned
  // cash and user-owned equity, not external cash flow. The cash-side
  // counterpart (the wire from checking to brokerage) is a regular
  // `transactions` row that already represents the household cash flow.
  // Counting BOTH the cash-side row and the investment-side row in Sankey
  // double-counts every dollar moved into or out of brokerage. Verified
  // against real account data: investment Buys appeared on BOTH the
  // cash-side (a brokerage-funding wire labeled under a "Transfers" budget
  // — Sankey doesn't honor budget-name semantics, so it counts as expense)
  // AND the invest-side, producing a spurious deficit that contradicted the
  // Accounts donut's balance Δ for the same month. Skipping investment txns
  // brings the two views into reconciliation modulo market appreciation.
  // See issue 564 for the cross-table transfer-detection follow-up that
  // would surface the cash-side wires as confirmed-transfer halves and let
  // Sankey attribute investment activity per-budget.
  test("a BUY is skipped (no contribution to expense or income)", () => {
    const { tableData } = runInv(buildInvDicts([mkInvestment(InvestmentTransactionType.Buy, 10, 100)]));
    expect(tableData.expense).toBe(0);
    expect(tableData.income).toBe(0);
  });

  test("a SELL is skipped (no contribution to expense or income)", () => {
    const { tableData } = runInv(buildInvDicts([mkInvestment(InvestmentTransactionType.Sell, -8, 100)]));
    expect(tableData.expense).toBe(0);
    expect(tableData.income).toBe(0);
  });

  test("mixed buys + sells contribute nothing to Sankey flow", () => {
    const { tableData, graphData } = runInv(
      buildInvDicts([
        mkInvestment(InvestmentTransactionType.Buy, 10, 100),
        mkInvestment(InvestmentTransactionType.Sell, -8, 100),
      ]),
    );
    expect(tableData.expense).toBe(0);
    expect(tableData.income).toBe(0);
    expect(graphData.every((col) => col.length === 0)).toBe(true);
  });

  test("a non-buy/sell investment type (transfer/cash/fee/dividend) is skipped — same as before", () => {
    const { tableData, graphData } = runInv(
      buildInvDicts([mkInvestment(InvestmentTransactionType.Transfer, 4875, 1)]),
    );
    expect(tableData.income).toBe(0);
    expect(tableData.expense).toBe(0);
    expect(graphData.every((col) => col.length === 0)).toBe(true);
  });

  test("regular transactions keep their convention (positive amount = expense)", () => {
    const regular = new Transaction({
      transaction_id: "t-reg",
      account_id: INV_ACCT,
      amount: 50,
      date: "2026-02-10",
      authorized_date: "2026-02-10",
    });
    const { tableData } = runInv(buildInvDicts([], [regular]));
    expect(tableData.expense).toBe(50);
    expect(tableData.income).toBe(0);
  });
});

describe("getSankeyData — budget_ids whitelist filter", () => {
  // Build the world ONCE per test so the random ids on budgets/account
  // line up across the fixture construction and the assertions.
  const setup = () => {
    const w = makeWorld();
    const txnA = new Transaction({
      account_id: w.account.id,
      transaction_id: "tx-a",
      amount: 100,
      date: DATE,
      label: { budget_id: w.budgetA.id, category_id: w.categoryA.id, category_confidence: 1 },
    });
    const txnB = new Transaction({
      account_id: w.account.id,
      transaction_id: "tx-b",
      amount: 200,
      date: DATE,
      label: { budget_id: w.budgetB.id, category_id: w.categoryB.id, category_confidence: 1 },
    });
    const transactions = new TransactionDictionary();
    transactions.set(txnA.id, txnA);
    transactions.set(txnB.id, txnB);
    const run = (budget_ids: string[]) =>
      getSankeyData(
        [w.account],
        transactions,
        emptyInvestments,
        new SplitTransactionDictionary(),
        w.budgets,
        w.sections,
        w.categories,
        viewDate,
        noTransfers,
        budget_ids,
      );
    return { w, run };
  };

  test("empty whitelist = no filter (all budgets included)", () => {
    const { w, run } = setup();
    const { tableData, graphData } = run([]);
    expect(tableData.expense).toBe(300);
    expect(findBudget(graphData[3], w.budgetA.id)?.amount).toBe(100);
    expect(findBudget(graphData[3], w.budgetB.id)?.amount).toBe(200);
  });

  test("whitelist with only Budget A excludes Budget B's transaction", () => {
    const { w, run } = setup();
    const { tableData, graphData } = run([w.budgetA.id]);
    expect(tableData.expense).toBe(100);
    expect(findBudget(graphData[3], w.budgetA.id)?.amount).toBe(100);
    expect(findBudget(graphData[3], w.budgetB.id)).toBeUndefined();
  });

  test("whitelist with only Budget B excludes Budget A's transaction", () => {
    const { w, run } = setup();
    const { tableData, graphData } = run([w.budgetB.id]);
    expect(tableData.expense).toBe(200);
    expect(findBudget(graphData[3], w.budgetB.id)?.amount).toBe(200);
    expect(findBudget(graphData[3], w.budgetA.id)).toBeUndefined();
  });

  test("whitelist with a non-matching id excludes all", () => {
    const { run } = setup();
    const { tableData, graphData } = run(["non-existent-budget-id"]);
    expect(tableData.expense).toBe(0);
    expect(tableData.income).toBe(0);
    expect(graphData.every((col) => col.length === 0)).toBe(true);
  });

  test("empty whitelist includes unsorted (no-budget-label) transactions", () => {
    const w = makeWorld();
    // An unlabeled transaction on an account whose own label.budget_id is
    // unset → effective budget_id falls through to the "Unknown" sentinel.
    const unlabeledAccount = new Account({ account_id: "acc-unlabeled" });
    const txn = new Transaction({
      account_id: unlabeledAccount.id,
      transaction_id: "tx-unlabeled",
      amount: 42,
      date: DATE,
    });
    const transactions = new TransactionDictionary();
    transactions.set(txn.id, txn);
    const { tableData } = getSankeyData(
      [unlabeledAccount],
      transactions,
      emptyInvestments,
      new SplitTransactionDictionary(),
      w.budgets,
      w.sections,
      w.categories,
      viewDate,
      noTransfers,
      [],
    );
    expect(tableData.expense).toBe(42);
  });

  test('whitelist with "Unknown" sentinel includes unsorted txns only', () => {
    const w = makeWorld();
    const unlabeledAccount = new Account({ account_id: "acc-unlabeled" });
    const unlabeledTxn = new Transaction({
      account_id: unlabeledAccount.id,
      transaction_id: "tx-unlabeled",
      amount: 42,
      date: DATE,
    });
    const labeledTxn = new Transaction({
      account_id: w.account.id,
      transaction_id: "tx-labeled",
      amount: 100,
      date: DATE,
      label: { budget_id: w.budgetA.id, category_id: w.categoryA.id, category_confidence: 1 },
    });
    const transactions = new TransactionDictionary();
    transactions.set(unlabeledTxn.id, unlabeledTxn);
    transactions.set(labeledTxn.id, labeledTxn);
    const { tableData } = getSankeyData(
      [unlabeledAccount, w.account],
      transactions,
      emptyInvestments,
      new SplitTransactionDictionary(),
      w.budgets,
      w.sections,
      w.categories,
      viewDate,
      noTransfers,
      ["Unknown"],
    );
    expect(tableData.expense).toBe(42);
  });
});

describe("getVerticalLines — the gap share is capped (#826)", () => {
  const col = (n: number, amount = 10): SankeyColumn =>
    Array.from({ length: n }, (_, i) => ({ id: `r${i}`, name: `Row ${i}`, amount }));

  const barCoverage = (lines: { start: number; end: number }[]) =>
    lines.reduce((sum, { start, end }) => sum + (start - end), 0);

  const gapTotal = (lines: { start: number; end: number }[]) =>
    lines.slice(1).reduce((sum, line, i) => sum + (lines[i]!.end - line.start), 0);

  const assertNoInversions = (lines: { start: number; end: number }[]) => {
    for (const { start, end } of lines) {
      expect(start).toBeGreaterThanOrEqual(end);
      expect(end).toBeGreaterThanOrEqual(0);
    }
    expect(lines[0]!.start).toBeLessThanOrEqual(1);
  };

  test("up to 10 gaps the layout is unchanged (3% per gap)", () => {
    const lines = getVerticalLines(col(11), 10);
    expect(lines).toHaveLength(11);
    expect(lines[0]!.end - lines[1]!.start).toBeCloseTo(0.03, 10);
    expect(barCoverage(lines)).toBeCloseTo(0.7, 10);
    assertNoInversions(lines);
  });

  test("23 gaps leave the bars 70% of the height instead of 31%", () => {
    // The issue's measured case: 24 rows on the Year interval.
    const lines = getVerticalLines(col(24), 23);
    expect(lines).toHaveLength(24);
    assertNoInversions(lines);
    expect(barCoverage(lines)).toBeCloseTo(0.7, 6);
    expect(gapTotal(lines)).toBeCloseTo(0.3, 6);
  });

  test("40 gaps cannot invert a line, with uneven amounts", () => {
    const uneven: SankeyColumn = Array.from({ length: 41 }, (_, i) => ({
      id: `r${i}`,
      name: `Row ${i}`,
      amount: 41 - i,
    }));
    const lines = getVerticalLines(uneven, 40);
    expect(lines).toHaveLength(41);
    assertNoInversions(lines);
    expect(barCoverage(lines)).toBeCloseTo(0.7, 6);
    expect(gapTotal(lines)).toBeCloseTo(0.3, 6);
  });

  test("a single row takes the full height", () => {
    expect(getVerticalLines(col(1), 0)).toEqual([{ start: 1, end: 0 }]);
  });
});
