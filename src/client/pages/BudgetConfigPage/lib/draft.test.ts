import { afterEach, describe, expect, it } from "bun:test";
import { LocalDate, MAX_FLOAT } from "client/common";
import {
  Budget,
  BudgetDictionary,
  Capacity,
  Category,
  CategoryDictionary,
  Section,
  SectionDictionary,
  globalData,
} from "client";
import {
  ALL_PAST,
  activePeriodAt,
  addCategory,
  addPeriod,
  addSection,
  capacitiesOf,
  draftOf,
  firstUnnamed,
  removeNode,
  removePeriod,
  setAmount,
  setSynced,
  shiftMonth,
  valueOf,
} from "./draft";

afterEach(() => {
  globalData.budgets = new BudgetDictionary();
  globalData.sections = new SectionDictionary();
  globalData.categories = new CategoryDictionary();
});

const MAR = "2026-03-01";
const SEP = "2026-09-01";
const DEC_15 = new Date(2026, 11, 15);

const cap = (month: number, from?: string, init: Partial<Capacity> = {}) =>
  new Capacity({ month, active_from: from ? new LocalDate(from) : undefined, ...init });

/**
 * Budget H with section S (categories R and U) and section F (category G).
 * `getActiveAmount` of a synced row reads its children through `globalData`,
 * so the family lives there too.
 */
const buildFamily = (synced: boolean) => {
  const is_synced = synced;
  const budget = new Budget({
    budget_id: "H",
    name: "Home",
    capacities: [cap(2000, undefined, { is_synced }), cap(2200, MAR, { is_synced })],
  });
  const housing = new Section({
    section_id: "S",
    budget_id: "H",
    name: "Housing",
    capacities: [cap(1500, undefined, { is_synced, capacity_id: "cap-s" })],
  });
  const food = new Section({
    section_id: "F",
    budget_id: "H",
    name: "Food",
    capacities: [cap(500, undefined, { is_synced })],
  });
  const rent = new Category({
    category_id: "R",
    section_id: "S",
    name: "Rent",
    capacities: [
      cap(1300, undefined, { capacity_id: "cap-r" }),
      cap(1400, SEP, { capacity_id: "cap-r-sep" }),
    ],
  });
  const utilities = new Category({
    category_id: "U",
    section_id: "S",
    name: "Utilities",
    capacities: [cap(200)],
  });
  const groceries = new Category({
    category_id: "G",
    section_id: "F",
    name: "Groceries",
    capacities: [cap(450)],
  });
  globalData.budgets.set("H", budget);
  [housing, food].forEach((s) => globalData.sections.set(s.id, s));
  [rent, utilities, groceries].forEach((c) => globalData.categories.set(c.id, c));
  return { budget, sections: [housing, food], categories: [rent, utilities, groceries] };
};

const draftOfFamily = (synced: boolean) => {
  const { budget, sections, categories } = buildFamily(synced);
  return draftOf(budget, sections, categories, DEC_15);
};

const node = (draft: ReturnType<typeof draftOfFamily>, id: string) =>
  [draft.budget, ...draft.sections, ...draft.categories].find((n) => n.id === id)!;

describe("draftOf", () => {
  it("gives every row of the family the same periods: every start any of them has", () => {
    const draft = draftOfFamily(true);
    expect(draft.periods).toEqual([ALL_PAST, MAR, SEP]);
    // Each row's amount in a period is what it had then.
    expect(node(draft, "R").amounts).toEqual({ [ALL_PAST]: 1300, [MAR]: 1300, [SEP]: 1400 });
    expect(node(draft, "U").amounts).toEqual({ [ALL_PAST]: 200, [MAR]: 200, [SEP]: 200 });
  });

  it("adds totals up from the categories when the budget and every section are synced", () => {
    const draft = draftOfFamily(true);
    expect(draft.isSynced).toBe(true);
    expect(valueOf(draft, node(draft, "S"), SEP)).toBe(1600);
    expect(valueOf(draft, draft.budget, SEP)).toBe(2050);
    expect(valueOf(draft, draft.budget, ALL_PAST)).toBe(1950);
  });

  it("starts unsynced from a mixed family, writing out the totals it shows today", () => {
    const { budget, sections, categories } = buildFamily(true);
    // Food keeps its own total: the family is no longer synced throughout.
    sections[1].capacities = [cap(500)];
    const draft = draftOf(budget, sections, categories, DEC_15);
    expect(draft.isSynced).toBe(false);
    // Housing was synced: its sum is written out.
    expect(node(draft, "S").amounts[SEP]).toBe(1600);
    // Food keeps its own amount, not its categories' sum.
    expect(node(draft, "F").amounts[SEP]).toBe(500);
    // The budget was synced: it adds up what its sections show.
    expect(draft.budget.amounts[SEP]).toBe(2100);
  });

  it("reads an income family's amounts as magnitudes", () => {
    const budget = new Budget({ budget_id: "I", name: "Pay", capacities: [cap(-5000)] });
    const draft = draftOf(budget, [], [], DEC_15);
    expect(draft.isIncome).toBe(true);
    expect(draft.budget.amounts[ALL_PAST]).toBe(5000);
  });

  it("reads an unlimited family as unlimited", () => {
    const budget = new Budget({ budget_id: "X", name: "Misc", capacities: [cap(MAX_FLOAT)] });
    const draft = draftOf(budget, [], [], DEC_15);
    expect(draft.isInfinite).toBe(true);
    expect(draft.budget.amounts[ALL_PAST]).toBe(0);
  });
});

describe("periods", () => {
  it("finds the period in effect in a month by the month's end", () => {
    const periods = [ALL_PAST, MAR, SEP];
    expect(activePeriodAt(periods, "2026-02-01")).toBe(ALL_PAST);
    expect(activePeriodAt(periods, "2026-03-01")).toBe(MAR);
    expect(activePeriodAt(periods, "2026-08-01")).toBe(MAR);
    expect(activePeriodAt(periods, "2027-01-01")).toBe(SEP);
  });

  it("moves a month key across years", () => {
    expect(shiftMonth("2026-12-01", 1)).toBe("2027-01-01");
    expect(shiftMonth("2026-01-01", -1)).toBe("2025-12-01");
  });

  it("starts a new period with the amounts each row has then", () => {
    const draft = addPeriod(draftOfFamily(false), "2027-01-01");
    expect(draft.periods).toEqual([ALL_PAST, MAR, SEP, "2027-01-01"]);
    expect(node(draft, "R").amounts["2027-01-01"]).toBe(1400);
    expect(node(draft, "S").amounts["2027-01-01"]).toBe(1500);
  });

  it("removes a period, but never the first", () => {
    const draft = draftOfFamily(false);
    expect(removePeriod(draft, ALL_PAST)).toBe(draft);
    const removed = removePeriod(draft, SEP);
    expect(removed.periods).toEqual([ALL_PAST, MAR]);
    expect(SEP in node(removed, "R").amounts).toBe(false);
  });

  it("edits a row's amount in one period only", () => {
    const draft = setAmount(draftOfFamily(true), "R", SEP, 1450);
    expect(node(draft, "R").amounts).toEqual({ [ALL_PAST]: 1300, [MAR]: 1300, [SEP]: 1450 });
    expect(valueOf(draft, draft.budget, SEP)).toBe(2100);
  });
});

describe("sections and categories", () => {
  it("adds new rows with every period at zero", () => {
    const [withSection, sectionId] = addSection(draftOfFamily(true));
    const [draft, categoryId] = addCategory(withSection, sectionId);
    expect(node(draft, sectionId)).toMatchObject({ isNew: true, parentId: "H", name: "" });
    expect(node(draft, categoryId)).toMatchObject({ isNew: true, parentId: sectionId });
    expect(node(draft, categoryId).amounts).toEqual({ [ALL_PAST]: 0, [MAR]: 0, [SEP]: 0 });
    expect(firstUnnamed(draft)?.id).toBe(sectionId);
  });

  it("removes a stored section with its categories, and deletes only the section", () => {
    const draft = removeNode(draftOfFamily(true), "S");
    expect(draft.sections.map((n) => n.id)).toEqual(["F"]);
    expect(draft.categories.map((n) => n.id)).toEqual(["G"]);
    expect(draft.removedSectionIds).toEqual(["S"]);
    expect(draft.removedCategoryIds).toEqual([]);
  });

  it("forgets a row added on the page without deleting anything", () => {
    const [added, sectionId] = addSection(draftOfFamily(true));
    const draft = removeNode(added, sectionId);
    expect(draft.sections.map((n) => n.id)).toEqual(["S", "F"]);
    expect(draft.removedSectionIds).toEqual([]);
  });

  it("writes out each total when sync is turned off, so none changes", () => {
    const draft = setSynced(draftOfFamily(true), false);
    expect(draft.isSynced).toBe(false);
    expect(node(draft, "S").amounts[SEP]).toBe(1600);
    expect(draft.budget.amounts[SEP]).toBe(2050);
  });
});

describe("capacitiesOf", () => {
  it("keeps the id of each period's stored capacity and gives new periods new rows", () => {
    const { categories } = buildFamily(true);
    const draft = draftOfFamily(true);
    const stored = categories[0].capacities;
    const written = capacitiesOf(draft, node(draft, "R"), stored);
    expect(written.map((c) => c.month)).toEqual([1300, 1300, 1400]);
    expect(written[0].capacity_id).toBe("cap-r");
    expect(written[2].capacity_id).toBe("cap-r-sep");
    // The March period is new to Rent: a fresh row.
    expect(written[1].capacity_id).toBeTruthy();
    expect(["cap-r", "cap-r-sep"]).not.toContain(written[1].capacity_id);
    expect(written.map((c) => c.is_synced)).toEqual([false, false, false]);
  });

  it("stores a synced section's sum as its month and marks it synced", () => {
    const draft = draftOfFamily(true);
    const written = capacitiesOf(draft, node(draft, "S"));
    expect(written.map((c) => c.month)).toEqual([1500, 1500, 1600]);
    expect(written.every((c) => c.is_synced)).toBe(true);
  });

  it("signs an income family's amounts", () => {
    const draft = { ...draftOfFamily(false), isIncome: true };
    expect(capacitiesOf(draft, node(draft, "U")).map((c) => c.month)).toEqual([-200, -200, -200]);
  });

  it("collapses an unlimited family to one capacity over all time", () => {
    const draft = { ...draftOfFamily(false), isInfinite: true };
    const written = capacitiesOf(draft, node(draft, "S"), [cap(1, undefined, { capacity_id: "cap-s" })]);
    expect(written).toHaveLength(1);
    expect(written[0].month).toBe(MAX_FLOAT);
    expect(written[0].active_from).toBeUndefined();
    expect(written[0].capacity_id).toBe("cap-s");
  });
});
