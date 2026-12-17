import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, fireEvent } from "@testing-library/react";
import { LocalDate } from "client/common";
import { Budget, Calculations, Capacity, Category, Data, PATH, ScreenType, Section } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { BudgetBar } from "./BudgetBar";
import { CategoryBar } from "./CategoryBar";
import { SectionBar } from "./SectionBar";

afterEach(() => {
  cleanup();
  resetDom();
});

const budget = new Budget({ budget_id: "B", name: "Home" });
const sectionFor = (section_id: string) => new Section({ section_id, budget_id: "B", name: "Bills" });

const renderOnBudgetDetail = (
  ui: JSX.Element,
  screenType: ScreenType,
  stack?: Parameters<typeof buildRouter>[2],
  data = new Data(),
) => {
  data.budgets.set("B", budget);
  const params = new URLSearchParams("budget_id=B");
  const { router, calls } = buildRouter(PATH.BUDGET_DETAIL, params, stack);
  const result = renderWithContext(ui, buildContext({ data, router, screenType }));
  const bar = result.container.querySelector<HTMLElement>(".LabeledBar")!;
  const title = result.container.querySelector<HTMLElement>(".sectionTitle")!;
  return { bar, title, calls, container: result.container };
};

const opened = (calls: ReturnType<typeof buildRouter>["calls"]) =>
  calls.go.map((call) => `${call.path}?${call.params?.toString() ?? ""}`);

describe("bars on the budget page", () => {
  test("a section shows its categories without being opened", () => {
    const data = new Data();
    data.sections.set("S1", sectionFor("S1"));
    data.categories.set("C1", new Category({ category_id: "C1", section_id: "S1", name: "Rent" }));
    data.categories.set("C2", new Category({ category_id: "C2", section_id: "S1", name: "Power" }));
    data.categories.set("C3", new Category({ category_id: "C3", section_id: "OTHER", name: "Gas" }));
    const { container } = renderOnBudgetDetail(
      <SectionBar section={data.sections.get("S1")!} />,
      ScreenType.Narrow,
      undefined,
      data,
    );
    expect(container.querySelector(".sectionTitle")?.textContent).toBe("Bills");
    const names = Array.from(container.querySelectorAll(".LabeledBar .label")).map(
      (e) => e.textContent,
    );
    expect(names).toEqual(["Rent", "Power"]);
  });

  test("a section without categories says so", () => {
    const { container } = renderOnBudgetDetail(
      <SectionBar section={sectionFor("S2")} />,
      ScreenType.Narrow,
    );
    expect(container.querySelector(".noCategories")?.textContent).toBe(
      "No categories in this section yet.",
    );
  });

  test("a section shows its name only: no totals, and no edit or reorder buttons", () => {
    const { container } = renderOnBudgetDetail(
      <SectionBar section={sectionFor("S3")} />,
      ScreenType.Wide,
    );
    // No category either, so no bar at all: the section has none of its own.
    expect(container.querySelector(".LabeledBar")).toBeNull();
    expect(container.querySelector('button[aria-label^="Edit"]')).toBeNull();
  });

  test("side by side, a section's name opens its transactions beside the page", () => {
    const { title, calls } = renderOnBudgetDetail(
      <SectionBar section={sectionFor("S4")} />,
      ScreenType.Wide,
    );
    fireEvent.click(title);
    fireEvent.click(title);
    // Each click opens the same list: there is nothing to fold.
    expect(opened(calls)).toEqual([
      "transactions?budget_id=B&section_id=S4",
      "transactions?budget_id=B&section_id=S4",
    ]);
  });

  test("on a phone, a section's name opens its transactions too", () => {
    const { title, calls } = renderOnBudgetDetail(
      <SectionBar section={sectionFor("S5")} />,
      ScreenType.Narrow,
    );
    fireEvent.click(title);
    expect(opened(calls)).toEqual(["transactions?budget_id=B&section_id=S5"]);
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
    // Nor does it look clickable.
    expect(bar.classList.contains("clickable")).toBe(false);
  });

  test("on its own page, the budget's bar has no edit button: the page has a row for it", () => {
    const { bar } = renderOnBudgetDetail(<BudgetBar budget={budget} />, ScreenType.Narrow);
    expect(bar.querySelector("button")).toBeNull();
  });

  test("a rolled-over amount sits on the title row, right of the name and amount", () => {
    const travel = new Budget({
      budget_id: "T",
      name: "Travel",
      roll_over: true,
      roll_over_start_date: new LocalDate("2025-06-01"),
      capacities: [new Capacity({ month: 650 })],
    });
    const data = new Data();
    data.budgets.set("T", travel);
    const calculations = new Calculations();
    // The test context's view month is January 2026.
    calculations.budgetData.set("T", new Date(2026, 0, 15), { rolled_over_amount: -875 });
    const { router } = buildRouter(PATH.BUDGETS, new URLSearchParams());
    const { container } = renderWithContext(
      <BudgetBar budget={travel} onSetOrder={() => {}} />,
      buildContext({ data, router, calculations }),
    );

    const title = container.querySelector(".LabeledBar > .title")!;
    // Name and amount, then the rolled-over amount: the list's rows have no
    // reorder handle or edit button beside it.
    expect([...title.children].map((e) => e.className)).toEqual(["name", "rolled"]);
    expect(title.querySelector(".rolled")?.textContent).toBe("+$875\u00a0rolled over");
    // The amount at the size of the bar's other amounts; only the words after it are smaller.
    expect(title.querySelector(".rolled > .smallText")?.textContent).toBe("\u00a0rolled over");
    expect(title.querySelector(".capacity")?.classList.contains("smallText")).toBe(false);
    expect(container.querySelector(".statusBarWithText .rolled")).toBeNull();
  });

  test("spending past a limit is in red, earning past an income target is not", () => {
    const { router } = buildRouter(PATH.BUDGETS, new URLSearchParams());
    const overOf = (budget_id: string, month: number, sorted_amount: number) => {
      const budget = new Budget({ budget_id, name: budget_id, capacities: [new Capacity({ month })] });
      const data = new Data();
      data.budgets.set(budget_id, budget);
      const calculations = new Calculations();
      calculations.budgetData.set(budget_id, new Date(2026, 0, 15), { sorted_amount });
      const { container } = renderWithContext(
        <BudgetBar budget={budget} />,
        buildContext({ data, router, calculations }),
      );
      const left = container.querySelector(".infoText > div:last-child")!;
      return { text: left.textContent, isRed: left.classList.contains("over") };
    };
    expect(overOf("Spent", 500, 600)).toEqual({ text: "$100\u00a0over", isRed: true });
    expect(overOf("Earned", -5000, -6000)).toEqual({ text: "$1,000\u00a0over", isRed: false });
  });

  test("a category always opens its own transactions, even from an old link that named it", () => {
    const data = new Data();
    data.budgets.set("B", budget);
    data.sections.set("S6", sectionFor("S6"));
    const category = new Category({ category_id: "C", section_id: "S6", name: "Rent" });
    const params = new URLSearchParams("budget_id=B&category_id=C");
    const { router, calls } = buildRouter(PATH.BUDGET_DETAIL, params);
    const result = renderWithContext(
      <CategoryBar category={category} />,
      buildContext({ data, router, screenType: ScreenType.Wide }),
    );
    fireEvent.click(result.container.querySelector<HTMLElement>(".LabeledBar")!);
    expect(opened(calls)).toEqual(["transactions?budget_id=B&category_id=C"]);
  });
});
