import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, screen } from "@testing-library/react";
import { ViewDate } from "client/common";
import { buildContext, renderWithContext, resetDom } from "test-render";
import { BalanceInfo } from "./BalanceInfo";

afterEach(() => {
  cleanup();
  resetDom();
});

const renderInfo = (viewDate: ViewDate) =>
  renderWithContext(
    <BalanceInfo
      balanceTotal={0}
      currencySymbol="$"
      donutData={[]}
      totalCredit={0}
      numberOfCredits={0}
      isShrunk={true}
    />,
    buildContext({ viewDate }),
  );

describe("BalanceInfo — what the change counts from", () => {
  test("a month or a year counts from the last one", () => {
    renderInfo(new ViewDate("month", new Date(2026, 0, 15)));
    expect(screen.getByText("from last month")).toBeDefined();
    cleanup();
    renderInfo(new ViewDate("year", new Date(2026, 0, 15)));
    expect(screen.getByText("from last year")).toBeDefined();
  });

  test("all time counts from when it began", () => {
    renderInfo(new ViewDate("all", undefined, new Date(2022, 2, 17)));
    expect(screen.getByText("since Mar 2022")).toBeDefined();
  });
});
