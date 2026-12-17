import { afterEach, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import { Budget, Calculations, Capacity, Data, PATH } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { BudgetDetailPage } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const MISSING_ID = "budget-that-does-not-exist";

const renderDetailPage = (data: Data, budgetId: string) => {
  const { router, calls } = buildRouter(
    PATH.BUDGET_DETAIL,
    new URLSearchParams({ budget_id: budgetId }),
  );
  renderWithContext(<BudgetDetailPage />, buildContext({ data, router }));
  return { calls };
};

describe("BudgetDetailPage — missing budget", () => {
  it("renders a not-found state with a way back instead of an empty body", async () => {
    const { calls } = renderDetailPage(new Data(), MISSING_ID);

    expect(screen.getByText("This budget no longer exists.")).toBeTruthy();
    // The empty wrapper the page used to render has no interactive content.
    expect(document.querySelector(".BudgetDetailPage")?.children.length).toBe(1);

    const backButton = screen.getByRole("button", { name: "Back to Budgets" });
    await act(async () => {
      fireEvent.click(backButton);
    });

    expect(calls.go).toHaveLength(1);
    expect(calls.go[0].path).toBe(PATH.BUDGETS);
  });

  it("does not show the not-found state for a budget that exists", () => {
    const data = new Data();
    data.budgets.set(
      "budget-under-view",
      new Budget({
        budget_id: "budget-under-view",
        name: "Groceries",
        capacities: [new Capacity({ month: 500 })],
      }),
    );

    renderDetailPage(data, "budget-under-view");

    expect(screen.queryByText("This budget no longer exists.")).toBeNull();
    expect(document.querySelector(".BudgetDetail")).toBeTruthy();
  });
});

describe("BudgetDetailPage — unsorted transactions", () => {
  const groceries = () =>
    new Budget({
      budget_id: "budget-under-view",
      name: "Groceries",
      capacities: [new Capacity({ month: 500 })],
    });

  it("says everything is sorted as plain text, not as a disabled button", () => {
    const data = new Data();
    data.budgets.set("budget-under-view", groceries());
    renderDetailPage(data, "budget-under-view");

    const row = screen.getByText("All transactions are sorted");
    expect(row.tagName).toBe("DIV");
    expect(screen.queryByRole("button", { name: /unsorted/ })).toBeNull();
  });

  it("opens the budget's unsorted transactions from the row that counts them", async () => {
    const data = new Data();
    data.budgets.set("budget-under-view", groceries());
    const calculations = new Calculations();
    // The test context's view month is January 2026.
    calculations.budgetData.set("budget-under-view", new Date(2026, 0, 15), {
      number_of_unsorted_items: 3,
    });
    const { router, calls } = buildRouter(
      PATH.BUDGET_DETAIL,
      new URLSearchParams({ budget_id: "budget-under-view" }),
    );
    renderWithContext(<BudgetDetailPage />, buildContext({ data, router, calculations }));

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "3 unsorted transactions" }));
    });
    expect(calls.go[0].path).toBe(PATH.TRANSACTIONS);
    expect(calls.go[0].params?.toString()).toBe(
      "transactions_type=unsorted&budget_id=budget-under-view",
    );
  });

  it("opens the budget's settings from the card's row under the unsorted one", () => {
    const data = new Data();
    data.budgets.set("budget-under-view", groceries());
    const { calls } = renderDetailPage(data, "budget-under-view");

    const edit = screen.getByRole("button", { name: "Edit Budget" });
    // The card's last row, after the unsorted one; the bar itself has no button.
    const rows = [...document.querySelectorAll(".summary > .summaryRow")];
    expect(rows.map((row) => row.textContent)).toEqual([
      "All transactions are sorted",
      "Edit Budget",
    ]);
    expect(rows[1]).toBe(edit);
    expect(document.querySelector(".summary > .LabeledBar button")).toBeNull();

    fireEvent.click(edit);
    expect(calls.go[0].path).toBe(PATH.BUDGET_CONFIG);
    expect(calls.go[0].params?.toString()).toBe("budget_id=budget-under-view");
  });
});
