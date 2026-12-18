import {
  assign,
  excludeEnumeration,
  getDateTimeString,
  JSONBudgetFamily,
  LocalDate,
  MAX_FLOAT,
  ViewDate,
} from "client/common";
import { Capacity, sortCapacities, type Interval } from "./Capacity";
import { globalData } from "./Data";

export type BudgetFamilyType = "budget" | "section" | "category";
export type BudgetFamilyDictionaryKey = "budgets" | "sections" | "categories";

const getParentType = (type: BudgetFamilyType) => {
  switch (type) {
    case "budget":
      return undefined;
    case "section":
      return "budget";
    case "category":
      return "section";
  }
};

export class BudgetFamily {
  get id(): string {
    throw new Error("Not implemented: id");
  }

  get type(): BudgetFamilyType {
    throw new Error("Not implemented: type");
  }

  get dictionaryKey(): BudgetFamilyDictionaryKey {
    switch (this.type) {
      case "budget":
        return "budgets";
      case "section":
        return "sections";
      case "category":
        return "categories";
      default:
        throw new Error(`Unknown budget type: ${this.type}`);
    }
  }

  name: string = "";
  capacities: Capacity[] = [];
  roll_over: boolean = false;
  roll_over_start_date?: Date;

  constructor(init?: Partial<BudgetFamily | JSONBudgetFamily>) {
    assign(this, init);
    this.fromJSON();
    if (!this.capacities.length) this.capacities = [new Capacity()];
    excludeEnumeration(this, [
      "fromJSON",
      "toJSON",
      "clone",
      "sortCapacities",
      "getActiveCapacity",
      "getActiveAmount",
      "getYearlyAmount",
      "getAmountOverMonths",
      "getPeriodAmount",
      "getChildren",
      "getParent",
    ]);
  }

  protected fromJSON = () => {
    if (typeof this.roll_over_start_date === "string") {
      this.roll_over_start_date = new LocalDate(this.roll_over_start_date);
    }
    // The server models declare capacities nullable (isNullableArray),
    // and rows with capacities = NULL reach the client: assign()
    // overwrites the `[]` field default with null, so a bare .map throws
    // here and aborts the whole hydration pass. Null degrades to the
    // same empty default an empty payload already gets (a default
    // Capacity, filled in below).
    this.capacities = (this.capacities ?? []).map((c) => new Capacity(c));
    if (!this.capacities.length) this.capacities = [new Capacity()];
  };

  toJSON(): JSONBudgetFamily {
    const rollDate = this.roll_over_start_date;
    const roll_over_start_date = rollDate && getDateTimeString(rollDate);
    const capacities = this.capacities.map((c) => c.toJSON());
    return { ...this, roll_over_start_date, capacities };
  }

  clone = (override?: Partial<BudgetFamily | JSONBudgetFamily>): this => {
    const overrode = override ? assign(this.clone(), override) : this;
    const Constructor = this.constructor as new (init?: Partial<BudgetFamily | JSONBudgetFamily>) => this;
    return new Constructor(overrode);
  };

  sortCapacities = (order: "asc" | "desc" = "asc") => {
    return [...this.capacities].sort((a, b) => sortCapacities(a, b, order));
  };

  getActiveCapacity = (date: Date) => {
    if (!this.capacities.length) return new Capacity();
    const sorted = this.sortCapacities("desc");
    const validCapacity = sorted.find((capacity) => {
      const { active_from } = capacity;
      return new LocalDate(active_from || 0) <= date;
    });

    return validCapacity || sorted[sorted.length - 1] || new Capacity();
  };

  /**
   * Children-aware shortcut for the common pattern
   *   `entity.getActiveCapacity(date).getActiveAmount(date, interval, entity.getChildren())`.
   *
   * Use this everywhere a UI or calc reads "the capacity's amount" — it
   * resolves synced capacities by summing children at the **caller's
   * view date** (not the parent capacity's active_from), and falls
   * through to the stored `month` for non-synced rows.
   */
  getActiveAmount = (date: Date, interval: Interval): number => {
    if (interval === "year") return this.getYearlyAmount(date);
    const capacity = this.getActiveCapacity(date);
    return capacity.getActiveAmount(date, interval, this.getChildren());
  };

  /**
   * Yearly amount = the sum of each of the 12 months' active capacities,
   * NOT the single year-end rate annualized (`month × 12`). A budget whose
   * monthly capacity changed mid-year (e.g. $4000/mo through Jan, $3000/mo
   * from Feb) must report Jan@4000 + Feb–Dec@3000, not Dec-rate × 12.
   *
   * This mirrors `Calculations.aggregateYear` on the spending side: the
   * `LabeledBar` computes `left = capacity − spent`, and `spent` is the
   * true per-month sum across the year, so the capacity side must aggregate
   * the same way or the two halves of the bar disagree about the year's
   * budget. Walking the months also resolves synced rows correctly (each
   * month sums children at that month's active capacities).
   *
   * Infinity poisons the year to ±MAX_FLOAT — summing 12 × MAX_FLOAT would
   * overflow the sentinel — matching `Capacity.year`'s own guard.
   */
  getYearlyAmount = (date: Date): number => {
    const year = date.getFullYear();
    return this.getAmountOverMonths(new Date(year, 0, 1), new Date(year, 11, 1));
  };

  /**
   * The sum of each month's active capacity, from `start`'s month through
   * `end`'s, the way `getYearlyAmount` sums a year's twelve. Infinity poisons
   * the sum to ±MAX_FLOAT.
   */
  getAmountOverMonths = (start: Date, end: Date): number => {
    const children = this.getChildren();
    const month = new ViewDate("month", start);
    const last = new ViewDate("month", end).getEndDate();
    let total = 0;
    for (; month.getEndDate() <= last; month.next()) {
      const monthEnd = month.getEndDate();
      const amount = this.getActiveCapacity(monthEnd).getActiveAmount(monthEnd, "month", children);
      if (Number.isNaN(amount)) continue;
      if (Math.abs(amount) === MAX_FLOAT) return amount > 0 ? MAX_FLOAT : -MAX_FLOAT;
      total += amount;
    }
    return total;
  };

  /**
   * The capacity for the whole of `viewDate`'s period: a month's, a year's,
   * or for all time every month's from its start through the current one,
   * summed. What a budget bar sets the period's spending against.
   */
  getPeriodAmount = (viewDate: ViewDate): number => {
    const interval = viewDate.getInterval();
    const end = viewDate.getEndDate();
    if (interval === "all") return this.getAmountOverMonths(viewDate.getStartDate(), end);
    return this.getActiveAmount(end, interval);
  };

  getChildren = () => {
    const { id, type } = this;
    const { sections, categories } = globalData;
    if (type === "budget") return sections.filter((s) => s.budget_id === id);
    else if (type === "section") return categories.filter((c) => c.section_id === id);
    else return [];
  };

  getParent = () => {
    const { type } = this;
    const parentType = getParentType(type);
    const parentIdKey = `${parentType}_id`;
    // Assuming each budget member has correct parent id property
    const parentId = (this as unknown as Record<string, string>)[parentIdKey];
    if (!parentId || typeof parentId !== "string") return;
    const { budgets, sections } = globalData;
    const parentBudget = budgets.get(parentId);
    if (parentBudget) return parentBudget;
    return sections.get(parentId);
  };
}
