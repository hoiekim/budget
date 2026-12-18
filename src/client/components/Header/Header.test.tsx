import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, fireEvent } from "@testing-library/react";
import { PATH, PaneStack, ScreenType } from "client";
import { ViewDate } from "client/common";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { Header } from "./index";

afterEach(() => {
  cleanup();
  resetDom();
});

const route = (id: string, path: PATH, search = "") => ({ id, path, search });

const renderHeader = (
  stack: PaneStack,
  screenType: ScreenType,
  hiddenRight = 0,
  viewDate?: ViewDate,
) => {
  const top = stack[stack.length - 1];
  const { router, calls } = buildRouter(top.path, new URLSearchParams(top.search), stack);
  router.hiddenRight = hiddenRight;
  const context = buildContext({ router, screenType, ...(viewDate && { viewDate }) });
  const result = renderWithContext(<Header />, context);
  const tab = (label: string) =>
    [...result.container.querySelectorAll<HTMLElement>(".navigators a")].find(
      (a) => a.textContent === label,
    )!;
  const hamburger = result.container.querySelector<HTMLElement>(".hamburger a")!;
  return { tab, hamburger, calls, container: result.container };
};

describe("Header", () => {
  test("side by side, the tab of the leftmost pane is the one lit", () => {
    const { tab } = renderHeader(
      [
        route("a", PATH.ACCOUNTS),
        route("d", PATH.ACCOUNT_DETAIL, "account_id=A"),
        route("t", PATH.TRANSACTIONS, "account_id=A"),
      ],
      ScreenType.Wide,
    );
    expect(tab("Accounts").classList.contains("selected")).toBe(true);
    expect(tab("Budgets").classList.contains("selected")).toBe(false);
  });

  test("on a phone, the tab of the page on screen is the one lit", () => {
    const { tab } = renderHeader(
      [route("a", PATH.ACCOUNTS), route("t", PATH.TRANSACTION_DETAIL, "transaction_id=T")],
      ScreenType.Narrow,
    );
    expect(tab("Transactions").classList.contains("selected")).toBe(true);
    expect(tab("Accounts").classList.contains("selected")).toBe(false);
  });

  test("side by side, the menu opens settings even when a settings page sits on the right", () => {
    const { hamburger, calls } = renderHeader(
      [
        route("a", PATH.ACCOUNTS),
        route("d", PATH.ACCOUNT_DETAIL, "account_id=A"),
        route("c", PATH.CONNECTION_DETAIL, "item_id=I"),
      ],
      ScreenType.Wide,
    );
    fireEvent.click(hamburger);
    expect(calls.go).toEqual([{ path: PATH.CONFIG, params: undefined, reset: true }]);
    expect(calls.back).toBe(0);
  });

  test("side by side, the menu leaves settings when settings is the leftmost pane", () => {
    const { hamburger, calls } = renderHeader(
      [route("s", PATH.CONFIG), route("c", PATH.CONNECTION_DETAIL, "item_id=I")],
      ScreenType.Wide,
    );
    fireEvent.click(hamburger);
    expect(calls.go).toEqual([]);
    expect(calls.back).toBe(1);
  });

  test("the menu leaves settings past every settings page opened since", () => {
    const { hamburger, calls } = renderHeader(
      [route("s", PATH.CONFIG), route("c", PATH.CONNECTION_DETAIL, "item_id=I")],
      ScreenType.Narrow,
      1,
    );
    fireEvent.click(hamburger);
    expect(calls.backOut).toHaveLength(1);
    const [isLeaving] = calls.backOut;
    // An entry is in settings by the page on screen, its newest on a phone.
    expect(isLeaving([route("x", PATH.CONFIG)])).toBe(true);
    expect(isLeaving([route("x", PATH.CONFIG), route("y", PATH.CONNECTION_DETAIL)])).toBe(true);
    expect(isLeaving([route("x", PATH.ACCOUNTS), route("y", PATH.CONNECTION_DETAIL)])).toBe(true);
    expect(isLeaving([route("x", PATH.CONFIG), route("y", PATH.ACCOUNTS)])).toBe(false);
    // Nowhere known before settings: one step back, as before.
    expect(calls.back).toBe(1);
  });

  test("on a phone, the menu leaves settings from every settings page", () => {
    const config = route("s", PATH.CONFIG);
    [
      route("k", PATH.API_KEY_DETAIL, "key_id=K"),
      route("d", PATH.SHARE_DATA),
      route("c", PATH.CONNECTION_DETAIL, "item_id=I"),
    ].forEach((page) => {
      const { hamburger, calls } = renderHeader([config, page], ScreenType.Narrow);
      fireEvent.click(hamburger);
      expect(calls.go).toEqual([]);
      const [isLeaving] = calls.backOut;
      // Leaving steps past an earlier visit to any settings page.
      expect(isLeaving([config, route("k", PATH.API_KEY_DETAIL, "key_id=K")])).toBe(true);
      expect(isLeaving([config, route("d", PATH.SHARE_DATA)])).toBe(true);
      cleanup();
    });
  });

  test("side by side, leaving settings stops at a page that only has a connection open", () => {
    const { hamburger, calls } = renderHeader([route("s", PATH.CONFIG)], ScreenType.Wide);
    fireEvent.click(hamburger);
    const [isLeaving] = calls.backOut;
    // The section is the leftmost page: an account with its connection
    // open beside it is not settings.
    const accounts = route("a", PATH.ACCOUNTS);
    expect(isLeaving([accounts, route("c", PATH.CONNECTION_DETAIL, "item_id=I")])).toBe(false);
    expect(isLeaving([route("s", PATH.CONFIG), accounts])).toBe(true);
  });

  test("on a phone, the transactions tab filters by the page on screen", () => {
    const stack = [route("a", PATH.ACCOUNTS), route("d", PATH.ACCOUNT_DETAIL, "account_id=A")];
    const { tab, calls } = renderHeader(stack, ScreenType.Narrow, 1);
    fireEvent.click(tab("Transactions"));
    expect(calls.go).toHaveLength(1);
    expect(calls.go[0].path).toBe(PATH.TRANSACTIONS);
    expect(calls.go[0].params?.toString()).toBe("");

    const newest = renderHeader(stack, ScreenType.Narrow);
    fireEvent.click(newest.tab("Transactions"));
    expect(newest.calls.go[0].params?.toString()).toBe("account_id=A");
  });

  test("has no back button: it lives in the leftmost pane", () => {
    for (const screenType of [ScreenType.Wide, ScreenType.Narrow]) {
      const { container } = renderHeader(
        [route("a", PATH.ACCOUNTS), route("d", PATH.ACCOUNT_DETAIL, "account_id=A")],
        screenType,
      );
      expect(container.querySelector(".viewController .backButton button")).toBeNull();
      cleanup();
    }
  });

  test("on a phone showing an earlier page, that page's tab is the one lit", () => {
    const { tab } = renderHeader(
      [route("a", PATH.ACCOUNTS), route("t", PATH.TRANSACTION_DETAIL, "transaction_id=T")],
      ScreenType.Narrow,
      1,
    );
    expect(tab("Accounts").classList.contains("selected")).toBe(true);
    expect(tab("Transactions").classList.contains("selected")).toBe(false);
  });

  test("a month shows its name between steppers; all time has nothing to step to", () => {
    const stack = [route("p1", PATH.BUDGETS)];
    const month = renderHeader(stack, ScreenType.Narrow);
    const picker = () => month.container.querySelector(".datePicker")!;
    expect(picker().querySelector(".datePickerTrigger")!.textContent).toBe("January 2026");
    expect(picker().querySelectorAll(".stepper")).toHaveLength(2);
    cleanup();

    const allTime = new ViewDate("all", undefined, new Date(2022, 2, 1));
    const all = renderHeader(stack, ScreenType.Narrow, 0, allTime);
    const allPicker = all.container.querySelector(".datePicker")!;
    expect(allPicker.querySelector(".datePickerTrigger")!.textContent).toBe("All Time");
    expect(allPicker.querySelectorAll(".stepper")).toHaveLength(0);
  });
});
