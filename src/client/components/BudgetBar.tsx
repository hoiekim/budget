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
  hideEditButton?: boolean;
  className?: string;
}

export const BudgetBar = ({ budget, onSetOrder, hideEditButton, className }: Props) => {
  const { router, screenType } = useAppContext();
  const { path, go } = router;

  const { budget_id, iso_currency_code } = budget;
  const isUnnamed = !budget.name;

  const onClickInfo = () => {
    if (path === BUDGET_DETAIL) {
      if (screenType === ScreenType.Narrow) return;
      const paramObj: TransactionsPageParams = { budget_id };
      go(PATH.TRANSACTIONS, { params: new URLSearchParams(paramObj) });
      return;
    }
    const paramObj: BudgetDetailPageParams = { budget_id };
    const params = new URLSearchParams(paramObj);
    go(BUDGET_DETAIL, { params });
  };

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
      onClickEdit={onClickEdit}
      onSetOrder={onSetOrder}
      hideEditButton={hideEditButton}
      className={className}
    />
  );
};
