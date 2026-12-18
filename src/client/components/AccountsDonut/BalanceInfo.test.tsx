import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, screen } from "@testing-library/react";
import { Account, BalanceData, Calculations, Data } from "client";
import { ViewDate } from "client/common";
import { buildContext, renderWithContext, resetDom } from "test-render";
import { BalanceInfo } from "./BalanceInfo";

afterEach(() => {
  cleanup();
  resetDom();
});

const ACCOUNT_ID = "checking";
const BALANCE_NOW = 5000;
// The balance at the end of February 2022, the month before all time begins.
const BALANCE_BEFORE_START = 1000;

// One account, worth 5000 today and 1000 at the end of February 2022.
const renderInfo = (viewDate: ViewDate) => {
  const data = new Data();
  data.accounts.set(ACCOUNT_ID, new Account({ account_id: ACCOUNT_ID }));
  const balanceData = new BalanceData();
  balanceData.set(ACCOUNT_ID, new Date(), BALANCE_NOW);
  balanceData.set(ACCOUNT_ID, new Date(2022, 1, 28), BALANCE_BEFORE_START);
  const calculations = new Calculations({ balanceData });
  return renderWithContext(
    <BalanceInfo
      balanceTotal={BALANCE_NOW}
      currencySymbol="$"
      donutData={[{ id: ACCOUNT_ID, value: BALANCE_NOW }]}
      totalCredit={0}
      numberOfCredits={0}
      isShrunk={true}
    />,
    buildContext({ data, calculations, viewDate }),
  );
};

const change = () => document.querySelector(".BalanceInfo .Changes")?.textContent;

describe("BalanceInfo — what the change counts from", () => {
  test("a month or a year counts from the last one", () => {
    renderInfo(new ViewDate("month", new Date(2026, 0, 15)));
    expect(screen.getByText("from last month")).toBeDefined();
    cleanup();
    renderInfo(new ViewDate("year", new Date(2026, 0, 15)));
    expect(screen.getByText("from last year")).toBeDefined();
  });

  test("all time counts from the balance before it began", () => {
    renderInfo(new ViewDate("all", undefined, new Date(2022, 2, 17)));
    expect(screen.getByText("since Mar 2022")).toBeDefined();
    expect(change()).toBe("+$4,000.00");
  });
});
