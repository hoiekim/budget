import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, screen } from "@testing-library/react";
import { Account, Data, PATH, RecurringDictionary, Transaction, TransactionLabel } from "client";
import { ViewDate, type JSONTransaction, type Recurring } from "client/common";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { TransactionsPage } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const ACCOUNT_ID = "account-1";
const RECURRING_ID = "recurring-1";
const IN_RECURRING = { transactions_type: "recurring", recurring_id: RECURRING_ID };

const buildTransaction = (transaction_id: string, date: string, name: string) =>
  new Transaction({
    transaction_id,
    account_id: ACCOUNT_ID,
    amount: 30,
    date,
    authorized_date: date,
    iso_currency_code: "USD",
    merchant_name: name,
    name,
    label: new TransactionLabel(),
  });

// The test context views January 2026 unless a test passes its own period.
// The rent recurring has a charge in that month, two in 2024 and one in 2022.
// In January 2026 there is also a charge of another recurring, and a coffee
// in no recurring.
const setup = (params: Record<string, string> = {}, viewDate?: ViewDate) => {
  const data = new Data();
  data.accounts.set(ACCOUNT_ID, new Account({ account_id: ACCOUNT_ID, name: "Checking" }));
  const members = [
    buildTransaction("rent-2022", "2022-03-02", "Rent March 2022"),
    buildTransaction("rent-2024-06", "2024-06-03", "Rent June 2024"),
    buildTransaction("rent-2024-07", "2024-07-02", "Rent July 2024"),
    buildTransaction("rent-2026", "2026-01-03", "Rent January 2026"),
  ];
  const streaming = buildTransaction("streaming", "2026-01-05", "Streaming January 2026");
  const coffee = buildTransaction("coffee", "2026-01-10", "Coffee January 2026");
  [...members, streaming, coffee].forEach((t) => data.transactions.set(t.transaction_id, t));
  const buildRecurring = (recurring_id: string, name: string, transactions: Transaction[]) => ({
    recurring_id,
    merchant_key: name.toLowerCase(),
    merchant_name: name,
    cadence: "monthly" as const,
    is_income: false,
    status: "confirmed" as const,
    transactions: transactions as unknown as JSONTransaction[],
  });
  const recurrings: [string, Recurring][] = [
    [RECURRING_ID, buildRecurring(RECURRING_ID, "Rent", members)],
    ["recurring-2", buildRecurring("recurring-2", "Streaming", [streaming])],
  ];
  data.recurrings = new RecurringDictionary(recurrings);

  const { router, calls } = buildRouter(PATH.TRANSACTIONS, new URLSearchParams(params));
  const context = buildContext({ data, router, ...(viewDate && { viewDate }) });
  renderWithContext(<TransactionsPage />, context);
  return { routerCalls: calls };
};

const shownNames = () =>
  [
    "Rent March 2022",
    "Rent June 2024",
    "Rent July 2024",
    "Rent January 2026",
    "Streaming January 2026",
    "Coffee January 2026",
  ].filter((name) => screen.queryByText(name));

const titleButton = () => screen.getByRole("heading", { level: 2 }).querySelector("button")!;
const subtitle = () => screen.queryByRole("heading", { level: 3 });

describe("TransactionsPage — one recurring's transactions", () => {
  it("shows the recurring's charges in the month in view, titled by the recurring", () => {
    setup(IN_RECURRING);

    expect(shownNames()).toEqual(["Rent January 2026"]);
    expect(titleButton().textContent).toBe("Recurring");
    expect(subtitle()?.textContent).toBe("Rent");
  });

  it("follows the period picker: a year in view shows that year's charges", () => {
    setup(IN_RECURRING, new ViewDate("year", new Date(2024, 0, 1)));

    expect(shownNames()).toEqual(["Rent June 2024", "Rent July 2024"]);
  });

  it("without a recurring, shows every transaction in the month in view", () => {
    setup();

    expect(shownNames()).toEqual([
      "Rent January 2026",
      "Streaming January 2026",
      "Coffee January 2026",
    ]);
    expect(titleButton().textContent).toBe("All Transactions");
    expect(subtitle()).toBeNull();
  });

  it("says the recurring no longer exists when its id finds none", () => {
    setup({ transactions_type: "recurring", recurring_id: "gone" });

    expect(shownNames()).toEqual([]);
    expect(screen.getByText("This recurring no longer exists.")).toBeDefined();
  });

  it("says the period is empty when the recurring has no charge in it", () => {
    setup(IN_RECURRING, new ViewDate("month", new Date(2026, 1, 1)));

    expect(shownNames()).toEqual([]);
    expect(screen.getByText("No transactions in this period.")).toBeDefined();
    expect(screen.queryByText("This recurring no longer exists.")).toBeNull();
    expect(subtitle()?.textContent).toBe("Rent");
  });

  it("picking All Transactions leaves the recurring's view", () => {
    const { routerCalls } = setup(IN_RECURRING);

    fireEvent.click(titleButton());
    fireEvent.click(screen.getByText("All Transactions"));

    expect(routerCalls.go).toHaveLength(1);
    expect(routerCalls.go[0].params?.toString()).toBe("");
  });

  it("picking another type leaves the recurring's view too", () => {
    const { routerCalls } = setup(IN_RECURRING);

    fireEvent.click(titleButton());
    fireEvent.click(screen.getByText("Expenses"));

    expect(routerCalls.go).toHaveLength(1);
    expect(routerCalls.go[0].params?.toString()).toBe("transactions_type=expenses%2Crecurring");
  });
});
