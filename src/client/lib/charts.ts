import { Account, AmountInTime, BalanceData, Data, ProjectionChartConfiguration } from "client";
import { AccountType } from "client/common/lib/plaid-enums";
import type { BudgetFamily } from "client/lib/models/BudgetFamily";
import {
  ChartType,
  estimateIncomeTax,
  grossUpIncome,
  JSONAverageInflation,
  MAX_FLOAT,
  Optional,
  pluralize,
  TAX_YEAR,
  US_STATE_NAMES,
  ViewDate,
} from "client/common";

export const getChartTypeName = (type: ChartType) => {
  if (type === ChartType.BALANCE) return "Balance Chart";
  if (type === ChartType.PROJECTION) return "Projection Chart";
  if (type === ChartType.FLOW) return "Flow Chart";
  return "Unknown";
};

export const chartTypeNames = Object.values(ChartType).map(getChartTypeName);

/**
 * The selected accounts a chart counts: those in `accountIds` that still
 * exist and aren't hidden. A stored id can outlive its account's visibility
 * (the account was hidden or deleted after the chart was configured), so
 * anything worked out from a chart's selection goes through this to count
 * the same accounts the chart draws.
 */
export const getChartAccounts = (accounts: Data["accounts"], accountIds: string[]): Account[] =>
  accounts.filter((a) => !a.hide && accountIds.includes(a.id));

/**
 * The selection row of a balance or projection chart's settings, e.g.
 * `"12 selected (11 accounts & 1 budget)"`. Hidden accounts and ids that no
 * longer resolve (a deleted account or budget) aren't counted.
 */
export const getSelectionLabel = (
  { accounts, budgets }: Pick<Data, "accounts" | "budgets">,
  accountIds: string[],
  budgetIds: string[],
) => {
  const accountCount = getChartAccounts(accounts, accountIds).length;
  const budgetCount = budgets.filter((b) => budgetIds.includes(b.id)).length;
  return `${accountCount + budgetCount} selected (${pluralize(accountCount, "account")} & ${pluralize(budgetCount, "budget")})`;
};

/**
 * Initial saving and monthly contribution fitted to the summed balances of
 * `accountIds`, so the projection's Plan line passes through their balance
 * this month. Pass the accounts the chart draws (`getChartAccounts`), not the
 * stored selection: an account counted here but left off the chart puts Plan
 * above or below the chart's own balance, and Plan then parts from Trajectory.
 */
export const inferSavingConfig = (
  balanceData: BalanceData,
  accountIds: string[],
  viewDate: ViewDate,
  accountTypes: Record<string, AccountType> = {},
): Omit<ProjectionChartConfiguration, "living_cost" | "year_over_year_inflation"> => {
  let maxLength = 0;
  let startValue = 0;
  let endValue = 0;

  accountIds.forEach((accountId) => {
    const balanceArray = balanceData.get(accountId).toArray(viewDate);
    if (maxLength < balanceArray.length) {
      startValue = 0;
      maxLength = balanceArray.length;
    }
    // Credit/loan balances are debt owed, so they subtract from savings.
    const type = accountTypes[accountId];
    const sign = type === AccountType.Credit || type === AccountType.Loan ? -1 : 1;
    startValue += sign * (balanceArray[maxLength - 1] || 0);
    endValue += sign * (balanceArray[0] || 0);
  });

  const n = maxLength - 1;

  const startValueAsOf = viewDate.clone().previous(Math.max(0, n)).getEndDate();

  const config: Optional<ProjectionChartConfiguration, "living_cost" | "year_over_year_inflation"> =
    new ProjectionChartConfiguration({
      account_ids: accountIds,
      auto_saving_config: true,
      initial_saving: new AmountInTime({ amount: startValue, amountAsOf: startValueAsOf }),
    });

  // Leave out so we don't accidentally carry the default value to the downstreams
  delete config.living_cost;
  delete config.year_over_year_inflation;

  if (n > 0) {
    const { anual_percentage_yield } = config;
    const mpy = Math.pow(anual_percentage_yield, 1 / 12);
    const mpyn = Math.pow(mpy, n);

    // enjoy the math
    config.contribution = ((endValue - startValue * mpyn) * (mpy - 1)) / (mpyn - 1);
  }

  return config;
};

/**
 * The latest `active_from` behind an entity's amount at `date`: its own active
 * capacity's start and, when that capacity is synced (its amount is the sum of
 * its children), every descendant's too — a synced budget's amount last
 * changed whenever any child's did. `undefined` when every capacity involved
 * is a default one with no start date.
 */
export const getLatestActiveFrom = (entity: BudgetFamily, date: Date): Date | undefined => {
  const capacity = entity.getActiveCapacity(date);
  let latest = capacity.active_from;
  if (capacity.is_synced) {
    for (const child of entity.getChildren()) {
      const childLatest = getLatestActiveFrom(child, date);
      if (childLatest && (!latest || childLatest > latest)) latest = childLatest;
    }
  }
  return latest;
};

/**
 * What a budget adds to living cost each month at `date`: its active amount
 * when that is spending. Income budgets (negative or zero amounts) and
 * unlimited ones add nothing and return `undefined` — the one rule both the
 * inference and the budget picker use.
 */
export const getLivingCostAmount = (budget: BudgetFamily, date: Date): number | undefined => {
  const monthly = budget.getActiveAmount(date, "month");
  if (!Number.isFinite(monthly) || monthly <= 0 || Math.abs(monthly) === MAX_FLOAT) return undefined;
  return monthly;
};

/**
 * Living cost from the selected budgets: the sum of their monthly amounts at
 * `today`, as of the latest start date among the budget periods (capacities)
 * those amounts come from — the amounts are in that date's dollars. With no
 * dated period at all, the start of the current month stands in.
 *
 * Only budgets `getLivingCostAmount` counts contribute. `undefined` when none
 * does, so the caller can fall back to the manual value.
 */
export const inferLivingCost = (
  budgets: BudgetFamily[],
  today: Date = new Date(),
): AmountInTime | undefined => {
  let amount = 0;
  let contributing = 0;
  let latest: Date | undefined;

  for (const budget of budgets) {
    const monthly = getLivingCostAmount(budget, today);
    if (monthly === undefined) continue;
    amount += monthly;
    contributing++;
    const activeFrom = getLatestActiveFrom(budget, today);
    if (activeFrom && (!latest || activeFrom > latest)) latest = activeFrom;
  }

  if (!contributing) return undefined;
  const amountAsOf = latest ?? new ViewDate("month", today).getStartDate();
  return new AmountInTime({ amount, amountAsOf });
};

const MS_PER_YEAR = 365.25 * 24 * 60 * 60 * 1000;

/** The dollars the tax tables are in: the middle of their tax year. */
const TAX_TABLE_DATE = new Date(TAX_YEAR, 6, 1);

/**
 * The rate the projection grosses a living cost up by: the effective tax rate
 * on the income that leaves the annual living cost after tax, so
 * `amount / (1 - rate)` recovers that income. The amount is first carried from
 * its as-of date into the tax tables' dollars at `yearOverYearInflation`
 * (forward or back), since the brackets are inflation-indexed: an old amount
 * would otherwise land in too low a bracket, and once the tables' year is past,
 * a constant real living cost would climb into higher ones.
 */
export const inferTaxRate = (
  livingCost: Pick<AmountInTime, "amount" | "amountAsOf">,
  state: string | undefined,
  yearOverYearInflation: number,
): number => {
  const years = (TAX_TABLE_DATE.getTime() - livingCost.amountAsOf.getTime()) / MS_PER_YEAR;
  const growth = Math.pow(yearOverYearInflation > 0 ? yearOverYearInflation : 1, years);
  const gross = grossUpIncome(livingCost.amount * 12 * growth, state);
  return estimateIncomeTax(gross, state).effectiveRate;
};

export interface InferredGoalConfig
  extends Pick<ProjectionChartConfiguration, "living_cost" | "year_over_year_inflation"> {
  /** USPS code of the state the tax estimate used; `undefined` means federal only. */
  state?: string;
  /** The selected budgets that add to the inferred living cost; absent in manual mode. */
  livingCostBudgetIds?: string[];
}

export interface InferGoalConfigInput {
  configuration: Pick<
    ProjectionChartConfiguration,
    "budget_ids" | "living_cost" | "year_over_year_inflation"
  >;
  /** Looks up a budget by id — `data.budgets` in the app. */
  getBudget: (budget_id: string) => BudgetFamily | undefined;
  inflation: JSONAverageInflation | null | undefined;
  state: string | undefined;
  today?: Date;
}

/**
 * Goal configuration for a projection chart in auto mode. Each field falls
 * back to the stored manual value on its own when its source has nothing yet
 * (no budgets selected, CPI not backfilled), so turning auto on never blanks
 * the chart. The tax rate is always estimated — federal tax needs no input,
 * and an unknown state only drops the state share.
 */
export const inferGoalConfig = ({
  configuration,
  getBudget,
  inflation,
  state,
  today = new Date(),
}: InferGoalConfigInput): InferredGoalConfig => {
  const selected = (configuration.budget_ids ?? [])
    .map((id) => getBudget(id))
    .filter((b): b is BudgetFamily => !!b);

  const inferredLivingCost = inferLivingCost(selected, today);
  const livingCostBudgetIds = selected
    .filter((b) => getLivingCostAmount(b, today) !== undefined)
    .map((b) => b.id);
  const year_over_year_inflation =
    inflation?.year_over_year_inflation ?? configuration.year_over_year_inflation;

  const base = inferredLivingCost ?? configuration.living_cost;
  const taxRate = inferTaxRate(base, state, year_over_year_inflation);
  const living_cost = new AmountInTime({
    amount: base.amount,
    amountAsOf: base.amountAsOf,
    taxRate,
  });

  return { living_cost, year_over_year_inflation, state, livingCostBudgetIds };
};

/**
 * How each auto goal value was inferred, for the goal configuration's info
 * icon: the sources it used (budgets, residence state, CPI range) or why it
 * fell back to the manual value.
 */
export const describeGoalInference = (
  goal: Pick<InferredGoalConfig, "state" | "livingCostBudgetIds">,
  inflation: JSONAverageInflation | null | undefined,
): string => {
  const budgets = goal.livingCostBudgetIds?.length ?? 0;
  const livingCost = budgets
    ? `Living cost: the monthly amounts of ${pluralize(budgets, "selected spending budget")}, as of the latest date one of their budget periods started.`
    : "Living cost: your manual amount, because no selected budget is a spending budget. Select budgets under Selected Accounts & Budgets.";

  const stateName = goal.state && US_STATE_NAMES[goal.state];
  const taxRate = stateName
    ? `Tax rate: federal and ${stateName} income tax for a single filer with the standard deduction, on the income that leaves the living cost after tax. ${stateName} is the state your transactions from the past year show most often.`
    : "Tax rate: federal income tax only, for a single filer with the standard deduction, on the income that leaves the living cost after tax. None of your transactions from the past year shows a U.S. state.";

  const inflationRate = inflation
    ? `Inflation: the average yearly change in the Consumer Price Index (CPI-U, Bureau of Labor Statistics) from ${inflation.from} to ${inflation.to}.`
    : inflation === null
      ? "Inflation: your manual rate, because the Consumer Price Index history hasn't been collected yet."
      : "Inflation: your manual rate, because the Consumer Price Index average isn't available right now.";

  return [livingCost, taxRate, inflationRate].join("\n\n");
};
