import { LocalDate, MAX_FLOAT, ViewDate, getDateString } from "client/common";
import { Budget, Capacity, Category, Section } from "client";

/**
 * The settings page edits a whole budget family at once — the budget, its
 * sections and their categories — as one draft, and writes it on Save.
 *
 * Capacity periods belong to the family: every member has an amount for
 * every period, and a period starts on the same day for all of them. A
 * period is keyed by its start as `YYYY-MM-DD`; the first period, which
 * reaches back over all past, has no start and the key `ALL_PAST`.
 *
 * Amounts are kept as monthly magnitudes. Whether they are spent or earned,
 * whether the family is limited at all, and whether totals add up, are
 * family-wide options. A stored family can mix them row by row, though, and
 * the page shows only one of each: so a row keeps its own until that option
 * is changed here or its amount is edited (see `capacitiesOf`).
 */
export const ALL_PAST = "";

export type DraftKind = "budget" | "section" | "category";

export interface DraftNode {
  /** The stored id, or a temporary `new-…` id until the row is saved. */
  id: string;
  kind: DraftKind;
  /** The budget's id for a section, the section's id for a category, `""` for the budget. */
  parentId: string;
  name: string;
  isNew: boolean;
  /** Monthly magnitude per period key. A missing key reads as 0. */
  amounts: Record<string, number>;
  /** A stored row's amounts as the page opened with them. */
  initialAmounts?: Record<string, number>;
}

/**
 * Whether a row was stored when the page opened. A row added here is not,
 * even once an earlier, failed Save has made it: it takes the family's
 * options, not the defaults it was made with.
 */
export const wasStored = (node: DraftNode) => node.initialAmounts !== undefined;

/** The family-wide options and periods as the page opened with them. */
export interface DraftInitial {
  periods: string[];
  isIncome: boolean;
  isInfinite: boolean;
  isSynced: boolean;
  rollOver: boolean;
  rollOverStartDate: Date;
}

export interface BudgetDraft {
  periods: string[];
  isIncome: boolean;
  isInfinite: boolean;
  /** Budget and section totals add up from the categories. */
  isSynced: boolean;
  rollOver: boolean;
  rollOverStartDate: Date;
  budget: DraftNode;
  sections: DraftNode[];
  categories: DraftNode[];
  /** Stored sections to delete on Save; their categories go with them. */
  removedSectionIds: string[];
  /** Stored categories to delete on Save whose section stays. */
  removedCategoryIds: string[];
  initial: DraftInitial;
}

export const periodKeyOf = (active_from?: Date): string =>
  active_from ? getDateString(active_from) : ALL_PAST;

export const periodDateOf = (key: string): Date | undefined =>
  key === ALL_PAST ? undefined : new LocalDate(key);

const sortPeriods = (keys: Iterable<string>) =>
  Array.from(new Set(keys)).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));

/** The first day of `date`'s month, as a period key. */
export const monthKeyOf = (date: Date): string =>
  getDateString(new ViewDate("month", date).getStartDate());

/** The last moment of the month a period key starts in. */
export const monthEndOf = (key: string): Date =>
  new ViewDate("month", new LocalDate(key)).getEndDate();

/** The key of `monthKey` moved by `delta` months. */
export const shiftMonth = (monthKey: string, delta: number): string => {
  const date = new LocalDate(monthKey);
  return monthKeyOf(new Date(date.getFullYear(), date.getMonth() + delta, 1));
};

/**
 * The period in effect during a month: the last one starting by the month's
 * end, the same rule the budget's bars use (`getActiveCapacity(endDate)`).
 */
export const activePeriodAt = (periods: string[], monthKey: string): string => {
  const end = monthEndOf(monthKey);
  let active = periods[0] ?? ALL_PAST;
  for (const key of periods) {
    if (key === ALL_PAST || new LocalDate(key) <= end) active = key;
  }
  return active;
};

export const childrenOf = (draft: BudgetDraft, node: DraftNode): DraftNode[] => {
  if (node.kind === "budget") return draft.sections;
  if (node.kind === "section") return draft.categories.filter((c) => c.parentId === node.id);
  return [];
};

/**
 * What a row's total is in a period. A category's is its own amount. With
 * totals synced, a section's is the sum of its categories and the budget's
 * the sum of its sections — except a row with nothing under it, which keeps
 * its own amount, as `Capacity.getActiveAmount` does for a synced leaf.
 */
export const valueOf = (draft: BudgetDraft, node: DraftNode, period: string): number => {
  const own = node.amounts[period] ?? 0;
  if (node.kind === "category" || !draft.isSynced) return own;
  const children = childrenOf(draft, node);
  if (!children.length) return own;
  return children.reduce((sum, child) => sum + valueOf(draft, child, period), 0);
};

type Entity = Budget | Section | Category;

const nodeOf = (entity: Entity, kind: DraftKind, parentId: string, periods: string[]): DraftNode => {
  const amounts: Record<string, number> = {};
  for (const key of periods) {
    const capacity = entity.getActiveCapacity(periodDateOf(key) ?? new Date(0));
    amounts[key] = capacity.isInfinite ? 0 : Math.abs(capacity.month);
  }
  return { id: entity.id, kind, parentId, name: entity.name, isNew: false, amounts };
};

/** Whether a row's total adds up from its rows in every period. */
const isSyncedEntity = (entity: Entity) =>
  entity.capacities.length > 0 && entity.capacities.every((c) => c.is_synced === true);

/** Whether a row's total adds up from its rows in the period starting at `key`. */
const isSyncedAt = (entity: Entity, key: string) =>
  entity.getActiveCapacity(periodDateOf(key) ?? new Date(0)).is_synced === true;

/**
 * The draft of a stored family. `date` decides which period the family's
 * type is read from: the one on screen.
 *
 * Totals start synced only when the budget and every section are, in every
 * period: then the page's sums are exactly what the bars show. Any other
 * mix starts unsynced with each synced period's total written out as the
 * sum it shows, so opening and saving the page changes no total.
 */
export const draftOf = (
  budget: Budget,
  sections: Section[],
  categories: Category[],
  date: Date,
): BudgetDraft => {
  const members: Entity[] = [budget, ...sections, ...categories];
  const periods = sortPeriods(
    members.flatMap((m) => m.capacities.map((c) => periodKeyOf(c.active_from))),
  );
  if (!periods.length) periods.push(ALL_PAST);

  const activeAmount = budget.getActiveAmount(date, "month");
  const isInfinite = Math.abs(activeAmount) === MAX_FLOAT;
  const firstSigned = [activeAmount, ...members.map((m) => m.getActiveCapacity(date).month)].find(
    (n) => n !== 0 && !Number.isNaN(n),
  );
  const isIncome = (firstSigned ?? 0) < 0;

  const isSynced = isSyncedEntity(budget) && sections.every(isSyncedEntity);

  const rollOver = budget.roll_over;
  const rollOverStartDate = budget.roll_over_start_date || new ViewDate("month").getStartDate();

  const draft: BudgetDraft = {
    periods,
    isIncome,
    isInfinite,
    isSynced: true,
    rollOver,
    rollOverStartDate,
    initial: { periods, isIncome, isInfinite, isSynced, rollOver, rollOverStartDate },
    budget: nodeOf(budget, "budget", "", periods),
    sections: sections.map((s) => nodeOf(s, "section", budget.id, periods)),
    categories: categories.map((c) => nodeOf(c, "category", c.section_id, periods)),
    removedSectionIds: [],
    removedCategoryIds: [],
  };

  if (isSynced) return withInitialAmounts(draft);

  // Freeze each synced period's derived total into the row's own amounts,
  // bottom up, reading the sums while the draft still derives them. An
  // unsynced period keeps the amount it stores.
  const frozenSections = draft.sections.map((node, i) => {
    const amounts = Object.fromEntries(
      periods.map((p) => [
        p,
        isSyncedAt(sections[i], p) ? valueOf(draft, node, p) : node.amounts[p],
      ]),
    );
    return { ...node, amounts };
  });
  // The budget sums what each section shows: a synced section's sum, now
  // frozen, or an unsynced one's own amount.
  const budgetAmounts = Object.fromEntries(
    periods.map((p) => [
      p,
      isSyncedAt(budget, p) && frozenSections.length
        ? frozenSections.reduce((sum, s) => sum + (s.amounts[p] ?? 0), 0)
        : draft.budget.amounts[p],
    ]),
  );
  return withInitialAmounts({
    ...draft,
    isSynced: false,
    sections: frozenSections,
    budget: { ...draft.budget, amounts: budgetAmounts },
  });
};

const withInitialAmounts = (draft: BudgetDraft): BudgetDraft => {
  const remember = (node: DraftNode): DraftNode => ({ ...node, initialAmounts: node.amounts });
  return {
    ...draft,
    budget: remember(draft.budget),
    sections: draft.sections.map(remember),
    categories: draft.categories.map(remember),
  };
};

// ---------- edits ----------

const mapNode = (
  draft: BudgetDraft,
  id: string,
  update: (node: DraftNode) => DraftNode,
): BudgetDraft => {
  if (draft.budget.id === id) return { ...draft, budget: update(draft.budget) };
  return {
    ...draft,
    sections: draft.sections.map((n) => (n.id === id ? update(n) : n)),
    categories: draft.categories.map((n) => (n.id === id ? update(n) : n)),
  };
};

export const renameNode = (draft: BudgetDraft, id: string, name: string): BudgetDraft =>
  mapNode(draft, id, (node) => ({ ...node, name }));

export const setAmount = (
  draft: BudgetDraft,
  id: string,
  period: string,
  amount: number,
): BudgetDraft =>
  mapNode(draft, id, (node) => ({ ...node, amounts: { ...node.amounts, [period]: amount } }));

let newIdCounter = 0;
const newId = (kind: DraftKind) => `new-${kind}-${++newIdCounter}`;

const emptyAmounts = (periods: string[]) => Object.fromEntries(periods.map((p) => [p, 0]));

export const addSection = (draft: BudgetDraft): [BudgetDraft, string] => {
  const node: DraftNode = {
    id: newId("section"),
    kind: "section",
    parentId: draft.budget.id,
    name: "",
    isNew: true,
    amounts: emptyAmounts(draft.periods),
  };
  return [{ ...draft, sections: [...draft.sections, node] }, node.id];
};

export const addCategory = (draft: BudgetDraft, sectionId: string): [BudgetDraft, string] => {
  const node: DraftNode = {
    id: newId("category"),
    kind: "category",
    parentId: sectionId,
    name: "",
    isNew: true,
    amounts: emptyAmounts(draft.periods),
  };
  return [{ ...draft, categories: [...draft.categories, node] }, node.id];
};

export const removeNode = (draft: BudgetDraft, id: string): BudgetDraft => {
  const section = draft.sections.find((n) => n.id === id);
  if (section) {
    return {
      ...draft,
      sections: draft.sections.filter((n) => n.id !== id),
      categories: draft.categories.filter((n) => n.parentId !== id),
      removedSectionIds: section.isNew
        ? draft.removedSectionIds
        : [...draft.removedSectionIds, id],
    };
  }
  const category = draft.categories.find((n) => n.id === id);
  if (!category) return draft;
  return {
    ...draft,
    categories: draft.categories.filter((n) => n.id !== id),
    removedCategoryIds: category.isNew
      ? draft.removedCategoryIds
      : [...draft.removedCategoryIds, id],
  };
};

const mapAll = (draft: BudgetDraft, update: (node: DraftNode) => DraftNode): BudgetDraft => ({
  ...draft,
  budget: update(draft.budget),
  sections: draft.sections.map(update),
  categories: draft.categories.map(update),
});

/** Starts a new period in `monthKey`, every row carrying over the amount it has then. */
export const addPeriod = (draft: BudgetDraft, monthKey: string): BudgetDraft => {
  if (draft.periods.includes(monthKey)) return draft;
  const from = activePeriodAt(draft.periods, monthKey);
  const periods = sortPeriods([...draft.periods, monthKey]);
  return mapAll({ ...draft, periods }, (node) => ({
    ...node,
    amounts: { ...node.amounts, [monthKey]: node.amounts[from] ?? 0 },
  }));
};

/** Ends a period: the one before it reaches on over its months. The first period stays. */
export const removePeriod = (draft: BudgetDraft, key: string): BudgetDraft => {
  if (key === draft.periods[0] || !draft.periods.includes(key)) return draft;
  const periods = draft.periods.filter((p) => p !== key);
  return mapAll({ ...draft, periods }, (node) => {
    const amounts = { ...node.amounts };
    delete amounts[key];
    return { ...node, amounts };
  });
};

/**
 * Turns synced totals on or off. Turning them off writes out each total as
 * the sum it shows, so nothing on screen jumps when the fields unlock.
 */
export const setSynced = (draft: BudgetDraft, isSynced: boolean): BudgetDraft => {
  if (isSynced === draft.isSynced) return draft;
  if (isSynced) return { ...draft, isSynced };
  const freeze = (node: DraftNode): DraftNode => ({
    ...node,
    amounts: Object.fromEntries(draft.periods.map((p) => [p, valueOf(draft, node, p)])),
  });
  return {
    ...draft,
    isSynced,
    budget: freeze(draft.budget),
    sections: draft.sections.map(freeze),
  };
};

// ---------- validation and output ----------

/** The kind of the first row without a name, if any. */
export const firstUnnamed = (draft: BudgetDraft): DraftNode | undefined =>
  [draft.budget, ...draft.sections, ...draft.categories].find((n) => !n.name.trim());

/**
 * Whether roll over is as the page opened with it. Then each stored row
 * keeps its own roll-over setting when saved; changed, the family takes the
 * page's.
 */
export const isRollOverKept = ({ rollOver, rollOverStartDate, initial }: BudgetDraft) =>
  rollOver === initial.rollOver &&
  rollOverStartDate.getTime() === initial.rollOverStartDate.getTime();

/** The stored capacity in effect from a period's start, as `getActiveCapacity` reads it. */
const storedAt = (stored: Capacity[], key: string): Capacity | undefined => {
  let active: Capacity | undefined;
  for (const capacity of stored) {
    const from = periodKeyOf(capacity.active_from);
    if (from > key) continue;
    if (!active || from >= periodKeyOf(active.active_from)) active = capacity;
  }
  return active;
};

/**
 * A row's capacities as they will be stored. Each period keeps the id of the
 * stored capacity starting on the same day, so a save churns no ids. A synced
 * row stores the sum it shows now as its advisory `month`.
 *
 * The family-wide options reach a stored row only when they were changed on
 * the page. Until then the row keeps its own: an income row in an expense
 * family stays income, and a synced section among unsynced rows stays
 * synced. So does an unlimited row among limited ones, until its amount is
 * edited; an edited amount is taken as the row's new, limited, unsynced one.
 */
export const capacitiesOf = (
  draft: BudgetDraft,
  node: DraftNode,
  stored: Capacity[] = [],
): Capacity[] => {
  const { initial } = draft;
  const familySign = draft.isIncome ? -1 : 1;
  const familySynced = node.kind !== "category" && draft.isSynced;
  const isTypeKept = draft.isIncome === initial.isIncome;
  const isLimitKept = draft.isInfinite === initial.isInfinite;
  const isSyncKept = draft.isSynced === initial.isSynced;

  const storedIdAt = (key: string) =>
    stored.find((c) => periodKeyOf(c.active_from) === key)?.capacity_id;
  const signOf = (base?: Capacity) =>
    isTypeKept && base && base.month !== 0 ? Math.sign(base.month) : familySign;

  if (draft.isInfinite) {
    // The amounts were not on the page, so an unlimited family that stayed
    // so keeps every row's capacities, turned over if the type changed.
    if (isLimitKept && stored.length) {
      return stored.map(
        (c) =>
          new Capacity({ ...c, month: isTypeKept ? c.month : familySign * Math.abs(c.month) }),
      );
    }
    // An unlimited family has one capacity reaching over all time.
    const base = stored[stored.length - 1];
    return [
      new Capacity({
        capacity_id: storedIdAt(ALL_PAST),
        month: signOf(base) * MAX_FLOAT,
        is_synced: familySynced,
      }),
    ];
  }

  return draft.periods.map((key) => {
    const base = storedAt(stored, key);
    const amount = node.amounts[key] ?? 0;
    const initialKey = key === ALL_PAST ? ALL_PAST : activePeriodAt(initial.periods, key);
    const initialAmount = node.initialAmounts?.[initialKey];
    const isAsStored = !!base && initialAmount !== undefined && amount === initialAmount;

    const sign = signOf(base);
    const isUnlimited = isLimitKept && isAsStored && !!base?.isInfinite;
    const is_synced = isSyncKept && isAsStored ? !!base?.is_synced : familySynced;
    // An unsynced total is the row's own amount, whatever the page sums.
    const total = is_synced ? valueOf(draft, node, key) : amount;
    return new Capacity({
      capacity_id: storedIdAt(key),
      month: sign * (isUnlimited ? MAX_FLOAT : total),
      active_from: periodDateOf(key),
      is_synced,
    });
  });
};
