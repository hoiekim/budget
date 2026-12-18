import { InvestmentTransaction, SplitTransaction, Transaction, useAppContext } from "client";
import { Placeholder } from "client/components";
import TransactionRow from "./TransactionRow";
import InvestmentTransactionRow from "./InvestmentTransactionRow";
import TransferRow from "./TransferRow";
import "./index.css";

export { getTransactionTitle } from "./transactionTitle";

interface Props {
  transactions: (Transaction | InvestmentTransaction | SplitTransaction)[];
  /** What an empty list says: a view that isn't one period names its own
   *  scope. */
  emptyMessage?: string;
  /** Show each row's year under its date, for a list from every date. */
  showYears?: boolean;
}

export const TransactionsTable = ({
  transactions,
  emptyMessage = "No transactions in this period.",
  showYears,
}: Props) => {
  const { data } = useAppContext();
  const { transfers } = data;

  // Confirmed transfer pairs render as a single bundled row. Walk the
  // list in order, emitting one `TransferRow` for each pair the first
  // time we encounter either of its transaction ids; the second
  // sighting is suppressed so the two halves don't double-render.
  const renderedPairIds = new Set<string>();
  const transactionRows = transactions
    .map((e) => {
      if (e instanceof InvestmentTransaction) {
        return <InvestmentTransactionRow key={e.id} investmentTransaction={e} />;
      }
      // Bundled-pair dedup applies to parent Transaction rows only —
      // SplitTransactions inherit their parent's transaction_id but
      // never participate in a transfer pair (the detection engine
      // pairs whole transactions). Only CONFIRMED pairs bundle into
      // a TransferRow; suggested pairs still render as two
      // individual TransactionRows with the Confirm/Reject controls.
      if (e instanceof Transaction) {
        const lookedUp = transfers.byTransactionId.get(e.transaction_id);
        const pair = lookedUp?.status === "confirmed" ? lookedUp : undefined;
        if (pair) {
          if (renderedPairIds.has(pair.pair_id)) return null;
          renderedPairIds.add(pair.pair_id);
          return (
            <TransferRow
              key={`transfer_${pair.pair_id}`}
              transactions={data.transactions.resolveTransferSides(pair)}
              showYear={showYears}
            />
          );
        }
      }
      return <TransactionRow key={e.id} transaction={e} showYear={showYears} />;
    })
    .filter((row) => row !== null);

  return (
    <div className="TransactionsTable">
      {transactionRows.length ? (
        <div>{transactionRows}</div>
      ) : (
        <Placeholder>{emptyMessage}</Placeholder>
      )}
    </div>
  );
};
