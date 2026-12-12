import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { act, cleanup, fireEvent } from "@testing-library/react";
import { PATH, PaneStack, ScreenType } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { Panes } from "./Panes";

const originalWidth = window.innerWidth;
const setWidth = (width: number) => {
  Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
};

beforeEach(() => setWidth(1300));
afterEach(() => {
  cleanup();
  resetDom();
  setWidth(originalWidth);
});

const route = (id: string, path: PATH, search = "") => ({ id, path, search });
const accounts = route("a", PATH.ACCOUNTS);
const budgets = route("g", PATH.BUDGETS);
const config = route("c", PATH.TRANSACTIONS);
const dashboard = route("d", PATH.DASHBOARD);

const contextWith = (stack: PaneStack, hiddenRight = 0) => {
  const { router, calls } = buildRouter(stack[stack.length - 1].path);
  router.stack = stack;
  router.hiddenRight = hiddenRight;
  return { context: buildContext({ router, screenType: ScreenType.Wide }), calls };
};

const sections = (container: HTMLElement) =>
  [...container.querySelectorAll<HTMLElement>("main.Panes > section.Pane")];
const labels = (container: HTMLElement) => sections(container).map((s) => s.getAttribute("aria-label"));

describe("Panes", () => {
  test("shows as many of the last pages as fit, each with its own close button", () => {
    setWidth(1300); // three panes
    const { context, calls } = contextWith([budgets, accounts, config, dashboard]);
    const { container, getByLabelText } = renderWithContext(<Panes />, context);
    expect(labels(container)).toEqual(["Accounts", "Transactions", "Dashboard"]);

    fireEvent.click(getByLabelText("Close Transactions"));
    expect(calls.closePane).toEqual(["c"]);
  });

  test("a lone page has no close button and the transactions list beside it does", () => {
    const { context, calls } = contextWith([accounts]);
    const { container, queryByLabelText, getByLabelText } = renderWithContext(<Panes />, context);
    expect(labels(container)).toEqual(["Accounts", "Transactions"]);
    expect(queryByLabelText("Close Accounts")).toBeNull();

    fireEvent.click(getByLabelText("Close Transactions"));
    expect(calls.closePane).toEqual(["a-companion"]);
  });

  test("the pane count follows the window width", () => {
    setWidth(900); // two panes
    const { context } = contextWith([budgets, accounts, config, dashboard]);
    const { container } = renderWithContext(<Panes />, context);
    expect(labels(container)).toEqual(["Transactions", "Dashboard"]);

    act(() => {
      setWidth(1700); // four panes
      window.dispatchEvent(new Event("resize"));
    });
    expect(labels(container)).toEqual(["Budgets", "Accounts", "Transactions", "Dashboard"]);
  });

  test("a closing pane stays, out of reach, until it has slid away", async () => {
    const { context } = contextWith([budgets, accounts, config]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    expect(labels(container)).toEqual(["Budgets", "Accounts", "Transactions"]);

    const next = contextWith([budgets, config]).context;
    rerenderWithContext(next);
    const leaving = sections(container).find((s) => s.dataset.pane === "a")!;
    expect(labels(container)).toEqual(["Budgets", "Accounts", "Transactions"]);
    expect(leaving.classList.contains("leaving")).toBe(true);
    expect(leaving.hasAttribute("inert")).toBe(true);
    expect(leaving.getAttribute("aria-hidden")).toBe("true");
    expect(leaving.querySelector("button.paneClose")).toBeNull();

    await act(() => new Promise((resolve) => setTimeout(resolve, 350)));
    expect(labels(container)).toEqual(["Budgets", "Transactions"]);
  });

  test("a pane that changed in place slides out showing its newest page", () => {
    const { context } = contextWith([budgets, config]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    const unsorted = route("c", PATH.TRANSACTIONS, "transactions_type=unsorted");
    rerenderWithContext(contextWith([budgets, unsorted]).context);
    rerenderWithContext(contextWith([budgets]).context);
    const leaving = sections(container).find((s) => s.dataset.pane === "c")!;
    expect(leaving.classList.contains("leaving")).toBe(true);
    expect(leaving.textContent).toContain("Unsorted");
  });

  test("a pane pushed out on the left slides out at the left", () => {
    setWidth(900); // two panes
    const { context } = contextWith([budgets, accounts]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    rerenderWithContext(contextWith([budgets, accounts, config]).context);
    const [first, second, third] = sections(container);
    expect(first.dataset.pane).toBe("g");
    expect(first.classList.contains("leaving")).toBe(true);
    expect(first.classList.contains("anchorEnd")).toBe(true);
    expect(second.dataset.pane).toBe("a");
    expect(third.dataset.pane).toBe("c");
    expect(third.classList.contains("anchorEnd")).toBe(false);
  });

  test("starting over swaps every pane at once", () => {
    const { context } = contextWith([accounts, config]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    rerenderWithContext(contextWith([budgets]).context);
    expect(labels(container)).toEqual(["Budgets", "Transactions"]);
  });

  test("focus moves into a page the user opened from a pane", () => {
    const { context } = contextWith([budgets, accounts]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    const scrollOf = (key: string) =>
      container.querySelector<HTMLElement>(`section[data-pane="${key}"] .paneScroll`)!;
    scrollOf("a").focus();
    rerenderWithContext(contextWith([budgets, accounts, config]).context);
    expect(document.activeElement).toBe(scrollOf("c"));
  });

  test("focus moves to the nearest open pane when the focused pane closes", () => {
    const { context } = contextWith([budgets, accounts, config]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    const scrollOf = (key: string) =>
      container.querySelector<HTMLElement>(`section[data-pane="${key}"] .paneScroll`)!;
    scrollOf("a").focus();
    rerenderWithContext(contextWith([budgets, config]).context);
    expect(document.activeElement).toBe(scrollOf("c"));
  });

  test("a pane that slid out comes back where the user left it", async () => {
    setWidth(900); // two panes
    const { context } = contextWith([budgets, accounts]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    const scrollOf = (key: string) =>
      container.querySelector<HTMLElement>(`section[data-pane="${key}"] .paneScroll`);
    scrollOf("g")!.scrollTop = 120;

    rerenderWithContext(contextWith([budgets, accounts, config]).context);
    await act(() => new Promise((resolve) => setTimeout(resolve, 350)));
    expect(scrollOf("g")).toBeNull();

    rerenderWithContext(contextWith([budgets, accounts]).context);
    expect(scrollOf("g")!.scrollTop).toBe(120);
  });

  describe("the pane back button", () => {
    test("sits in the leftmost pane only while a page is hidden left of it", () => {
      setWidth(900); // two panes
      const { context, calls } = contextWith([budgets, accounts, config]);
      const { container, getByLabelText } = renderWithContext(<Panes />, context);
      const [left, right] = sections(container);
      expect(left.querySelector("button.paneBack")).not.toBeNull();
      expect(right.querySelector("button.paneBack")).toBeNull();
      expect(container.querySelector("button.paneForward")).toBeNull();

      // It moves the window, never history: no back, no close.
      fireEvent.click(getByLabelText("Show Budgets"));
      expect(calls.setHiddenRight).toEqual([1]);
      expect(calls.back).toBe(0);
      expect(calls.closePane).toEqual([]);
      expect(calls.closePanesFrom).toEqual([]);
    });

    test("is not there when every open page fits", () => {
      const { context } = contextWith([budgets, accounts]);
      const { container } = renderWithContext(<Panes />, context);
      expect(container.querySelector("button.paneBack")).toBeNull();
      expect(container.querySelector("button.paneForward")).toBeNull();
    });

    test("pages it hid on the right come back with the forward button in the rightmost pane", () => {
      setWidth(900); // two panes
      const { context, calls } = contextWith([budgets, accounts, config, dashboard], 1);
      const { container, getByLabelText } = renderWithContext(<Panes />, context);
      expect(labels(container)).toEqual(["Accounts", "Transactions"]);
      const [left, right] = sections(container);
      expect(left.querySelector("button.paneBack")!.getAttribute("aria-label")).toBe(
        "Show Budgets",
      );
      expect(right.querySelector("button.paneForward")!.getAttribute("aria-label")).toBe(
        "Show Dashboard",
      );

      fireEvent.click(getByLabelText("Show Dashboard"));
      expect(calls.setHiddenRight).toEqual([0]);
      fireEvent.click(getByLabelText("Show Budgets"));
      expect(calls.setHiddenRight).toEqual([0, 2]);
    });

    test("the forward button names the page just right of the window", () => {
      setWidth(900); // two panes
      const stack = [budgets, accounts, config, dashboard, route("s", PATH.CONFIG)];
      const { container } = renderWithContext(<Panes />, contextWith(stack, 2).context);
      expect(labels(container)).toEqual(["Accounts", "Transactions"]);
      const forward = container.querySelector("button.paneForward")!;
      expect(forward.getAttribute("aria-label")).toBe("Show Dashboard");
    });

    test("revealing a page slides it in on the left and the rightmost pane out to the right", async () => {
      setWidth(900); // two panes
      const stack = [budgets, accounts, config];
      const { container, rerenderWithContext } = renderWithContext(
        <Panes />,
        contextWith(stack).context,
      );
      rerenderWithContext(contextWith(stack, 1).context);
      const [first, second, third] = sections(container);
      expect(first.dataset.pane).toBe("g");
      expect(first.classList.contains("leaving")).toBe(false);
      expect(first.classList.contains("anchorEnd")).toBe(true);
      expect(second.dataset.pane).toBe("a");
      expect(third.dataset.pane).toBe("c");
      expect(third.classList.contains("leaving")).toBe(true);
      expect(third.classList.contains("anchorEnd")).toBe(false);

      await act(() => new Promise((resolve) => setTimeout(resolve, 350)));
      expect(labels(container)).toEqual(["Budgets", "Accounts"]);
      expect(sections(container)[0].classList.contains("anchorEnd")).toBe(false);
    });

    test("focus follows the button to the next leftmost pane, then into the first page", () => {
      setWidth(900); // two panes
      const stack = [budgets, accounts, config, dashboard];
      const { context } = contextWith(stack);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);

      const back = () =>
        container.querySelector<HTMLElement>("section.Pane:not(.leaving) button.paneBack");
      back()!.focus();
      fireEvent.click(back()!);
      rerenderWithContext(contextWith(stack, 1).context);
      expect(document.activeElement).toBe(back());
      expect(back()!.closest("section")!.dataset.pane).toBe("a");

      fireEvent.click(back()!);
      rerenderWithContext(contextWith(stack, 2).context);
      expect(back()).toBeNull();
      const firstScroll = container.querySelector<HTMLElement>(
        'section[data-pane="g"] .paneScroll',
      );
      expect(document.activeElement).toBe(firstScroll);
    });

    test("a wider window that shows the hidden pages drops the count", () => {
      setWidth(900); // two panes
      const { context, calls } = contextWith([budgets, accounts, config], 1);
      renderWithContext(<Panes />, context);
      expect(calls.setHiddenRight).toEqual([]);

      setWidth(1300); // three panes: nothing left to hide
      act(() => {
        window.dispatchEvent(new Event("resize"));
      });
      expect(calls.setHiddenRight).toEqual([0]);
    });
  });
});
