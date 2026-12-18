import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, screen } from "@testing-library/react";
import { Account, Data, PATH, RecurringDictionary, Transaction, TransactionLabel } from "client";
import type { JSONTransaction, Recurring } from "client/common";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { TransactionsPage } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const ACCOUNT_ID = "account-1";
const RECURRING_ID = "recurring-1";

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

// The test context views January 2026. The recurring has a charge in it and
// two from earlier years; the coffee in the same month is in no recurring.
const setup = (params: Record<string, string> = {}) => {
  const data = new Data();
  data.accounts.set(ACCOUNT_ID, new Account({ account_id: ACCOUNT_ID, name: "Checking" }));
  const members = [
    buildTransaction("rent-2022", "2022-03-02", "Rent March 2022"),
    buildTransaction("rent-2024", "2024-06-03", "Rent June 2024"),
    buildTransaction("rent-2026", "2026-01-03", "Rent January 2026"),
  ];
  const coffee = buildTransaction("coffee", "2026-01-10", "Coffee January 2026");
  [...members, coffee].forEach((t) => data.transactions.set(t.transaction_id, t));
  const recurring: Recurring = {
    recurring_id: RECURRING_ID,
    merchant_key: "rent",
    merchant_name: "Rent",
    cadence: "monthly",
    is_income: false,
    status: "confirmed",
    transactions: members as unknown as JSONTransaction[],
  };
  data.recurrings = new RecurringDictionary([[RECURRING_ID, recurring]]);

  const { router } = buildRouter(PATH.TRANSACTIONS, new URLSearchParams(params));
  renderWithContext(<TransactionsPage />, buildContext({ data, router }));
};

/** The years shown under the rows' dates, top to bottom. */
const shownYears = () =>
  Array.from(document.querySelectorAll(".authorized_date .smallText")).map((e) => e.textContent);

const shownNames = () =>
  ["Rent March 2022", "Rent June 2024", "Rent January 2026", "Coffee January 2026"].filter(
    (name) => screen.queryByText(name),
  );

describe("TransactionsPage — one recurring's transactions", () => {
  it("lists every charge in the recurring, from every date, and nothing else", () => {
    setup({ recurring_id: RECURRING_ID });

    expect(shownNames()).toEqual(["Rent March 2022", "Rent June 2024", "Rent January 2026"]);
    expect(screen.getByRole("heading", { level: 3 }).textContent).toBe("Rent · All Dates");
    // Newest first, each with its year: the list spans more than one.
    expect(shownYears()).toEqual(["2026", "2024", "2022"]);
  });

  it("without a recurring, shows the month in view", () => {
    setup();

    expect(shownNames()).toEqual(["Rent January 2026", "Coffee January 2026"]);
    expect(screen.queryByRole("heading", { level: 3 })).toBeNull();
    expect(shownYears()).toEqual([]);
  });

  it("says the recurring has no transactions when it no longer exists", () => {
    setup({ recurring_id: "gone" });

    expect(shownNames()).toEqual([]);
    expect(screen.getByText("No transactions in this recurring.")).toBeDefined();
  });
});
