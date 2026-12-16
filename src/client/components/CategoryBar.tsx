import { Budget, Category, Section, useAppContext, PATH } from "client";
import { LabeledBar } from "client/components";

interface Props {
  category: Category & { amount?: number };
}

export const CategoryBar = ({ category }: Props) => {
  const { section_id, category_id } = category;

  const { data, router } = useAppContext();
  const { budgets, sections } = data;

  const section = sections.get(section_id) as Section;
  const budget_id = section.budget_id;
  const budget = budgets.get(budget_id) as Budget;

  const onClickInfo = () => {
    const params = new URLSearchParams(router.params);
    params.set("category_id", category_id);
    params.delete("transactions_type");
    router.go(PATH.TRANSACTIONS, { params });
  };

  const { iso_currency_code } = budget;

  return (
    <div className="CategoryBar">
      <LabeledBar
        dataId={category_id}
        barData={category}
        iso_currency_code={iso_currency_code}
        onClickInfo={onClickInfo}
        hideActions={true}
      />
    </div>
  );
};
