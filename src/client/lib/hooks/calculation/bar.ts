import { MAX_FLOAT, ViewDate } from "client/common";
import type { BudgetFamily } from "client/lib/models/BudgetFamily";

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

interface Amounts {
  sorted_amount: number;
  unsorted_amount: number;
  rolled_over_amount: number;
}

/**
 * The bar's figures for `family` in `viewDate`, from its summary there.
 * Mirrored by the server's `calculation::bar`; the calculation conformance
 * check compares the two.
 */
export const getBarFigures = (
  family: Pick<BudgetFamily, "roll_over" | "roll_over_start_date" | "getActiveAmount">,
  viewDate: ViewDate,
  summary: Amounts,
): BarFigures => {
  const end = viewDate.getEndDate();
  // For synced capacities the stored `capacity[interval]` is just the
  // advisory cache, not the live sum, so go through getActiveAmount.
  const capacity = family.getActiveAmount(end, viewDate.getInterval());
  const isInfinite = capacity === MAX_FLOAT || capacity === -MAX_FLOAT;
  const isIncome = capacity < 0;
  const { sorted_amount, unsorted_amount, rolled_over_amount } = summary;
  const total = sorted_amount + unsorted_amount;
  const leftover = capacity - total;
  const isOver = !(0 <= (isIncome ? -leftover : leftover));
  const { roll_over, roll_over_start_date } = family;
  const showsRolled =
    !isInfinite &&
    roll_over &&
    rolled_over_amount !== undefined &&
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
