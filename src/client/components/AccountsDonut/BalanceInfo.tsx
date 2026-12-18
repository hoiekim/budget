import { DonutData, getDisplayBalance, isLiabilityAccount, useAppContext } from "client";
import { Changes } from "client/components";

interface Props {
  balanceTotal: number;
  currencySymbol: string;
  donutData: DonutData[];
  totalCredit: number;
  numberOfCredits: number;
  isShrunk: boolean;
}

const toMonthYear = (date: Date) =>
  date.toLocaleString("en-US", { month: "short", year: "numeric" });

export const BalanceInfo = ({
  balanceTotal,
  currencySymbol,
  donutData,
  totalCredit,
  numberOfCredits,
  isShrunk,
}: Props) => {
  const { calculations, viewDate, data } = useAppContext();
  const { balanceData } = calculations;
  const { accounts } = data;

  const today = new Date();
  const viewDateSpan = Math.max(-viewDate.getSpanFrom(today), 0);
  const previousDate = viewDate.getPreviousEndDate();
  // All time has no last period: its change runs from before it began.
  const changeLabel = viewDate.isAllTime()
    ? `since ${toMonthYear(viewDate.getStartDate())}`
    : `from last ${viewDate.getInterval()}`;

  // Match the headline total's loading-aware fallback: while history is
  // still streaming, missing previous-period balances fall back to the live
  // balance rather than 0, so the "from last <period>" delta doesn't spike.
  const previousAmount = donutData.reduce((a, { id }) => {
    const account = accounts.get(id);
    if (!account) return a;
    const value = getDisplayBalance(balanceData, account, previousDate, today, data.status.isLoading);
    return a + (isLiabilityAccount(account.type) ? -value : value);
  }, 0);

  return (
    <div className="BalanceInfo">
      <Changes
        currentAmount={balanceTotal}
        previousAmount={previousAmount}
        currencySymbol={currencySymbol}
      />
      <div className="label">{changeLabel.replaceAll(" ", "\u00a0")}</div>
      {!isShrunk && (
        <>
          <div className="label">in&nbsp;{donutData.length}&nbsp;Accounts</div>
          {numberOfCredits > 0 && (
            <>
              <br />
              <Changes
                currentAmount={0}
                previousAmount={!viewDateSpan ? totalCredit : 0}
                currencySymbol={currencySymbol}
              />
              <div className="credit label">outstanding</div>
              <div className="credit label">in&nbsp;{numberOfCredits}&nbsp;Credits</div>
            </>
          )}
        </>
      )}
    </div>
  );
};
