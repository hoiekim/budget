import { useEffect } from "react";
import {
  Budget,
  Section,
  PATH,
  compareByOrder,
  useAppContext,
  useLocalStorageState,
} from "client";
import { LabeledBar, CategoryBar } from "client/components";

interface Props {
  section: Section;
}

/**
 * One section of a budget's detail page: a card that holds the section's
 * own bar as its header and its categories under it, always open, so where
 * a section starts and ends is the card's edge. Sections and categories are
 * added, removed, renamed and reordered on the budget's settings page.
 */
export const SectionBar = ({ section }: Props) => {
  const { budget_id, section_id } = section;

  const { data, router } = useAppContext();
  const { budgets, categories } = data;

  // The order the settings page arranges; kept here only to read it.
  const [categoriesOrder, setCategoriesOrder] = useLocalStorageState<string[]>(
    `categoriesOrder_${section_id}`,
    [],
  );

  useEffect(() => {
    setCategoriesOrder((oldOrder) => {
      const set = new Set(oldOrder);
      categories.forEach((category, key) => {
        if (category.section_id === section_id) set.add(key);
      });
      return Array.from(set.values());
    });
  }, [categories, section_id, setCategoriesOrder]);

  const categoryBars = Array.from(categories)
    .filter(([_category_id, category]) => category.section_id === section_id)
    .sort(([a], [b]) => compareByOrder(categoriesOrder, a, b))
    .map(([category_id, category]) => <CategoryBar key={category_id} category={category} />);

  const budget = budgets.get(budget_id) as Budget;
  const { iso_currency_code } = budget;

  // The section's transactions, beside this page side by side or in its
  // place on a phone: the section is always open, so its header has no
  // folding left to do.
  const onClickInfo = () => {
    router.go(PATH.TRANSACTIONS, { params: new URLSearchParams({ budget_id, section_id }) });
  };

  return (
    <div className="SectionBar">
      <LabeledBar
        className="sectionHeader"
        dataId={section_id}
        barData={section}
        iso_currency_code={iso_currency_code}
        onClickInfo={onClickInfo}
        hideActions={true}
      />
      <div className="children">
        {categoryBars.length ? (
          categoryBars
        ) : (
          <div className="noCategories smallText">No categories in this section yet.</div>
        )}
      </div>
    </div>
  );
};
