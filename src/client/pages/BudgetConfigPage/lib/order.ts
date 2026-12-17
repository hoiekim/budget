import { Dispatch, SetStateAction, useState } from "react";
import { compareByOrder, useLocalStorageState, writeLocalStorage } from "client";
import { BudgetDraft, DraftNode } from "./draft";

const categoriesKey = (sectionId: string) => `categoriesOrder_${sectionId}`;

const readOrder = (key: string): string[] => {
  try {
    const item = window.localStorage.getItem(key);
    const parsed: unknown = item ? JSON.parse(item) : [];
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === "string") : [];
  } catch (error) {
    console.error(error);
    return [];
  }
};

/**
 * `order` with every id of `ids` in it: a reorder moves ids by their index
 * in the stored order, so one missing from it would move the wrong row.
 * `ids` are stored rows only: a row added on the page has a temporary id
 * until Save, and can't be moved before then, so it stays out of storage.
 */
const complete = (order: string[], ids: string[]) => [
  ...order,
  ...ids.filter((id) => !order.includes(id)),
];

export interface FamilyOrder {
  /** The draft's sections as arranged. */
  sections: DraftNode[];
  /** A section's categories as arranged. */
  categoriesOf: (sectionId: string) => DraftNode[];
  setSectionsOrder: Dispatch<SetStateAction<string[]>>;
  setCategoriesOrder: (sectionId: string) => Dispatch<SetStateAction<string[]>>;
}

/**
 * How the budget's sections and categories are arranged: the same order the
 * Budget Details page shows them in, kept per device in local storage. Held
 * once for the page, so the chart stacks its layers in the order the rows
 * below list them, and a row moved below moves in the chart too.
 */
export const useFamilyOrder = (draft: BudgetDraft | undefined): FamilyOrder => {
  const [storedSectionsOrder, setStoredSectionsOrder] = useLocalStorageState<string[]>(
    `sectionsOrder_${draft?.budget.id ?? ""}`,
    [],
  );
  // Category orders this page has changed; any other is read from storage.
  const [categoryOrders, setCategoryOrders] = useState<Record<string, string[]>>({});

  const draftSections = draft?.sections ?? [];
  const draftCategories = draft?.categories ?? [];
  const sectionIds = draftSections.filter((s) => !s.isNew).map((s) => s.id);
  const categoryIdsOf = (sectionId: string) =>
    draftCategories.filter((c) => c.parentId === sectionId && !c.isNew).map((c) => c.id);
  const categoryOrderOf = (sectionId: string) =>
    categoryOrders[sectionId] ?? readOrder(categoriesKey(sectionId));

  const sections = [...draftSections].sort((a, b) =>
    compareByOrder(storedSectionsOrder, a.id, b.id),
  );

  const categoriesOf = (sectionId: string) => {
    const order = categoryOrderOf(sectionId);
    return draftCategories
      .filter((c) => c.parentId === sectionId)
      .sort((a, b) => compareByOrder(order, a.id, b.id));
  };

  const setSectionsOrder: Dispatch<SetStateAction<string[]>> = (action) =>
    setStoredSectionsOrder((order) => {
      const current = complete(order, sectionIds);
      return typeof action === "function" ? action(current) : action;
    });

  const setCategoriesOrder =
    (sectionId: string): Dispatch<SetStateAction<string[]>> =>
    (action) =>
      setCategoryOrders((orders) => {
        const key = categoriesKey(sectionId);
        const current = complete(orders[sectionId] ?? readOrder(key), categoryIdsOf(sectionId));
        const next = typeof action === "function" ? action(current) : action;
        try {
          writeLocalStorage(key, JSON.stringify(next));
        } catch (error) {
          console.error(error);
        }
        return { ...orders, [sectionId]: next };
      });

  return { sections, categoriesOf, setSectionsOrder, setCategoriesOrder };
};
