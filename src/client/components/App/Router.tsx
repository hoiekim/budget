import { ReactNode, useLayoutEffect, useMemo, useRef } from "react";
import {
  Context,
  DEFAULT_TRANSITION_DURATION,
  PATH,
  PaneRoute,
  ScreenType,
  getPaneParams,
  getPaneWindow,
  getScrollKey,
  scopeRouterToPane,
  scrollMemory,
  useAppContext,
} from "client";
import { Spinner } from "./Spinner";
import { getPage } from "./getPage";
import { Panes, prefersReducedMotion } from "./Panes";
import { PaneBackButton, PaneForwardButton } from "./PaneSteps";
import { PANE_LABELS } from "./paneTitle";

const Router = () => {
  const { user, router, status, screenType } = useAppContext();
  const { path, transition } = router;
  const { incomingPath, transitioning, direction, slideAnchorY } = transition;

  const classNames = ["Router"];
  if (transitioning && direction) classNames.push("transitioning", direction);

  const currentPage = useMemo(() => getPage(path), [path]);
  const incomingPage = useMemo(() => getPage(incomingPath), [incomingPath]);

  // During the horizontal slide animation, the previousPage / nextPage
  // panels are `position: fixed; top: 0`, so they default to showing
  // their content from y=0. `slideAnchorY` carries the INCOMING page's
  // OWN saved scroll position; shifting `top` by `-slideAnchorY`
  // anchors the sliding-in page at the exact scrollY it had when the
  // user last left it — so the slide previews the post-transition
  // restored state with no jump at swap time. The outgoing currentPage
  // is relative-positioned and ignores this style; after
  // `endTransition` restores the actual window scroll, `slideAnchorY`
  // resets to 0.
  const slidePanelStyle = transitioning ? { top: -slideAnchorY } : undefined;

  if (path === PATH.LOGIN) {
    return (
      <div className={classNames.join(" ")}>
        <div className="currentPage">{currentPage}</div>
      </div>
    );
  }

  if (!user) {
    return <></>;
  }

  if (screenType === ScreenType.Narrow) {
    return (
      <PhonePages
        className={classNames.join(" ")}
        slidePanelStyle={slidePanelStyle}
        currentPage={status.isInit ? currentPage : <Spinner />}
        incomingPage={incomingPage}
      />
    );
  }

  classNames.push("wideScreen");

  return (
    <div className={classNames.join(" ")}>{status.isInit ? <Panes /> : <Spinner />}</div>
  );
};

export default Router;

const getPageScrollKey = (page: PaneRoute) => getScrollKey(page.path, getPaneParams(page));

interface PhonePagesProps {
  className: string;
  slidePanelStyle: { top: number } | undefined;
  currentPage: ReactNode;
  incomingPage: ReactNode;
}

/**
 * A phone shows one page of `router.stack`: the newest, or an earlier one
 * the pane back button moved to (`router.hiddenRight`), the same window
 * the wide layout slides over, one page wide. The back and forward
 * buttons sit above the page; the router's slide animates opening and
 * closing pages, and a step slides the revealed page in on its side.
 */
const PhonePages = ({ className, slidePanelStyle, currentPage, incomingPage }: PhonePagesProps) => {
  const context = useAppContext();
  const { router } = context;
  const { stack, hiddenRight, setHiddenRight, transition } = router;
  const { transitioning, direction } = transition;

  const { end } = getPaneWindow(stack.length, 1, hiddenRight);
  const shownIndex = end - 1;
  const shown: PaneRoute | undefined = stack[shownIndex];
  const isRevealed = end < stack.length;

  // An earlier page renders as a pane does, with a router of its own,
  // so it opens pages after itself and its own back closes it.
  const revealedPage = useMemo(() => {
    if (!isRevealed || !shown) return undefined;
    const pane = { route: shown, index: shownIndex, isCompanion: false };
    const paneContext = { ...context, router: scopeRouterToPane(router, pane) };
    return <Context.Provider value={paneContext}>{getPage(shown.path)}</Context.Provider>;
  }, [isRevealed, shown, shownIndex, context, router]);

  const pendingStep = useRef<"back" | "forward">();
  const currentPanel = useRef<HTMLDivElement>(null);
  const step = (to: "back" | "forward") => {
    // The window scrolls on a phone. Each page's place is kept where the
    // router keeps it when a page opens from it, so either way of leaving
    // a page finds it again.
    if (shown) scrollMemory.set(getPageScrollKey(shown), window.scrollY);
    pendingStep.current = to;
    const shownRight = stack.length - end;
    setHiddenRight(to === "back" ? shownRight + 1 : shownRight - 1);
  };

  useLayoutEffect(() => {
    const to = pendingStep.current;
    pendingStep.current = undefined;
    if (!to || !shown) return;
    window.scrollTo(0, scrollMemory.get(getPageScrollKey(shown)) ?? 0);
    const panel = currentPanel.current;
    if (panel && typeof panel.animate === "function" && !prefersReducedMotion()) {
      const from = to === "back" ? "-30%" : "30%";
      panel.animate(
        [
          { transform: `translateX(${from})`, opacity: 0 },
          { transform: "none", opacity: 1 },
        ],
        { duration: DEFAULT_TRANSITION_DURATION, easing: "ease-out" },
      );
    }
    // Focus stays on the button pressed, which is still there unless the
    // end of the stack was reached; then the other one takes it.
    const own = to === "back" ? "paneBack" : "paneForward";
    const other = to === "back" ? "paneForward" : "paneBack";
    const toolbar = panel?.querySelector(":scope > div.pageToolbar");
    (
      toolbar?.querySelector<HTMLElement>(`button.${own}`) ??
      toolbar?.querySelector<HTMLElement>(`button.${other}`)
    )?.focus({ preventScroll: true });
  }, [shown?.id]);

  const back = shownIndex > 0 ? stack[shownIndex - 1] : undefined;
  const forward = isRevealed ? stack[shownIndex + 1] : undefined;
  const toolbar = (back || forward) && (
    <div className="pageToolbar">
      {back && <PaneBackButton label={PANE_LABELS[back.path]} onClick={() => step("back")} />}
      {forward && (
        <PaneForwardButton label={PANE_LABELS[forward.path]} onClick={() => step("forward")} />
      )}
    </div>
  );

  // While the router slides a page in, the toolbar belongs to it: the
  // stack already holds the page arriving, not the one leaving. The page
  // leaving keeps an empty row in its place if it had one, so it slides
  // out without moving up. The slide only runs from the newest page,
  // which had a toolbar when it had a page before it.
  const settledStack = useRef(stack);
  if (!transitioning) settledStack.current = stack;
  const leavingHadToolbar = transitioning && settledStack.current.length > 1;

  return (
    <div className={className}>
      <div className="previousPage" style={slidePanelStyle}>
        {transitioning && direction === "backward" && (
          <>
            {toolbar}
            {incomingPage}
          </>
        )}
      </div>
      <div className="currentPage" ref={currentPanel}>
        {!transitioning && toolbar}
        {leavingHadToolbar && <div className="pageToolbar" aria-hidden="true" />}
        {revealedPage ?? currentPage}
      </div>
      <div className="nextPage" style={slidePanelStyle}>
        {transitioning && direction === "forward" && (
          <>
            {toolbar}
            {incomingPage}
          </>
        )}
      </div>
    </div>
  );
};
