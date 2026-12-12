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

const renderOnBudgetDetail = (ui: JSX.Element, screenType: ScreenType) => {
  const data = new Data();
  data.budgets.set("B", budget);
  const { router, calls } = buildRouter(PATH.BUDGET_DETAIL, new URLSearchParams("budget_id=B"));
  const result = renderWithContext(ui, buildContext({ data, router, screenType }));
  const bar = result.container.querySelector<HTMLElement>(".LabeledBar")!;
  return { bar, calls };
};

const opened = (calls: ReturnType<typeof buildRouter>["calls"]) =>
  calls.go.map((call) => `${call.path}?${call.params?.toString() ?? ""}`);

describe("bars on the budget page", () => {
  test("side by side, opening a section also opens its transactions", () => {
    const section = sectionFor("S1");
    const { bar, calls } = renderOnBudgetDetail(<SectionBar section={section} />, ScreenType.Wide);
    fireEvent.click(bar);
    expect(opened(calls)).toEqual([
      "budget-detail?budget_id=B&section_id=S1",
      "transactions?budget_id=B&section_id=S1",
    ]);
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
