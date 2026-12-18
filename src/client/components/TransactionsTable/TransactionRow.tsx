import { ChangeEventHandler, MouseEventHandler } from "react";
import {
  useAppContext,
  useBudgetCategorySelect,
  useRecurrings,
  useTransfers,
  getPairSplitImpact,
  formatSplitImpact,
  call,
  PATH,
  Transaction,
  TransactionLabel,
  Data,
  TransactionDictionary,
  SplitTransaction,
  SplitTransactionDictionary,
  indexedDb,
} from "client";
import { CheckIcon, TransactionRowInfo } from "client/components";
import { ApiResponse } from "client/common";
import TransferControls from "./TransferControls";
import RecurringControls from "./RecurringControls";
import { getTransactionTitle } from "./transactionTitle";

interface Props {
  transaction: Transaction | SplitTransaction;
  /** Show the year under the date. */
  showYear?: boolean;
}

const TransactionRow = ({ transaction, showYear }: Props) => {
  const { data, calculations, setData, router } = useAppContext();
  const transferActions = useTransfers();
  const recurringActions = useRecurrings();
  const { transfers, recurrings } = data;
  const { transactionFamilies } = calculations;
  const { id, transaction_id, amount, label } = transaction;
  const parentTransaction = data.transactions.get(transaction_id)!;
  const { account_id, authorized_date, date, merchant_name, name, iso_currency_code } =
    parentTransaction;
  const amountAfterSplit = amount - transactionFamilies.getChildrenAmountTotal(id);

  const { accounts } = data;
  const { go } = router;

  const account = accounts.get(account_id);

  const {
    selectedBudgetIdLabel,
    setSelectedBudgetIdLabel,
    selectedCategoryIdLabel,
    setSelectedCategoryIdLabel,
    budgetOptions,
    categoryOptions,
  } = useBudgetCategorySelect(label, account, `transaction_${id}`);
  const categoryConfidence = label.category_confidence ?? null;

  const isSuggested =
    !!selectedCategoryIdLabel &&
    categoryConfidence !== null &&
    categoryConfidence > 0 &&
    categoryConfidence < 1;
  const categoryWrapperClass = !selectedCategoryIdLabel
    ? "notification"
    : isSuggested
      ? "suggested"
      : "";

  const isSplitTransaction = transaction instanceof SplitTransaction;

  // A row whose parent transaction belongs to a still-suggested transfer pair
  // shows Confirm/Reject instead of the budget/category controls. Split
  // rows never carry the affordance — the detection engine pairs whole
  // transactions, and a split inherits its parent's transaction_id.
  const pendingTransferPair = isSplitTransaction
    ? undefined
    : transfers.byTransactionId.get(transaction_id);
  const suggestedPairId =
    pendingTransferPair?.status === "suggested" ? pendingTransferPair.pair_id : undefined;

  // A suggested leg renders the amount the pair was matched on — the
  // parent's full amount — not the post-split remainder, so the two legs
  // visibly offset. The remainder is what a plain split parent shows;
  // a pair leg matched on the full amount showing short by exactly its
  // splits' total asks the user to confirm a pair that doesn't balance.
  const displayedAmount = suggestedPairId ? amount : amountAfterSplit;

  // Confirming the pair also drops every live split child of either leg
  // from the budget rollups. The confirm surfaces (modal, quick-accept)
  // must say so up front; the checkmark routes through the modal when
  // anything is at stake instead of confirming silently.
  const splitImpact =
    suggestedPairId && pendingTransferPair
      ? getPairSplitImpact(pendingTransferPair, data.transactions, transactionFamilies)
      : undefined;

  // A split shares its parent's recurring, but a suggestion is answered on the
  // parent row, so the split keeps its own label controls.
  const recurring = recurrings.byTransactionId.get(transaction_id);
  const suggestedRecurringId =
    !isSplitTransaction && recurring?.status === "suggested" ? recurring.recurring_id : undefined;
  const isConfirmedRecurring = recurring?.status === "confirmed";

  const title = getTransactionTitle(label.memo, merchant_name, name);
  const subtitle =
    !label.memo && merchant_name && name && merchant_name.toLowerCase() !== name.toLowerCase()
      ? name
      : null;

  const onChangeBudgetSelect: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    const { value } = e.target;
    if (value === selectedBudgetIdLabel) return;

    setSelectedBudgetIdLabel(value);
    setSelectedCategoryIdLabel("");

    let response: ApiResponse;
    if (isSplitTransaction) {
      response = await call.post("/api/split-transaction", {
        split_transaction_id: id,
        label: { budget_id: value || null, category_id: null, category_confidence: 0 },
      });
    } else {
      response = await call.post("/api/transaction", {
        transaction_id: id,
        label: { budget_id: value || null, category_id: null, category_confidence: 0 },
      });
    }

    if (response.status === "success") {
      setData((oldData) => {
        const newData = new Data(oldData);
        if (isSplitTransaction) {
          const newSplitTransaction = new SplitTransaction(transaction);
          newSplitTransaction.label.budget_id = value || null;
          newSplitTransaction.label.category_id = null;
          newSplitTransaction.label.category_confidence = 0;
          indexedDb.save(newSplitTransaction).catch(console.error);
          const newSplitTransactions = new SplitTransactionDictionary(newData.splitTransactions);
          newSplitTransactions.set(id, newSplitTransaction);
          newData.splitTransactions = newSplitTransactions;
        } else {
          const newTransaction = new Transaction(parentTransaction);
          newTransaction.label.budget_id = value || null;
          newTransaction.label.category_id = null;
          newTransaction.label.category_confidence = 0;
          indexedDb.save(newTransaction).catch(console.error);
          const newTransactions = new TransactionDictionary(newData.transactions);
          newTransactions.set(id, newTransaction);
          newData.transactions = newTransactions;
        }
        return newData;
      });
    } else {
      setSelectedBudgetIdLabel(selectedBudgetIdLabel);
      setSelectedCategoryIdLabel(selectedCategoryIdLabel);
    }
  };

  const onChangeCategorySelect: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    const { value } = e.target;
    if (value === selectedCategoryIdLabel) return;

    setSelectedCategoryIdLabel(value);
    // Any user-driven category change resolves the suggestion: 1 = accept
    // (picked a value), 0 = reject (cleared to "Select Category"). Per the
    // JSONTransactionLabel docstring, 1.0 = confirmed and 0.0 = rejected.
    const nextConfidence = value ? 1 : 0;
    const labelQuery = new TransactionLabel({
      category_id: value || null,
      category_confidence: nextConfidence,
    });
    if (!label.budget_id) labelQuery.budget_id = account?.label.budget_id;

    let response: ApiResponse;
    if (isSplitTransaction) {
      response = await call.post("/api/split-transaction", {
        split_transaction_id: id,
        label: labelQuery,
      });
    } else {
      response = await call.post("/api/transaction", {
        transaction_id: id,
        label: labelQuery,
      });
    }

    if (response.status === "success") {
      setData((oldData) => {
        const newData = new Data(oldData);
        if (isSplitTransaction) {
          const newSplitTransaction = new SplitTransaction(transaction);
          if (!newSplitTransaction.label.budget_id) {
            newSplitTransaction.label.budget_id = account?.label.budget_id;
          }
          newSplitTransaction.label.category_id = value || null;
          newSplitTransaction.label.category_confidence = nextConfidence;
          indexedDb.save(newSplitTransaction).catch(console.error);
          const newSplitTransactions = new SplitTransactionDictionary(newData.splitTransactions);
          newSplitTransactions.set(id, newSplitTransaction);
          newData.splitTransactions = newSplitTransactions;
        } else {
          const newTransaction = new Transaction(parentTransaction);
          if (!newTransaction.label.budget_id) {
            newTransaction.label.budget_id = account?.label.budget_id;
          }
          newTransaction.label.category_id = value || null;
          newTransaction.label.category_confidence = nextConfidence;
          indexedDb.save(newTransaction).catch(console.error);
          const newTransactions = new TransactionDictionary(newData.transactions);
          newTransactions.set(id, newTransaction);
          newData.transactions = newTransactions;
        }
        return newData;
      });
    } else {
      setSelectedCategoryIdLabel(selectedCategoryIdLabel);
    }
  };

  // Accept-in-place: clicking the yellow dot (without changing the select)
  // confirms the suggested category as-is. Per issue #98 §2 "On transaction
  // row label interaction" — the dot itself is the interaction surface.
  const onAcceptSuggestion = async () => {
    if (!isSuggested || !selectedCategoryIdLabel) return;
    let response: ApiResponse;
    if (isSplitTransaction) {
      response = await call.post("/api/split-transaction", {
        split_transaction_id: id,
        label: { category_confidence: 1 },
      });
    } else {
      response = await call.post("/api/transaction", {
        transaction_id: id,
        label: { category_confidence: 1 },
      });
    }
    if (response.status !== "success") return;
    setData((oldData) => {
      const newData = new Data(oldData);
      if (isSplitTransaction) {
        const newSplitTransaction = new SplitTransaction(transaction);
        newSplitTransaction.label.category_confidence = 1;
        indexedDb.save(newSplitTransaction).catch(console.error);
        const newSplitTransactions = new SplitTransactionDictionary(newData.splitTransactions);
        newSplitTransactions.set(id, newSplitTransaction);
        newData.splitTransactions = newSplitTransactions;
      } else {
        const newTransaction = new Transaction(parentTransaction);
        newTransaction.label.category_confidence = 1;
        indexedDb.save(newTransaction).catch(console.error);
        const newTransactions = new TransactionDictionary(newData.transactions);
        newTransactions.set(id, newTransaction);
        newData.transactions = newTransactions;
      }
      return newData;
    });
  };

  const onClickCategoryWrapper: MouseEventHandler<HTMLDivElement> = (e) => {
    // Only handle clicks landing directly on the wrapper (the ::after dot)
    // — not clicks bubbled from the inner <select>.
    if (e.target !== e.currentTarget) return;
    if (isSuggested) void onAcceptSuggestion();
  };

  const onClickConfirm: MouseEventHandler<HTMLButtonElement> = () => {
    if (isSuggested) void onAcceptSuggestion();
  };

  const onClickInfo = () => {
    const params = new URLSearchParams(router.params);
    // Clear the sibling id so navigating tx → inv-tx → tx doesn't leave a
    // stale investment_transaction_id in the URL that would win the branch
    // in `TransactionDetailPage`.
    params.delete("investment_transaction_id");
    params.set("transaction_id", parentTransaction.transaction_id);
    go(PATH.TRANSACTION_DETAIL, { params });
  };

  return (
    <div className="TransactionRow">
      <TransactionRowInfo
        date={authorized_date || date}
        showYear={showYear}
        amount={displayedAmount}
        isoCurrency={iso_currency_code || ""}
        onClickInfo={onClickInfo}
      >
        <div className="titleLine">
          <div className="bigText">{title}</div>
          {isConfirmedRecurring && <span className="recurringChip">Recurring</span>}
        </div>
        {subtitle && <div className="smallText">{subtitle}</div>}
        <div className="smallText">{account?.custom_name || account?.name}</div>
      </TransactionRowInfo>
      <div className="budgetCategoryActions">
        {suggestedPairId ? (
          <TransferControls
            splitWarning={
              splitImpact ? formatSplitImpact(splitImpact, iso_currency_code || "") : undefined
            }
            onConfirm={() => transferActions.confirm(suggestedPairId)}
            onReject={() => transferActions.reject(suggestedPairId)}
          />
        ) : suggestedRecurringId ? (
          <RecurringControls
            merchantName={recurring?.merchant_name ?? ""}
            onConfirm={() => recurringActions.confirm(suggestedRecurringId)}
            onDismiss={() => recurringActions.dismiss(suggestedRecurringId)}
          />
        ) : (
          <>
            <div className="labelControls">
              <select
                id={`budget-label-picker-${id}`}
                value={selectedBudgetIdLabel}
                onChange={onChangeBudgetSelect}
              >
                <option value="">Select Budget</option>
                {budgetOptions}
              </select>
              <div
                className={categoryWrapperClass}
                onClick={onClickCategoryWrapper}
                title={isSuggested ? "Click the yellow dot to accept this suggestion" : undefined}
              >
                <select
                  id={`category-label-picker-${id}`}
                  value={selectedCategoryIdLabel}
                  onChange={onChangeCategorySelect}
                >
                  <option value="">Select Category</option>
                  {categoryOptions}
                </select>
              </div>
            </div>
            <div className="confirmButtonBox">
              {isSuggested && (
                <button className="confirmButton" onClick={onClickConfirm}>
                  <CheckIcon size={20} />
                </button>
              )}
            </div>
          </>
        )}
      </div>
    </div>
  );
};

export default TransactionRow;
