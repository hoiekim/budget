import { describe, test, expect } from "bun:test";
import { renderHook } from "@testing-library/react";
import { PATH } from "client";
import { ViewDate } from "client/common";
import { buildRouter } from "test-render";
import {
  Account,
  AccountDictionary,
  InvestmentTransaction,
  InvestmentTransactionDictionary,
  Transaction,
  TransactionDictionary,
} from "client";
import { getEarliestTransactionDate, parseViewDateString, useViewDate } from "./viewDate";

describe("parseViewDateString", () => {
  test("YYYY-MM parses to the correct month", () => {
    // Reads position 5-6 for month via `parseYearMonthString`. Pre-fix,
    // the hook used `substring(4, 6)` which grabbed the dash + first
    // month digit ("-0"), parseInt("-0") = 0, || 1 → month index 0,
    // resetting every session to January of the year in URL. This
    // pins the corrected behavior.
    const { interval, date } = parseViewDateString("2026-07");
    expect(interval).toBe("month");
    expect(date.getFullYear()).toBe(2026);
    expect(date.getMonth()).toBe(6); // July (0-indexed)
  });

  test("YYYY-01 parses January without off-by-one", () => {
    const { interval, date } = parseViewDateString("2026-01");
    expect(interval).toBe("month");
    expect(date.getMonth()).toBe(0);
  });

  test("YYYY-12 parses December without off-by-one", () => {
    const { interval, date } = parseViewDateString("2026-12");
    expect(interval).toBe("month");
    expect(date.getMonth()).toBe(11);
  });

  test("YYYY parses to year interval + January 1st of that year", () => {
    // Year interval is still readable so a bookmarked year URL still
    // works even though there's no UI toggle post-Header simplification.
    const { interval, date } = parseViewDateString("2026");
    expect(interval).toBe("year");
    expect(date.getFullYear()).toBe(2026);
    expect(date.getMonth()).toBe(0);
  });

  test("garbage input falls back to month interval + today", () => {
    // Invalid input shouldn't throw. Falls back to `new Date()` for
    // the date; interval defaults to month. Pin so a hand-edited URL
    // can't crash the app.
    const before = Date.now();
    const { interval, date } = parseViewDateString("garbage");
    const after = Date.now();
    expect(interval).toBe("month");
    expect(date.getTime()).toBeGreaterThanOrEqual(before);
    expect(date.getTime()).toBeLessThanOrEqual(after);
  });

  test("empty string falls back to month interval + today", () => {
    const before = Date.now();
    const { interval, date } = parseViewDateString("");
    const after = Date.now();
    expect(interval).toBe("month");
    expect(date.getTime()).toBeGreaterThanOrEqual(before);
    expect(date.getTime()).toBeLessThanOrEqual(after);
  });
});

describe("parseViewDateString — all time", () => {
  test("`all` parses to all time", () => {
    expect(parseViewDateString("all").interval).toBe("all");
  });
});

describe("getEarliestTransactionDate", () => {
  const ACCOUNT_ID = "checking";
  const accounts = new AccountDictionary([
    [ACCOUNT_ID, new Account({ account_id: ACCOUNT_ID })],
  ]);
  const transaction = (
    transaction_id: string,
    date: string,
    authorized_date: string | null,
    account_id = ACCOUNT_ID,
  ) => new Transaction({ transaction_id, account_id, date, authorized_date });
  const trade = (date: string, account_id = ACCOUNT_ID) =>
    new InvestmentTransactionDictionary([
      ["i", new InvestmentTransaction({ investment_transaction_id: "i", account_id, date })],
    ]);

  test("the earliest date across cash and investment transactions, authorized first", () => {
    const transactions = new TransactionDictionary([
      ["a", transaction("a", "2023-05-02", null)],
      // Posted later than it was authorized: the list shows, and counts, the authorization.
      ["b", transaction("b", "2022-03-04", "2022-02-27")],
    ]);
    const earliest = getEarliestTransactionDate(accounts, transactions, trade("2022-06-01"));
    expect(earliest).toEqual(new Date(2022, 1, 27));

    const olderTrade = trade("2021-11-30");
    expect(getEarliestTransactionDate(accounts, transactions, olderTrade)).toEqual(
      new Date(2021, 10, 30),
    );
  });

  test("a hidden account's transactions don't move the start", () => {
    const HIDDEN_ID = "old-duplicate";
    const withHidden = new AccountDictionary([
      [ACCOUNT_ID, new Account({ account_id: ACCOUNT_ID })],
      [HIDDEN_ID, new Account({ account_id: HIDDEN_ID, hide: true })],
    ]);
    const transactions = new TransactionDictionary([
      ["visible", transaction("visible", "2022-03-02", null)],
      ["hidden", transaction("hidden", "2019-01-05", null, HIDDEN_ID)],
    ]);
    const earliest = getEarliestTransactionDate(
      withHidden,
      transactions,
      trade("2018-06-01", HIDDEN_ID),
    );
    expect(earliest).toEqual(new Date(2022, 2, 2));
  });

  test("nothing loaded has no earliest date", () => {
    const none = getEarliestTransactionDate(
      accounts,
      new TransactionDictionary(),
      new InvestmentTransactionDictionary(),
    );
    expect(none).toBeUndefined();
  });
});

describe("useViewDate — all time", () => {
  const START = new Date(2022, 2, 17);

  test("`view_date=all` reads all time from the earliest transaction's month", () => {
    const { router } = buildRouter(PATH.BUDGETS, new URLSearchParams("view_date=all"));
    const { result } = renderHook(() => useViewDate(router, START));
    const [viewDate] = result.current;
    expect(viewDate.isAllTime()).toBe(true);
    expect(viewDate.getStartDate()).toEqual(new Date(2022, 2, 1));
  });

  test("setting all time writes `view_date=all`", () => {
    const { router, calls } = buildRouter(PATH.BUDGETS, new URLSearchParams("view_date=2024-06"));
    const { result } = renderHook(() => useViewDate(router, START));
    const [, setViewDate] = result.current;
    setViewDate(new ViewDate("all"));
    expect(calls.go[0].params?.get("view_date")).toBe("all");
  });
});
