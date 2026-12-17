import { describe, expect, test } from "bun:test";
import { ItemProvider } from "client/common";
import {
  Account,
  Budget,
  Category,
  Chart,
  Data,
  InvestmentTransaction,
  Item,
  PATH,
  Section,
  Security,
  Transaction,
} from "client";
import { CASH_TICKER } from "client/components";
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
data.investmentTransactions.set(
  "I",
  new InvestmentTransaction({
    investment_transaction_id: "I",
    name: "BUY VANGUARD S&P 500 ETF",
    label: {},
  } as never),
);
data.investmentTransactions.set(
  "J",
  new InvestmentTransaction({
    investment_transaction_id: "J",
    name: "DIVIDEND",
    label: { memo: "Q3 dividend" },
  } as never),
);
data.budgets.set("X", new Budget({ budget_id: "X", name: "Household" } as never));
data.sections.set("Y", new Section({ section_id: "Y", budget_id: "X", name: "Food" } as never));
data.categories.set(
  "C",
  new Category({ category_id: "C", section_id: "Y", name: "Groceries" } as never),
);
data.securities.set("sec_Abc", new Security({ security_id: "sec_Abc", name: "Private Fund" }));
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

  test("names an investment transaction by its memo, else its name", () => {
    expect(subject(PATH.TRANSACTION_DETAIL, "investment_transaction_id=J")).toBe("Q3 dividend");
    expect(subject(PATH.TRANSACTION_DETAIL, "investment_transaction_id=I")).toBe(
      "BUY VANGUARD S&P 500 ETF",
    );
    expect(subject(PATH.TRANSACTION_DETAIL, "investment_transaction_id=gone")).toBeUndefined();
  });

  test("names the budget of a budget's pages, even when a link names a section or category", () => {
    expect(subject(PATH.BUDGET_DETAIL, "budget_id=X")).toBe("Household");
    expect(subject(PATH.BUDGET_CONFIG, "budget_id=X")).toBe("Household");
    // Settings links from before sections and categories were set up on
    // their budget's page.
    expect(subject(PATH.BUDGET_CONFIG, "section_id=Y")).toBe("Household");
    expect(subject(PATH.BUDGET_CONFIG, "category_id=C")).toBe("Household");
    expect(subject(PATH.BUDGET_CONFIG, "category_id=gone")).toBeUndefined();
  });

  test("names a holding as its page does", () => {
    expect(subject(PATH.HOLDING_DETAIL, "account_id=A&ticker=VOO")).toBe("VOO");
    expect(subject(PATH.HOLDING_DETAIL, `account_id=A&ticker=${CASH_TICKER}`)).toBe("Cash");
    // A security without a ticker is keyed by its security_id.
    expect(subject(PATH.HOLDING_DETAIL, "account_id=A&ticker=sec_Abc")).toBe("Private Fund");
    expect(subject(PATH.HOLDING_DETAIL, "account_id=A&ticker=sec_Xyz")).toBe("sec_Xyz");
  });

  test("names the connection and the chart", () => {
    expect(subject(PATH.CONNECTION_DETAIL, "item_id=P")).toBe("Chase");
    expect(subject(PATH.CONNECTION_DETAIL, "item_id=M")).toBe("Manual Accounts");
    expect(subject(PATH.CHART_DETAIL, "chart_id=H")).toBe("Net Worth");
    expect(subject(PATH.CHART_ACCOUNTS, "chart_id=H")).toBe("Net Worth");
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
