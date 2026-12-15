import { useState, useEffect, useRef, useCallback, Dispatch, SetStateAction } from "react";
import { Timeout } from "client/common";
import { ScreenType } from "./context";
import {
  PaneRoute,
  PaneStack,
  VisiblePane,
  applyViewDate,
  canClosePane,
  closePaneAt,
  closePanesFrom,
  getCompanion,
  NARROW_BREAKPOINT,
  getPaneParams,
  getPaneWindow,
  hasNewPane,
  isSameStack,
  isStackStep,
  openFrom,
  readStackFromHistory,
  toPaneRoute,
} from "./paneStack";

export type TransitionDirection = "forward" | "backward";

export enum PATH {
  LOGIN = "login",
  BUDGETS = "budgets",
  BUDGET_DETAIL = "budget-detail",
  BUDGET_CONFIG = "budget-config",
  ACCOUNTS = "accounts",
  ACCOUNT_DETAIL = "account-detail",
  HOLDING_DETAIL = "holding-detail",
  SNAPSHOTS = "snapshots",
  PLAN_STATEMENT_IMPORT = "plan-statement-import",
  TRANSACTIONS = "transactions",
  TRANSACTION_DETAIL = "transaction-detail",
  CONFIG = "config",
  CONNECTION_DETAIL = "connection-detail",
  API_KEY_DETAIL = "api-key-detail",
  SHARE_DATA = "share-data",
  DASHBOARD = "dashboard",
  CHART_DETAIL = "chart-detail",
  CHART_ACCOUNTS = "chart-accounts",
}

/**
 * Pure helper backing `router.getActiveParams`. Extracted so it can be
 * unit-tested without mounting the router hook. See the docstring on
 * `getActiveParams` inside `useRouter` for the semantics + the foot-gun
 * on passing a sibling page's PATH.
 */
export const deriveActiveParams = (
  targetPath: PATH,
  currentPath: PATH,
  screenType: ScreenType,
  params: URLSearchParams,
  incomingParams: URLSearchParams,
): URLSearchParams => {
  if (currentPath === targetPath || screenType !== ScreenType.Narrow) return params;
  return incomingParams;
};

const getHighLevelPage = (path: string): PATH | undefined => {
  switch (path) {
    case PATH.BUDGETS:
    case PATH.BUDGET_DETAIL:
    case PATH.BUDGET_CONFIG:
      return PATH.BUDGETS;
    case PATH.ACCOUNTS:
    case PATH.ACCOUNT_DETAIL:
    case PATH.HOLDING_DETAIL:
    case PATH.SNAPSHOTS:
    case PATH.PLAN_STATEMENT_IMPORT:
      return PATH.ACCOUNTS;
    case PATH.TRANSACTIONS:
    case PATH.TRANSACTION_DETAIL:
      return PATH.TRANSACTIONS;
    case PATH.DASHBOARD:
    case PATH.CHART_DETAIL:
    case PATH.CHART_ACCOUNTS:
      return PATH.DASHBOARD;
  }
};

/**
 * URL params that describe HOW the current page is being viewed rather than
 * WHICH page the user is on. Changing only these is not a step through the
 * page tree, so it REPLACES the history entry instead of pushing one.
 *
 * Without this, every period step in the header's date picker leaves a
 * history entry behind, and the back button walks back through the view
 * dates one at a time instead of leaving the page.
 *
 * - `view_date` — the period every page renders against. `useViewDate`'s
 *   writer navigates same-path on each prev/next/pick.
 * - `transactions_type` / `account_type` / `budget_filter` / `chart_type`
 *   — every `useMultiSelectQueryFilter` chip on the four sections. Each
 *   filter's `toggle` / `clearAll` navigates same-path on click, and they
 *   all share the same "filter state stays put across a page change,
 *   but toggling a chip is not a page change" contract. Arriving at any
 *   of these pages *with* a preset filter (e.g. Transactions from the
 *   budget detail page) is a genuine step because the path changes.
 *
 * Every other param in the app identifies which entity's page is open
 * (`account_id`, `budget_id`, `transaction_id`, `chart_id`, …), so a change
 * to one is a real navigation and stays pushed.
 */
export const NON_NAVIGATIONAL_PARAMS = new Set([
  "view_date",
  "transactions_type",
  "account_type",
  "budget_filter",
  "chart_type",
]);

/**
 * The parent page to fall back to when the back button has no in-session
 * history to walk — a reload or a shared link that lands straight on a
 * detail page. `getHighLevelPage` covers the four navigator sections;
 * the config subtree has no navigator entry, so it is named here.
 *
 * Only a FALLBACK. Several pages have more than one parent
 * (`transaction-detail` hangs off both Accounts and Transactions,
 * `connection-detail` off both Accounts and Config), so the real
 * previous page comes from session history whenever there is one.
 * Returns `undefined` for a section root, which is where back stops.
 */
export const getParentPath = (path: PATH): PATH | undefined => {
  if (
    path === PATH.CONNECTION_DETAIL ||
    path === PATH.API_KEY_DETAIL ||
    path === PATH.SHARE_DATA
  ) {
    return PATH.CONFIG;
  }
  const section = getHighLevelPage(path);
  return section === path ? undefined : section;
};

/**
 * The settings pages: Config and the pages opened from it. The header
 * menu opens and leaves them as one section, and no transactions list
 * sits beside them.
 */
export const isSettingsPath = (path: PATH) =>
  path === PATH.CONFIG || getParentPath(path) === PATH.CONFIG;

/**
 * Whether navigating from one route to another is a step through the page
 * tree (push a history entry) rather than a change of view on the page the
 * user is already on (replace it).
 *
 * Exported for unit testing; `go()` is the only caller.
 */
export const isPageTreeStep = (
  fromPath: PATH,
  fromParams: URLSearchParams,
  toPath: PATH,
  toParams: URLSearchParams,
): boolean => {
  if (fromPath !== toPath) return true;
  // Same page: a step only if a param that identifies the page changed.
  // Compare the union of both sides' keys so that ADDING or REMOVING a
  // navigational param counts, not just editing one that exists on both.
  const keys = new Set([...fromParams.keys(), ...toParams.keys()]);
  for (const key of keys) {
    if (NON_NAVIGATIONAL_PARAMS.has(key)) continue;
    if (fromParams.get(key) !== toParams.get(key)) return true;
  }
  return false;
};

/**
 * Pure helper used by the popstate handler to patch the restored URL's
 * `view_date` so a back navigation NEVER changes which period the user is
 * viewing. Returns a new URLSearchParams; the input is not mutated.
 *
 * Symmetric on both directions of the mismatch:
 * - Outgoing has `view_date=X`, restored has `view_date=Y` (or missing) →
 *   patched has `view_date=X`.
 * - Outgoing has no `view_date` (Current mode), restored has `view_date=Y` →
 *   patched has `view_date` DROPPED (stay on Current across back).
 *
 * `null` in / `null` out on the outgoing side both mean "no view_date on
 * the URL," which is the app's Current-mode signal (`useViewDate`'s
 * `resetViewDate` deletes the param rather than substituting a value).
 *
 * Exported for unit testing; the popstate handler in `useRouter` is the
 * only production caller.
 */
export const preserveViewDateAcrossBack = (
  outgoingParams: URLSearchParams,
  restoredParams: URLSearchParams,
): URLSearchParams => {
  const outgoing = outgoingParams.get("view_date");
  const restored = restoredParams.get("view_date");
  if ((outgoing ?? null) === (restored ?? null)) return restoredParams;
  const patched = new URLSearchParams(restoredParams);
  if (outgoing) {
    patched.set("view_date", outgoing);
  } else {
    patched.delete("view_date");
  }
  return patched;
};

/**
 * Index of the current entry within this session's history, carried on
 * `history.state` so it survives a browser back/forward. Reading it back
 * out in the popstate handler is what tells the router which direction the
 * user moved — `event.state` is the entry being restored, not the one
 * being left.
 */
type HistoryState = { idx: number; stack?: PaneStack } | null;

const getHistoryIndex = (state: unknown): number => {
  const idx = (state as HistoryState)?.idx;
  return typeof idx === "number" ? idx : 0;
};

export interface ClientRouter {
  path: PATH;
  params: URLSearchParams;
  transition: {
    incomingPath: PATH;
    incomingParams: URLSearchParams;
    transitioning: boolean;
    direction: TransitionDirection | undefined;
    /**
     * Vertical offset applied to the slide-in / slide-out panels during
     * a forward/backward transition so both pages visually share the
     * outgoing scroll position. Snapshots `window.scrollY` at transition
     * start and resets to 0 when the new page's saved scroll is restored.
     */
    slideAnchorY: number;
  };
  getActiveParams: (targetPath: PATH) => URLSearchParams;
  /**
   * The pages open, left to right; the last one is `path`/`params`. Wide
   * layouts show as many of the last ones as fit (see `paneStack.ts`).
   */
  stack: PaneStack;
  /** The close button on a pane: that page goes, the others stay. */
  closePane: (paneId: string) => void;
  /** A page leaving by itself: it and the pages opened from it close. */
  closePanesFrom: (paneId: string) => void;
  /**
   * How many open pages sit off screen to the right because the pane
   * back button moved the window left (see `getPaneWindow`). 0 shows the
   * newest pages. Not a history entry: browser back/forward, a reload and
   * opening a page all start from 0 again.
   */
  hiddenRight: number;
  /** The pane back and forward buttons: move the window over the stack. */
  setHiddenRight: (count: number) => void;
  go: (path: PATH, options?: GoOptions) => void;
  forward: (options?: NavigateOptions) => void;
  back: (options?: NavigateOptions) => void;
  /**
   * Steps back through this session's history past every entry
   * `isLeaving` matches, to the newest entry before them. False, with
   * nothing done, when this session does not know such an entry.
   */
  backOut: (isLeaving: (entry: PaneStack) => boolean) => boolean;
  /**
   * Whether `back()` has anywhere to go — an earlier page in this session,
   * or a parent in the page tree. False on a section root opened directly.
   * Read by the header's menu toggle; the pane back button is a different
   * thing (`hiddenRight`) and never walks history.
   */
  canGoBack: boolean;
}

export type GoOptions = NavigateOptions & {
  params?: URLSearchParams;
  /**
   * `router.go()` copies `view_date` from the current URL into the new
   * params by default, so cross-page navigation stays anchored to the
   * period the user was viewing. Pass `preserveViewDate: false` to
   * bypass — needed for `useViewDate`'s `resetViewDate` (the modal's
   * Current button) which wants to REMOVE the param entirely, not have
   * it re-injected.
   */
  preserveViewDate?: boolean;
  /**
   * Start over with `path` as the only open page, as the navigator tabs
   * do. Without it, the page opens to the right of the page the call came
   * from (`from`/`source`), or of the last open page.
   */
  reset?: boolean;
  /**
   * Set by `scopeRouterToPane`: the route of the pane whose page made the
   * call. Pages never pass it themselves.
   */
  source?: PaneRoute;
};

export interface NavigateOptions {
  animate?: boolean;
}

export const DEFAULT_TRANSITION_DURATION = 300;

let isRouterRegistered = false;

/**
 * Per-(path+params) scroll memory. Survives in-session navigation
 * (module-level Map, like `stateMemory` in `cache.ts`) but NOT page
 * reload. Key is the URL minus the leading slash, so each filter combo
 * has its own scroll position (e.g. `/transactions?budget_id=X` and
 * `/transactions?budget_id=Y` track independently).
 *
 * Reset to 0 if no entry is present, matching the historical behavior
 * of always-scroll-to-top.
 */
export const scrollMemory = new Map<string, number>();

export const getScrollKey = (path: PATH, params?: URLSearchParams): string => {
  const paramString = params?.toString();
  return path + (paramString ? "?" + paramString : "");
};

const getPath = () => {
  const locationPath = window.location.pathname.split("/")[1];
  const foundInLocation = Object.values(PATH).find((e) => e === locationPath);
  if (foundInLocation) return foundInLocation;
  const localStoragePath = window.localStorage.getItem("path") || "";
  const foundInLocalStorage = getHighLevelPage(localStoragePath);
  if (foundInLocalStorage) return foundInLocalStorage;
  return PATH.DASHBOARD;
};

const getParams = () => {
  return new URLSearchParams(window.location.search);
};

const getURLString = (path: PATH, params?: URLSearchParams) => {
  const paramString = params?.toString();
  return "/" + path + (paramString ? "?" + paramString : "");
};

export const useRouter = (screenType: ScreenType): ClientRouter => {
  const [path, _setPath] = useState<PATH>(getPath());
  const setPath: Dispatch<SetStateAction<PATH>> = useCallback(
    (value) => {
      _setPath((oldValue) => {
        const valueToStore = value instanceof Function ? value(oldValue) : value;
        window.localStorage.setItem("path", valueToStore);
        return valueToStore;
      });
    },
    [_setPath],
  );

  const [incomingPath, setIncomingPath] = useState(getPath());
  const [params, setParams] = useState(getParams());
  const [incomingParams, setIncomingParams] = useState(getParams());
  const [direction, setDirection] = useState<TransitionDirection>("forward");
  const [slideAnchorY, setSlideAnchorY] = useState(0);

  // Position within this session's history. State (not just a ref) because
  // the header reads `canGoBack` during render. The ref mirrors it so the
  // popstate listener — registered once, and so closed over the first
  // render's values — reads the live value instead of a stale 0.
  const [historyIndex, setHistoryIndex] = useState(() =>
    getHistoryIndex(window.history.state),
  );
  const historyIndexRef = useRef(historyIndex);
  const setHistoryIndexTo = useCallback((idx: number) => {
    historyIndexRef.current = idx;
    setHistoryIndex(idx);
  }, []);

  const [stack, setStack] = useState<PaneStack>(() =>
    readStackFromHistory(window.history.state, getPath(), getParams()),
  );
  // Read by callbacks that outlive a render (the popstate listener, pane
  // routers held by pages) so they act on the stack as it is now.
  const stackRef = useRef(stack);
  // The stack each history entry of this session holds, by index, so that
  // closing the page the user just opened can step back to the entry
  // before it instead of pushing a copy of it.
  const stackByIndex = useRef(new Map<number, PaneStack>([[historyIndex, stack]]));
  // Pages the pane back button has moved off screen to the right. Reset
  // when a page opens, so the page the user just opened is on screen.
  // When pages close, it counts the hidden ones still open, so the pages
  // on screen stay on screen.
  const [hiddenRight, _setHiddenRight] = useState(0);
  const hiddenRightRef = useRef(0);
  const setHiddenRight = useCallback((count: number) => {
    const next = Math.max(0, Math.min(count, stackRef.current.length - 1));
    hiddenRightRef.current = next;
    _setHiddenRight(next);
  }, []);
  const setStackTo = useCallback((next: PaneStack) => {
    const current = stackRef.current;
    const hidden = hiddenRightRef.current;
    let nextHidden = 0;
    if (hidden > 0 && !hasNewPane(current, next)) {
      const hiddenIds = new Set(current.slice(current.length - hidden).map(({ id }) => id));
      nextHidden = next.filter(({ id }) => hiddenIds.has(id)).length;
    }
    if (nextHidden !== hidden) {
      hiddenRightRef.current = nextHidden;
      _setHiddenRight(nextHidden);
    }
    stackRef.current = next;
    setStack(next);
  }, []);

  // The earlier page a phone shows instead of the newest one, if any.
  // The one-page slide below animates `path`, the newest page, which is
  // not the one on screen then, so moves from there swap without it.
  const screenTypeRef = useRef(screenType);
  screenTypeRef.current = screenType;
  const getRevealedOnPhone = useCallback(() => {
    if (screenTypeRef.current !== ScreenType.Narrow) return undefined;
    const length = stackRef.current.length;
    const { end } = getPaneWindow(length, 1, hiddenRightRef.current);
    return end < length ? stackRef.current[end - 1] : undefined;
  }, []);
  const recordHistory = useCallback((idx: number, next: PaneStack, isPush: boolean) => {
    const byIndex = stackByIndex.current;
    if (isPush) for (const key of [...byIndex.keys()]) if (key >= idx) byIndex.delete(key);
    byIndex.set(idx, next);
  }, []);

  // Save the starting stack on the entry the app opened on, so a reload
  // or a later back to it restores the same panes.
  useEffect(() => {
    const state: HistoryState = { idx: historyIndexRef.current, stack: stackRef.current };
    window.history.replaceState(state, "", window.location.href);
  }, []);

  const isAnimationEnabled = useRef(false);

  // Set while a close waits for the browser to step back, so a second
  // click landing before the step does not act on the stack it leaves.
  // Cleared by the popstate listener, or after a second if none comes.
  const pendingBack = useRef(false);
  const pendingBackTimeout = useRef<Timeout>();

  // Mirror current path/params into refs so `transition()` can read the
  // OUTGOING route at the moment it's invoked. `getPath()`/`getParams()`
  // (which read window.location) are NOT safe here: the popstate
  // listener fires AFTER the browser has already updated the URL to the
  // back-target, so window.location at that point is the INCOMING route,
  // not the outgoing one. Using refs keyed off React state survives that.
  const currentPathRef = useRef(getPath());
  const currentParamsRef = useRef(getParams());

  const timeout = useRef<Timeout>();
  // Handle of the in-flight scroll-restore rAF loop, so a new
  // transition can cancel a stale loop before its terminal
  // setSlideAnchorY(0) / scrollTo fires mid-slide.
  const rafHandle = useRef<number>();

  // `skipScrollRestore` short-circuits the endTransition scroll-restore
  // rAF loop. Same-path navigation (a control changing query params on
  // the currently-mounted page) preserves the DOM — the caller usually
  // wants to control scroll itself (e.g. a section header wanting to
  // `scrollIntoView` on unfold). Without this, the router's terminal
  // `window.scrollTo(0, restoredY=0)` fires 16× across 250ms and
  // clobbers any scroll the caller set up.
  const transition = useCallback(
    (
      newPath: PATH,
      newParams: URLSearchParams,
      newStack: PaneStack,
      skipScrollRestore = false,
    ) => {
      // Read before the stack changes: an earlier page on a phone's
      // screen holds the window's scroll, not the newest page.
      const revealed = getRevealedOnPhone();
      if (revealed) isAnimationEnabled.current = false;

      // The panes change at once; only the narrow layout's one-page slide
      // below waits for the animation.
      setStackTo(newStack);

      // Supersede any in-flight transition tail before starting a new
      // one: cancel the pending animated endTransition AND the
      // scroll-restore rAF loop. Without this, a rapid re-navigation
      // leaves a stale loop running whose terminal setSlideAnchorY(0)
      // and window.scrollTo fire mid-slide of THIS transition —
      // collapsing its anchor (the jolt the feature prevents) and
      // fighting the new page's scroll.
      clearTimeout(timeout.current);
      if (rafHandle.current !== undefined) cancelAnimationFrame(rafHandle.current);

      // Snapshot OUTGOING scroll position keyed by the outgoing path —
      // read from the ref (not window.location), see comment above — or
      // by the earlier page a phone shows, whose scroll the window holds.
      const outgoingPath = currentPathRef.current;
      const outgoingParams = currentParamsRef.current;
      const outgoingScrollY = window.scrollY;
      const outgoingKey = revealed
        ? getScrollKey(revealed.path, getPaneParams(revealed))
        : getScrollKey(outgoingPath, outgoingParams);
      scrollMemory.set(outgoingKey, outgoingScrollY);

      // Advance the current-route refs IMMEDIATELY, not in
      // endTransition. endTransition is cancelled by a rapid
      // re-navigation (clearTimeout above), so if the refs only
      // advanced there, the interrupting transition would read this
      // stale outgoing route and mis-key its own snapshot under it —
      // clobbering the previous page's real saved scrollY with the
      // mid-animation (often clamped-to-0) value.
      currentPathRef.current = newPath;
      currentParamsRef.current = newParams;

      // Set the slide-anchor offset to the INCOMING page's OWN saved
      // scroll position. The fixed-positioned previousPage / nextPage
      // panels default to showing content from y=0; shifting their
      // `top` by `-incomingSavedY` makes the sliding-in page render at
      // exactly the scroll position it had when the user last left it,
      // matching the post-transition restore — so there's no jump at
      // the moment the page swaps into normal flow. The outgoing
      // (currentPage) is relative-positioned and ignores this offset,
      // continuing to render at its in-progress scrollY.
      const incomingSavedY = scrollMemory.get(getScrollKey(newPath, newParams)) ?? 0;
      setSlideAnchorY(incomingSavedY);

      setIncomingPath(newPath);
      setIncomingParams(newParams);

      const endTransition = () => {
        // Restore INCOMING scroll position (or 0 if never visited).
        // The new page may need async data fetches + layout passes
        // before its content reaches the target scrollHeight, so a
        // single `requestAnimationFrame` is not enough — `scrollTo`
        // would clamp to the partial height. Retry across a few
        // frames until either the actual `scrollY` matches the
        // requested value OR ~250ms have elapsed, whichever comes
        // first. Bounded by a max-attempt count so a genuinely-short
        // page (where target Y is unreachable) doesn't loop forever.
        const restoredY = scrollMemory.get(getScrollKey(newPath, newParams)) ?? 0;
        setPath(newPath);
        setParams(newParams);

        if (skipScrollRestore) {
          isAnimationEnabled.current = false;
          return;
        }

        const startedAt = performance.now();
        let attempts = 0;
        const tryRestore = () => {
          window.scrollTo(0, restoredY);
          attempts++;
          const reached = Math.abs(window.scrollY - restoredY) < 1;
          const tooLong = performance.now() - startedAt > 250;
          if (reached || tooLong || attempts > 16) {
            rafHandle.current = undefined;
            setSlideAnchorY(0);
            return;
          }
          rafHandle.current = requestAnimationFrame(tryRestore);
        };
        rafHandle.current = requestAnimationFrame(tryRestore);

        isAnimationEnabled.current = false;
      };

      // Same-path (query-param-only) transitions never slide. Animation
      // is meaningful for a NEW view — a URL that swapped one filter for
      // another, or a browser-back stepping through the view_date
      // history on the current page, should not flash a 300ms slide
      // over otherwise-identical layout. Callers that navigate
      // explicitly (e.g. `useMultiSelectQueryFilter`'s writer) already
      // pass `animate: false` to `go()`, but browser-driven popstate
      // flips this on: `back()` defaults `isAnimationEnabled.current =
      // true`, and popstate can't know whether the target is same-path.
      // Detect it here instead — the refs advanced above hold the
      // outgoing route.
      const isSamePath = newPath === outgoingPath;
      if (isSamePath) {
        isAnimationEnabled.current = false;
      }

      if (window.innerWidth < NARROW_BREAKPOINT && isAnimationEnabled.current) {
        timeout.current = setTimeout(endTransition, DEFAULT_TRANSITION_DURATION);
      } else {
        endTransition();
      }
    },
    [setPath, setStackTo, getRevealedOnPhone],
  );

  useEffect(() => {
    if (!isRouterRegistered) {
      const listner = (event: PopStateEvent) => {
        // `event.state` belongs to the entry being RESTORED, so comparing
        // it against the index we were sitting on says which way the user
        // moved. Browser back/forward reach the router only through here,
        // and without this they would animate in whatever direction the
        // last programmatic navigation happened to set.
        pendingBack.current = false;
        const nextIndex = getHistoryIndex(event.state);
        const isBackward = nextIndex < historyIndexRef.current;
        setDirection(isBackward ? "backward" : "forward");
        setHistoryIndexTo(nextIndex);

        // Preserve `view_date` across a BACK navigation — user's mental
        // model is "back means previous PAGE, not previous date." Without
        // this, `window.history.back()` restores the pushed URL's
        // `view_date` verbatim, so any earlier navigation that pushed a
        // different period walks the picker back to it and the user
        // suddenly sees a different month. Applies to both browser back
        // and app back button — this handler is the single entry point
        // for both. On forward, do nothing: the restored URL's
        // `view_date` is what the user picked when they pushed the entry.
        let nextParams = getParams();
        // Read before the period patch below: the saved stack's last page
        // is the URL as it was pushed.
        let nextStack = readStackFromHistory(event.state, getPath(), nextParams);
        if (isBackward) {
          const patched = preserveViewDateAcrossBack(
            currentParamsRef.current,
            nextParams,
          );
          if (patched !== nextParams) {
            nextStack = applyViewDate(nextStack, patched.get("view_date"));
            const url = getURLString(getPath(), patched);
            window.history.replaceState({ idx: nextIndex, stack: nextStack }, "", url);
            nextParams = patched;
          }
        }
        recordHistory(nextIndex, nextStack, false);

        // Back/forward show the entry's newest pages, as a reload would.
        // After `transition`, which reads the window it is leaving.
        transition(getPath(), nextParams, nextStack);
        hiddenRightRef.current = 0;
        _setHiddenRight(0);
      };
      window.addEventListener("popstate", listner, false);
      isRouterRegistered = true;
    }
  }, [transition, setHistoryIndexTo, recordHistory]);

  /**
   * Make `next` the open pages. The URL becomes its last page. Opening or
   * closing a pane is a step the back button walks (push); a change of
   * view on pages that stay open overwrites the entry it happened on
   * (replace), so back steps through pages rather than through every
   * period or filter the user tried. `forceReplace` is for `back`'s
   * page-tree fallback, which climbs into the entry it started on instead
   * of pushing a new one.
   */
  const commitStack = useCallback(
    (
      requested: PaneStack,
      animate: boolean,
      // Named `transitionDirection` to avoid shadowing the outer
      // `[direction, setDirection] = useState(...)` state variable.
      transitionDirection: TransitionDirection,
      forceReplace = false,
    ) => {
      const current = stackRef.current;
      // The same pages keep their ids, so nothing remounts.
      const next = isSameStack(current, requested) ? current : requested;
      isAnimationEnabled.current = animate;
      setDirection(transitionDirection);

      // Decided BEFORE `transition`, which advances the refs this reads.
      const isStep = !forceReplace && isStackStep(current, next);

      const top = next[next.length - 1];
      const topParams = getPaneParams(top);
      // The newest page changing in place (a control changing query
      // params on it) keeps its id and its DOM state. Let the caller
      // handle scroll — see the `skipScrollRestore` comment on
      // `transition` above. A new page with the same path, opened from
      // an earlier page a phone shows, gets a new id and its own scroll.
      const skipScrollRestore = top.id === current[current.length - 1]?.id;
      transition(top.path, topParams, next, skipScrollRestore);

      // The URL updates either way, so reload and share keep working.
      const url = getURLString(top.path, topParams);
      if (isStep) {
        const nextIndex = historyIndexRef.current + 1;
        const state: HistoryState = { idx: nextIndex, stack: next };
        window.history.pushState(state, "", url);
        setHistoryIndexTo(nextIndex);
        recordHistory(nextIndex, next, true);
      } else {
        const state: HistoryState = { idx: historyIndexRef.current, stack: next };
        window.history.replaceState(state, "", url);
        recordHistory(historyIndexRef.current, next, false);
      }
    },
    [transition, setHistoryIndexTo, recordHistory],
  );

  /** Where a pane is on the stack now: `stack.length` for the companion. */
  const findPane = useCallback((paneId: string): number | undefined => {
    const current = stackRef.current;
    const index = current.findIndex((route) => route.id === paneId);
    if (index !== -1) return index;
    if (getCompanion(current)?.id === paneId) return current.length;
    return undefined;
  }, []);

  /**
   * Closing panes. When the result is the stack the previous history
   * entry holds — closing the page the user just opened — this goes back
   * to that entry rather than pushing a copy of it, so the back button
   * afterwards does not reopen the page.
   */
  const close = useCallback(
    (next: PaneStack) => {
      if (pendingBack.current) return;
      const current = stackRef.current;
      if (isSameStack(current, next)) return;
      const idx = historyIndexRef.current;
      const before = stackByIndex.current.get(idx - 1);
      const viewDate = getPaneParams(current[current.length - 1]).get("view_date");
      if (idx > 0 && before && isSameStack(applyViewDate(before, viewDate), next)) {
        isAnimationEnabled.current = true;
        setDirection("backward");
        pendingBack.current = true;
        clearTimeout(pendingBackTimeout.current);
        pendingBackTimeout.current = setTimeout(() => (pendingBack.current = false), 1000);
        window.history.back();
        return;
      }
      commitStack(next, true, "backward");
    },
    [commitStack],
  );

  const navigate = useCallback(
    (target: PATH, options: GoOptions | undefined, transitionDirection: TransitionDirection) => {
      const {
        params: providedParams,
        animate = true,
        preserveViewDate = true,
        reset = false,
        source,
      } = options || {};
      if (pendingBack.current) return;

      // Preserve `view_date` across every cross-page navigation. Users
      // expect the period they're viewing to persist as they move
      // between pages — jumping from `/budgets?view_date=2026-05` to a
      // detail view or the accounts page should keep them anchored to
      // May 2026 rather than snapping back to the current month.
      //
      // Skip preservation when:
      // - Caller sets `preserveViewDate: false` — explicit opt-out for
      //   `resetViewDate` (the modal's Current button), which wants to
      //   REMOVE the param entirely, not have it re-injected.
      // - Caller supplies `view_date` in `options.params` — caller wins.
      // - Current URL has NO `view_date` (Current mode = implicit "now")
      //   — no injection, so bookmarks stay clean.
      const finalParams = new URLSearchParams(providedParams);
      if (preserveViewDate && !finalParams.has("view_date")) {
        const currentViewDate = currentParamsRef.current.get("view_date");
        if (currentViewDate) finalParams.set("view_date", currentViewDate);
      }

      const current = stackRef.current;
      const destination = { path: target, params: finalParams };
      let next: PaneStack;
      // Set when the page asked for is already open but off screen to the
      // right: the pages after it close and the view returns to the right
      // end, so it shows, as opening a page always does.
      let reveals = false;
      if (reset) {
        next = [toPaneRoute(target, finalParams)];
      } else if (source) {
        // Looked up by id, not by the position the pane rendered at: a
        // pane to its left may have closed since.
        const from = findPane(source.id);
        // A pane that has already closed — a click landing while it
        // slides out — opens nothing.
        if (from === undefined) return;
        const sourceNow = current[from] ?? getCompanion(current) ?? source;
        next = openFrom(current, from, sourceNow, destination);
        const isHidden = from + 1 >= current.length - hiddenRightRef.current;
        if (next === current && from + 1 < current.length && isHidden) {
          next = current.slice(0, from + 2);
          reveals = true;
        }
      } else {
        const last = current.length - 1;
        next = openFrom(current, last, current[last], destination);
      }
      next = applyViewDate(next, finalParams.get("view_date"));
      const isReturn =
        !reset &&
        next.length < current.length &&
        next.every((route, i) => route.id === current[i].id);
      if (isReturn) close(next);
      else if (!reveals) commitStack(next, animate, transitionDirection);
      else if (getRevealedOnPhone()) {
        // The newest page, already open: no history to step, but the
        // window's scroll moves from the page on screen to it.
        const top = current[current.length - 1];
        transition(top.path, getPaneParams(top), current);
      }
      // A step back in history resets the view when it lands.
      if (reveals && !pendingBack.current) setHiddenRight(0);
    },
    [commitStack, findPane, close, setHiddenRight, getRevealedOnPhone, transition],
  );

  const go = useCallback(
    (target: PATH, options?: GoOptions) => navigate(target, options, "forward"),
    [navigate],
  );

  const forward = useCallback((options?: NavigateOptions) => {
    const { animate = true } = options || {};
    isAnimationEnabled.current = animate;
    setDirection("forward");
    window.history.forward();
  }, []);

  /**
   * Session history first: it knows which of a page's several parents the
   * user actually came through, and with which params. Only when there is
   * none — a reload or a shared link opening straight onto a detail page —
   * does back close the last page instead, which leaves its parent open
   * (`getDefaultStack` opened it beside the page). `history.back()` there
   * would hand the user to whatever site preceded the app.
   */
  const back = useCallback(
    (options?: NavigateOptions) => {
      const { animate = true } = options || {};
      if (historyIndexRef.current > 0) {
        isAnimationEnabled.current = animate;
        setDirection("backward");
        window.history.back();
        return;
      }
      const current = stackRef.current;
      const last = current.length - 1;
      if (canClosePane(current, last)) {
        commitStack(closePanesFrom(current, last), animate, "backward", true);
      }
    },
    [commitStack],
  );

  const backOut = useCallback(
    (isLeaving: (entry: PaneStack) => boolean) => {
      const idx = historyIndexRef.current;
      for (let i = idx - 1; i >= 0; i--) {
        const entry = stackByIndex.current.get(i);
        if (!entry) return false;
        if (isLeaving(entry)) continue;
        isAnimationEnabled.current = true;
        setDirection("backward");
        window.history.go(i - idx);
        return true;
      }
      return false;
    },
    [],
  );

  const closePane = useCallback(
    (paneId: string) => {
      const index = findPane(paneId);
      if (index !== undefined) close(closePaneAt(stackRef.current, index));
    },
    [close, findPane],
  );

  const closePanesFromPane = useCallback(
    (paneId: string) => {
      const index = findPane(paneId);
      if (index !== undefined) close(closePanesFrom(stackRef.current, index));
    },
    [close, findPane],
  );

  /**
   * URL params source for a page or component that renders during a
   * narrow-screen route transition — while BOTH the outgoing and
   * incoming page share the DOM for the slide animation.
   *
   * `targetPath` must be the {@link PATH} the caller BELONGS to.
   * The state model during a narrow-screen animated transition (see
   * `transition()` above, which calls `setIncomingPath` / `setIncomingParams`
   * immediately but defers `setPath` / `setParams` inside `endTransition`
   * behind a `setTimeout(..., DEFAULT_TRANSITION_DURATION)`):
   *
   * - `path` still holds the OUTGOING route.
   * - `params` still holds the OUTGOING URL params.
   * - `incomingPath` holds the DESTINATION route.
   * - `incomingParams` holds the DESTINATION URL params.
   *
   * So for the OUTGOING caller, `path === targetPath` succeeds and this
   * returns `params` — the caller keeps rendering its own URL as it slides
   * out. For the INCOMING caller, `path === targetPath` fails (path still
   * holds the outgoing route), and this returns `incomingParams` — the
   * caller reads its destination URL before the delayed `setParams` fires
   * ~300ms later, avoiding a flash-empty title / filter / detail lookup
   * on the first paint.
   *
   * Wide-screen viewports skip the animation entirely (`endTransition`
   * runs synchronously), so the `screenType !== Narrow` guard returns
   * `params` unconditionally — reads and writes stay in sync.
   *
   * Passing the wrong `PATH` (a sibling page's identity) silently keeps
   * the caller reading `incomingParams` at steady-state under narrow,
   * which reads as "the filter dropdown never updates from the URL" —
   * verify the arg matches the enclosing route.
   */
  const getActiveParams = useCallback(
    (targetPath: PATH) => deriveActiveParams(targetPath, path, screenType, params, incomingParams),
    [path, screenType, params, incomingParams],
  );

  return {
    path,
    params,
    transition: {
      incomingPath,
      incomingParams,
      transitioning: incomingPath !== path,
      direction: incomingPath !== path ? direction : undefined,
      slideAnchorY,
    },
    getActiveParams,
    stack,
    closePane,
    closePanesFrom: closePanesFromPane,
    hiddenRight,
    setHiddenRight,
    go,
    forward,
    back,
    backOut,
    canGoBack: historyIndex > 0 || canClosePane(stack, stack.length - 1),
  };
};

/**
 * The router a page inside one pane of the wide layout sees: its own
 * route as `path`/`params`, `go` opening pages to the right of it, and
 * `back` closing it along with the pages opened from it. Pages are
 * written against one router and need no idea that they share the
 * screen.
 */
export const scopeRouterToPane = (router: ClientRouter, pane: VisiblePane): ClientRouter => {
  const { route, index } = pane;
  const params = getPaneParams(route);
  return {
    ...router,
    path: route.path,
    params,
    getActiveParams: () => params,
    go: (target, options) => router.go(target, { ...options, source: route }),
    back: () => router.closePanesFrom(route.id),
    canGoBack: canClosePane(router.stack, index),
  };
};
