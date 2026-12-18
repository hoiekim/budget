import { ChangeEventHandler } from "react";
import { ChartType, MAX_FLOAT, numberToCommaString, UNSORTED_BUDGET_ID } from "client/common";
import {
  useAppContext,
  useMutate,
  PATH,
  BalanceChartConfiguration,
  Chart,
  ProjectionChartConfiguration,
  FlowChartConfiguration,
  getLivingCostAmount,
} from "client";
import { ToggleInput, Properties, PropertyLabel, Property, Row } from "client/components";

export const ChartAccountsPage = () => {
  const { data, router, viewDate } = useAppContext();
  const chartMutate = useMutate(Chart);
  const { charts } = data;

  const params = router.getActiveParams(PATH.CHART_ACCOUNTS);
  const chart_id = params.get("chart_id") || "";

  const chart = charts.get(chart_id);

  if (!chart) return <></>;

  const { type, configuration } = chart;
  const { account_ids } = configuration;
  const showBudgetSelector =
    type === ChartType.BALANCE || type === ChartType.FLOW || type === ChartType.PROJECTION;
  const budget_ids = showBudgetSelector
    ? ((
        configuration as
          | BalanceChartConfiguration
          | FlowChartConfiguration
          | ProjectionChartConfiguration
      ).budget_ids ?? [])
    : [];
  const { accounts, budgets } = data;

  const updateAccountIds = async (newAccountIds: string[]) => {
    const updated = { ...configuration, account_ids: newAccountIds };
    let updatedConfiguration:
      | BalanceChartConfiguration
      | ProjectionChartConfiguration
      | FlowChartConfiguration;
    if (type === ChartType.BALANCE) {
      updatedConfiguration = new BalanceChartConfiguration(updated);
    } else if (type === ChartType.PROJECTION) {
      updatedConfiguration = new ProjectionChartConfiguration(updated);
    } else {
      updatedConfiguration = new FlowChartConfiguration(updated);
    }
    await chartMutate.update(new Chart({ ...chart, configuration: updatedConfiguration }));
  };

  const accountRows = accounts
    .filter((a) => !a.hide)
    .map((a) => {
      const onChangeToggle: ChangeEventHandler<HTMLInputElement> = async () => {
        const newAccountIds = account_ids.includes(a.account_id)
          ? account_ids.filter((id) => id !== a.account_id)
          : [...account_ids, a.account_id];
        await updateAccountIds(newAccountIds);
      };

      return (
        <Row key={a.id} className="keyValue">
          <div>
            <span>{a.custom_name || a.name}</span>
            <span className="small">&nbsp;&nbsp;{a.type}</span>
          </div>
          <ToggleInput
            defaultChecked={account_ids.includes(a.account_id)}
            onChange={onChangeToggle}
          />
        </Row>
      );
    });

  // Stored ids that resolve to no visible account — the account was hidden
  // or deleted after the chart was configured. Without a row for them the
  // id can never be deselected (removal is keyed off a rendered account),
  // and for a projection chart the dead selection bricks the dashboard.
  // They render as selected rows so the user can toggle them off; the
  // existing rows for visible accounts are untouched.
  const staleAccountIds = account_ids.filter(
    (id) => accounts.find((a) => !a.hide && a.account_id === id) === undefined,
  );

  const staleAccountRows = staleAccountIds.map((id) => {
    const account = accounts.find((a) => a.account_id === id);
    const onChangeToggle: ChangeEventHandler<HTMLInputElement> = async () => {
      await updateAccountIds(account_ids.filter((staleId) => staleId !== id));
    };

    return (
      <Row key={id} className="keyValue">
        <div>
          <span>{account ? account.custom_name || account.name : "Missing account"}</span>
          <span className="small">&nbsp;&nbsp;{account ? "hidden" : "account not found"}</span>
        </div>
        <ToggleInput defaultChecked onChange={onChangeToggle} />
      </Row>
    );
  });

  const makeBudgetToggleHandler =
    (budget_id: string): ChangeEventHandler<HTMLInputElement> =>
    async () => {
      const newBudgetIds = budget_ids.includes(budget_id)
        ? budget_ids.filter((id) => id !== budget_id)
        : [...budget_ids, budget_id];
      const updatedFields = { ...configuration, budget_ids: newBudgetIds };
      const updatedConfiguration =
        type === ChartType.BALANCE
          ? new BalanceChartConfiguration(updatedFields)
          : type === ChartType.PROJECTION
            ? new ProjectionChartConfiguration(updatedFields as Partial<ProjectionChartConfiguration>)
            : new FlowChartConfiguration(updatedFields);
      await chartMutate.update(new Chart({ ...chart, configuration: updatedConfiguration }));
    };

  // Synthetic "Others" toggle (Flow chart only) for transactions whose
  // effective budget_id is the UNSORTED_BUDGET_ID sentinel — i.e. no
  // category, no budget label on the transaction and no fallback label
  // on the account.
  // Italic name signals this row is a system-reserved sentinel, not a
  // user-created budget. Without it, a user who whitelists any real
  // budget would silently lose unsorted transactions with no escape
  // hatch other than deselecting every budget (= include all).
  const othersRow =
    type === ChartType.FLOW ? (
      <Row key={UNSORTED_BUDGET_ID} className="keyValue">
        <div>
          <em>Others</em>
          <span className="small">&nbsp;&nbsp;transactions without a budget label</span>
        </div>
        <ToggleInput
          defaultChecked={budget_ids.includes(UNSORTED_BUDGET_ID)}
          onChange={makeBudgetToggleHandler(UNSORTED_BUDGET_ID)}
        />
      </Row>
    ) : null;

  // A projection sums budgets into living cost, so it offers only the ones that
  // can add to it, plus any already selected so they can still be turned off.
  const now = new Date();
  const budgetChoices =
    type === ChartType.PROJECTION
      ? budgets
          .toArray()
          .filter((b) => getLivingCostAmount(b, now) !== undefined || budget_ids.includes(b.id))
      : budgets.toArray();

  const budgetRows = showBudgetSelector
    ? budgetChoices.map((b) => {
        // Use the derived amount (sums children for synced budgets) for
        // both the display total and the infinite/income classification —
        // stored `month` / `isInfinite` / `isIncome` are stale for synced
        // rows. A chart's budgets read a point in time: in all time, today's
        // month, as the balance sheet does.
        const derivedAmount = b.getPeriodAmount(viewDate.toPointInTime());
        const isInfinite = Math.abs(derivedAmount) === MAX_FLOAT;
        const isIncome = derivedAmount < 0;
        const capacityAmount = Math.abs(derivedAmount);
        const sign = isIncome ? "+" : "";
        const capacityString = [sign, "$", numberToCommaString(capacityAmount, 0)].join(" ");

        return (
          <Row key={b.id} className="keyValue">
            <div>
              <span>{b.name}</span>
              <span className="small">&nbsp;&nbsp;{isInfinite ? "Unlimited" : capacityString}</span>
            </div>
            <ToggleInput
              defaultChecked={budget_ids.includes(b.id)}
              onChange={makeBudgetToggleHandler(b.id)}
            />
          </Row>
        );
      })
    : [];

  return (
    <div className="ChartAccountsPage">
      <Properties className="sidePadding">
        <PropertyLabel>Select accounts</PropertyLabel>
        <Property>
          {accountRows}
          {staleAccountRows}
        </Property>
        {showBudgetSelector && (
          <>
            <PropertyLabel>
              {type === ChartType.PROJECTION ? "Select budgets for living cost" : "Select budgets"}
            </PropertyLabel>
            <Property>
              {othersRow}
              {budgetRows}
            </Property>
          </>
        )}
      </Properties>
    </div>
  );
};
