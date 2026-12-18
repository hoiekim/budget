import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, screen } from "@testing-library/react";
import { Account, Data, PATH, Transaction, TransactionLabel } from "client";
import { ViewDate } from "client/common";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { TransactionsPage } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const ACCOUNT_ID = "account-1";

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

const NAMES = ["Gym 2022", "Gym 2024", "Gym January 2026"];

const setup = (viewDate: ViewDate) => {
  const data = new Data();
  data.accounts.set(ACCOUNT_ID, new Account({ account_id: ACCOUNT_ID, name: "Checking" }));
  [
    buildTransaction("t-2022", "2022-03-02", NAMES[0]),
    buildTransaction("t-2024", "2024-06-03", NAMES[1]),
    buildTransaction("t-2026", "2026-01-03", NAMES[2]),
  ].forEach((t) => data.transactions.set(t.transaction_id, t));
  const { router } = buildRouter(PATH.TRANSACTIONS);
  renderWithContext(<TransactionsPage />, buildContext({ data, router, viewDate }));
};

const shownNames = () => NAMES.filter((name) => screen.queryByText(name));

/** The years shown under the rows' dates, top to bottom. */
const shownYears = () =>
  Array.from(document.querySelectorAll(".authorized_date .smallText")).map((e) => e.textContent);

describe("TransactionsPage — all time", () => {
  it("lists every transaction since the first, each with its year", () => {
    setup(new ViewDate("all", undefined, new Date(2022, 2, 2)));

    expect(shownNames()).toEqual(NAMES);
    expect(shownYears()).toEqual(["2026", "2024", "2022"]);
  });

  it("a month lists only its own, with no years: the header names it", () => {
    setup(new ViewDate("month", new Date(2026, 0, 15)));

    expect(shownNames()).toEqual(["Gym January 2026"]);
    expect(shownYears()).toEqual([]);
  });
});
