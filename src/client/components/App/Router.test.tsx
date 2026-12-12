import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, fireEvent } from "@testing-library/react";
import { PATH, PaneStack, ScreenType, Status } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import Router from "./Router";

afterEach(() => {
  cleanup();
  resetDom();
});

const route = (id: string, path: PATH, search = "") => ({ id, path, search });
const budgets = route("g", PATH.BUDGETS);
const transactions = route("c", PATH.TRANSACTIONS);

const phoneWith = (stack: PaneStack, hiddenRight = 0) => {
  const top = stack[stack.length - 1];
  const { router, calls } = buildRouter(top.path, new URLSearchParams(top.search), stack);
  router.hiddenRight = hiddenRight;
  const status = new Status();
  status.isInit = true;
  const context = buildContext({
    router,
    status,
    screenType: ScreenType.Narrow,
    user: { user_id: "u-1", username: "alice" },
  });
  return { context, calls };
};

describe("Router on a phone", () => {
  test("the newest page shows, with a back button above it for the page before", () => {
    const { context, calls } = phoneWith([budgets, transactions]);
    const { container, getByLabelText } = renderWithContext(<Router />, context);
    const page = container.querySelector(".currentPage")!;
    expect(page.querySelector(".TransactionsPage")).not.toBeNull();
    expect(page.querySelector(".BudgetsPage")).toBeNull();
    expect(page.querySelector("button.paneForward")).toBeNull();

    fireEvent.click(getByLabelText("Show Budgets"));
    expect(calls.setHiddenRight).toEqual([1]);
    expect(calls.back).toBe(0);
  });

  test("a lone page has no toolbar", () => {
    const { context } = phoneWith([budgets]);
    const { container } = renderWithContext(<Router />, context);
    expect(container.querySelector(".pageToolbar")).toBeNull();
  });

  test("the back button shows the page before; forward brings the newer one back", () => {
    const { context } = phoneWith([budgets, transactions]);
    const { container, getByLabelText, rerenderWithContext } = renderWithContext(
      <Router />,
      context,
    );
    getByLabelText("Show Budgets").focus();
    fireEvent.click(getByLabelText("Show Budgets"));
    const revealed = phoneWith([budgets, transactions], 1);
    rerenderWithContext(revealed.context);

    const page = container.querySelector(".currentPage")!;
    expect(page.querySelector(".BudgetsPage")).not.toBeNull();
    expect(page.querySelector(".TransactionsPage")).toBeNull();
    expect(page.querySelector("button.paneBack")).toBeNull();
    // At the first page focus moves to the button still there.
    expect(document.activeElement).toBe(getByLabelText("Show Transactions"));

    fireEvent.click(getByLabelText("Show Transactions"));
    expect(revealed.calls.setHiddenRight).toEqual([0]);
  });
});
