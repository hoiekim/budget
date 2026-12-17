import { Dispatch, SetStateAction } from "react";
import {
  Budget,
  useAppContext,
  PATH,
  BudgetDetailPageParams,
  ScreenType,
  TransactionsPageParams,
} from "client";
import { LabeledBar } from "client/components";

const { BUDGET_DETAIL } = PATH;

interface Props {
  budget: Budget;
  onSetOrder?: Dispatch<SetStateAction<string[]>>;
  className?: string;
}

/**
 * A budget's bar. In the list it opens the budget; on the budget's own page
 * it carries the edit button, and beside other panes it opens the budget's
 * transactions. On a phone the page's own rows lead on from there, so the
 * bar is not clickable.
 */
export const BudgetBar = ({ budget, onSetOrder, className }: Props) => {
  const { router, screenType } = useAppContext();
  const { path, go } = router;

  const { budget_id, iso_currency_code } = budget;
  const isUnnamed = !budget.name;
  const isOwnPage = path === BUDGET_DETAIL;

  const openBudget = () => {
    const paramObj: BudgetDetailPageParams = { budget_id };
    go(BUDGET_DETAIL, { params: new URLSearchParams(paramObj) });
  };

  const openTransactions = () => {
    const paramObj: TransactionsPageParams = { budget_id };
    go(PATH.TRANSACTIONS, { params: new URLSearchParams(paramObj) });
  };

  let onClickInfo: (() => void) | undefined = openBudget;
  if (isOwnPage) onClickInfo = screenType === ScreenType.Narrow ? undefined : openTransactions;

  const onClickEdit = () => {
    go(PATH.BUDGET_CONFIG, { params: new URLSearchParams({ budget_id }) });
  };

  const displayBudget = isUnnamed ? new Budget({ ...budget, name: "Unnamed Budget" }) : budget;

  return (
    <LabeledBar
      key={budget_id}
      dataId={budget_id}
      barData={displayBudget}
      iso_currency_code={iso_currency_code}
      onClickInfo={onClickInfo}
      onClickEdit={isOwnPage ? onClickEdit : undefined}
      onSetOrder={onSetOrder}
      className={className}
    />
  );
};
