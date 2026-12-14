import { PATH, getParentPath, isPageTreeStep } from "./router";

/**
 * The pages a user has open, left to right. Narrow screens show the last
 * one; wider screens show as many of the last ones as fit side by side
 * (see `getPaneCount`). The last entry is the page the URL names, so a
 * reload, a shared link and the narrow layout all agree on which page is
 * "current".
 *
 * Kept in `history.state` beside the session index, so back/forward
 * restore the exact set of panes the user had, and a reload keeps them.
 * Stored as plain strings because `history.state` is structured-cloned
 * and `URLSearchParams` is not cloneable.
 */
export interface PaneRoute {
  /** Stable for the life of the pane, so React keeps the page mounted
   *  (and its scroll and local state) while panes around it change. */
  id: string;
  path: PATH;
  /** `URLSearchParams.toString()` of the page's own params. */
  search: string;
  /**
   * Only read on a stack of one page: `false` once the user closed the
   * transactions list that wide layouts show beside a lone page. See
   * `getCompanion`.
   */
  companion?: boolean;
  /** Only read on a stack of one page: the companion list's own params
   *  once the user filtered it, in place of this page's. */
  companionSearch?: string;
}

export type PaneStack = PaneRoute[];

let idCounter = 0;
export const newPaneId = () => `pane-${Date.now().toString(36)}-${(idCounter++).toString(36)}`;

export const toPaneRoute = (path: PATH, params: URLSearchParams, id = newPaneId()): PaneRoute => ({
  id,
  path,
  search: params.toString(),
});

export const getPaneParams = (route: PaneRoute) => new URLSearchParams(route.search);

const sortedSearch = (search: string) => {
  const params = new URLSearchParams(search);
  params.sort();
  return params.toString();
};

/** Same page with the same params, in any param order. Ids are ignored. */
export const isSameRoute = (
  a: Pick<PaneRoute, "path" | "search">,
  b: Pick<PaneRoute, "path" | "search">,
) => a.path === b.path && sortedSearch(a.search) === sortedSearch(b.search);

export const isSameStack = (a: PaneStack, b: PaneStack) =>
  a.length === b.length &&
  a.every(
    (route, i) =>
      isSameRoute(route, b[i]) &&
      route.companion === b[i].companion &&
      route.companionSearch === b[i].companionSearch,
  );

/**
 * Whether moving between two stacks is a step the back button should walk
 * (push a history entry), as opposed to a change of view on pages that
 * stay open (replace the entry). A pane opening or closing is a step; a
 * filter chip or the period changing on an open pane is not — the same
 * contract `isPageTreeStep` gives the single-page URL.
 */
export const isStackStep = (from: PaneStack, to: PaneStack) => {
  if (from.length !== to.length) return true;
  return from.some((route, i) => {
    const next = to[i];
    if (route.companion !== next.companion) return true;
    return isPageTreeStep(route.path, getPaneParams(route), next.path, getPaneParams(next));
  });
};

/** The params every pane shares. Only the period is shared today. */
const sharedParams = (params: URLSearchParams) => {
  const shared = new URLSearchParams();
  const viewDate = params.get("view_date");
  if (viewDate) shared.set("view_date", viewDate);
  return shared;
};

/**
 * The stack to start from when nothing better is known. A page that has a
 * parent in the page tree opens beside it — `/account-detail?account_id=A`
 * from a shared link shows the accounts list and the account — so a wide
 * screen has the context it would have had if the user clicked there.
 */
export const getDefaultStack = (path: PATH, params: URLSearchParams): PaneStack => {
  const current = toPaneRoute(path, params);
  const parent = getParentPath(path);
  if (!parent || path === PATH.LOGIN) return [current];
  const stack = [toPaneRoute(parent, sharedParams(params))];
  // A holding is opened from its account, and its Back, Cancel and Add
  // return there, so a link to one shows that account too.
  const accountId = params.get("account_id");
  if (path === PATH.HOLDING_DETAIL && accountId) {
    const accountParams = sharedParams(params);
    accountParams.set("account_id", accountId);
    stack.push(toPaneRoute(PATH.ACCOUNT_DETAIL, accountParams));
  }
  return [...stack, current];
};

const isPaneRoute = (value: unknown): value is PaneRoute => {
  if (!value || typeof value !== "object") return false;
  const { id, path, search, companionSearch } = value as Record<string, unknown>;
  return (
    typeof id === "string" &&
    typeof search === "string" &&
    (companionSearch === undefined || typeof companionSearch === "string") &&
    Object.values(PATH).includes(path as PATH)
  );
};

/**
 * The stack saved on a history entry, if it is usable for the URL the
 * browser is showing. An entry written before panes existed, or a URL the
 * user edited by hand, has no stack or one whose last page is not the URL;
 * those fall back to `getDefaultStack`.
 */
export const readStackFromHistory = (
  state: unknown,
  path: PATH,
  params: URLSearchParams,
): PaneStack => {
  const stack = (state as { stack?: unknown } | null)?.stack;
  if (Array.isArray(stack) && stack.length && stack.every(isPaneRoute)) {
    const top = stack[stack.length - 1];
    if (isSameRoute(top, { path, search: params.toString() })) return stack;
  }
  return getDefaultStack(path, params);
};

/**
 * Open `target` from the page at `from`. `source` is that page's route —
 * passed separately because the page may be the companion list, which is
 * not on the stack yet (`from === stack.length`) and joins it here.
 *
 * - Same page as the source (a filter, a period, a section expanding):
 *   the source pane changes in place and keeps its id, and the panes
 *   opened from it stay open.
 * - The same page on the companion list: the list's own params change,
 *   and it stays beside the lone page rather than joining the stack.
 * - A page already open at or left of the source (a "back to the list"
 *   link): that pane becomes the last one, and the panes after it close.
 * - Any other page: it opens in the pane right after the source, and
 *   whatever was open further right closes. Opening the page that is
 *   already there changes nothing.
 */
export const openFrom = (
  stack: PaneStack,
  from: number,
  source: PaneRoute,
  target: { path: PATH; params: URLSearchParams },
): PaneStack => {
  const search = target.params.toString();
  const base = [...stack.slice(0, from), source];
  const isCompanion = from === stack.length;
  if (isCompanion && target.path === source.path) {
    return [{ ...stack[0], companionSearch: search }];
  }
  if (target.path === source.path) {
    const replaced: PaneRoute = { ...source, search };
    return [...stack.slice(0, from), replaced, ...stack.slice(from + 1)];
  }
  const destination = { path: target.path, search };
  const open = stack.slice(0, from).findIndex((route) => isSameRoute(route, destination));
  if (open !== -1) return stack.slice(0, open + 1);
  const next = stack[from + 1];
  if (next && isSameRoute(next, destination)) return stack;
  return [...base, toPaneRoute(target.path, target.params)];
};

/**
 * What remains when every page from `index` on is gone. An empty result
 * would leave nothing on screen, so the first page's parent takes its
 * place; a section root, which has none, stays.
 */
const fallBackToParent = (rest: PaneStack, removed: PaneRoute): PaneStack => {
  if (rest.length) return rest;
  const parent = getParentPath(removed.path);
  if (!parent) return [removed];
  return [toPaneRoute(parent, sharedParams(getPaneParams(removed)))];
};

/** The params that filter a transactions list by the page it was opened
 *  from. */
const SOURCE_FILTERS = ["account_id", "budget_id", "section_id", "category_id"];
/** The list's own params: its type filter and the shared period. */
const LIST_PARAMS = ["transactions_type", "view_date"];

/**
 * A transactions list whose source page closed: it takes its filter from
 * the page now on its left, as if it had been opened from there, or shows
 * every transaction when nothing is left on its left. Its own params stay
 * and anything else it carried from the closed page goes. It keeps its id,
 * as any change of view in place does.
 */
const refilterFrom = (list: PaneRoute, source: PaneRoute | undefined): PaneRoute => {
  const own = getPaneParams(list);
  const from = source ? getPaneParams(source) : new URLSearchParams();
  const params = new URLSearchParams();
  SOURCE_FILTERS.forEach((key) => {
    const value = from.get(key);
    if (value) params.set(key, value);
  });
  LIST_PARAMS.forEach((key) => {
    const value = own.get(key);
    if (value) params.set(key, value);
  });
  const search = params.toString();
  return isSameRoute(list, { path: list.path, search }) ? list : { ...list, search };
};

/**
 * The close button: this one page goes, the rest stay. A transactions
 * list right after it was filtered by it, so it is filtered again by what
 * is left (closing the account between the accounts list and its
 * transactions shows every account's transactions).
 */
export const closePaneAt = (stack: PaneStack, index: number): PaneStack => {
  if (index === stack.length && stack.length === 1) {
    // The companion list beside a lone page.
    return [{ ...stack[0], companion: false }];
  }
  const removed = stack[index];
  if (!removed) return stack;
  const after = stack.slice(index + 1);
  if (after[0]?.path === PATH.TRANSACTIONS && removed.path !== PATH.TRANSACTIONS) {
    after[0] = refilterFrom(after[0], stack[index - 1]);
  }
  return fallBackToParent([...stack.slice(0, index), ...after], removed);
};

/**
 * A page leaving by itself (`router.back()` after a save, a cancel or a
 * delete): it closes along with the pages opened from it, which were
 * about what it showed.
 */
export const closePanesFrom = (stack: PaneStack, index: number): PaneStack => {
  if (index === stack.length && stack.length === 1) return closePaneAt(stack, index);
  const removed = stack[index];
  if (!removed) return stack;
  return fallBackToParent(stack.slice(0, index), removed);
};

/** Whether the pane at `index` has a close button. */
export const canClosePane = (stack: PaneStack, index: number) => {
  if (index === stack.length) return stack.length === 1;
  const route = stack[index];
  if (!route) return false;
  return stack.length > 1 || getParentPath(route.path) !== undefined;
};

const withViewDate = (search: string, viewDate: string | null) => {
  const params = new URLSearchParams(search);
  if ((params.get("view_date") ?? null) === viewDate) return search;
  if (viewDate) params.set("view_date", viewDate);
  else params.delete("view_date");
  return params.toString();
};

/** Every pane shows the same period, so a period change reaches them all. */
export const applyViewDate = (stack: PaneStack, viewDate: string | null): PaneStack =>
  stack.map((route) => {
    const search = withViewDate(route.search, viewDate);
    const companionSearch =
      route.companionSearch === undefined
        ? undefined
        : withViewDate(route.companionSearch, viewDate);
    if (search === route.search && companionSearch === route.companionSearch) return route;
    return companionSearch === undefined
      ? { ...route, search }
      : { ...route, search, companionSearch };
  });

/**
 * The settings pages, which no transactions list is about. A function, not
 * a set built at load: `router.ts`, which defines `PATH`, imports this
 * module, so `PATH` may not be defined yet while this one loads.
 */
const isSettingsPath = (path: PATH) =>
  path === PATH.CONFIG ||
  path === PATH.CONNECTION_DETAIL ||
  path === PATH.API_KEY_DETAIL ||
  path === PATH.SHARE_DATA;

/**
 * Wide layouts show the transactions list beside a page that is open on
 * its own, filtered by that page's params — what the second column showed
 * before panes. It is not on the stack until the user opens something
 * from it, so the narrow layout and the URL never show it. A settings
 * page has none: its place stays empty (see `getVisiblePanes`).
 */
export const getCompanion = (stack: PaneStack): PaneRoute | undefined => {
  if (stack.length !== 1) return undefined;
  const [only] = stack;
  if (only.companion === false) return undefined;
  if (only.path === PATH.TRANSACTIONS || only.path === PATH.LOGIN) return undefined;
  if (isSettingsPath(only.path)) return undefined;
  const search = only.companionSearch ?? only.search;
  return { id: `${only.id}-companion`, path: PATH.TRANSACTIONS, search };
};

/** Narrowest a pane gets before one fewer is shown. */
export const MIN_PANE_WIDTH = 400;
/** The wide layout's navigator column. */
export const NAVIGATOR_WIDTH = 80;
/** Below this the app shows one page at a time (`ScreenType.Narrow`). */
export const NARROW_BREAKPOINT = 768;

/** How many panes fit side by side in a window this wide. */
export const getPaneCount = (windowWidth: number) => {
  if (windowWidth < NARROW_BREAKPOINT) return 1;
  return Math.max(2, Math.floor((windowWidth - NAVIGATOR_WIDTH) / MIN_PANE_WIDTH));
};

export interface VisiblePane {
  route: PaneRoute;
  /** Position on the stack; `stack.length` for the companion. */
  index: number;
  isCompanion: boolean;
  /**
   * The empty place beside a lone settings page, where any other page has
   * its companion. Shows no page; its route is the settings page's, under
   * an id of its own.
   */
  isBlank?: boolean;
}

/**
 * Which pages of the stack are on screen: `stack[start]` to
 * `stack[end - 1]`. Normally the last `paneCount` pages. The pane back
 * button moves this window left one page at a time, and the pages it
 * passes over stay open off screen to the right (`hiddenRight` of them)
 * until the forward button brings them back or a page opens.
 *
 * The right edge stays put as the window narrows, so panes drop off the
 * left. It moves right only when the screen has room for more pages than
 * sit left of it, so a window that widens brings hidden pages back from
 * the right once none are left to show on the left.
 */
export const getPaneWindow = (stackLength: number, paneCount: number, hiddenRight = 0) => {
  const count = Math.min(Math.max(1, paneCount), stackLength);
  const end = Math.min(stackLength, Math.max(count, stackLength - Math.max(0, hiddenRight)));
  return { start: end - count, end };
};

/**
 * The panes on screen (see `getPaneWindow`), plus the companion, or the
 * empty place beside a lone settings page: it keeps the page at the width
 * it has beside another rather than stretched across the screen.
 */
export const getVisiblePanes = (
  stack: PaneStack,
  paneCount: number,
  hiddenRight = 0,
): VisiblePane[] => {
  const { start, end } = getPaneWindow(stack.length, paneCount, hiddenRight);
  const visible: VisiblePane[] = stack
    .slice(start, end)
    .map((route, i) => ({ route, index: start + i, isCompanion: false }));
  if (paneCount < 2) return visible;
  const companion = getCompanion(stack);
  if (companion) {
    visible.push({ route: companion, index: stack.length, isCompanion: true });
  } else if (stack.length === 1 && isSettingsPath(stack[0].path)) {
    const blank = { ...stack[0], id: `${stack[0].id}-blank` };
    visible.push({ route: blank, index: stack.length, isCompanion: false, isBlank: true });
  }
  return visible;
};

/**
 * Whether a page opened: `next` holds a pane `current` did not. Closing
 * panes and changing one in place (a filter, the period) keep the panes
 * the user moved the window to; opening a page shows it, so the window
 * goes back to the right end.
 */
export const hasNewPane = (current: PaneStack, next: PaneStack) => {
  const ids = new Set(current.map((route) => route.id));
  return next.some((route) => !ids.has(route.id));
};

/**
 * Ordered union of the panes on screen before and after a change, so the
 * ones leaving can animate out where they stood while the new ones come
 * in. Keeps the order of both lists; a leaving key sits before the next
 * key that both lists share.
 *
 * `opened` names the keys of pages just opened from the pane on their
 * left: they slide out from under it, so the panes leaving on that side
 * go after them, pushed off to the right.
 */
export const mergePaneKeys = (
  prev: string[],
  next: string[],
  opened: ReadonlySet<string> = new Set(),
): string[] => {
  const nextSet = new Set(next);
  const result = [...next];
  let pending: string[] = [];
  let lastShared = -1;
  for (const key of prev) {
    if (!nextSet.has(key)) {
      pending.push(key);
      continue;
    }
    const at = result.indexOf(key);
    result.splice(at, 0, ...pending);
    lastShared = at + pending.length;
    pending = [];
  }
  // Leaving after the last shared key: it stood to the right of that key,
  // so it goes right after it, and after a page opened there, before any
  // other key that is new on the right.
  let at = lastShared + 1;
  while (at < result.length && opened.has(result[at])) at++;
  result.splice(at, 0, ...pending);
  return result;
};

/**
 * Whether a transactions pane on the stack lists one budget section, so a
 * section that collapses only resets the list it opened.
 */
export const isShowingSection = (stack: PaneStack, sectionId: string) =>
  stack.some(
    (route) =>
      route.path === PATH.TRANSACTIONS && getPaneParams(route).get("section_id") === sectionId,
  );
