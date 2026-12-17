import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { act, cleanup, fireEvent } from "@testing-library/react";
import { Account, Data, PATH, PaneStack, ScreenType } from "client";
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

const contextWith = (stack: PaneStack, hiddenRight = 0, data = new Data()) => {
  const { router, calls } = buildRouter(stack[stack.length - 1].path);
  router.stack = stack;
  router.hiddenRight = hiddenRight;
  return { context: buildContext({ router, screenType: ScreenType.Wide, data }), calls };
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
  });

  describe("a page opened from a pane", () => {
    test("slides out from under it: anchored to its right edge while it grows in", async () => {
      const { context } = contextWith([budgets, accounts]);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
      rerenderWithContext(contextWith([budgets, accounts, config]).context);
      const opened = sections(container).find((s) => s.dataset.pane === "c")!;
      expect(opened.classList.contains("anchorEnd")).toBe(true);

      await act(() => new Promise((resolve) => setTimeout(resolve, 350)));
      expect(opened.classList.contains("anchorEnd")).toBe(false);
    });

    test("comes in before the panes it pushes off to the right", () => {
      // The transactions list beside a lone page gives way to the page
      // opened from it.
      const detail = route("x", PATH.ACCOUNT_DETAIL, "account_id=A");
      const { context } = contextWith([accounts]);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
      rerenderWithContext(contextWith([accounts, detail]).context);
      const [first, second, third] = sections(container);
      expect(first.dataset.pane).toBe("a");
      expect(second.dataset.pane).toBe("x");
      expect(second.classList.contains("anchorEnd")).toBe(true);
      expect(third.dataset.pane).toBe("a-companion");
      expect(third.classList.contains("leaving")).toBe(true);
      expect(third.classList.contains("anchorEnd")).toBe(false);
    });

    test("pushes a page of another kind in its place off to the right", () => {
      const { context } = contextWith([budgets, accounts]);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
      rerenderWithContext(contextWith([budgets, config]).context);
      expect(sections(container).map((s) => s.dataset.pane)).toEqual(["g", "c", "a"]);
      const [, opened, pushed] = sections(container);
      expect(opened.classList.contains("anchorEnd")).toBe(true);
      expect(pushed.classList.contains("leaving")).toBe(true);
      expect(pushed.classList.contains("blank")).toBe(false);
      expect(pushed.classList.contains("anchorEnd")).toBe(false);
    });

    test("empties a page of its own kind in its place at once, and still slides in", async () => {
      const first = route("x", PATH.ACCOUNT_DETAIL, "account_id=A");
      const second = route("y", PATH.ACCOUNT_DETAIL, "account_id=B");
      const { context } = contextWith([accounts, first]);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
      rerenderWithContext(contextWith([accounts, second]).context);
      expect(sections(container).map((s) => s.dataset.pane)).toEqual(["a", "y", "x"]);
      const [, opened, replaced] = sections(container);
      expect(opened.classList.contains("anchorEnd")).toBe(true);
      // Its place closes as the new page grows in, but shows nothing.
      expect(replaced.classList.contains("blank")).toBe(true);
      expect(replaced.classList.contains("leaving")).toBe(true);
      expect(replaced.textContent).toBe("");

      await act(() => new Promise((resolve) => setTimeout(resolve, 350)));
      expect(sections(container).map((s) => s.dataset.pane)).toEqual(["a", "y"]);
      expect(opened.classList.contains("anchorEnd")).toBe(false);
    });

    test("pushes off the pages of its kind further right", () => {
      setWidth(1700); // four panes
      const first = route("x", PATH.ACCOUNT_DETAIL, "account_id=A");
      const further = route("z", PATH.ACCOUNT_DETAIL, "account_id=Z");
      const second = route("y", PATH.ACCOUNT_DETAIL, "account_id=B");
      const { context } = contextWith([accounts, first, config, further]);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
      rerenderWithContext(contextWith([accounts, second]).context);
      expect(sections(container).map((s) => s.dataset.pane)).toEqual(["a", "y", "x", "c", "z"]);
      const [, , replaced, list, other] = sections(container);
      expect(replaced.classList.contains("blank")).toBe(true);
      for (const pushed of [list, other]) {
        expect(pushed.classList.contains("leaving")).toBe(true);
        expect(pushed.classList.contains("blank")).toBe(false);
        expect(pushed.classList.contains("anchorEnd")).toBe(false);
      }
    });
  });

  test("a page closed slides away though one of its kind comes into view in its place", () => {
    setWidth(900); // two panes
    const first = route("w", PATH.ACCOUNT_DETAIL, "account_id=C");
    const closing = route("x", PATH.ACCOUNT_DETAIL, "account_id=A");
    const hidden = route("y", PATH.ACCOUNT_DETAIL, "account_id=B");
    const { context } = contextWith([first, closing, hidden], 1);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    expect(sections(container).map((s) => s.dataset.pane)).toEqual(["w", "x"]);
    rerenderWithContext(contextWith([first, hidden], 0).context);
    const closed = sections(container).find((s) => s.dataset.pane === "x")!;
    expect(closed.classList.contains("leaving")).toBe(true);
    expect(closed.classList.contains("blank")).toBe(false);
    expect(closed.classList.contains("anchorEnd")).toBe(true);
  });

  test("a page closed slides back under the pane on its left", () => {
    const { context } = contextWith([budgets, accounts, config]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    rerenderWithContext(contextWith([budgets, config]).context);
    const closed = sections(container).find((s) => s.dataset.pane === "a")!;
    expect(closed.classList.contains("leaving")).toBe(true);
    expect(closed.classList.contains("anchorEnd")).toBe(true);
    const following = sections(container).find((s) => s.dataset.pane === "c")!;
    expect(following.classList.contains("anchorEnd")).toBe(false);
  });

  test("the list beside a lone page comes back into view behind a page closed", () => {
    const detail = route("x", PATH.ACCOUNT_DETAIL, "account_id=A");
    const { context } = contextWith([accounts, detail]);
    const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
    rerenderWithContext(contextWith([accounts]).context);
    const [first, second, third] = sections(container);
    expect(first.dataset.pane).toBe("a");
    expect(second.dataset.pane).toBe("x");
    expect(second.classList.contains("anchorEnd")).toBe(true);
    expect(third.dataset.pane).toBe("a-companion");
    expect(third.classList.contains("anchorEnd")).toBe(false);
  });

  describe("a lone settings page", () => {
    const settings = route("s", PATH.CONFIG);

    test("has an empty place beside it, not the transactions list", () => {
      const { context } = contextWith([settings]);
      const { container } = renderWithContext(<Panes />, context);
      const [page, blank] = sections(container);
      expect(sections(container)).toHaveLength(2);
      expect(page.getAttribute("aria-label")).toBe("Settings");
      expect(blank.classList.contains("blank")).toBe(true);
      expect(blank.getAttribute("aria-hidden")).toBe("true");
      expect(blank.textContent).toBe("");
      expect(blank.querySelector("button")).toBeNull();
    });

    test("a page opened from it takes the empty place", () => {
      const detail = route("k", PATH.API_KEY_DETAIL, "key_id=K");
      const { context } = contextWith([settings]);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
      rerenderWithContext(contextWith([settings, detail]).context);
      expect(sections(container).map((s) => s.dataset.pane)).toEqual(["s", "k", "s-blank"]);
      expect(sections(container)[1].classList.contains("anchorEnd")).toBe(true);
    });

    test("focus goes back to it when the page opened from it closes", () => {
      const detail = route("k", PATH.SHARE_DATA);
      const { context } = contextWith([settings, detail]);
      const { container, rerenderWithContext } = renderWithContext(<Panes />, context);
      const scrollOf = (key: string) =>
        container.querySelector<HTMLElement>(`section[data-pane="${key}"] .paneScroll`)!;
      scrollOf("k").focus();
      rerenderWithContext(contextWith([settings]).context);
      expect(document.activeElement).toBe(scrollOf("s"));
    });
  });

  describe("the pane title", () => {
    const title = (section: HTMLElement) =>
      [...section.querySelectorAll(".paneTitle > span")].map((span) => span.textContent);

    test("names the kind of page, and for a page about one thing, that thing", () => {
      const data = new Data();
      const checking = new Account({ account_id: "A", name: "Checking", custom_name: "" } as never);
      data.accounts.set("A", checking);
      const detail = route("x", PATH.ACCOUNT_DETAIL, "account_id=A");
      const { context } = contextWith([accounts, detail], 0, data);
      const { container } = renderWithContext(<Panes />, context);
      const [list, page] = sections(container);
      expect(title(list)).toEqual(["Accounts"]);
      expect(title(page)).toEqual(["Account Details", "Checking"]);
      expect(page.getAttribute("aria-label")).toBe("Account Details - Checking");
      expect(page.querySelector("button.paneClose")!.getAttribute("aria-label")).toBe(
        "Close Account Details",
      );
    });

    test("follows the page past the back button", () => {
      setWidth(900); // two panes
      const { context } = contextWith([budgets, accounts, config]);
      const { container } = renderWithContext(<Panes />, context);
      const toolbar = sections(container)[0].querySelector(".paneToolbar")!;
      const children = [...toolbar.children].map((child) => child.className);
      expect(children.slice(0, 2)).toEqual(["paneStep paneBack", "paneTitle"]);
    });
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
