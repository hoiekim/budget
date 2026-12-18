import { MouseEventHandler, ReactNode, useState } from "react";
import {
  useAppContext,
  PATH,
  ClientRouter,
  PaneStack,
  ScreenType,
  getPaneParams,
  getPaneWindow,
  isSettingsPath,
} from "client";
import {
  BankIcon,
  ChartIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  DatePickerModal,
  HamburgerIcon,
  ListIcon,
  RecieptIcon,
} from "client/components";
import "./index.css";

/**
 * The page that decides which section the header shows as open. Side by
 * side, it is the leftmost open page: the pages to its right were opened
 * from it, whatever they are. On a phone it is the page on screen, which
 * the pane back button may have moved to an earlier one.
 */
const getSectionPage = (stack: PaneStack, screenType: ScreenType, hiddenRight: number) => {
  if (screenType !== ScreenType.Narrow) return stack[0];
  const { end } = getPaneWindow(stack.length, 1, hiddenRight);
  return stack[end - 1];
};

const getShownPage = (router: ClientRouter) =>
  getSectionPage(router.stack, ScreenType.Narrow, router.hiddenRight);

const getSectionPath = (router: ClientRouter, screenType: ScreenType) =>
  getSectionPage(router.stack, screenType, router.hiddenRight)?.path ?? router.path;

export const Header = () => {
  const { user, router, viewDate, setViewDate, screenType } = useAppContext();

  const { go, back, backOut, canGoBack } = router;

  const {
    DASHBOARD,
    CHART_DETAIL,
    CHART_ACCOUNTS,
    BUDGETS,
    BUDGET_DETAIL,
    BUDGET_CONFIG,
    ACCOUNTS,
    ACCOUNT_DETAIL,
    TRANSACTIONS,
    TRANSACTION_DETAIL,
  } = PATH;

  const onClickHamburger: MouseEventHandler<HTMLAnchorElement> = (e) => {
    e.preventDefault();
    // A toggle: it opens Config, and closes it by going back the way the
    // user came in, past every settings page opened since. Config opened
    // directly has no way back, so closing it lands on the dashboard
    // rather than leaving the button inert.
    if (isSettingsPath(getSectionPath(router, screenType))) {
      // Back/forward show an entry's newest pages, so its section is
      // read with nothing hidden.
      const isInSettings = (entry: PaneStack) => {
        const page = getSectionPage(entry, screenType, 0);
        return !!page && isSettingsPath(page.path);
      };
      if (backOut(isInSettings)) return;
      if (canGoBack) back();
      else go(DASHBOARD, { reset: true });
    } else go(PATH.CONFIG, { reset: true });
  };
  const { innerHeight, innerWidth } = window;
  const navigatorsHeight =
    screenType !== ScreenType.Narrow ? "100%" : innerHeight / innerWidth > 2 ? 80 : 60;

  const classNames = ["Header"];
  if (screenType !== ScreenType.Narrow) classNames.push("wideScreen");

  const [datePickerOpen, setDatePickerOpen] = useState(false);
  const interval = viewDate.getInterval();
  const isAllTime = viewDate.isAllTime();
  const datePickerLabel = viewDate.toString(
    interval === "year" ? undefined : { year: "numeric", month: "long" },
  );

  const onPrev = () => setViewDate((v) => v.clone().previous());
  const onNext = () => setViewDate((v) => v.clone().next());

  return (
    <div className={classNames.join(" ")} style={{ display: user ? undefined : "none" }}>
      <div className="viewController">
        <div className="centerBox">
          {/* Keeps the date picker centred. */}
          <div className="backButton" />
          <div className="datePicker">
            {/* All time has no neighbors to step to. */}
            {!isAllTime && (
              <button className="stepper" onClick={onPrev} aria-label="Previous period">
                <ChevronLeftIcon size={14} />
              </button>
            )}
            <button
              className="datePickerTrigger"
              onClick={() => setDatePickerOpen(true)}
              aria-haspopup="dialog"
              aria-expanded={datePickerOpen}
            >
              {datePickerLabel}
            </button>
            {!isAllTime && (
              <button className="stepper" onClick={onNext} aria-label="Next period">
                <ChevronRightIcon size={14} />
              </button>
            )}
          </div>
          <div className="hamburger">
            <a href={PATH.CONFIG} onClick={onClickHamburger}>
              <HamburgerIcon size={20} />
            </a>
          </div>
        </div>
      </div>
      {datePickerOpen && <DatePickerModal onClose={() => setDatePickerOpen(false)} />}
      <div className="navigators" style={{ height: navigatorsHeight }}>
        <div className="centerBox">
          <Navigator target={DASHBOARD} subPages={[CHART_DETAIL, CHART_ACCOUNTS]}>
            <ChartIcon size={20} />
            <span>Dashboard</span>
          </Navigator>
          <Navigator target={BUDGETS} subPages={[BUDGET_DETAIL, BUDGET_CONFIG]}>
            <ListIcon size={20} />
            <span>Budgets</span>
          </Navigator>
          <Navigator target={ACCOUNTS} subPages={[ACCOUNT_DETAIL]}>
            <BankIcon size={20} />
            <span>Accounts</span>
          </Navigator>
          {screenType === ScreenType.Narrow && (
            <TransactionsNavigator target={TRANSACTIONS} subPages={[TRANSACTION_DETAIL]}>
              <RecieptIcon size={20} />
              <span>Transactions</span>
            </TransactionsNavigator>
          )}
        </div>
      </div>
    </div>
  );
};

interface NavigatorProps {
  target: PATH;
  subPages?: PATH[];
  children: ReactNode;
}

const Navigator = ({ target, subPages = [], children }: NavigatorProps) => {
  const { router, screenType } = useAppContext();
  const { go } = router;
  const classNames = ["navigator"];
  const sectionPath = getSectionPath(router, screenType);
  const seleted = [...subPages, target].includes(sectionPath);
  if (seleted) classNames.push("selected");
  return (
    <a
      className={classNames.join(" ")}
      href={target}
      onClick={(e) => {
        e.preventDefault();
        // A tab starts the section over: its page is the only one open.
        go(target, { animate: false, reset: true });
      }}
    >
      {children}
    </a>
  );
};

const TransactionsNavigator = ({ children }: NavigatorProps) => {
  const { router, screenType } = useAppContext();
  const { go } = router;
  const classNames = ["navigator"];
  const { TRANSACTIONS, TRANSACTION_DETAIL } = PATH;
  const sectionPath = getSectionPath(router, screenType);
  const seleted = [TRANSACTION_DETAIL, TRANSACTIONS].includes(sectionPath);
  if (seleted) classNames.push("selected");
  const onClickLink: MouseEventHandler<HTMLAnchorElement> = (e) => {
    e.preventDefault();
    // This tab shows on phones only. The list filters by the page on
    // screen, which the back arrow may have moved to an earlier one.
    const page = getShownPage(router);
    const path = page?.path ?? router.path;
    const params = page ? getPaneParams(page) : router.params;
    if (path === TRANSACTIONS) {
      go(TRANSACTIONS, { animate: false, reset: true });
    } else {
      go(TRANSACTIONS, { params, animate: false, reset: true });
    }
  };
  return (
    <a className={classNames.join(" ")} href={TRANSACTIONS} onClick={onClickLink}>
      {children}
    </a>
  );
};
