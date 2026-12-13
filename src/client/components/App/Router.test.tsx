import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { cleanup, fireEvent } from "@testing-library/react";
import { PATH, PaneStack, ScreenType, Status, scrollMemory } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import Router from "./Router";

afterEach(() => {
  cleanup();
  resetDom();
});

const route = (id: string, path: PATH, search = "") => ({ id, path, search });
const budgets = route("g", PATH.BUDGETS);
const transactions = route("c", PATH.TRANSACTIONS);
const accounts = route("a", PATH.ACCOUNTS);

/** `incoming` makes the router slide that page in on top of `stack`. */
const phoneWith = (stack: PaneStack, hiddenRight = 0, incoming?: PATH) => {
  const top = stack[stack.length - 1];
  const { router, calls } = buildRouter(top.path, new URLSearchParams(top.search), stack);
  router.hiddenRight = hiddenRight;
  if (incoming) {
    router.transition = {
      ...router.transition,
      incomingPath: incoming,
      transitioning: true,
      direction: "forward",
    };
  }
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

  test("each arrow is named after the page next to the one on screen", () => {
    const { container } = renderWithContext(
      <Router />,
      phoneWith([budgets, transactions, accounts], 2).context,
    );
    const forward = container.querySelector(".currentPage button.paneForward")!;
    expect(forward.getAttribute("aria-label")).toBe("Show Transactions");
  });

  test("a page shown by the arrow gets a router of its own", () => {
    const missing = route("b", PATH.BUDGET_DETAIL, "budget_id=missing");
    const { context, calls } = phoneWith([budgets, missing, transactions], 1);
    const { getByText } = renderWithContext(<Router />, context);
    fireEvent.click(getByText("Back to Budgets"));
    expect(calls.go).toHaveLength(1);
    expect(calls.go[0].source).toBe("b");
  });

  test("each page keeps its scroll position, also when it was left by opening a page", () => {
    const scrollTo = spyOn(window, "scrollTo");
    Object.defineProperty(window, "scrollY", { configurable: true, value: 210 });
    try {
      // The router saved the list's place when the user opened a page from it.
      scrollMemory.set("budgets", 640);
      const stack = [budgets, transactions];
      const { getByLabelText, rerenderWithContext } = renderWithContext(
        <Router />,
        phoneWith(stack).context,
      );
      fireEvent.click(getByLabelText("Show Budgets"));
      expect(scrollMemory.get("transactions")).toBe(210);
      scrollTo.mockClear();
      rerenderWithContext(phoneWith(stack, 1).context);
      expect(scrollTo).toHaveBeenLastCalledWith(0, 640);

      fireEvent.click(getByLabelText("Show Transactions"));
      expect(scrollMemory.get("budgets")).toBe(210);
      rerenderWithContext(phoneWith(stack).context);
      expect(scrollTo).toHaveBeenLastCalledWith(0, 210);
    } finally {
      scrollTo.mockRestore();
      Object.defineProperty(window, "scrollY", { configurable: true, value: 0 });
      scrollMemory.clear();
    }
  });

  test("a page sliding out keeps the height of its toolbar, which the arriving page takes", () => {
    const { container, rerenderWithContext } = renderWithContext(
      <Router />,
      phoneWith([budgets, transactions]).context,
    );
    rerenderWithContext(phoneWith([budgets, transactions, accounts], 0, PATH.ACCOUNTS).context);
    const leaving = container.querySelector(".currentPage")!;
    const spacer = leaving.querySelector(":scope > .pageToolbar")!;
    expect(spacer.getAttribute("aria-hidden")).toBe("true");
    expect(spacer.childElementCount).toBe(0);
    const arriving = container.querySelector(".nextPage > .pageToolbar")!;
    expect(arriving.querySelector("button.paneBack")!.getAttribute("aria-label")).toBe(
      "Show Transactions",
    );
  });

  test("a lone page sliding out has no toolbar to keep", () => {
    const { container, rerenderWithContext } = renderWithContext(
      <Router />,
      phoneWith([budgets]).context,
    );
    rerenderWithContext(phoneWith([budgets, transactions], 0, PATH.TRANSACTIONS).context);
    expect(container.querySelector(".currentPage > .pageToolbar")).toBeNull();
    expect(container.querySelector(".nextPage > .pageToolbar")).not.toBeNull();
  });
});
