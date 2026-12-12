import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, fireEvent } from "@testing-library/react";
import { Budget, Data, PATH, ScreenType, Section } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { BudgetBar } from "./BudgetBar";
import { SectionBar } from "./SectionBar";

afterEach(() => {
  cleanup();
  resetDom();
});

const budget = new Budget({ budget_id: "B", name: "Home" });
// Each test uses its own section: whether a section is open is kept in
// memory across renders, by section id.
const sectionFor = (section_id: string) => new Section({ section_id, budget_id: "B", name: "Bills" });

const renderOnBudgetDetail = (
  ui: JSX.Element,
  screenType: ScreenType,
  stack?: Parameters<typeof buildRouter>[2],
) => {
  const data = new Data();
  data.budgets.set("B", budget);
  const params = new URLSearchParams("budget_id=B");
  const { router, calls } = buildRouter(PATH.BUDGET_DETAIL, params, stack);
  const result = renderWithContext(ui, buildContext({ data, router, screenType }));
  const bar = result.container.querySelector<HTMLElement>(".LabeledBar")!;
  const openLabel = () => result.container.querySelector<HTMLElement>(".openLabel")!;
  return { bar, calls, openLabel };
};

const opened = (calls: ReturnType<typeof buildRouter>["calls"]) =>
  calls.go.map((call) => `${call.path}?${call.params?.toString() ?? ""}`);

describe("bars on the budget page", () => {
  test("side by side, opening a section opens its transactions and nothing else", () => {
    const section = sectionFor("S1");
    const { bar, calls } = renderOnBudgetDetail(<SectionBar section={section} />, ScreenType.Wide);
    fireEvent.click(bar);
    expect(opened(calls)).toEqual(["transactions?budget_id=B&section_id=S1"]);
  });

  test("side by side, closing a section puts the budget's list back where it showed", () => {
    const section = sectionFor("S3");
    const stack = [
      { id: "budget", path: PATH.BUDGET_DETAIL, search: "budget_id=B" },
      { id: "list", path: PATH.TRANSACTIONS, search: "budget_id=B&section_id=S3" },
    ];
    const { bar, calls, openLabel } = renderOnBudgetDetail(
      <SectionBar section={section} />,
      ScreenType.Wide,
      stack,
    );
    fireEvent.click(bar);
    fireEvent.click(openLabel());
    expect(opened(calls)).toEqual([
      "transactions?budget_id=B&section_id=S3",
      "transactions?budget_id=B",
    ]);
  });

  test("side by side, closing a section leaves panes it no longer shows", () => {
    const section = sectionFor("S4");
    const stack = [
      { id: "budget", path: PATH.BUDGET_DETAIL, search: "budget_id=B" },
      { id: "list", path: PATH.TRANSACTIONS, search: "budget_id=B&section_id=OTHER" },
    ];
    const { bar, calls, openLabel } = renderOnBudgetDetail(
      <SectionBar section={section} />,
      ScreenType.Wide,
      stack,
    );
    fireEvent.click(bar);
    fireEvent.click(openLabel());
    expect(opened(calls)).toEqual(["transactions?budget_id=B&section_id=S4"]);
  });

  test("on a phone, opening a section only opens it", () => {
    const section = sectionFor("S2");
    const { bar, calls } = renderOnBudgetDetail(<SectionBar section={section} />, ScreenType.Narrow);
    fireEvent.click(bar);
    expect(opened(calls)).toEqual(["budget-detail?budget_id=B&section_id=S2"]);
  });

  test("side by side, the budget's own bar opens the budget's transactions", () => {
    const { bar, calls } = renderOnBudgetDetail(<BudgetBar budget={budget} />, ScreenType.Wide);
    fireEvent.click(bar);
    expect(opened(calls)).toEqual(["transactions?budget_id=B"]);
  });

  test("on a phone, the budget's own bar does nothing on its own page", () => {
    const { bar, calls } = renderOnBudgetDetail(<BudgetBar budget={budget} />, ScreenType.Narrow);
    fireEvent.click(bar);
    expect(calls.go).toEqual([]);
  });
});
