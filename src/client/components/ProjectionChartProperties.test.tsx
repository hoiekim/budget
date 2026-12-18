import { afterEach, describe, expect, it, spyOn } from "bun:test";
import { act, cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import { ChartType, numberToCommaString, ViewDate } from "client/common";
import {
  Account,
  AmountInTime,
  Budget,
  Calculations,
  Capacity,
  Chart,
  Data,
  PATH,
  ProjectionChart,
  ProjectionChartConfiguration,
  Transaction,
  inferSavingConfig,
  inferTaxRate,
} from "client";
import { buildContext, buildRouter, renderWithContext, resetDom, stubFetch } from "test-render";
import { ProjectionChartProperties } from "./ProjectionChartProperties";

let fetchStub: ReturnType<typeof stubFetch> | undefined;

afterEach(() => {
  cleanup();
  resetDom();
  fetchStub?.restore();
  fetchStub = undefined;
});

const CHART_ID = "chart-1";

const INFLATION = {
  year_over_year_inflation: 1.025,
  from: "1996-09",
  to: "2026-09",
  series_id: "CUUR0000SA0",
};

const buildChart = (overrides: Partial<ProjectionChartConfiguration> = {}) =>
  new Chart({
    chart_id: CHART_ID,
    name: "Retirement",
    type: ChartType.PROJECTION,
    configuration: new ProjectionChartConfiguration({
      living_cost: new AmountInTime({ amount: 4000, amountAsOf: new Date(2024, 0, 1), taxRate: 0.3 }),
      year_over_year_inflation: 1.038,
      ...overrides,
    }),
  }) as unknown as ProjectionChart;

const recentDay = () => {
  const d = new Date();
  d.setDate(d.getDate() - 10);
  return d.toISOString().slice(0, 10);
};

const buildData = (chart: ProjectionChart, inflation: Data["inflation"]) => {
  const data = new Data({ inflation });
  data.charts.set(CHART_ID, chart as unknown as Chart);
  data.accounts.set("acc", new Account({ account_id: "acc", name: "Savings" } as never));
  data.accounts.set("old", new Account({ account_id: "old", name: "Closed", hide: true } as never));
  data.budgets.set(
    "rent",
    new Budget({ budget_id: "rent", name: "Rent", capacities: [new Capacity({ month: 2000 })] }),
  );
  data.budgets.set(
    "food",
    new Budget({ budget_id: "food", name: "Food", capacities: [new Capacity({ month: 600 })] }),
  );
  data.budgets.set(
    "salary",
    new Budget({ budget_id: "salary", name: "Salary", capacities: [new Capacity({ month: -8000 })] }),
  );
  for (let i = 0; i < 3; i++) {
    const t = new Transaction({ account_id: "acc", transaction_id: `t-${i}`, date: recentDay() });
    t.location = { ...t.location, region: "CA", country: "US" };
    data.transactions.set(t.transaction_id, t);
  }
  return data;
};

/** `synced` stands in for what the last sync put on `Data.inflation`. */
const render = (
  chart: ProjectionChart,
  synced = { inflation: INFLATION as Data["inflation"] },
  calculations?: Calculations,
) => {
  const { router, calls } = buildRouter(
    PATH.CHART_DETAIL,
    new URLSearchParams({ chart_id: CHART_ID }),
  );
  renderWithContext(
    <ProjectionChartProperties chart={chart} />,
    buildContext({
      data: buildData(chart, synced.inflation),
      router,
      ...(calculations ? { calculations } : {}),
    }),
  );
  return calls;
};

const input = (label: string) => screen.getByLabelText(label) as HTMLInputElement;

describe("ProjectionChartProperties — goal configuration", () => {
  const infoButton = () => screen.queryByLabelText("How the auto goal values are inferred");

  /** The text the info button's alert shows. */
  const explanation = () => {
    const alert = spyOn(window, "alert").mockImplementation(() => {});
    try {
      act(() => {
        fireEvent.click(infoButton()!);
      });
      expect(alert).toHaveBeenCalledTimes(1);
      return String(alert.mock.calls[0][0]);
    } finally {
      alert.mockRestore();
    }
  };

  it("in manual mode shows the stored values, stays editable, and has no info button", () => {
    fetchStub = stubFetch([]);
    render(buildChart());

    expect(input("Living cost").value).toBe("4,000");
    expect(input("Living cost").disabled).toBe(false);
    expect(input("Tax rate").value).toBe("30.00");
    expect(input("Year over year inflation").value).toBe("3.80");
    expect(infoButton()).toBeNull();
    expect(fetchStub.calls.requests).toEqual([]);
  });

  it("in auto mode shows inferred values and explains them behind the info button", () => {
    fetchStub = stubFetch([]);
    render(buildChart({ auto_goal_config: true, budget_ids: ["rent", "food"] }));

    expect(input("Year over year inflation").value).toBe("2.50");
    expect(input("Living cost").value).toBe("2,600");
    expect(input("Living cost").disabled).toBe(true);
    expect(input("Tax rate").disabled).toBe(true);
    // Budgets with no dated period are as of the start of this month.
    const asOf = new ViewDate("month", new Date()).getStartDate();
    const rate = inferTaxRate({ amount: 2600, amountAsOf: asOf }, "CA", INFLATION.year_over_year_inflation);
    expect(input("Tax rate").value).toBe(numberToCommaString(rate * 100, 2));

    // The sources live in the info alert now, not in rows of their own.
    expect(screen.queryByText(/^Tax.Residence$/)).toBeNull();
    expect(screen.queryByText(/^Inflation.Data$/)).toBeNull();
    expect(screen.queryByText(/^Living cost from/)).toBeNull();
    const text = explanation();
    expect(text).toContain("2 selected spending budgets");
    expect(text).toContain("federal and California income tax");
    expect(text).toContain("from 1996-09 to 2026-09");

    // The panel reads the synced value; it never fetches data itself.
    expect(fetchStub.calls.requests).toEqual([]);
  });

  it("counts only the selected budgets that add to the living cost", () => {
    render(buildChart({ auto_goal_config: true, budget_ids: ["rent", "salary"] }));
    expect(input("Living cost").value).toBe("2,000");
    expect(explanation()).toContain("1 selected spending budget,");
    cleanup();

    // An income budget alone contributes nothing: the manual value stands.
    render(buildChart({ auto_goal_config: true, budget_ids: ["salary"] }));
    expect(input("Living cost").value).toBe("4,000");
    expect(explanation()).toContain("Living cost: your manual amount");
  });

  it("explains a missing CPI history apart from an average that has not arrived", () => {
    render(buildChart({ auto_goal_config: true }), { inflation: null });
    expect(input("Year over year inflation").value).toBe("3.80");
    expect(explanation()).toContain("hasn't been collected yet");
    cleanup();

    render(buildChart({ auto_goal_config: true }), { inflation: undefined });
    expect(input("Year over year inflation").value).toBe("3.80");
    expect(explanation()).toContain("isn't available right now");
  });

  it("counts selected accounts and budgets under Selected Accounts & Budgets, in either mode", () => {
    // A hidden account stays selected but isn't counted.
    render(buildChart({ account_ids: ["acc", "old"], budget_ids: ["rent", "food"] }));
    expect(screen.getByText(/^Selected.Accounts.&.Budgets$/)).toBeTruthy();
    expect(screen.getByText("3 selected (1 account & 2 budgets)")).toBeTruthy();
    cleanup();

    render(buildChart({ auto_goal_config: true, account_ids: ["acc"], budget_ids: ["rent"] }));
    expect(screen.getByText("2 selected (1 account & 1 budget)")).toBeTruthy();
    cleanup();

    // A deleted budget's leftover id is not counted.
    render(buildChart({ account_ids: [], budget_ids: ["deleted-budget"] }));
    expect(screen.getByText("0 selected (0 accounts & 0 budgets)")).toBeTruthy();
  });

  it("opens the account and budget picker from the selection row", () => {
    const calls = render(buildChart({ budget_ids: ["rent"] }));

    act(() => {
      fireEvent.click(screen.getByText("1 selected (0 accounts & 1 budget)"));
    });
    expect(calls.go).toHaveLength(1);
    expect(calls.go[0].path).toBe(PATH.CHART_ACCOUNTS);
    expect(calls.go[0].params?.get("chart_id")).toBe(CHART_ID);
  });

  it("turning auto on saves the flag on the chart and shows the info button", async () => {
    fetchStub = stubFetch([{ path: "/api/chart", response: { status: "success" } }]);
    render(buildChart());

    act(() => {
      fireEvent.click(screen.getByLabelText("Infer goal configuration automatically"));
    });

    await waitFor(() => expect(fetchStub!.calls.requests).toHaveLength(1));
    expect(fetchStub.calls.requests[0]).toMatchObject({ url: "/api/chart", method: "POST" });
    expect(input("Living cost").disabled).toBe(true);
    expect(infoButton()).not.toBeNull();
  });
});

describe("ProjectionChartProperties — saving configuration", () => {
  it("in auto mode infers from the accounts the chart draws, leaving a hidden selected one out", () => {
    // "old" is hidden but still in account_ids. The chart row graphs and
    // infers from "acc" alone; the values shown here must be the same ones,
    // or settings show a Plan the chart doesn't draw.
    const calculations = new Calculations();
    const thisMonth = new ViewDate("month");
    for (let i = 24; i >= 0; i--) {
      const date = thisMonth.clone().previous(i).getEndDate();
      calculations.balanceData.set("acc", date, 100000 + (24 - i) * 5000);
      calculations.balanceData.set("old", date, 50000);
    }
    const visibleOnly = inferSavingConfig(calculations.balanceData, ["acc"], new ViewDate("month"));
    const withHidden = inferSavingConfig(
      calculations.balanceData,
      ["acc", "old"],
      new ViewDate("month"),
    );
    // The hidden account changes both values, so the assertions below can tell.
    expect(numberToCommaString(withHidden.contribution, 0)).not.toBe(
      numberToCommaString(visibleOnly.contribution, 0),
    );

    render(
      buildChart({ auto_saving_config: true, account_ids: ["acc", "old"] }),
      undefined,
      calculations,
    );

    expect(input("Initial saving").value).toBe("100,000");
    expect(input("Initial saving").disabled).toBe(true);
    expect(input("Monthly contribution").value).toBe(
      numberToCommaString(visibleOnly.contribution, 0),
    );
    expect(input("Monthly contribution").disabled).toBe(true);
  });
});
