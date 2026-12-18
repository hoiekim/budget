import { afterEach, describe, expect, test } from "bun:test";
import { cleanup } from "@testing-library/react";
import { Account, BalanceData, Calculations, Data } from "client";
import { AccountType } from "client/common/lib/plaid-enums";
import { ViewDate } from "client/common";
import { buildContext, renderWithContext, resetDom } from "test-render";
import { Balance } from "./Balance";

afterEach(() => {
  cleanup();
  resetDom();
});

// A checking account worth 5000 today and 1000 at the end of February 2022.
const renderBalance = (viewDate: ViewDate) => {
  const account = new Account({ account_id: "checking", type: AccountType.Depository });
  const data = new Data();
  data.accounts.set(account.id, account);
  const balanceData = new BalanceData();
  balanceData.set(account.id, new Date(), 5000);
  balanceData.set(account.id, new Date(2022, 1, 28), 1000);
  const calculations = new Calculations({ balanceData });
  renderWithContext(<Balance account={account} />, buildContext({ data, calculations, viewDate }));
};

const change = () => document.querySelector(".Balance .Changes")?.textContent;

describe("Balance — an account row's change", () => {
  test("in all time, the change runs from the balance before all time began", () => {
    renderBalance(new ViewDate("all", undefined, new Date(2022, 2, 17)));
    expect(change()).toBe("+$4,000.00");
  });
});
