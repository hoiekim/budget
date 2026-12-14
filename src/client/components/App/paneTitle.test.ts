import { describe, expect, test } from "bun:test";
import { ItemProvider } from "client/common";
import { Account, Category, Chart, Data, Item, PATH, Transaction } from "client";
import { PANE_LABELS, getPaneSubject } from "./paneTitle";

const data = new Data();
data.accounts.set(
  "A",
  new Account({ account_id: "A", name: "TOTAL CHECKING", custom_name: "Chase Checking" } as never),
);
data.accounts.set("B", new Account({ account_id: "B", name: "Savings", custom_name: "" } as never));
data.transactions.set(
  "T",
  new Transaction({
    transaction_id: "T",
    name: "TRADER JOES #123",
    merchant_name: "Trader Joe's",
    label: {},
  } as never),
);
data.categories.set("C", new Category({ category_id: "C", name: "Groceries" } as never));
data.items.set("M", new Item({ item_id: "M", provider: ItemProvider.MANUAL }));
data.items.set("P", new Item({ item_id: "P", provider: ItemProvider.PLAID, institution_id: "ins_3" }));
data.institutions.set("ins_3", { institution_id: "ins_3", name: "Chase" } as never);
data.charts.set("H", new Chart({ chart_id: "H", name: "Net Worth" } as never));

const subject = (path: PATH, search = "") => getPaneSubject({ path, search }, data);

describe("getPaneSubject", () => {
  test("names the account a page is about, by the name the user gave it first", () => {
    expect(subject(PATH.ACCOUNT_DETAIL, "account_id=A")).toBe("Chase Checking");
    expect(subject(PATH.ACCOUNT_DETAIL, "account_id=B")).toBe("Savings");
    expect(subject(PATH.SNAPSHOTS, "account_id=A")).toBe("Chase Checking");
    expect(subject(PATH.PLAN_STATEMENT_IMPORT, "account_id=B")).toBe("Savings");
  });

  test("names a transaction as its row does", () => {
    expect(subject(PATH.TRANSACTION_DETAIL, "transaction_id=T")).toBe("Trader Joe's");
  });

  test("names the budget, section or category, the connection, the chart and the holding", () => {
    expect(subject(PATH.BUDGET_CONFIG, "budget_id=X&section_id=Y&category_id=C")).toBe(
      "Groceries",
    );
    expect(subject(PATH.CONNECTION_DETAIL, "item_id=P")).toBe("Chase");
    expect(subject(PATH.CONNECTION_DETAIL, "item_id=M")).toBe("Manual Accounts");
    expect(subject(PATH.CHART_DETAIL, "chart_id=H")).toBe("Net Worth");
    expect(subject(PATH.CHART_ACCOUNTS, "chart_id=H")).toBe("Net Worth");
    expect(subject(PATH.HOLDING_DETAIL, "account_id=A&ticker=voo")).toBe("VOO");
  });

  test("names nothing for a list, a page making something new, or what is not loaded", () => {
    expect(subject(PATH.ACCOUNTS)).toBeUndefined();
    expect(subject(PATH.TRANSACTIONS, "account_id=A")).toBeUndefined();
    expect(subject(PATH.HOLDING_DETAIL, "account_id=A")).toBeUndefined();
    expect(subject(PATH.ACCOUNT_DETAIL, "account_id=gone")).toBeUndefined();
    expect(subject(PATH.TRANSACTION_DETAIL)).toBeUndefined();
    expect(subject(PATH.SHARE_DATA)).toBeUndefined();
  });
});

describe("PANE_LABELS", () => {
  test("every page has a label", () => {
    Object.values(PATH).forEach((path) => expect(PANE_LABELS[path]).toBeTruthy());
  });
});
