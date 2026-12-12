import { useMemo } from "react";
import { useAppContext, PATH, ScreenType } from "client";
import { Spinner } from "./Spinner";
import { getPage } from "./getPage";
import { Panes } from "./Panes";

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
      <div className={classNames.join(" ")}>
        <div className="previousPage" style={slidePanelStyle}>
          {transitioning && direction === "backward" && incomingPage}
        </div>
        <div className="currentPage">{status.isInit ? currentPage : <Spinner />}</div>
        <div className="nextPage" style={slidePanelStyle}>
          {transitioning && direction === "forward" && incomingPage}
        </div>
      </div>
    );
  }

  classNames.push("wideScreen");

  return (
    <div className={classNames.join(" ")}>{status.isInit ? <Panes /> : <Spinner />}</div>
  );
};

export default Router;
