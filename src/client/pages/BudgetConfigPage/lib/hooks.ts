import { NewCategoryGetResponse, NewSectionGetResponse } from "client/common";
import { BudgetFamily } from "client/lib/models/BudgetFamily";
import {
  call,
  useAppContext,
  Data,
  Budget,
  BudgetDictionary,
  Category,
  CategoryDictionary,
  Section,
  SectionDictionary,
  indexedDb,
  StoreName,
} from "client";
import { BudgetDraft, DraftNode, capacitiesOf } from "./draft";

type Entity = Budget | Section | Category;

/**
 * Writes a draft: makes the rows added on the page, saves every row of the
 * family, then deletes the rows removed on the page. New rows are made only
 * now, so a cancelled page leaves nothing behind.
 *
 * Everything that reached the server goes into the store in one `setData`,
 * also when a later request fails — the rows already written stay visible
 * instead of waiting for the next full sync — and the failure is thrown.
 * `onMade` hears each row made, so the page can keep its id and a retry
 * saves that row instead of making it again.
 */
export const useSaveDraft = () => {
  const { data, setData } = useAppContext();

  return async (draft: BudgetDraft, onMade: (draftId: string, storedId: string) => void) => {
    const { budgets, sections, categories } = data;
    const storedBudget = budgets.get(draft.budget.id);
    if (!storedBudget) throw new Error("This budget no longer exists.");

    const madeIds = new Map<string, string>();
    const made: Entity[] = [];
    const saved: Entity[] = [];
    const deletedSectionIds: string[] = [];
    const deletedCategoryIds: string[] = [];
    let failure: Error | undefined;

    const rollOverOf = (stored: BudgetFamily | undefined) =>
      draft.rollOverTouched || !stored
        ? { roll_over: draft.rollOver, roll_over_start_date: draft.rollOverStartDate }
        : { roll_over: stored.roll_over, roll_over_start_date: stored.roll_over_start_date };

    const edited = <T extends Entity>(stored: T, node: DraftNode, original?: T): T =>
      stored.clone({
        name: node.name.trim(),
        ...rollOverOf(original),
        capacities: capacitiesOf(draft, node, original?.capacities),
      }) as T;

    try {
      for (const node of draft.sections.filter((n) => n.isNew)) {
        const params = new URLSearchParams({ parent: draft.budget.id });
        const { status, body, message } = await call.get<NewSectionGetResponse>(
          `/api/new-section?${params}`,
        );
        if (status !== "success" || !body) throw new Error(message || "Failed to create section.");
        const section = new Section(body.section);
        madeIds.set(node.id, section.id);
        made.push(section);
        onMade(node.id, section.id);
      }

      for (const node of draft.categories.filter((n) => n.isNew)) {
        const parent = madeIds.get(node.parentId) ?? node.parentId;
        const params = new URLSearchParams({ parent });
        const { status, body, message } = await call.get<NewCategoryGetResponse>(
          `/api/new-category?${params}`,
        );
        if (status !== "success" || !body) {
          throw new Error(message || "Failed to create category.");
        }
        const category = new Category(body.category);
        madeIds.set(node.id, category.id);
        made.push(category);
        onMade(node.id, category.id);
      }

      const madeOf = (node: DraftNode) => made.find((e) => e.id === madeIds.get(node.id));

      const toSave: Entity[] = [edited(storedBudget, draft.budget, storedBudget)];
      for (const node of draft.sections) {
        const original = sections.get(node.id);
        const stored = original ?? (madeOf(node) as Section | undefined);
        if (stored) toSave.push(edited(stored, node, original));
      }
      for (const node of draft.categories) {
        const original = categories.get(node.id);
        const stored = original ?? (madeOf(node) as Category | undefined);
        if (stored) toSave.push(edited(stored, node, original));
      }

      for (const entity of toSave) {
        const { status, message } = await call.post(`/api/${entity.type}`, entity);
        if (status !== "success") {
          throw new Error(message || `Failed to update ${entity.type}: ${entity.name}`);
        }
        saved.push(entity);
      }

      // A deleted section takes its categories with it on the server, so
      // only categories whose section stays are deleted one by one.
      for (const id of draft.removedCategoryIds) {
        const { status, message } = await call.delete(`/api/category?${new URLSearchParams({ id })}`);
        if (status !== "success") throw new Error(message || `Failed to delete category: ${id}`);
        deletedCategoryIds.push(id);
      }
      for (const id of draft.removedSectionIds) {
        const { status, message } = await call.delete(`/api/section?${new URLSearchParams({ id })}`);
        if (status !== "success") throw new Error(message || `Failed to delete section: ${id}`);
        deletedSectionIds.push(id);
      }
    } catch (error: unknown) {
      failure = error instanceof Error ? error : new Error(String(error));
    }

    if (made.length || saved.length || deletedSectionIds.length || deletedCategoryIds.length) {
      setData((oldData) => {
        const newData = new Data(oldData);
        const newBudgets = new BudgetDictionary(newData.budgets);
        const newSections = new SectionDictionary(newData.sections);
        const newCategories = new CategoryDictionary(newData.categories);

        // What was saved supersedes what was only made.
        const written = new Map<string, Entity>();
        for (const entity of [...made, ...saved]) written.set(entity.id, entity);
        written.forEach((entity) => {
          indexedDb.save(entity).catch(console.error);
          if (entity instanceof Budget) newBudgets.set(entity.id, entity);
          else if (entity instanceof Section) newSections.set(entity.id, entity);
          else newCategories.set(entity.id, entity);
        });

        const goneSections = new Set(deletedSectionIds);
        const goneCategories = new Set(deletedCategoryIds);
        newCategories.forEach((category, id) => {
          if (goneSections.has(category.section_id)) goneCategories.add(id);
        });
        goneSections.forEach((id) => {
          newSections.delete(id);
          indexedDb.remove(StoreName.sections, id).catch(console.error);
        });
        goneCategories.forEach((id) => {
          newCategories.delete(id);
          indexedDb.remove(StoreName.categories, id).catch(console.error);
        });

        newData.budgets = newBudgets;
        newData.sections = newSections;
        newData.categories = newCategories;
        return newData;
      });
    }

    if (failure) throw failure;
  };
};

/** Deletes the budget, after asking. Resolves whether it was deleted. */
export const useRemoveBudget = () => {
  const { setData } = useAppContext();

  return async (budget: Budget) => {
    const name = budget.name || "Unnamed";
    if (!window.confirm(`Do you want to delete budget: ${name}?`)) return false;

    const { id } = budget;
    const { status, message } = await call.delete(`/api/budget?${new URLSearchParams({ id })}`);
    if (status !== "success") throw new Error(message || `Failed to delete budget: ${id}`);

    setData((oldData) => {
      const newData = new Data(oldData);
      indexedDb.remove(StoreName.budgets, id).catch(console.error);
      const newBudgets = new BudgetDictionary(newData.budgets);
      newBudgets.delete(id);
      newData.budgets = newBudgets;
      return newData;
    });
    return true;
  };
};
