import { ReactNode } from "react";
import { currencyCodeToSymbol, LocalDate, numberToCommaString } from "client/common";
import { useAppContext } from "client";

interface Props {
  /** ISO date string or any Date-parseable value. Rendered as
   *  `M/D` in en-US locale — every list row uses this shape — with the
   *  year under it in all time, where a list spans years. */
  date: string;
  /** Absolute value drives the display; `amountSign="auto"` prepends
   *  "+ " when this is negative (app convention: negative = incoming). */
  amount: number;
  /** ISO 4217 code, or `""` for unknown. */
  isoCurrency: string;
  /** `"auto"` prepends "+ " when `amount < 0`; `"none"` renders the
   *  absolute value with no sign prefix (transfer bundles, investment
   *  trades). Defaults to `"auto"`. */
  amountSign?: "auto" | "none";
  /** Extra class on the `.amount` cell (e.g. `"transferAmount"`). */
  amountClassName?: string;
  /** Click handler on the whole info block — navigates to the detail
   *  page in every caller today. */
  onClickInfo?: () => void;
  /** Contents of the middle `.merchant_name` cell — each row type
   *  arranges its own bigText/smallText stack (merchant + account,
   *  "Transfer" + from→to, "Buy" + cash→holding, …). */
  children: ReactNode;
}

/**
 * Shared header block for every list-view transaction row:
 * date · name/subline stack · amount. Wraps the three-column
 * `.transactionInfo` scaffold that `TransactionRow`,
 * `InvestmentTransactionRow`, and `TransferRow` all rendered inline.
 * The row-specific chrome (label controls, transfer controls, empty)
 * sits outside this primitive as a sibling of `.transactionInfo`
 * inside `.TransactionRow`.
 */
export const TransactionRowInfo = ({
  date,
  amount,
  isoCurrency,
  amountSign = "auto",
  amountClassName,
  onClickInfo,
  children,
}: Props) => {
  const { viewDate } = useAppContext();
  const amountClasses = ["amount", amountClassName].filter(Boolean).join(" ");
  const localDate = new LocalDate(date);
  return (
    <div className="transactionInfo" onClick={onClickInfo}>
      <div className="authorized_date bigText">
        {localDate.toLocaleString("en-US", {
          month: "numeric",
          day: "numeric",
        })}
        {viewDate.isAllTime() && <div className="smallText">{localDate.getFullYear()}</div>}
      </div>
      <div className="merchant_name">{children}</div>
      <div className={amountClasses}>
        {amountSign === "auto" && amount < 0 && <>+&nbsp;</>}
        {currencyCodeToSymbol(isoCurrency)}&nbsp;
        {numberToCommaString(Math.abs(amount))}
      </div>
    </div>
  );
};
