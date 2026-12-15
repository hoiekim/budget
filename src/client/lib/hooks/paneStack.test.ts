import { describe, test, expect } from "bun:test";
import { PATH } from "./router";
import {
  PaneRoute,
  PaneStack,
  applyViewDate,
  canClosePane,
  closePaneAt,
  closePanesFrom,
  getCompanion,
  getDefaultStack,
  getPaneCount,
  getPaneWindow,
  getVisiblePanes,
  hasNewPane,
  isSameRoute,
  isSameStack,
  isStackStep,
  mergePaneKeys,
  openFrom,
  readStackFromHistory,
} from "./paneStack";

const p = (init: string) => new URLSearchParams(init);
const route = (id: string, path: PATH, search = "", extra: Partial<PaneRoute> = {}) => ({
  id,
  path,
  search,
  ...extra,
});
const paths = (stack: PaneStack) => stack.map((r) => r.path);
const ids = (stack: PaneStack) => stack.map((r) => r.id);

const accounts = route("a", PATH.ACCOUNTS);
const account = route("b", PATH.ACCOUNT_DETAIL, "account_id=A");
const transactions = route("c", PATH.TRANSACTIONS, "account_id=A");
const transaction = route("d", PATH.TRANSACTION_DETAIL, "transaction_id=T");

describe("openFrom", () => {
  test("a page opens to the right of the pane it was opened from", () => {
    const next = openFrom([accounts], 0, accounts, {
      path: PATH.ACCOUNT_DETAIL,
      params: p("account_id=A"),
    });
    expect(paths(next)).toEqual([PATH.ACCOUNTS, PATH.ACCOUNT_DETAIL]);
    expect(next[0]).toBe(accounts);
    expect(next[1].search).toBe("account_id=A");
    expect(next[1].id).not.toBe(accounts.id);
  });

  test("opening from a pane closes every pane further right", () => {
    const stack = [accounts, account, transactions, transaction];
    const next = openFrom(stack, 0, accounts, {
      path: PATH.ACCOUNT_DETAIL,
      params: p("account_id=B"),
    });
    expect(paths(next)).toEqual([PATH.ACCOUNTS, PATH.ACCOUNT_DETAIL]);
    expect(next[1].search).toBe("account_id=B");
    // A different account is a new page, not the old pane reused.
    expect(next[1].id).not.toBe(account.id);
  });

  test("opening the page already open to the right changes nothing", () => {
    const stack = [accounts, account, transactions];
    const next = openFrom(stack, 0, accounts, {
      path: PATH.ACCOUNT_DETAIL,
      params: p("account_id=A"),
    });
    expect(next).toBe(stack);
  });

  test("the same page with other params changes in place and keeps the panes after it", () => {
    const stack = [accounts, account, transactions, transaction];
    const next = openFrom(stack, 2, transactions, {
      path: PATH.TRANSACTIONS,
      params: p("account_id=A&category_id=X"),
    });
    expect(ids(next)).toEqual(["a", "b", "c", "d"]);
    expect(next[2].search).toBe("account_id=A&category_id=X");
  });

  test("a page already open on the left becomes the last pane again", () => {
    const stack = [accounts, account, transactions, transaction];
    const next = openFrom(stack, 3, transaction, {
      path: PATH.ACCOUNT_DETAIL,
      params: p("account_id=A"),
    });
    expect(ids(next)).toEqual(["a", "b"]);
    const other = openFrom(stack, 3, transaction, {
      path: PATH.ACCOUNT_DETAIL,
      params: p("account_id=B"),
    });
    expect(paths(other)).toEqual([...paths(stack), PATH.ACCOUNT_DETAIL]);
  });

  test("a filter on the companion list stays on the companion", () => {
    const companion = getCompanion([account])!;
    const next = openFrom([account], 1, companion, {
      path: PATH.TRANSACTIONS,
      params: p("account_id=A&transactions_type=unsorted"),
    });
    expect(next).toEqual([{ ...account, companionSearch: "account_id=A&transactions_type=unsorted" }]);
    expect(getCompanion(next)?.search).toBe("account_id=A&transactions_type=unsorted");
    expect(getCompanion(next)?.id).toBe(companion.id);
    expect(isStackStep([account], next)).toBe(false);
    expect(isSameStack([account], next)).toBe(false);
    const dated = applyViewDate(next, "2026-05");
    expect(p(dated[0].companionSearch!).get("view_date")).toBe("2026-05");
    expect(p(dated[0].search).get("view_date")).toBe("2026-05");
  });

  test("the companion list joins the stack, keeping its id, when a page opens from it", () => {
    const companion = getCompanion([account])!;
    const next = openFrom([account], 1, companion, {
      path: PATH.TRANSACTION_DETAIL,
      params: p("transaction_id=T"),
    });
    expect(paths(next)).toEqual([
      PATH.ACCOUNT_DETAIL,
      PATH.TRANSACTIONS,
      PATH.TRANSACTION_DETAIL,
    ]);
    expect(next[1].id).toBe(companion.id);
  });
});

describe("closing panes", () => {
  test("the close button removes only that pane", () => {
    const stack = [accounts, account, transactions, transaction];
    expect(ids(closePaneAt(stack, 1))).toEqual(["a", "c", "d"]);
    expect(ids(closePaneAt(stack, 0))).toEqual(["b", "c", "d"]);
    expect(ids(closePaneAt(stack, 3))).toEqual(["a", "b", "c"]);
  });

  test("closing the page a transactions list came from filters it by what is left", () => {
    const list = route("c", PATH.TRANSACTIONS, "account_id=A&transactions_type=expense&view_date=2026-05");
    const stack = [accounts, account, list, transaction];
    const next = closePaneAt(stack, 1);
    expect(ids(next)).toEqual(["a", "c", "d"]);
    // The accounts list filters nothing: every account's transactions,
    // keeping the list's own type filter and the period.
    expect(next[1].search).toBe("transactions_type=expense&view_date=2026-05");
    expect(next[2]).toBe(transaction);
  });

  test("a transactions list takes the filter of the page now on its left", () => {
    const budgets = route("e", PATH.BUDGETS);
    const budget = route("f", PATH.BUDGET_DETAIL, "budget_id=B");
    const category = route("g", PATH.TRANSACTIONS, "budget_id=B&category_id=K&view_date=2026-05");
    const section = route("h", PATH.TRANSACTIONS, "budget_id=B&section_id=S");
    // A budget's category list beside the budgets list: every transaction.
    expect(closePaneAt([budgets, budget, category], 1)[1].search).toBe("view_date=2026-05");
    expect(closePaneAt([budgets, budget, section], 1)[1].search).toBe("");
    // A page on its left that filters: a holding left of its account.
    const holding = route("i", PATH.HOLDING_DETAIL, "account_id=A&holding_id=H");
    const list = route("c", PATH.TRANSACTIONS, "transactions_type=expense&account_id=A");
    const kept = closePaneAt([accounts, holding, account, list], 2);
    expect(kept[2]).toBe(list);
    // A budget filter is copied the same way.
    expect(closePaneAt([budget, account, transactions], 1)[1].search).toBe("budget_id=B");
    // Nothing left on its left: every transaction.
    expect(closePaneAt([account, transactions], 0)).toEqual([{ ...transactions, search: "" }]);
    // Params it carried from a companion's host go too.
    const fromChart = route("j", PATH.TRANSACTIONS, "chart_id=X&transactions_type=income");
    const chart = route("k", PATH.CHART_DETAIL, "chart_id=X");
    expect(closePaneAt([chart, fromChart], 0)[0].search).toBe("transactions_type=income");
    // Closing a list next to another list leaves it alone.
    expect(closePaneAt([budget, section, category], 1)[1]).toBe(category);
  });

  test("closing a pane before anything but a transactions list leaves it as it was", () => {
    const holding = route("h", PATH.HOLDING_DETAIL, "account_id=A&holding_id=H");
    const stack = [accounts, account, holding];
    expect(closePaneAt(stack, 1)[1]).toBe(holding);
    // A page's own back is not a close button: no list stays to refilter.
    expect(ids(closePanesFrom([accounts, account, transactions], 1))).toEqual(["a"]);
  });

  test("a page leaving by itself takes the pages opened from it", () => {
    const stack = [accounts, account, transactions, transaction];
    expect(ids(closePanesFrom(stack, 1))).toEqual(["a"]);
    expect(ids(closePanesFrom(stack, 3))).toEqual(["a", "b", "c"]);
  });

  test("closing the last page leaves its parent, with the period", () => {
    const lone = route("x", PATH.TRANSACTION_DETAIL, "transaction_id=T&view_date=2026-05");
    const next = closePaneAt([lone], 0);
    expect(paths(next)).toEqual([PATH.TRANSACTIONS]);
    expect(next[0].search).toBe("view_date=2026-05");
    expect(paths(closePanesFrom([lone], 0))).toEqual([PATH.TRANSACTIONS]);
  });

  test("a section root alone cannot close", () => {
    expect(canClosePane([accounts], 0)).toBe(false);
    expect(closePaneAt([accounts], 0)).toEqual([accounts]);
    expect(canClosePane([accounts, account], 0)).toBe(true);
    expect(canClosePane([account], 0)).toBe(true);
    expect(canClosePane([accounts, account], 5)).toBe(false);
  });

  test("closing the companion list hides it, and only it", () => {
    expect(canClosePane([account], 1)).toBe(true);
    expect(canClosePane([accounts, account], 2)).toBe(false);
    const next = closePaneAt([account], 1);
    expect(next).toEqual([{ ...account, companion: false }]);
    expect(getCompanion(next)).toBeUndefined();
    expect(closePanesFrom([account], 1)).toEqual(next);
  });

  test("closing a pane that is not there changes nothing", () => {
    const stack = [accounts, account];
    expect(closePaneAt(stack, 4)).toBe(stack);
    expect(closePanesFrom(stack, 4)).toBe(stack);
  });
});

describe("getCompanion", () => {
  test("a lone page gets the transactions list filtered by its params", () => {
    expect(getCompanion([account])).toEqual({
      id: "b-companion",
      path: PATH.TRANSACTIONS,
      search: "account_id=A",
    });
  });

  test("no companion beside a transactions list, the login page, or two pages", () => {
    expect(getCompanion([transactions])).toBeUndefined();
    expect(getCompanion([route("l", PATH.LOGIN)])).toBeUndefined();
    expect(getCompanion([accounts, account])).toBeUndefined();
    expect(getCompanion([])).toBeUndefined();
  });

  test("no companion beside a settings page: no transactions are about it", () => {
    expect(getCompanion([route("s", PATH.CONFIG)])).toBeUndefined();
    expect(getCompanion([route("n", PATH.CONNECTION_DETAIL, "item_id=I")])).toBeUndefined();
    expect(getCompanion([route("k", PATH.API_KEY_DETAIL, "key_id=K")])).toBeUndefined();
    expect(getCompanion([route("h", PATH.SHARE_DATA)])).toBeUndefined();
  });
});

describe("getPaneCount", () => {
  test("one pane below the narrow breakpoint, then one per 400px, at least two", () => {
    expect(getPaneCount(375)).toBe(1);
    expect(getPaneCount(767)).toBe(1);
    expect(getPaneCount(768)).toBe(2);
    expect(getPaneCount(1279)).toBe(2);
    expect(getPaneCount(1280)).toBe(3);
    expect(getPaneCount(1679)).toBe(3);
    expect(getPaneCount(1680)).toBe(4);
    expect(getPaneCount(2560)).toBe(6);
  });
});

describe("getVisiblePanes", () => {
  const stack = [accounts, account, transactions, transaction];

  test("shows the last pages that fit, with their stack positions", () => {
    const visible = getVisiblePanes(stack, 2);
    expect(visible.map((v) => v.route.id)).toEqual(["c", "d"]);
    expect(visible.map((v) => v.index)).toEqual([2, 3]);
    expect(getVisiblePanes(stack, 6).map((v) => v.route.id)).toEqual(["a", "b", "c", "d"]);
  });

  test("adds the companion beside a lone page only when two panes fit", () => {
    const wide = getVisiblePanes([account], 3);
    expect(wide.map((v) => [v.route.id, v.index, v.isCompanion])).toEqual([
      ["b", 0, false],
      ["b-companion", 1, true],
    ]);
    expect(getVisiblePanes([account], 1).map((v) => v.route.id)).toEqual(["b"]);
  });

  test("keeps an empty place beside a lone settings page when two panes fit", () => {
    const settings = route("s", PATH.CONFIG);
    const wide = getVisiblePanes([settings], 3);
    expect(wide.map((v) => [v.route.id, v.index, v.isCompanion, !!v.isBlank])).toEqual([
      ["s", 0, false, false],
      ["s-blank", 1, false, true],
    ]);
    expect(getVisiblePanes([settings], 1).map((v) => v.route.id)).toEqual(["s"]);
    expect(getVisiblePanes([settings, route("k", PATH.API_KEY_DETAIL)], 3)).toHaveLength(2);
  });

  test("shows the pages the back button moved to, with their stack positions", () => {
    const visible = getVisiblePanes(stack, 2, 1);
    expect(visible.map((v) => [v.route.id, v.index])).toEqual([
      ["b", 1],
      ["c", 2],
    ]);
  });
});

describe("getPaneWindow", () => {
  test("shows the newest pages until the back button moves the window left", () => {
    expect(getPaneWindow(5, 2)).toEqual({ start: 3, end: 5 });
    expect(getPaneWindow(5, 2, 1)).toEqual({ start: 2, end: 4 });
    expect(getPaneWindow(5, 2, 3)).toEqual({ start: 0, end: 2 });
  });

  test("never moves past the first page or the last", () => {
    expect(getPaneWindow(5, 2, 9)).toEqual({ start: 0, end: 2 });
    expect(getPaneWindow(5, 2, -1)).toEqual({ start: 3, end: 5 });
    expect(getPaneWindow(2, 4, 1)).toEqual({ start: 0, end: 2 });
  });

  test("a narrower window drops panes off the left; a wider one fills from the left first", () => {
    // Four pages, one hidden on the right.
    expect(getPaneWindow(4, 3, 1)).toEqual({ start: 0, end: 3 });
    expect(getPaneWindow(4, 2, 1)).toEqual({ start: 1, end: 3 });
    expect(getPaneWindow(4, 1, 1)).toEqual({ start: 2, end: 3 });
    // Room for all four brings the hidden page back on the right.
    expect(getPaneWindow(4, 4, 1)).toEqual({ start: 0, end: 4 });
  });

  test("a phone shows one page, and the back button steps through the earlier ones", () => {
    expect(getPaneWindow(3, 1)).toEqual({ start: 2, end: 3 });
    expect(getPaneWindow(3, 1, 2)).toEqual({ start: 0, end: 1 });
  });
});

describe("hasNewPane", () => {
  const stack = [accounts, account, transactions];

  test("opening a page or starting over is new", () => {
    expect(hasNewPane(stack, [...stack, transaction])).toBe(true);
    expect(hasNewPane(stack, [accounts, transaction])).toBe(true);
    expect(hasNewPane(stack, [route("x", PATH.BUDGETS)])).toBe(true);
  });

  test("closing panes or changing one in place is not", () => {
    expect(hasNewPane(stack, [accounts, transactions])).toBe(false);
    expect(hasNewPane(stack, applyViewDate(stack, "2026-05"))).toBe(false);
    expect(hasNewPane(stack, stack)).toBe(false);
  });
});

describe("mergePaneKeys", () => {
  test("a pane leaving on the left stays left of the panes that remain", () => {
    expect(mergePaneKeys(["a", "b"], ["b", "c"])).toEqual(["a", "b", "c"]);
  });

  test("a pane leaving in the middle stays where it stood", () => {
    expect(mergePaneKeys(["a", "b", "c"], ["a", "c"])).toEqual(["a", "b", "c"]);
  });

  test("panes leaving on the right sit before a new pane that comes back into view", () => {
    expect(mergePaneKeys(["a", "b", "c"], ["a", "x"])).toEqual(["a", "b", "c", "x"]);
  });

  test("panes leaving on the right sit after a page opened in their place", () => {
    expect(mergePaneKeys(["a", "b", "c"], ["a", "x"], new Set(["x"]))).toEqual([
      "a",
      "x",
      "b",
      "c",
    ]);
    expect(mergePaneKeys(["a", "b"], ["a", "x", "y"], new Set(["x"]))).toEqual([
      "a",
      "x",
      "b",
      "y",
    ]);
  });

  test("with nothing shared, the old panes come first", () => {
    expect(mergePaneKeys(["a"], ["x"])).toEqual(["a", "x"]);
    expect(mergePaneKeys([], ["x"])).toEqual(["x"]);
  });
});

describe("history entries", () => {
  test("a saved stack is used when its last page is the URL", () => {
    const stack = [accounts, account];
    const state = { idx: 3, stack };
    expect(readStackFromHistory(state, PATH.ACCOUNT_DETAIL, p("account_id=A"))).toBe(stack);
  });

  test("an entry with no stack, a broken one, or one for another URL starts over", () => {
    const stack = [accounts, account];
    for (const state of [
      null,
      { idx: 1 },
      { idx: 1, stack: [] },
      { idx: 1, stack: [{ id: 1, path: "nope", search: "" }] },
      { idx: 1, stack: [{ id: "x", path: PATH.ACCOUNT_DETAIL, search: "account_id=B", companionSearch: 1 }] },
      { idx: 1, stack },
    ]) {
      const next = readStackFromHistory(state, PATH.ACCOUNT_DETAIL, p("account_id=B"));
      expect(paths(next)).toEqual([PATH.ACCOUNTS, PATH.ACCOUNT_DETAIL]);
      expect(next[1].search).toBe("account_id=B");
    }
  });

  test("a deep link opens beside its parent; a section root opens alone", () => {
    const deep = getDefaultStack(PATH.TRANSACTION_DETAIL, p("transaction_id=T&view_date=2026-05"));
    expect(paths(deep)).toEqual([PATH.TRANSACTIONS, PATH.TRANSACTION_DETAIL]);
    expect(deep[0].search).toBe("view_date=2026-05");
    expect(paths(getDefaultStack(PATH.BUDGETS, p("")))).toEqual([PATH.BUDGETS]);
    expect(paths(getDefaultStack(PATH.LOGIN, p("")))).toEqual([PATH.LOGIN]);
  });

  test("a link to a holding opens beside its account, so going back returns to it", () => {
    const holding = getDefaultStack(
      PATH.HOLDING_DETAIL,
      p("account_id=A&holding_id=H&view_date=2026-05"),
    );
    expect(paths(holding)).toEqual([PATH.ACCOUNTS, PATH.ACCOUNT_DETAIL, PATH.HOLDING_DETAIL]);
    expect(holding[1].search).toBe("view_date=2026-05&account_id=A");
    // A new holding with no account yet opens beside the list alone.
    expect(paths(getDefaultStack(PATH.HOLDING_DETAIL, p("")))).toEqual([
      PATH.ACCOUNTS,
      PATH.HOLDING_DETAIL,
    ]);
  });

  test("opening or closing a pane is a step; a filter on an open pane is not", () => {
    const stack = [accounts, account];
    expect(isStackStep(stack, [accounts])).toBe(true);
    expect(isStackStep(stack, [accounts, account, transactions])).toBe(true);
    expect(isStackStep([account], [{ ...account, companion: false }])).toBe(true);
    expect(isStackStep(stack, [accounts, { ...account, search: "account_id=B" }])).toBe(true);
    expect(
      isStackStep(stack, [accounts, { ...account, search: "account_id=A&view_date=2026-05" }]),
    ).toBe(false);
  });

  test("routes compare by page and params in any order, not by id", () => {
    expect(isSameRoute({ path: PATH.TRANSACTIONS, search: "a=1&b=2" }, route("z", PATH.TRANSACTIONS, "b=2&a=1"))).toBe(true);
    expect(isSameRoute(transactions, { ...transactions, path: PATH.ACCOUNTS })).toBe(false);
    expect(isSameStack([accounts], [{ ...accounts, id: "other" }])).toBe(true);
    expect(isSameStack([accounts], [{ ...accounts, companion: false }])).toBe(false);
    expect(isSameStack([accounts], [accounts, account])).toBe(false);
  });
});

describe("applyViewDate", () => {
  test("sets, replaces and clears the period on every pane", () => {
    const stack = [accounts, route("t", PATH.TRANSACTIONS, "view_date=2026-01&account_id=A")];
    const set = applyViewDate(stack, "2026-05");
    expect(set.map((r) => p(r.search).get("view_date"))).toEqual(["2026-05", "2026-05"]);
    expect(p(set[1].search).get("account_id")).toBe("A");
    expect(set[0].id).toBe("a");
    const cleared = applyViewDate(set, null);
    expect(cleared.map((r) => p(r.search).get("view_date"))).toEqual([null, null]);
  });

  test("leaves a pane that already shows the period untouched", () => {
    const stack = [route("t", PATH.TRANSACTIONS, "view_date=2026-05")];
    expect(applyViewDate(stack, "2026-05")[0]).toBe(stack[0]);
  });
});
