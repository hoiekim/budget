import { useEffect } from "react";
import { Section, PATH, compareByOrder, useAppContext, useLocalStorageState } from "client";
import { CategoryBar, ChevronRightIcon } from "client/components";

interface Props {
  section: Section;
}

/**
 * One section of a budget's detail page: the section's name as a title and
 * its categories in a card under it, always open, so where a section starts
 * and ends is plain. The section's own totals aren't shown here; its name
 * opens its transactions. Sections and categories are added, removed,
 * renamed and reordered on the budget's settings page.
 */
export const SectionBar = ({ section }: Props) => {
  const { section_id } = section;

  const { data, router } = useAppContext();
  const { categories } = data;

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

  // The section's transactions, beside this page side by side or in its
  // place on a phone.
  const onClickTitle = () => {
    const { budget_id } = section;
    router.go(PATH.TRANSACTIONS, { params: new URLSearchParams({ budget_id, section_id }) });
  };

  const name = section.name || "Unnamed section";

  return (
    <section className="SectionBar" aria-label={name}>
      <button
        className="sectionTitle"
        onClick={onClickTitle}
        aria-label={`${name} transactions`}
      >
        <span>{name}</span>
        <ChevronRightIcon size={10} />
      </button>
      <div className="children">
        {categoryBars.length ? (
          categoryBars
        ) : (
          <div className="noCategories smallText">No categories in this section yet.</div>
        )}
      </div>
    </section>
  );
};
