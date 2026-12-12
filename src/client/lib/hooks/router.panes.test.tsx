import { afterEach, describe, expect, test } from "bun:test";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { resetDom } from "test-render";
import { ScreenType } from "./context";
import { PATH, scopeRouterToPane, useRouter } from "./router";
import { getVisiblePanes } from "./paneStack";

/**
 * `useRouter` registers its popstate listener once per process, bound to
 * the first router mounted. No other test file mounts it, so the scenario
 * that walks history back runs first here, against that first router.
 */

afterEach(() => {
  cleanup();
  resetDom();
});

const mount = (url: string) => {
  window.history.replaceState(null, "", url);
  return renderHook(() => useRouter(ScreenType.Wide));
};

/** The router the page in pane `index` would see. */
const paneRouter = (router: ReturnType<typeof useRouter>, index: number) => {
  const pane = getVisiblePanes(router.stack, 10).find((v) => v.index === index)!;
  return scopeRouterToPane(router, pane);
};

const summary = (router: ReturnType<typeof useRouter>) =>
  router.stack.map((route) => (route.search ? `${route.path}?${route.search}` : route.path));

describe("useRouter pane stack", () => {
  test("open from a pane, close the newest pane, and back/forward restore the panes", async () => {
    const { result } = mount("/accounts");
    expect(summary(result.current)).toEqual(["accounts"]);

    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=A") }));
    act(() => paneRouter(result.current, 1).go(PATH.TRANSACTIONS, { params: new URLSearchParams("account_id=A") }));
    act(() => paneRouter(result.current, 2).go(PATH.TRANSACTION_DETAIL, { params: new URLSearchParams("transaction_id=T") }));
    expect(summary(result.current)).toEqual([
      "accounts",
      "account-detail?account_id=A",
      "transactions?account_id=A",
      "transaction-detail?transaction_id=T",
    ]);
    expect(window.location.pathname + window.location.search).toBe(
      "/transaction-detail?transaction_id=T",
    );
    expect(result.current.canGoBack).toBe(true);

    // The X on the page just opened steps back to the entry before it, so
    // the back button afterwards does not reopen it.
    const indexBefore = window.history.state.idx;
    act(() => result.current.closePane(result.current.stack[3].id));
    await waitFor(() => expect(result.current.stack.length).toBe(3));
    expect(window.history.state.idx).toBe(indexBefore - 1);
    expect(window.location.pathname).toBe("/transactions");

    // Browser back restores the two panes before that, by id.
    const accountId = result.current.stack[1].id;
    act(() => window.history.back());
    await waitFor(() => expect(result.current.stack.length).toBe(2));
    expect(result.current.stack[1].id).toBe(accountId);
    expect(window.location.pathname).toBe("/account-detail");

    act(() => window.history.forward());
    await waitFor(() => expect(result.current.stack.length).toBe(3));
    expect(window.location.pathname).toBe("/transactions");
  });

  test("closing a pane in the middle keeps the panes on both sides", () => {
    const { result } = mount("/accounts");
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=A") }));
    act(() => paneRouter(result.current, 1).go(PATH.TRANSACTIONS, { params: new URLSearchParams("account_id=A") }));
    const [first, , third] = result.current.stack;
    act(() => result.current.closePane(result.current.stack[1].id));
    expect(result.current.stack.map((r) => r.id)).toEqual([first.id, third.id]);
    expect(window.location.pathname).toBe("/transactions");
  });

  test("a page going back closes itself and the panes opened from it", () => {
    const { result } = mount("/accounts");
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=A") }));
    act(() => paneRouter(result.current, 1).go(PATH.TRANSACTIONS, { params: new URLSearchParams("account_id=A") }));
    act(() => paneRouter(result.current, 1).back());
    expect(summary(result.current)).toEqual(["accounts"]);
  });

  test("clicking another row in a list replaces the detail pane and drops the ones after it", () => {
    const { result } = mount("/accounts");
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=A") }));
    act(() => paneRouter(result.current, 1).go(PATH.TRANSACTIONS, { params: new URLSearchParams("account_id=A") }));
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=B") }));
    expect(summary(result.current)).toEqual(["accounts", "account-detail?account_id=B"]);
  });

  test("a click from a pane that already closed opens nothing", () => {
    const { result } = mount("/accounts");
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=A") }));
    const stale = paneRouter(result.current, 1);
    // Another account replaces the one `stale` belongs to.
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=B") }));
    const before = result.current.stack;
    act(() => stale.go(PATH.TRANSACTIONS, { params: new URLSearchParams("account_id=A") }));
    expect(result.current.stack).toBe(before);
    expect(summary(result.current)).toEqual(["accounts", "account-detail?account_id=B"]);
  });

  test("a navigator tab starts over with one page", () => {
    const { result } = mount("/accounts");
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=A") }));
    act(() => result.current.go(PATH.BUDGETS, { reset: true }));
    expect(summary(result.current)).toEqual(["budgets"]);
  });

  test("a deep link opens beside its parent, and the period reaches every pane", () => {
    const { result } = mount("/transaction-detail?transaction_id=T&view_date=2026-05");
    expect(summary(result.current)).toEqual([
      "transactions?view_date=2026-05",
      "transaction-detail?transaction_id=T&view_date=2026-05",
    ]);
    act(() =>
      paneRouter(result.current, 0).go(PATH.TRANSACTIONS, {
        params: new URLSearchParams("view_date=2026-06"),
      }),
    );
    expect(summary(result.current)).toEqual([
      "transactions?view_date=2026-06",
      "transaction-detail?transaction_id=T&view_date=2026-06",
    ]);
  });

  test("opening from the companion list keeps it as a pane", () => {
    const { result } = mount("/accounts");
    act(() => paneRouter(result.current, 0).go(PATH.ACCOUNT_DETAIL, { params: new URLSearchParams("account_id=A") }));
    act(() => result.current.closePane(result.current.stack[0].id));
    expect(summary(result.current)).toEqual(["account-detail?account_id=A"]);
    const companion = paneRouter(result.current, 1);
    expect(companion.path).toBe(PATH.TRANSACTIONS);
    act(() => companion.go(PATH.TRANSACTION_DETAIL, { params: new URLSearchParams("transaction_id=T") }));
    expect(summary(result.current)).toEqual([
      "account-detail?account_id=A",
      "transactions?account_id=A",
      "transaction-detail?transaction_id=T",
    ]);
  });
});
