import { ItemProvider } from "client/common";
import { Data, PATH, PaneRoute } from "client";
import { CASH_TICKER, getTransactionTitle } from "client/components";

/**
 * What each kind of page is called: the start of its pane's title, and the
 * name its close and step buttons use.
 */
export const PANE_LABELS: Record<PATH, string> = {
  [PATH.LOGIN]: "Login",
  [PATH.BUDGETS]: "Budgets",
  [PATH.BUDGET_DETAIL]: "Budget Details",
  [PATH.BUDGET_CONFIG]: "Budget Settings",
  [PATH.ACCOUNTS]: "Accounts",
  [PATH.ACCOUNT_DETAIL]: "Account Details",
  [PATH.HOLDING_DETAIL]: "Holding Details",
  [PATH.SNAPSHOTS]: "Snapshots",
  [PATH.PLAN_STATEMENT_IMPORT]: "Plan Statement Import",
  [PATH.TRANSACTIONS]: "Transactions",
  [PATH.TRANSACTION_DETAIL]: "Transaction Details",
  [PATH.CONFIG]: "Settings",
  [PATH.CONNECTION_DETAIL]: "Connection Details",
  [PATH.API_KEY_DETAIL]: "API Key Details",
  [PATH.SHARE_DATA]: "Share Data",
  [PATH.DASHBOARD]: "Dashboard",
  [PATH.CHART_DETAIL]: "Chart Details",
  [PATH.CHART_ACCOUNTS]: "Chart Accounts",
};

const accountName = (data: Data, id: string | null) => {
  const account = id ? data.accounts.get(id) : undefined;
  return account?.custom_name || account?.name;
};

/**
 * The one thing a page is about, named as the page names it: the account
 * of an account's details, snapshots or plan statement import, the
 * transaction of a transaction's details, and so on. The second half of a
 * pane's title, after `PANE_LABELS`. `undefined` for a page about many
 * things (a list), a page making something new, and anything not loaded.
 */
export const getPaneSubject = (
  route: Pick<PaneRoute, "path" | "search">,
  data: Data,
): string | undefined => {
  const params = new URLSearchParams(route.search);
  const subject = (() => {
    switch (route.path) {
      case PATH.ACCOUNT_DETAIL:
      case PATH.SNAPSHOTS:
      case PATH.PLAN_STATEMENT_IMPORT:
        return accountName(data, params.get("account_id"));
      case PATH.HOLDING_DETAIL: {
        // The holdings list's bucket key: a ticker, the cash sentinel, or
        // the security_id of a security without a ticker.
        const ticker = params.get("ticker");
        if (!ticker) return undefined;
        if (ticker === CASH_TICKER) return "Cash";
        return data.securities.get(ticker)?.name || ticker;
      }
      case PATH.TRANSACTION_DETAIL: {
        const investmentId = params.get("investment_transaction_id");
        if (investmentId) {
          const investment = data.investmentTransactions.get(investmentId);
          return investment && (investment.label.memo || investment.name);
        }
        const id = params.get("transaction_id");
        const transaction = id ? data.transactions.get(id) : undefined;
        if (!transaction) return undefined;
        const { label, merchant_name, name } = transaction;
        return getTransactionTitle(label.memo, merchant_name, name);
      }
      case PATH.BUDGET_DETAIL: {
        const id = params.get("budget_id");
        return id ? data.budgets.get(id)?.name : undefined;
      }
      case PATH.BUDGET_CONFIG: {
        // One page sets up a budget with its sections and categories, so
        // it is about the budget, even when a link names one of those.
        const { budgets, sections, categories } = data;
        const categoryId = params.get("category_id");
        const sectionId =
          params.get("section_id") || (categoryId && categories.get(categoryId)?.section_id);
        const budgetId =
          params.get("budget_id") || (sectionId && sections.get(sectionId)?.budget_id);
        return budgetId ? budgets.get(budgetId)?.name : undefined;
      }
      case PATH.CONNECTION_DETAIL: {
        const id = params.get("item_id");
        const item = id ? data.items.get(id) : undefined;
        if (!item) return undefined;
        if (item.provider === ItemProvider.MANUAL) return "Manual Accounts";
        return item.institution_id ? data.institutions.get(item.institution_id)?.name : undefined;
      }
      case PATH.CHART_DETAIL:
      case PATH.CHART_ACCOUNTS: {
        const id = params.get("chart_id");
        return id ? data.charts.get(id)?.name : undefined;
      }
      default:
        return undefined;
    }
  })();
  return subject?.trim() || undefined;
};
