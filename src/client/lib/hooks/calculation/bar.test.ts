// The budget bar's left / over / rolled step. The server mirrors it in
// `src/server/src/calculation/bar.rs`, and scripts/calculation-conformance
// compares the two on random budgets; these pin the cases by hand.

import { describe, test, expect } from "bun:test";
import { LocalDate, MAX_FLOAT, ViewDate } from "client/common";
import "../../models/Data";
import { Budget } from "../../models/Budget";
import { Capacity } from "../../models/Capacity";
import { getBarFigures } from "./bar";

const march = new ViewDate("month", new LocalDate("2026-03-15"));

const budget = (month: number, roll_over = false, start?: string) =>
  new Budget({
    capacities: [new Capacity({ month })],
    roll_over,
    roll_over_start_date: start as unknown as Date,
  });

const spent = (sorted_amount: number, rolled_over_amount = 0) => ({
  sorted_amount,
  unsorted_amount: 0,
  rolled_over_amount,
});

describe("getBarFigures", () => {
  test("spending and income are over once past their plan", () => {
    const home = getBarFigures(budget(100), march, spent(120));
    expect([home.total, home.leftover, home.isOver, home.isIncome]).toEqual([120, -20, true, false]);
    expect(getBarFigures(budget(100), march, spent(100)).isOver).toBe(false);
    // Income: -500 planned; -300 gained leaves 200 to go, -600 is past it.
    expect(getBarFigures(budget(-500), march, spent(-300)).isOver).toBe(false);
    expect(getBarFigures(budget(-500), march, spent(-600)).isOver).toBe(true);
    expect(getBarFigures(budget(100), march, spent(NaN)).isOver).toBe(true);
  });

  test("the rolled line needs a limit, a rollover and its start before the period ends", () => {
    expect(getBarFigures(budget(100, true, "2026-01-01"), march, spent(0, -200)).rolled).toBe(-200);
    expect(getBarFigures(budget(100, true, "2026-04-01"), march, spent(0, -200)).rolled).toBeUndefined();
    expect(getBarFigures(budget(100, false, "2026-01-01"), march, spent(0, -200)).rolled).toBeUndefined();
    const limitless = getBarFigures(budget(MAX_FLOAT, true, "2026-01-01"), march, spent(0, -200));
    expect(limitless.isInfinite).toBe(true);
    expect(limitless.rolled).toBeUndefined();
  });

  test("all time sets its spending against every month's limit, with no rolled line", () => {
    const now = new Date();
    // From two months before this one: three months.
    const allTime = new ViewDate("all", undefined, new Date(now.getFullYear(), now.getMonth() - 2));
    const figures = getBarFigures(budget(100, true, "2020-01-01"), allTime, spent(250, -200));
    expect([figures.capacity, figures.leftover, figures.isOver]).toEqual([300, 50, false]);
    expect(figures.rolled).toBeUndefined();
  });
});
