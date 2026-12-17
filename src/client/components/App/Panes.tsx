import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  Context,
  DEFAULT_TRANSITION_DURATION,
  NAVIGATOR_WIDTH,
  VisiblePane,
  canClosePane,
  getPaneCount,
  getPaneWindow,
  getVisiblePanes,
  mergePaneKeys,
  scopeRouterToPane,
  useAppContext,
} from "client";
import { CloseIcon } from "client/components";
import { getPage } from "./getPage";
import { PaneBackButton, PaneForwardButton, PaneStep } from "./PaneSteps";
import { PANE_LABELS, getPaneSubject } from "./paneTitle";

/**
 * Scroll position of each pane while it is off screen — pushed out to the
 * left by a newer pane, or hidden when the window narrowed — so it comes
 * back where the user left it. Keyed by pane id; lives for the session.
 */
export const paneScrollMemory = new Map<string, number>();

const usePaneCount = () => {
  const [width, setWidth] = useState(() => window.innerWidth);
  useEffect(() => {
    const onResize = () => setWidth(window.innerWidth);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);
  return getPaneCount(width);
};

export const prefersReducedMotion = () =>
  typeof window.matchMedia === "function" &&
  window.matchMedia("(prefers-reduced-motion: reduce)").matches;


interface LeavingPane {
  pane: VisiblePane;
  /** How many panes shared the screen when it left: it keeps that share. */
  count: number;
  /** Anchored to its right edge: left of every pane that stays, so it
   *  slides out to the left, or closed, so it slides back under the pane
   *  on its left. */
  anchorEnd: boolean;
  /** A page of its own kind opened in its place: it shows nothing while
   *  its place closes, so only the new page is seen sliding. */
  replaced: boolean;
}

interface Shown {
  panes: VisiblePane[];
  /** Pane keys in screen order, the leaving ones included. */
  order: string[];
  leaving: Map<string, LeavingPane>;
  /** Coming in anchored to its right edge, until it has grown in: left of
   *  every pane that stays, so it slides in from the left, or just opened
   *  from the pane on its left, so it slides out from under that pane. */
  enteringEnd: Set<string>;
  /** The ids on the stack, to tell a page just opened from one coming
   *  back into view. */
  stackIds: Set<string>;
}

const keyOf = (pane: VisiblePane) => pane.route.id;

/**
 * The wide layout: the last pages of `router.stack`, as many as fit side
 * by side, each with its own router (`scopeRouterToPane`) so a page opens
 * the next one to its right and closes itself.
 *
 * When some panes stay and others come or go, the ones going shrink away
 * and the ones coming grow in, each keeping its final width inside the
 * pane so its content slides rather than reflows. A pane left of the ones
 * that stay is anchored to its right edge, so it slides out (or back in)
 * at the left. A page just opened is anchored to its right edge too, and
 * comes in before the panes leaving on its right: it slides out from
 * under the pane that opened it, pushing them off to the right. A page of
 * its own kind in its place (another account opened from the accounts
 * list) goes blank at once instead: its place still closes as the new page
 * comes in, so the new page slides the same way, alone. A page
 * closed slides back under the pane on its left the same way. Any other
 * pane — one coming back into view on the right, or going out of view
 * there — is anchored to its left edge, so it slides in or out at the
 * right with the panes beside it. A change that keeps no pane — a
 * navigator tab — swaps at once, and so does every change under reduced
 * motion.
 *
 * The leftmost pane has a back button while pages are hidden to its
 * left, and the rightmost a forward button while pages are hidden to its
 * right (`router.hiddenRight`). Each moves the view one page, so the
 * revealed page slides in on its side and the page at the other end
 * slides out; neither closes a page or leaves a history entry.
 */
export const Panes = () => {
  const { router } = useAppContext();
  const { stack, hiddenRight, setHiddenRight } = router;
  const paneCount = usePaneCount();
  const visible = useMemo(
    () => getVisiblePanes(stack, paneCount, hiddenRight),
    [stack, paneCount, hiddenRight],
  );
  const paneWindow = getPaneWindow(stack.length, paneCount, hiddenRight);
  const shownRight = stack.length - paneWindow.end;

  // Keep the count to what the screen shows: after a widening brought
  // hidden pages back, a narrowing should drop panes off the left as it
  // does for everyone else, not hide those pages again.
  useEffect(() => {
    if (hiddenRight > shownRight) setHiddenRight(shownRight);
  }, [hiddenRight, shownRight, setHiddenRight]);

  // Set by a step button, so focus follows the button to the pane it
  // moves to — repeated presses keep stepping — or, at the end of the
  // stack, lands in the page it revealed.
  const pendingStepFocus = useRef<"back" | "forward">();
  const stepBack: PaneStep | undefined =
    paneWindow.start > 0
      ? {
          label: PANE_LABELS[stack[paneWindow.start - 1].path],
          onClick: () => {
            pendingStepFocus.current = "back";
            setHiddenRight(shownRight + 1);
          },
        }
      : undefined;
  const stepForward: PaneStep | undefined =
    shownRight > 0
      ? {
          label: PANE_LABELS[stack[paneWindow.end].path],
          onClick: () => {
            pendingStepFocus.current = "forward";
            setHiddenRight(shownRight - 1);
          },
        }
      : undefined;
  const visibleKeys = visible.map(keyOf);
  const visibleKey = visibleKeys.join(" ");

  const stackIds = useMemo(() => new Set(stack.map((route) => route.id)), [stack]);

  const [shown, setShown] = useState<Shown>(() => ({
    panes: visible,
    order: visibleKeys,
    leaving: new Map(),
    enteringEnd: new Set(),
    stackIds,
  }));

  // What this render shows, derived from what was shown at the last
  // commit. Panes that just left are kept here, in the same render the
  // stack changed in, so they never unmount before sliding out.
  const shownKeys = shown.panes.map(keyOf);
  const keptKeys = visibleKeys.filter((key) => shownKeys.includes(key));
  const animate = keptKeys.length > 0 && !prefersReducedMotion();
  const entering = animate ? visibleKeys.filter((key) => !shownKeys.includes(key)) : [];
  const firstKeptNow = visibleKeys.indexOf(keptKeys[0]);
  const isEnteringLeft = (key: string) => visibleKeys.indexOf(key) < firstKeptNow;
  // A page new to the stack coming in on the right was opened from the
  // pane on its left. The companion list and the empty place beside a
  // settings page come back into view rather than open, and so does a
  // page the back button had moved out of view.
  const opened = new Set(
    entering.filter(
      (key) =>
        !isEnteringLeft(key) &&
        !shown.stackIds.has(key) &&
        visible.some((pane) => keyOf(pane) === key && !pane.isCompanion && !pane.isBlank),
    ),
  );
  const isReplaced = (pane: VisiblePane) =>
    visible.some(
      (next) =>
        opened.has(keyOf(next)) && next.index === pane.index && next.route.path === pane.route.path,
    );
  const leaving = new Map(animate ? shown.leaving : []);
  if (animate) {
    const firstKept = shownKeys.indexOf(keptKeys[0]);
    shown.panes.forEach((pane, i) => {
      const key = keyOf(pane);
      if (visibleKeys.includes(key)) return;
      // Off the stack with no page opened in its place: closed.
      const closed = !stackIds.has(key) && !opened.size;
      leaving.set(key, {
        pane,
        count: shown.panes.length,
        anchorEnd: i < firstKept || closed,
        replaced: isReplaced(pane),
      });
    });
  }
  for (const key of visibleKeys) leaving.delete(key);
  const order = mergePaneKeys(shown.order, visibleKeys, opened).filter(
    (key) => visibleKeys.includes(key) || leaving.has(key),
  );
  // Held across the re-render the commit below causes, or the pane would
  // lose its anchor in the first frame of growing in.
  const enteringEnd = new Set(
    [
      ...(animate ? [...shown.enteringEnd] : []),
      ...entering.filter((key) => isEnteringLeft(key) || opened.has(key)),
    ].filter((key) => visibleKeys.includes(key)),
  );

  const container = useRef<HTMLElement>(null);
  const timers = useRef<ReturnType<typeof setTimeout>[]>([]);
  useEffect(() => () => timers.current.forEach(clearTimeout), []);

  // The panes' width, measured: `100vw` would count a page scrollbar's
  // gutter and push each pane's right edge out of its box.
  const [containerWidth, setContainerWidth] = useState(() => window.innerWidth - NAVIGATOR_WIDTH);
  useLayoutEffect(() => {
    const measure = () => {
      const width = container.current?.clientWidth;
      if (width) setContainerWidth(width);
    };
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, []);

  useLayoutEffect(() => {
    const isChange = shown.panes.map(keyOf).join(" ") !== visibleKey;
    if (!isChange) {
      // A pane changed in place: remember its newest route, which it
      // shows if it later slides out.
      if (shown.panes !== visible) {
        setShown((current) => ({ ...current, panes: visible, stackIds }));
      }
      return;
    }
    const root = container.current;
    const find = (key: string) =>
      root?.querySelector<HTMLElement>(`:scope > section.Pane[data-pane="${key}"]`);
    const grow = (key: string, from: number, to: number) => {
      const element = find(key);
      if (typeof element?.animate !== "function") return;
      element.animate([{ flexGrow: from }, { flexGrow: to }], {
        duration: DEFAULT_TRANSITION_DURATION,
        easing: "ease-in-out",
        fill: "forwards",
      });
    };
    entering.forEach((key) => grow(key, 0, 1));
    const newlyLeaving = [...leaving.keys()].filter((key) => !shown.leaving.has(key));
    newlyLeaving.forEach((key) => grow(key, 1, 0));
    const newlyEnteringEnd = [...enteringEnd].filter((key) => !shown.enteringEnd.has(key));

    // Focus follows the user into the page they opened, and out of a
    // page that closed under it. Focus elsewhere (the header, a field) is
    // left alone.
    const active = document.activeElement;
    const leftKeys = shown.panes.map(keyOf).filter((key) => !visibleKeys.includes(key));
    const focusLost =
      !active ||
      active === document.body ||
      leftKeys.some((key) => find(key)?.contains(active));
    const focusInside = !!active && !!root?.contains(active);
    const focusPane = (key: string | undefined) => {
      if (!key) return;
      find(key)?.querySelector<HTMLElement>(":scope > .paneBody > .paneScroll")?.focus({
        preventScroll: true,
      });
    };
    // The empty place beside a settings page has nothing to focus.
    const focusable = visible.filter((pane) => !pane.isBlank).map(keyOf);
    const arrived = focusable.filter((key) => !shown.panes.some((p) => keyOf(p) === key));
    const step = pendingStepFocus.current;
    pendingStepFocus.current = undefined;
    const stepButton =
      step &&
      root?.querySelector<HTMLElement>(
        `:scope > section.Pane:not(.leaving) button.${step === "back" ? "paneBack" : "paneForward"}`,
      );
    if (stepButton) {
      stepButton.focus({ preventScroll: true });
    } else if (step && arrived.length) {
      focusPane(step === "back" ? arrived[0] : arrived[arrived.length - 1]);
    } else if (arrived.length && (focusLost || focusInside)) {
      focusPane(arrived[arrived.length - 1]);
    } else if (focusLost && leftKeys.length) {
      const at = order.indexOf(leftKeys[0]);
      focusPane(order.slice(at + 1).find((key) => focusable.includes(key)) ?? focusable.at(-1));
    }

    setShown({ panes: visible, order, leaving, enteringEnd, stackIds });
    if (newlyEnteringEnd.length) {
      timers.current.push(
        setTimeout(() => {
          setShown((current) => {
            const remaining = new Set(current.enteringEnd);
            newlyEnteringEnd.forEach((key) => remaining.delete(key));
            return { ...current, enteringEnd: remaining };
          });
        }, DEFAULT_TRANSITION_DURATION),
      );
    }
    if (newlyLeaving.length) {
      timers.current.push(
        setTimeout(() => {
          setShown((current) => {
            const remaining = new Map(current.leaving);
            newlyLeaving.forEach((key) => remaining.delete(key));
            return {
              ...current,
              order: current.order.filter(
                (key) => !newlyLeaving.includes(key) || current.panes.some((p) => keyOf(p) === key),
              ),
              leaving: remaining,
            };
          });
        }, DEFAULT_TRANSITION_DURATION),
      );
    }
  }, [visible]);

  // A pane changing in place (a filter, the period) keeps its key; the
  // newest route for it comes from `visible`, not from the last commit.
  const visibleByKey = new Map(visible.map((pane) => [keyOf(pane), pane]));

  return (
    <main className="Panes" ref={container}>
      {order.map((key) => {
        const current = visibleByKey.get(key);
        const gone = leaving.get(key);
        const pane = current ?? gone?.pane;
        if (!pane) return null;
        const anchorEnd = current ? enteringEnd.has(key) : !!gone?.anchorEnd;
        if (pane.isBlank || gone?.replaced) {
          return <BlankPane key={key} paneKey={key} isLeaving={!current} />;
        }
        const isStackPane = !!current && !current.isCompanion;
        return (
          <Pane
            key={key}
            pane={pane}
            width={containerWidth / (current ? visible.length : (gone?.count ?? visible.length))}
            isLeaving={!current}
            anchorEnd={anchorEnd}
            back={isStackPane && pane.index === paneWindow.start ? stepBack : undefined}
            forward={isStackPane && pane.index === paneWindow.end - 1 ? stepForward : undefined}
          />
        );
      })}
    </main>
  );
};

interface PaneProps {
  pane: VisiblePane;
  width: number;
  isLeaving: boolean;
  anchorEnd: boolean;
  /** Only on the leftmost pane, while a page is hidden left of it. */
  back?: PaneStep;
  /** Only on the rightmost pane, while a page is hidden right of it. */
  forward?: PaneStep;
}

/** The empty place beside a lone settings page (`VisiblePane.isBlank`), or
 *  the place of a page replaced by one of its own kind while it closes. */
const BlankPane = ({ paneKey, isLeaving }: { paneKey: string; isLeaving: boolean }) => (
  <section
    className={isLeaving ? "Pane blank leaving" : "Pane blank"}
    data-pane={paneKey}
    aria-hidden="true"
  />
);

const Pane = ({ pane, width, isLeaving, anchorEnd, back, forward }: PaneProps) => {
  const context = useAppContext();
  const { route, index } = pane;
  const label = PANE_LABELS[route.path];
  const subject = getPaneSubject(route, context.data);

  const paneContext = useMemo(
    () => ({ ...context, router: scopeRouterToPane(context.router, pane) }),
    [context, pane],
  );
  const page = useMemo(() => getPage(route.path), [route.path]);

  const section = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    // `inert` keeps a sliding-out pane's buttons out of reach of the
    // pointer, the keyboard and assistive tech while it is still drawn.
    section.current?.toggleAttribute("inert", isLeaving);
  }, [isLeaving]);

  const scroll = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const element = scroll.current;
    if (!element) return;
    element.scrollTop = paneScrollMemory.get(route.id) ?? 0;
    return () => {
      paneScrollMemory.set(route.id, element.scrollTop);
    };
  }, [route.id]);

  const closable = !isLeaving && canClosePane(context.router.stack, index);

  const classNames = ["Pane"];
  if (anchorEnd) classNames.push("anchorEnd");
  if (isLeaving) classNames.push("leaving");

  return (
    <section
      ref={section}
      className={classNames.join(" ")}
      data-pane={route.id}
      aria-label={subject ? `${label} - ${subject}` : label}
      aria-hidden={isLeaving || undefined}
    >
      <div className="paneBody" style={{ width }}>
        <div className="paneToolbar">
          {back && <PaneBackButton {...back} />}
          <div className="paneTitle" aria-hidden="true">
            <span className="paneLabel">{label}</span>
            {subject && <span className="paneSubject">{subject}</span>}
          </div>
          {forward && <PaneForwardButton {...forward} />}
          {closable && (
            <button
              className="paneClose"
              aria-label={`Close ${label}`}
              title={`Close ${label}`}
              onClick={() => context.router.closePane(route.id)}
            >
              <CloseIcon size={14} />
            </button>
          )}
        </div>
        <div className="paneScroll" ref={scroll} tabIndex={-1}>
          <Context.Provider value={paneContext}>{page}</Context.Provider>
        </div>
      </div>
    </section>
  );
};
