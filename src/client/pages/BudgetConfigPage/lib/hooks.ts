import { NewCategoryGetResponse, NewSectionGetResponse } from "client/common";
import { BudgetFamily } from "client/lib/models/BudgetFamily";
import {
  call,
  useAppContext,
  Data,
  Budget,
  BudgetDictionary,
  Capacity,
  Category,
  CategoryDictionary,
  Section,
  SectionDictionary,
  indexedDb,
  StoreName,
} from "client";
import {
  BudgetDraft,
  DraftNode,
  capacitiesOf,
  isRollOverKept,
  periodKeyOf,
  wasStored,
} from "./draft";

type Entity = Budget | Section | Category;

const timeOf = (date?: Date) => date?.getTime() ?? -Infinity;

const activeAt = (capacities: Capacity[], time: number) => {
  let active: Capacity | undefined;
  for (const c of capacities) {
    const from = timeOf(c.active_from);
    if (from <= time && (!active || from >= timeOf(active.active_from))) active = c;
  }
  return active;
};

/**
 * Whether two capacity lists read the same in every month: the page gives
 * every row a capacity for each of the family's periods, which changes
 * nothing for a row whose amount carries on through them.
 */
const readsTheSame = (a: Capacity[], b: Capacity[]) =>
  [...new Set([...a, ...b].map((c) => timeOf(c.active_from)))].every((time) => {
    const x = activeAt(a, time);
    const y = activeAt(b, time);
    return x?.month === y?.month && !!x?.is_synced === !!y?.is_synced;
  });

const startsOf = (capacities: Capacity[]) =>
  new Set(capacities.map((c) => periodKeyOf(c.active_from)));

/**
 * Whether two capacity lists start their periods on the same days. A start
 * `b` only gains because another row of the family has it (one of
 * `familyPeriods`) is no change; one the page added or removed is, even
 * where the amount carries on across it.
 */
const startsTheSame = (a: Capacity[], b: Capacity[], familyPeriods: string[]) => {
  const fromA = startsOf(a);
  const fromB = startsOf(b);
  return (
    [...fromA].every((key) => fromB.has(key)) &&
    [...fromB].every((key) => fromA.has(key) || familyPeriods.includes(key))
  );
};

/** Whether saving `edited` would change nothing `stored` already reads as. */
const isUnchanged = (stored: Entity, edited: Entity, familyPeriods: string[]) =>
  stored.name === edited.name &&
  stored.roll_over === edited.roll_over &&
  timeOf(stored.roll_over_start_date) === timeOf(edited.roll_over_start_date) &&
  startsTheSame(stored.capacities, edited.capacities, familyPeriods) &&
  readsTheSame(stored.capacities, edited.capacities);

/**
 * Writes a draft: makes the rows added on the page, saves the rows of the
 * family that changed, then deletes the rows removed on the page. New rows
 * are made only now, so a page cancelled before Save leaves nothing behind.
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

    const keepsRollOver = isRollOverKept(draft);
    const rollOverOf = (stored: BudgetFamily | undefined) =>
      !keepsRollOver || !stored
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

      const toSave: Entity[] = [];
      const save = (stored: Entity | undefined, node: DraftNode, original?: Entity) => {
        if (!stored) return;
        const entity = edited(stored, node, original);
        if (!original || !isUnchanged(original, entity, draft.initial.periods)) {
          toSave.push(entity);
        }
      };
      // A row made by an earlier, failed Save is in the store by now, with
      // the defaults it was made with: it saves as a new row, not as one
      // whose options to keep.
      save(storedBudget, draft.budget, storedBudget);
      for (const node of draft.sections) {
        const stored = sections.get(node.id) ?? madeOf(node);
        save(stored, node, wasStored(node) ? stored : undefined);
      }
      for (const node of draft.categories) {
        const stored = categories.get(node.id) ?? madeOf(node);
        save(stored, node, wasStored(node) ? stored : undefined);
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
