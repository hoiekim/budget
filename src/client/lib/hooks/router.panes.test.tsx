import { afterAll, beforeAll, describe, expect, spyOn, test } from "bun:test";
import { createRoot, Root } from "react-dom/client";
import { act, waitFor } from "@testing-library/react";
import { resetDom } from "test-render";
import { ScreenType } from "./context";
import { ClientRouter, PATH, scopeRouterToPane, scrollMemory, useRouter } from "./router";
import { getVisiblePanes } from "./paneStack";

/**
 * `useRouter` registers its popstate listener once per process, bound to
 * the first router mounted, so every test here drives one shared router
 * and starts over with a navigator-tab reset. It is mounted with its own
 * root because Testing Library unmounts what it rendered after each test.
 * No other test file mounts the router.
 */
let current: ClientRouter;
let root: Root;
let screenType = ScreenType.Wide;
const Probe = () => {
  current = useRouter(screenType);
  return null;
};

/** Runs `body` with the router laid out as on a phone. */
const onPhone = async (body: () => void | Promise<void>) => {
  const originalWidth = window.innerWidth;
  const setWidth = (width: number) =>
    Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
  setWidth(500);
  screenType = ScreenType.Narrow;
  act(() => root.render(<Probe />));
  try {
    await body();
  } finally {
    setWidth(originalWidth);
    screenType = ScreenType.Wide;
    act(() => root.render(<Probe />));
  }
};

beforeAll(() => {
  window.history.replaceState(null, "", "/accounts");
  root = createRoot(document.createElement("div"));
  act(() => root.render(<Probe />));
});

afterAll(() => {
  act(() => root.unmount());
  resetDom();
});

const router = () => current;
const q = (init: string) => new URLSearchParams(init);

/** Start a test from `path` alone, as a navigator tab would. */
const start = (path: PATH, params = q("")) => act(() => router().go(path, { params, reset: true }));

/** The pane at `index`; `stack.length` is the companion list. */
const visiblePane = (index: number) =>
  getVisiblePanes(router().stack, 10).find((v) => v.index === index)!;

/** The router the page in pane `index` sees. */
const pane = (index: number) => scopeRouterToPane(router(), visiblePane(index));

const open = (from: number, path: PATH, params = "") =>
  act(() => pane(from).go(path, { params: q(params) }));

const summary = () =>
  router().stack.map((route) => (route.search ? `${route.path}?${route.search}` : route.path));
const url = () => window.location.pathname + window.location.search;
const historyIndex = () => (window.history.state as { idx: number }).idx;

/** Waits for a close that steps back through history to land. */
const settle = (length: number) => waitFor(() => expect(router().stack.length).toBe(length));

describe("useRouter pane stack", () => {
  test("open from panes, close the newest pane, and back/forward restore the panes", async () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    open(2, PATH.TRANSACTION_DETAIL, "transaction_id=T");
    expect(summary()).toEqual([
      "accounts",
      "account-detail?account_id=A",
      "transactions?account_id=A",
      "transaction-detail?transaction_id=T",
    ]);
    expect(url()).toBe("/transaction-detail?transaction_id=T");

    // The X on the page just opened steps back to the entry before it, so
    // the back button afterwards does not reopen it.
    const indexBefore = historyIndex();
    act(() => router().closePane(router().stack[3].id));
    await settle(3);
    expect(historyIndex()).toBe(indexBefore - 1);
    expect(url()).toBe("/transactions?account_id=A");

    const accountId = router().stack[1].id;
    await act(async () => {
      window.history.back();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(2);
    expect(router().stack[1].id).toBe(accountId);
    expect(url()).toBe("/account-detail?account_id=A");

    await act(async () => {
      window.history.forward();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(3);
    expect(url()).toBe("/transactions?account_id=A");
  });

  test("a double click on the X closes one pane", async () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    const id = router().stack[2].id;
    act(() => {
      router().closePane(id);
      router().closePane(id);
    });
    await settle(2);
    expect(summary()).toEqual(["accounts", "account-detail?account_id=A"]);
  });

  test("closing a pane in the middle keeps the panes on both sides", async () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    const [first, , third] = router().stack;
    act(() => router().closePane(router().stack[1].id));
    expect(router().stack.map((r) => r.id)).toEqual([first.id, third.id]);
    // The list was the account's; beside the accounts list it shows every
    // account's transactions.
    expect(summary()).toEqual(["accounts", "transactions"]);
    expect(url()).toBe("/transactions");
    // Browser back brings the account and its filtered list back.
    await act(async () => {
      window.history.back();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(3);
    expect(summary()[2]).toBe("transactions?account_id=A");
    expect(router().stack[2].id).toBe(third.id);
    await act(async () => {
      window.history.forward();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(2);
    expect(url()).toBe("/transactions");
  });

  test("a page going back closes itself and the panes opened from it", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    act(() => pane(1).back());
    expect(summary()).toEqual(["accounts"]);
  });

  test("clicking another row in a list replaces the detail pane and drops the ones after it", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    open(0, PATH.ACCOUNT_DETAIL, "account_id=B");
    expect(summary()).toEqual(["accounts", "account-detail?account_id=B"]);
  });

  test("a click from a pane that already closed opens nothing", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    const stale = pane(1);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=B");
    const before = router().stack;
    act(() => stale.go(PATH.TRANSACTIONS, { params: q("account_id=A") }));
    expect(router().stack).toBe(before);
  });

  test("a page opened from a pane that changed in place keeps that change", () => {
    start(PATH.TRANSACTIONS);
    const held = pane(0);
    act(() => held.go(PATH.TRANSACTIONS, { params: q("transactions_type=unsorted") }));
    act(() => held.go(PATH.TRANSACTION_DETAIL, { params: q("transaction_id=T") }));
    expect(summary()).toEqual([
      "transactions?transactions_type=unsorted",
      "transaction-detail?transaction_id=T",
    ]);
  });

  test("a navigator tab starts over, and the section already open keeps its pane", () => {
    start(PATH.ACCOUNTS);
    const accountsId = router().stack[0].id;
    act(() => router().go(PATH.ACCOUNTS, { reset: true }));
    expect(router().stack[0].id).toBe(accountsId);

    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    act(() => router().go(PATH.BUDGETS, { reset: true }));
    expect(summary()).toEqual(["budgets"]);
  });

  test("links back to a page open on the left return to it", async () => {
    // Settings > API key > Back or Revoke.
    // Each steps back to the entry it came from, so the back button
    // afterwards does not reopen the page that was left.
    start(PATH.CONFIG);
    let index = historyIndex();
    open(0, PATH.API_KEY_DETAIL, "key_id=K");
    act(() => pane(1).go(PATH.CONFIG));
    await settle(1);
    expect(summary()).toEqual(["config"]);
    expect(historyIndex()).toBe(index);

    // Account > holding > Back, Cancel, Add or last snapshot deleted.
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    index = historyIndex();
    open(1, PATH.HOLDING_DETAIL, "account_id=A&holding_id=H");
    act(() => pane(2).go(PATH.ACCOUNT_DETAIL, { params: q("account_id=A") }));
    await settle(2);
    expect(summary()).toEqual(["accounts", "account-detail?account_id=A"]);
    expect(historyIndex()).toBe(index);

    // A deleted budget's "Back to Budgets".
    start(PATH.BUDGETS);
    index = historyIndex();
    open(0, PATH.BUDGET_DETAIL, "budget_id=B");
    act(() => pane(1).go(PATH.BUDGETS));
    await settle(1);
    expect(summary()).toEqual(["budgets"]);
    expect(url()).toBe("/budgets");
    expect(historyIndex()).toBe(index);
  });

  test("while a close steps back through history, other closes and links wait", async () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    const realBack = window.history.back.bind(window.history);
    let backs = 0;
    // Hold the step back so the second and third clicks land before it.
    window.history.back = () => {
      backs += 1;
    };
    try {
      act(() => router().closePane(router().stack[2].id));
      expect(backs).toBe(1);
      act(() => router().closePane(router().stack[1].id));
      open(0, PATH.ACCOUNT_DETAIL, "account_id=B");
      act(() => router().go(PATH.BUDGETS, { reset: true }));
      expect(backs).toBe(1);
      expect(summary()).toEqual([
        "accounts",
        "account-detail?account_id=A",
        "transactions?account_id=A",
      ]);
    } finally {
      window.history.back = realBack;
    }
    await act(async () => {
      realBack();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(2);
    expect(summary()).toEqual(["accounts", "account-detail?account_id=A"]);
    // Once the step has landed, the next click works again.
    open(0, PATH.ACCOUNT_DETAIL, "account_id=B");
    expect(summary()).toEqual(["accounts", "account-detail?account_id=B"]);
  });

  test("closing a pane after changing the period still steps back", async () => {
    start(PATH.ACCOUNTS, q("view_date=2026-01"));
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    const index = historyIndex();
    open(1, PATH.TRANSACTIONS, "account_id=A");
    act(() =>
      router().go(PATH.TRANSACTIONS, { params: q("account_id=A&view_date=2026-07") }),
    );
    act(() => router().closePane(router().stack[2].id));
    await settle(2);
    expect(historyIndex()).toBe(index);
    expect(router().stack[1].search).toContain("view_date=2026-07");
    // Leave no period behind for the tests after this one.
    act(() => router().go(PATH.ACCOUNTS, { reset: true, preserveViewDate: false }));
  });

  test("a deep link can go back to its parent without a new history entry", async () => {
    const stack = [
      { id: "deep-list", path: PATH.ACCOUNTS, search: "" },
      { id: "deep-account", path: PATH.ACCOUNT_DETAIL, search: "account_id=A" },
    ];
    await act(async () => {
      window.history.replaceState({ idx: 0, stack }, "", "/account-detail?account_id=A");
      window.dispatchEvent(new PopStateEvent("popstate", { state: { idx: 0, stack } }));
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(historyIndex()).toBe(0);
    expect(router().canGoBack).toBe(true);
    act(() => router().back());
    expect(summary()).toEqual(["accounts"]);
    expect(historyIndex()).toBe(0);
  });

  test("pages swap at once side by side and slide in on a phone", async () => {
    const originalWidth = window.innerWidth;
    const setWidth = (width: number) =>
      Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
    try {
      // Just above the phone layout: two panes, no slide.
      setWidth(800);
      act(() => router().go(PATH.BUDGETS, { reset: true, animate: false }));
      expect(router().path).toBe(PATH.BUDGETS);
      open(0, PATH.BUDGET_DETAIL, "budget_id=B");
      expect(router().path).toBe(PATH.BUDGET_DETAIL);

      // Phone width: the page slides in and lands when the slide ends.
      setWidth(500);
      open(1, PATH.TRANSACTIONS, "budget_id=B");
      expect(router().path).toBe(PATH.BUDGET_DETAIL);
      await waitFor(() => expect(router().path).toBe(PATH.TRANSACTIONS));
    } finally {
      setWidth(originalWidth);
    }
  });

  test("a filter on the transactions list beside a lone page stays beside it", () => {
    start(PATH.BUDGETS);
    const index = historyIndex();
    const companion = pane(1);
    expect(companion.path).toBe(PATH.TRANSACTIONS);
    act(() => companion.go(PATH.TRANSACTIONS, { params: q("transactions_type=unsorted") }));
    expect(summary()).toEqual(["budgets"]);
    expect(url()).toBe("/budgets");
    expect(historyIndex()).toBe(index);
    expect(pane(1).params.get("transactions_type")).toBe("unsorted");
  });

  test("opening from the companion list keeps it as a pane, with its id", () => {
    start(PATH.ACCOUNT_DETAIL, q("account_id=A"));
    const companionId = visiblePane(1).route.id;
    open(1, PATH.TRANSACTION_DETAIL, "transaction_id=T");
    expect(summary()).toEqual([
      "account-detail?account_id=A",
      "transactions?account_id=A",
      "transaction-detail?transaction_id=T",
    ]);
    expect(router().stack[1].id).toBe(companionId);
  });

  test("the period reaches every pane, and back keeps it on every pane and in the entry", async () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    act(() => router().go(PATH.TRANSACTIONS, { params: q("account_id=A&view_date=2026-05") }));
    expect(summary()).toEqual([
      "accounts?view_date=2026-05",
      "account-detail?account_id=A&view_date=2026-05",
      "transactions?account_id=A&view_date=2026-05",
    ]);

    await act(async () => {
      window.history.back();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(2);
    expect(summary()).toEqual([
      "accounts?view_date=2026-05",
      "account-detail?account_id=A&view_date=2026-05",
    ]);
    const saved = (window.history.state as { stack: { search: string }[] }).stack;
    expect(saved.map((r) => q(r.search).get("view_date"))).toEqual(["2026-05", "2026-05"]);
  });

  test("the pane back button moves the view without history; opening a page shows it", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    const index = historyIndex();
    const before = url();

    act(() => router().setHiddenRight(1));
    expect(router().hiddenRight).toBe(1);
    expect(summary()).toHaveLength(3);
    expect(historyIndex()).toBe(index);
    expect(url()).toBe(before);
    expect(getVisiblePanes(router().stack, 2, router().hiddenRight).map((v) => v.index)).toEqual([
      0, 1,
    ]);

    // Never past the first page.
    act(() => router().setHiddenRight(9));
    expect(router().hiddenRight).toBe(2);
    act(() => router().setHiddenRight(1));

    // A filter or the period on a pane on screen keeps the view.
    act(() =>
      pane(1).go(PATH.ACCOUNT_DETAIL, {
        params: q("account_id=A&view_date=2026-05"),
      }),
    );
    expect(router().hiddenRight).toBe(1);

    // Opening a page from a pane on screen drops the hidden ones and shows it.
    open(0, PATH.ACCOUNT_DETAIL, "account_id=B");
    expect(router().hiddenRight).toBe(0);
    expect(summary()).toEqual([
      "accounts?view_date=2026-05",
      "account-detail?account_id=B&view_date=2026-05",
    ]);
    // Back to the current period for the tests after this one.
    act(() => router().go(PATH.ACCOUNTS, { reset: true, preserveViewDate: false }));
  });

  test("closing a pane on screen keeps the pages the back button hid", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    open(2, PATH.TRANSACTION_DETAIL, "transaction_id=T");
    act(() => router().setHiddenRight(1));
    act(() => router().closePane(router().stack[1].id));
    expect(summary()).toEqual([
      "accounts",
      "transactions",
      "transaction-detail?transaction_id=T",
    ]);
    expect(router().hiddenRight).toBe(1);
  });

  test("browser back and forward show the newest pages of the entry", async () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    act(() => router().setHiddenRight(2));
    await act(async () => {
      window.history.back();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(2);
    expect(router().hiddenRight).toBe(0);
  });

  test("a tab starts over with the newest page on screen", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    act(() => router().setHiddenRight(1));
    start(PATH.BUDGETS);
    expect(router().hiddenRight).toBe(0);
  });

  test("opening a page that the back button hid on the right shows it", async () => {
    // Side by side: the page asked for is the hidden one on the right.
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    const index = historyIndex();
    act(() => router().setHiddenRight(1));
    open(1, PATH.TRANSACTIONS, "account_id=A");
    expect(summary()).toHaveLength(3);
    expect(router().hiddenRight).toBe(0);
    expect(historyIndex()).toBe(index);

    // With pages after it, those close: here the entry before holds the
    // rest, so it steps back to it.
    act(() => router().setHiddenRight(2));
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    await settle(2);
    expect(summary()).toEqual(["accounts", "account-detail?account_id=A"]);
    expect(router().hiddenRight).toBe(0);
    expect(historyIndex()).toBe(index - 1);
  });

  test("a page closing itself keeps on screen the pages that were", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    open(2, PATH.TRANSACTION_DETAIL, "transaction_id=T");
    // A phone showing the transactions list, the detail hidden on the right.
    act(() => router().setHiddenRight(1));
    // The list's own back closes it and the hidden detail opened from it.
    act(() => pane(2).back());
    expect(summary()).toEqual(["accounts", "account-detail?account_id=A"]);
    expect(router().hiddenRight).toBe(0);
  });

  test("leaving a section steps back past every entry of it opened since", async () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    // A connection opened from the account is still the accounts section.
    open(1, PATH.CONNECTION_DETAIL, "item_id=I");
    act(() => router().go(PATH.CONFIG, { reset: true }));
    open(0, PATH.CONNECTION_DETAIL, "item_id=I");
    const index = historyIndex();
    const isSettings = (entry: { path: PATH }[]) => entry[0].path === PATH.CONFIG;

    let went = false;
    await act(async () => {
      went = router().backOut(isSettings);
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(went).toBe(true);
    await settle(3);
    expect(summary()).toEqual([
      "accounts",
      "account-detail?account_id=A",
      "connection-detail?item_id=I",
    ]);
    expect(historyIndex()).toBe(index - 2);

    // No entry of this session is free of what it leaves: nothing happens.
    expect(router().backOut(() => true)).toBe(false);
    expect(historyIndex()).toBe(index - 2);
  });

  test("leaving a section starts from the entry before the current one", async () => {
    start(PATH.ACCOUNTS);
    act(() => router().go(PATH.CONFIG, { reset: true }));
    open(0, PATH.CONNECTION_DETAIL, "item_id=I");
    // An account opened from the connection: on a phone whose back arrow
    // shows the connection, this entry still reads as settings.
    open(1, PATH.ACCOUNT_DETAIL, "account_id=A");
    const index = historyIndex();
    const isSettings = (entry: { path: PATH }[]) =>
      [PATH.CONFIG, PATH.CONNECTION_DETAIL].includes(entry[entry.length - 1].path);
    await act(async () => {
      router().backOut(isSettings);
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await settle(1);
    expect(summary()).toEqual(["accounts"]);
    expect(historyIndex()).toBe(index - 3);
  });

  test("opening the page already open after the source changes nothing while it is on screen", () => {
    start(PATH.ACCOUNTS);
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    open(1, PATH.TRANSACTIONS, "account_id=A");
    const index = historyIndex();
    open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
    expect(summary()).toHaveLength(3);
    expect(historyIndex()).toBe(index);
  });

  test("on a phone, a page's own back and leaving a section slide backward", async () => {
    await onPhone(async () => {
      act(() => router().go(PATH.BUDGETS, { reset: true, animate: false }));
      act(() => pane(0).go(PATH.BUDGET_DETAIL, { params: q("budget_id=B"), animate: false }));
      act(() => pane(1).back());
      expect(router().transition.transitioning).toBe(true);
      expect(router().transition.direction).toBe("backward");
      await waitFor(() => expect(router().transition.transitioning).toBe(false));

      act(() => router().go(PATH.CONFIG, { reset: true, animate: false }));
      act(() => {
        router().backOut((entry) => entry[0].path === PATH.CONFIG);
      });
      expect(router().transition.transitioning).toBe(true);
      expect(router().transition.direction).toBe("backward");
      await waitFor(() => expect(router().transition.transitioning).toBe(false));
    });
  });

  test("on a phone, a page opened from an earlier page lands at its own scroll position", async () => {
    const scrollTo = spyOn(window, "scrollTo");
    await onPhone(async () => {
      act(() => router().go(PATH.ACCOUNTS, { reset: true, animate: false }));
      act(() => pane(0).go(PATH.ACCOUNT_DETAIL, { params: q("account_id=A"), animate: false }));
      try {
        scrollMemory.clear();
        scrollMemory.set("account-detail?account_id=A", 500);
        Object.defineProperty(window, "scrollY", { configurable: true, value: 300 });
        // The account, still open but hidden: the list keeps its place.
        act(() => router().setHiddenRight(1));
        scrollTo.mockClear();
        open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
        expect(router().hiddenRight).toBe(0);
        expect(scrollMemory.get("accounts")).toBe(300);
        await waitFor(() => expect(scrollTo).toHaveBeenCalledWith(0, 500));

        // Another account, the same kind of page as the hidden one: it
        // starts at its own place, not at the list's.
        Object.defineProperty(window, "scrollY", { configurable: true, value: 1500 });
        act(() => router().setHiddenRight(1));
        scrollTo.mockClear();
        open(0, PATH.ACCOUNT_DETAIL, "account_id=B");
        expect(scrollMemory.get("accounts")).toBe(1500);
        await waitFor(() => expect(scrollTo).toHaveBeenCalledWith(0, 0));
      } finally {
        scrollTo.mockRestore();
        Object.defineProperty(window, "scrollY", { configurable: true, value: 0 });
        scrollMemory.clear();
      }
    });
  });

  test("on a phone, a move from an earlier page swaps at once and keeps that page's place", async () => {
    await onPhone(async () => {
      act(() => router().go(PATH.BUDGETS, { reset: true, animate: false }));
      act(() => pane(0).go(PATH.BUDGET_DETAIL, { params: q("budget_id=B"), animate: false }));
      act(() => pane(1).go(PATH.TRANSACTIONS, { params: q("budget_id=B"), animate: false }));
      act(() => router().setHiddenRight(1)); // the budget on screen
      scrollMemory.clear();
      Object.defineProperty(window, "scrollY", { configurable: true, value: 300 });
      try {
        // Another budget from the list behind it: no slide, and the budget
        // on screen, not the hidden list, keeps its place.
        act(() => router().setHiddenRight(2)); // the list on screen
        open(0, PATH.BUDGET_DETAIL, "budget_id=C");
        expect(router().path).toBe(PATH.BUDGET_DETAIL);
        expect(router().transition.transitioning).toBe(false);
        expect(scrollMemory.get("budgets")).toBe(300);
        expect(scrollMemory.has("transactions?budget_id=B")).toBe(false);
        expect(router().hiddenRight).toBe(0);

        // Back on the list, the budget that was open: the entry before
        // holds it, so history steps back, also without a slide.
        open(1, PATH.TRANSACTIONS, "budget_id=C");
        await waitFor(() => expect(router().transition.transitioning).toBe(false));
        act(() => router().setHiddenRight(2));
        open(0, PATH.BUDGET_DETAIL, "budget_id=C");
        await settle(2);
        expect(router().path).toBe(PATH.BUDGET_DETAIL);
        expect(router().transition.transitioning).toBe(false);
      } finally {
        Object.defineProperty(window, "scrollY", { configurable: true, value: 0 });
        scrollMemory.clear();
      }
    });
  });

  test("on a phone, a page changing in place keeps its scroll to itself", async () => {
    const scrollTo = spyOn(window, "scrollTo");
    await onPhone(async () => {
      act(() => router().go(PATH.BUDGETS, { reset: true, animate: false }));
      act(() => pane(0).go(PATH.BUDGET_DETAIL, { params: q("budget_id=B"), animate: false }));
      try {
        scrollTo.mockClear();
        // A section unfolding on the budget: same page, new params.
        act(() => pane(1).go(PATH.BUDGET_DETAIL, { params: q("budget_id=B&section_id=S") }));
        expect(router().stack[1].search).toContain("section_id=S");
        await new Promise((resolve) => setTimeout(resolve, 350));
        expect(scrollTo).not.toHaveBeenCalled();
      } finally {
        scrollTo.mockRestore();
      }
    });
  });

  test("on a phone, a reveal that steps back in history keeps the view until the step lands", async () => {
    await onPhone(async () => {
      act(() => router().go(PATH.ACCOUNTS, { reset: true, animate: false }));
      act(() => pane(0).go(PATH.ACCOUNT_DETAIL, { params: q("account_id=A"), animate: false }));
      act(() => pane(1).go(PATH.TRANSACTIONS, { params: q("account_id=A"), animate: false }));
      act(() => router().setHiddenRight(2)); // the list on screen
      scrollMemory.clear();
      Object.defineProperty(window, "scrollY", { configurable: true, value: 420 });
      const realBack = window.history.back.bind(window.history);
      // Hold the step back, as a browser does until its history event.
      let held = false;
      window.history.back = () => {
        held = true;
      };
      try {
        open(0, PATH.ACCOUNT_DETAIL, "account_id=A");
        expect(held).toBe(true);
        expect(router().hiddenRight).toBe(2);
        window.history.back = realBack;
        await act(async () => {
          realBack();
          await new Promise((resolve) => setTimeout(resolve, 20));
        });
        await settle(2);
        // The list, on screen when the step began, keeps its place.
        expect(scrollMemory.get("accounts")).toBe(420);
        expect(router().hiddenRight).toBe(0);
      } finally {
        window.history.back = realBack;
        Object.defineProperty(window, "scrollY", { configurable: true, value: 0 });
        scrollMemory.clear();
      }
    });
  });
});
