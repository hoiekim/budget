import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, waitFor } from "@testing-library/react";
import { InvestmentTransactionSubtype, InvestmentTransactionType } from "client/common/lib/plaid-enums";
import { SyncStatus } from "client/common";
import { BENCHMARK_TICKER } from "client/common/constants";
import {
  Account,
  Calculations,
  Data,
  HoldingSnapshot,
  InvestmentTransaction,
  Item,
  SecuritySnapshot,
} from "client";
import { buildContext, renderWithContext, resetDom } from "test-render";
import { PerformanceBenchmark } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const ACCOUNT_ID = "acc-1";
const ITEM_ID = "item-1";
const SECURITY_ID = "sec-1";
const BENCHMARK_ID = "sec-voo";
const START = "2024-07-01";
const END = "2026-01-30";

/**
 * Ten shares bought at `startPrice` on START, held to END at `endPrice`. The
 * benchmark goes from 100 to 120 over the same dates.
 */
const buildWorld = (
  startPrice: number,
  endPrice: number,
  lastSyncAt?: string,
  lastSyncStatus: SyncStatus = SyncStatus.SUCCESS,
) => {
  const data = new Data();
  const account = new Account({
    account_id: ACCOUNT_ID,
    item_id: ITEM_ID,
    name: "Brokerage",
    type: "investment",
  } as never);
  data.accounts.set(ACCOUNT_ID, account);
  data.items.set(
    ITEM_ID,
    new Item({ item_id: ITEM_ID, last_sync_at: lastSyncAt, last_sync_status: lastSyncStatus }),
  );
  const buy = new InvestmentTransaction({
    investment_transaction_id: "tx-buy",
    account_id: ACCOUNT_ID,
    security_id: SECURITY_ID,
    date: START,
    type: InvestmentTransactionType.Buy,
    subtype: InvestmentTransactionSubtype.Buy,
    quantity: 10,
    price: startPrice,
    amount: 10 * startPrice,
    name: "Buy",
  } as never);
  data.investmentTransactions.set(buy.id, buy);
  for (const [securityId, ticker, date, price] of [
    [SECURITY_ID, "ABCD", START, startPrice],
    [SECURITY_ID, "ABCD", END, endPrice],
    [BENCHMARK_ID, BENCHMARK_TICKER, START, 100],
    [BENCHMARK_ID, BENCHMARK_TICKER, END, 120],
  ] as const) {
    const id = `ss_${securityId}_${date}`;
    data.securitySnapshots.set(
      id,
      new SecuritySnapshot({
        snapshot: { snapshot_id: id, date },
        security: { security_id: securityId, ticker_symbol: ticker, close_price: price, close_price_as_of: date },
      } as never),
    );
  }
  const calculations = new Calculations();
  for (const [date, price] of [
    [START, startPrice],
    [END, endPrice],
  ] as const) {
    const id = `hs_${SECURITY_ID}_${date}`;
    calculations.holdingSnapshots.set(
      id,
      new HoldingSnapshot({
        snapshot: { snapshot_id: id, date },
        holding: {
          account_id: ACCOUNT_ID,
          security_id: SECURITY_ID,
          quantity: 10,
          institution_price: price,
          institution_value: 10 * price,
          cost_basis: 10 * startPrice,
          institution_price_as_of: date,
          iso_currency_code: "USD",
          unofficial_currency_code: null,
        },
      } as never),
    );
  }
  return { account, context: { ...buildContext({ data }), calculations } };
};

const renderAllWindow = (
  startPrice: number,
  endPrice: number,
  lastSyncAt?: string,
  lastSyncStatus?: SyncStatus,
) => {
  const { account, context } = buildWorld(startPrice, endPrice, lastSyncAt, lastSyncStatus);
  const view = renderWithContext(<PerformanceBenchmark accounts={[account]} />, context);
  fireEvent.click(view.getByRole("button", { name: "All" }));
  return view;
};

/** A row's total and per-year lines, as rendered. */
const rowValues = (view: ReturnType<typeof renderWithContext>, label: string) => {
  const row = view.getByText(label).parentElement!;
  return {
    total: row.querySelector(".cum")?.textContent ?? null,
    perYear: row.querySelector(".ann")?.textContent ?? null,
  };
};
const mwrValues = (view: ReturnType<typeof renderWithContext>) => rowValues(view, "Your asset return (MWR)");
const pct = (n: number) => `${n >= 0 ? "+" : ""}${(n * 100).toFixed(2)}%`;

// The window ends at the end of the pinned view month (January 2026), not at END.
const WINDOW_END = "2026-01-31";
const YEARS = (Date.parse(WINDOW_END) - Date.parse(START)) / (365 * 24 * 3600 * 1000);

describe("PerformanceBenchmark implausible-return guard", () => {
  it("caps a return above 300%/yr on every row and says the data may be stale", async () => {
    const fiveHoursAgo = new Date(Date.now() - 5 * 3_600_000 - 60_000).toISOString();
    const view = renderAllWindow(10, 100, fiveHoursAgo);

    // 10 → 100 over ~1.58 years is +900%, ~327%/yr. Shown as 300%/yr and the
    // total that 300%/yr compounds to over the window, both marked with a "+".
    const capTotal = Math.pow(4, YEARS) - 1;
    const capped = { total: `${pct(capTotal)}+`, perYear: "+300.00%+/yr" };
    expect(capTotal).toBeLessThan(9);
    expect(mwrValues(view)).toEqual(capped);
    // No flows in the window, so the TWR is the same +900% and is capped alike.
    expect(rowValues(view, "Your asset return (TWR)")).toEqual(capped);

    // The Diff row is taken from the capped MWR against the benchmark's +20%, and keeps the marker.
    await waitFor(() => view.getByText("Diff"));
    const benchAnnualized = Math.pow(1.2, 1 / YEARS) - 1;
    expect(rowValues(view, "Diff")).toEqual({
      total: `${pct(capTotal - 0.2)}+`,
      perYear: `${pct(3 - benchAnnualized)}+/yr`,
    });

    const note = view.getByText(/returns above 300%\/yr shown capped/);
    expect(note.textContent).toContain("data may be stale, last sync 5 hours ago");
  });

  it("says the last sync failed instead of quoting the failed attempt's time", () => {
    const aMinuteAgo = new Date(Date.now() - 60_000).toISOString();
    const view = renderAllWindow(10, 100, aMinuteAgo, SyncStatus.FAILED);
    expect(view.getByText(/returns above 300%\/yr shown capped/).textContent).toContain(
      "data may be stale, the last sync failed",
    );
  });

  it("names an unknown sync time when no item has one", () => {
    const view = renderAllWindow(10, 100);
    expect(view.getByText(/returns above 300%\/yr shown capped/).textContent).toContain(
      "last sync time unknown",
    );
  });

  it("shows an ordinary return as it is, with no note", () => {
    const view = renderAllWindow(10, 15);
    const perYear = ((Math.pow(1.5, 1 / YEARS) - 1) * 100).toFixed(2);
    expect(mwrValues(view)).toEqual({ total: "+50.00%", perYear: `+${perYear}%/yr` });
    expect(view.queryByText(/shown capped/)).toBeNull();
  });
});
