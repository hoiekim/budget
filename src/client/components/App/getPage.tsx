import { PATH } from "client";
import {
  LoginPage,
  BudgetsPage,
  BudgetDetailPage,
  BudgetConfigPage,
  AccountsPage,
  TransactionsPage,
  TransactionDetailPage,
  ConfigPage,
  DashboardPage,
  ChartDetailPage,
  ConnectionDetailPage,
  ChartAccountsPage,
  AccountDetailPage,
  HoldingDetailPage,
  SnapshotsPage,
  PlanStatementImportPage,
  ApiKeyDetailPage,
  ShareDataPage,
} from "client/pages";

export const getPage = (path: string) => {
  if (path === PATH.LOGIN) return <LoginPage />;
  if (path === PATH.BUDGETS) return <BudgetsPage />;
  if (path === PATH.BUDGET_DETAIL) return <BudgetDetailPage />;
  if (path === PATH.BUDGET_CONFIG) return <BudgetConfigPage />;
  if (path === PATH.ACCOUNTS) return <AccountsPage />;
  if (path === PATH.ACCOUNT_DETAIL) return <AccountDetailPage />;
  if (path === PATH.HOLDING_DETAIL) return <HoldingDetailPage />;
  if (path === PATH.SNAPSHOTS) return <SnapshotsPage />;
  if (path === PATH.PLAN_STATEMENT_IMPORT) return <PlanStatementImportPage />;
  if (path === PATH.TRANSACTIONS) return <TransactionsPage />;
  if (path === PATH.TRANSACTION_DETAIL) return <TransactionDetailPage />;
  if (path === PATH.CONFIG) return <ConfigPage />;
  if (path === PATH.CONNECTION_DETAIL) return <ConnectionDetailPage />;
  if (path === PATH.API_KEY_DETAIL) return <ApiKeyDetailPage />;
  if (path === PATH.SHARE_DATA) return <ShareDataPage />;
  if (path === PATH.DASHBOARD) return <DashboardPage />;
  if (path === PATH.CHART_DETAIL) return <ChartDetailPage />;
  if (path === PATH.CHART_ACCOUNTS) return <ChartAccountsPage />;
  return <div>Not Found</div>;
};
