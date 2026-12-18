import { describe, test, expect } from "bun:test";
import {
  deriveActiveParams,
  getParentPath,
  isPageTreeStep,
  isSettingsPath,
  NON_NAVIGATIONAL_PARAMS,
  PATH,
  preserveViewDateAcrossBack,
} from "./router";
import { ScreenType } from "./context";

const p = (init: string) => new URLSearchParams(init);

/**
 * The two URLSearchParams args to `deriveActiveParams` come from the
 * router's `params` (steady-state = current URL; mid-transition = STILL
 * outgoing URL because `setParams` is deferred inside `endTransition`
 * behind a `setTimeout`) and `incomingParams` (mid-transition =
 * destination URL, set immediately). The naming below (`paramsLive` /
 * `paramsIncoming`) matches the router state names — NOT
 * "outgoing"/"live", which would mislead about which is which during
 * the animation window. See the JSDoc on `router.getActiveParams`.
 */
describe("deriveActiveParams", () => {
  test("outgoing caller (currentPath still matches its targetPath) under narrow reads params", () => {
    // At mid-transition, `path` still holds the outgoing route → `path
    // === targetPath` succeeds for the outgoing page. It reads
    // `params` (which still holds the outgoing URL). This is what
    // keeps the outgoing dropdown label from flashing empty during
    // slide-out.
    const paramsLive = p("account_type=depository");
    const paramsIncoming = p("account_id=abc");
    const out = deriveActiveParams(
      PATH.ACCOUNTS,
      PATH.ACCOUNTS,
      ScreenType.Narrow,
      paramsLive,
      paramsIncoming,
    );
    expect(out).toBe(paramsLive);
  });

  test("wide-screen bypass — currentPath differs but returns params anyway", () => {
    // Wide-screen skips the animation (`endTransition` runs
    // synchronously), so `screenType !== Narrow` short-circuits and
    // returns `params` regardless of currentPath.
    const paramsLive = p("account_type=depository");
    const paramsIncoming = p("account_id=abc");
    const out = deriveActiveParams(
      PATH.ACCOUNTS,
      PATH.ACCOUNT_DETAIL,
      ScreenType.Wide,
      paramsLive,
      paramsIncoming,
    );
    expect(out).toBe(paramsLive);
  });

  test("incoming caller (currentPath still on outgoing route) under narrow reads incomingParams", () => {
    // At mid-transition, `path` still holds the outgoing route →
    // `path === targetPath` fails for the incoming page. It reads
    // `incomingParams` (which holds the destination URL). This lets
    // the incoming page's title / lookup render its new URL on the
    // first paint of the slide-in, before the delayed `setParams`
    // fires ~300ms later.
    const paramsLive = p("account_type=depository");
    const paramsIncoming = p("account_id=abc");
    const out = deriveActiveParams(
      PATH.ACCOUNT_DETAIL,
      PATH.ACCOUNTS,
      ScreenType.Narrow,
      paramsLive,
      paramsIncoming,
    );
    expect(out).toBe(paramsIncoming);
  });

  test("foot-gun: passing sibling PATH on steady-state narrow returns incomingParams, not params", () => {
    // Bug case — the AccountsPage caller mistakenly passing
    // PATH.BUDGETS while the current page IS AccountsPage.
    // currentPath === ACCOUNTS !== BUDGETS, so under narrow it reads
    // incomingParams. The dropdown then never picks up URL changes
    // from AccountsPage. Pinning the behavior so a future refactor
    // can't silently change it.
    const paramsLive = p("account_type=depository");
    const paramsIncoming = p("");
    const out = deriveActiveParams(
      PATH.BUDGETS,
      PATH.ACCOUNTS,
      ScreenType.Narrow,
      paramsLive,
      paramsIncoming,
    );
    expect(out).toBe(paramsIncoming);
  });

  test("wide-screen keeps params even with wrong PATH", () => {
    // Wrong PATH under wide-screen still returns params — the target
    // check is short-circuited by `screenType !== Narrow`. So the
    // foot-gun only bites under narrow.
    const paramsLive = p("account_type=depository");
    const paramsIncoming = p("");
    const out = deriveActiveParams(
      PATH.BUDGETS,
      PATH.ACCOUNTS,
      ScreenType.Wide,
      paramsLive,
      paramsIncoming,
    );
    expect(out).toBe(paramsLive);
  });

  test("empty params on both sides — params still returned on match", () => {
    const paramsLive = p("");
    const paramsIncoming = p("");
    const out = deriveActiveParams(
      PATH.DASHBOARD,
      PATH.DASHBOARD,
      ScreenType.Narrow,
      paramsLive,
      paramsIncoming,
    );
    expect(out).toBe(paramsLive);
  });
});

/**
 * Which navigations leave a history entry behind. This is what decides
 * whether the header's back button walks pages or walks every period the
 * user stepped through on one page.
 */
describe("isPageTreeStep", () => {
  test("a different page is always a step", () => {
    expect(isPageTreeStep(PATH.ACCOUNTS, p(""), PATH.ACCOUNT_DETAIL, p("account_id=a"))).toBe(
      true,
    );
  });

  test("stepping the period on one page is not a step", () => {
    // The reported bug: `useViewDate`'s writer navigates same-path on
    // every prev/next/pick, so each one used to push an entry and back
    // rewound the date instead of leaving the page.
    expect(
      isPageTreeStep(PATH.DASHBOARD, p("view_date=2026-08"), PATH.DASHBOARD, p("view_date=2026-07")),
    ).toBe(false);
  });

  test("adding or removing the period param is not a step either", () => {
    // `resetViewDate` (the picker's Current button) DELETES the param, and
    // the first date pick ADDS it. Comparing only the keys present on one
    // side would miss both, and each would push an entry again.
    expect(isPageTreeStep(PATH.DASHBOARD, p("view_date=2026-08"), PATH.DASHBOARD, p(""))).toBe(
      false,
    );
    expect(isPageTreeStep(PATH.DASHBOARD, p(""), PATH.DASHBOARD, p("view_date=2026-08"))).toBe(
      false,
    );
  });

  test("toggling the transactions filter chips is not a step", () => {
    expect(
      isPageTreeStep(
        PATH.TRANSACTIONS,
        p("transactions_type=expenses"),
        PATH.TRANSACTIONS,
        p("transactions_type=expenses,deposits"),
      ),
    ).toBe(false);
  });

  test("toggling any of the four filter-chip families is not a step (same-page filter change)", () => {
    // Every `useMultiSelectQueryFilter` chip family in the app has to be in
    // NON_NAVIGATIONAL_PARAMS or the same-page toggle pushes a history entry
    // and back walks through chip states instead of leaving the page. One case
    // per section root:
    const cases: [PATH, string][] = [
      [PATH.ACCOUNTS, "account_type"],
      [PATH.BUDGETS, "budget_filter"],
      [PATH.DASHBOARD, "chart_type"],
      [PATH.TRANSACTIONS, "transactions_type"],
    ];
    for (const [path, key] of cases) {
      expect(
        isPageTreeStep(path, p(`${key}=a`), path, p(`${key}=a,b`)),
      ).toBe(false);
      // The empty-to-populated (or vice-versa) same-page toggle is the
      // exact click "clear all" fires. Also has to read as non-step.
      expect(isPageTreeStep(path, p(""), path, p(`${key}=a`))).toBe(false);
      expect(isPageTreeStep(path, p(`${key}=a`), path, p(""))).toBe(false);
    }
  });

  test("switching which entity the page shows IS a step", () => {
    // Same path, but a different account's detail page is a different
    // page in the tree — back has to return to the first one.
    expect(
      isPageTreeStep(
        PATH.ACCOUNT_DETAIL,
        p("account_id=a"),
        PATH.ACCOUNT_DETAIL,
        p("account_id=b"),
      ),
    ).toBe(true);
  });

  test("a navigational param changing alongside the period is a step", () => {
    // `go()` copies `view_date` into every cross-page navigation, so the
    // two kinds of param routinely change together. The non-navigational
    // one must not mask the other.
    expect(
      isPageTreeStep(
        PATH.ACCOUNT_DETAIL,
        p("account_id=a&view_date=2026-08"),
        PATH.ACCOUNT_DETAIL,
        p("account_id=b&view_date=2026-07"),
      ),
    ).toBe(true);
  });

  test("a navigational param appearing on only one side is a step", () => {
    // Comparing just the keys the CURRENT url has would read an added
    // param as "no key changed" and replace the entry, so back would skip
    // straight past the unfiltered page the user came from. The mirror
    // case (dropping the param) has the same hole.
    expect(isPageTreeStep(PATH.TRANSACTIONS, p(""), PATH.TRANSACTIONS, p("budget_id=b"))).toBe(
      true,
    );
    expect(isPageTreeStep(PATH.TRANSACTIONS, p("budget_id=b"), PATH.TRANSACTIONS, p(""))).toBe(
      true,
    );
  });

  test("navigating to the identical route is not a step", () => {
    expect(
      isPageTreeStep(PATH.BUDGETS, p("view_date=2026-08"), PATH.BUDGETS, p("view_date=2026-08")),
    ).toBe(false);
  });
});

/**
 * The NON_NAVIGATIONAL_PARAMS registry is the sole source that decides
 * push-vs-replace for a same-page param change. Every `useMultiSelectQueryFilter`
 * chip family + `useViewDate` writer has to be in it; a missing key silently
 * regresses back-button behavior on that section.
 */
describe("NON_NAVIGATIONAL_PARAMS registry", () => {
  test("covers every filter-chip param key + view_date — no silent drift", () => {
    // Anchoring this exact set means adding a new useMultiSelectQueryFilter
    // has to touch NON_NAVIGATIONAL_PARAMS, not silently pick a new key.
    expect([...NON_NAVIGATIONAL_PARAMS].sort()).toEqual([
      "account_type",
      "budget_filter",
      "chart_type",
      "transactions_type",
      "view_date",
    ]);
  });
});

/**
 * The fallback used when there is no session history to walk — a reload or
 * a shared link that opens straight onto a detail page.
 */
describe("getParentPath", () => {
  test("a detail page climbs to its section root", () => {
    expect(getParentPath(PATH.ACCOUNT_DETAIL)).toBe(PATH.ACCOUNTS);
    expect(getParentPath(PATH.HOLDING_DETAIL)).toBe(PATH.ACCOUNTS);
    expect(getParentPath(PATH.BUDGET_DETAIL)).toBe(PATH.BUDGETS);
    expect(getParentPath(PATH.BUDGET_CONFIG)).toBe(PATH.BUDGETS);
    expect(getParentPath(PATH.TRANSACTION_DETAIL)).toBe(PATH.TRANSACTIONS);
    expect(getParentPath(PATH.CHART_DETAIL)).toBe(PATH.DASHBOARD);
    expect(getParentPath(PATH.CHART_ACCOUNTS)).toBe(PATH.DASHBOARD);
  });

  test("the config subtree climbs to config — it has no navigator entry", () => {
    expect(getParentPath(PATH.CONNECTION_DETAIL)).toBe(PATH.CONFIG);
    expect(getParentPath(PATH.API_KEY_DETAIL)).toBe(PATH.CONFIG);
    expect(getParentPath(PATH.SHARE_DATA)).toBe(PATH.CONFIG);
  });

  test("a section root has no parent — this is where back stops", () => {
    // Drives `canGoBack`, so a root opened directly renders no back
    // button at all rather than one that hands the user to the previous
    // website.
    expect(getParentPath(PATH.DASHBOARD)).toBeUndefined();
    expect(getParentPath(PATH.BUDGETS)).toBeUndefined();
    expect(getParentPath(PATH.ACCOUNTS)).toBeUndefined();
    expect(getParentPath(PATH.TRANSACTIONS)).toBeUndefined();
    expect(getParentPath(PATH.CONFIG)).toBeUndefined();
  });
});

describe("isSettingsPath", () => {
  const settings = [PATH.CONFIG, PATH.CONNECTION_DETAIL, PATH.API_KEY_DETAIL, PATH.SHARE_DATA];

  test("is Config and every page opened from it", () => {
    settings.forEach((path) => expect(isSettingsPath(path)).toBe(true));
  });

  test("is no other page", () => {
    Object.values(PATH)
      .filter((path) => !settings.includes(path))
      .forEach((path) => expect(isSettingsPath(path)).toBe(false));
  });
});

/**
 * The popstate handler's `view_date`-preservation rule for BACK: the user
 * expects back to walk pages, not periods. Same rule applies to both the
 * app's back() button and the browser back button (popstate is the single
 * entry point). Forward navigation intentionally isn't patched — the
 * restored URL's `view_date` is what the user picked when they pushed
 * that entry.
 */
describe("preserveViewDateAcrossBack", () => {
  test("outgoing view_date wins when restored URL has a different one", () => {
    // Primary case: user is viewing view_date=2026-08 and hits back — restored
    // URL has view_date=2026-05 from an earlier push. Patched keeps 2026-08 so
    // the picker doesn't jump.
    const out = preserveViewDateAcrossBack(
      p("view_date=2026-08&account_id=a"),
      p("view_date=2026-05&account_id=b"),
    );
    expect(out.get("view_date")).toBe("2026-08");
    // Other params of the restored URL are preserved verbatim.
    expect(out.get("account_id")).toBe("b");
  });

  test("all time survives Back like any other period", () => {
    const out = preserveViewDateAcrossBack(
      p("view_date=all&account_id=a"),
      p("view_date=2026-05&account_id=b"),
    );
    expect(out.get("view_date")).toBe("all");
    expect(out.get("account_id")).toBe("b");
  });

  test("outgoing view_date wins when restored URL has none", () => {
    // The restored URL predates any period pick (view_date was never set
    // when the entry was pushed). Still fill it in with the current
    // period so the user doesn't get bumped back to Current.
    const out = preserveViewDateAcrossBack(
      p("view_date=2026-08"),
      p(""),
    );
    expect(out.get("view_date")).toBe("2026-08");
  });

  test("outgoing has no view_date (Current mode) — restored loses view_date too", () => {
    // Symmetric case: the user was on Current when they hit back. The
    // restored URL had a period pick from earlier — drop it so the user
    // stays on Current across the back. resetViewDate DELETES the param
    // rather than substituting a value, so "no view_date" IS the signal
    // for Current mode.
    const out = preserveViewDateAcrossBack(
      p(""),
      p("view_date=2026-05&account_id=b"),
    );
    expect(out.has("view_date")).toBe(false);
    expect(out.get("account_id")).toBe("b");
  });

  test("view_date already matches — same URLSearchParams reference back", () => {
    // The popstate handler branches on `patched !== nextParams` to decide
    // whether to `replaceState` — matching return-same-reference lets it
    // skip the redundant history write. Pinning that identity.
    const restored = p("view_date=2026-08&account_id=b");
    const out = preserveViewDateAcrossBack(
      p("view_date=2026-08&account_id=a"),
      restored,
    );
    expect(out).toBe(restored);
  });

  test("both sides missing view_date — same reference back (no-op)", () => {
    const restored = p("account_id=b");
    const out = preserveViewDateAcrossBack(p("account_id=a"), restored);
    expect(out).toBe(restored);
  });

  test("does not mutate the restored params object", () => {
    // The caller reads restored again via `nextParams` — the helper must
    // return a NEW URLSearchParams when patching, not edit-in-place.
    const restored = p("view_date=2026-05");
    preserveViewDateAcrossBack(p("view_date=2026-08"), restored);
    expect(restored.get("view_date")).toBe("2026-05");
  });
});
