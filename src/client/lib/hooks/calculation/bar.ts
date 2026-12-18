import { MAX_FLOAT, ViewDate } from "client/common";
import type { BudgetFamily } from "client/lib/models/BudgetFamily";
import type { BudgetSummary } from "client/lib/models/Calculations";

/** What a budget bar shows for one budget, section or category. */
export interface BarFigures {
  /** The limit for the period: negative for income, ±MAX_FLOAT for none. */
  capacity: number;
  /** No limit: the bar shows only the total. */
  isInfinite: boolean;
  isIncome: boolean;
  /** Sorted plus unsorted. */
  total: number;
  /** The limit minus the total. */
  leftover: number;
  /** "over" rather than "left". */
  isOver: boolean;
  /**
   * The rolled-over amount on the "rolled" line, or undefined where the bar
   * has no such line. At or below zero the line reads "+", above it "-".
   */
  rolled: number | undefined;
}

/**
 * The bar's figures for `family` in `viewDate`, from its summary there.
 * Mirrored by the server's `calculation::bar`; the calculation conformance
 * check compares the two.
 */
export const getBarFigures = (
  family: Pick<BudgetFamily, "roll_over" | "roll_over_start_date" | "getPeriodAmount">,
  viewDate: ViewDate,
  summary: Pick<BudgetSummary, "sorted_amount" | "unsorted_amount" | "rolled_over_amount">,
): BarFigures => {
  const end = viewDate.getEndDate();
  // For synced capacities the stored `capacity[interval]` is just the
  // advisory cache, not the live sum, so go through getActiveAmount (which
  // getPeriodAmount calls for a month or a year).
  const capacity = family.getPeriodAmount(viewDate);
  const isInfinite = capacity === MAX_FLOAT || capacity === -MAX_FLOAT;
  const isIncome = capacity < 0;
  const { sorted_amount, unsorted_amount, rolled_over_amount } = summary;
  const total = sorted_amount + unsorted_amount;
  const leftover = capacity - total;
  const isOver = !(0 <= (isIncome ? -leftover : leftover));
  const { roll_over, roll_over_start_date } = family;
  // Nothing carries into all time: it begins with the first transaction.
  const showsRolled =
    !viewDate.isAllTime() &&
    !isInfinite &&
    roll_over &&
    !!roll_over_start_date &&
    roll_over_start_date < end;
  return {
    capacity,
    isInfinite,
    isIncome,
    total,
    leftover,
    isOver,
    rolled: showsRolled ? rolled_over_amount : undefined,
  };
};
