/**
 * Cross-cutting name constants that both server and client reference. This
 * is the client's one copy, so the client — e.g. the SSE receiver hook —
 * names the same identifiers the server emits with; the server's copy is
 * `server/src/common/constants.rs`.
 */

/** Every database table. Table names are lowercase snake_case and mirror
 *  the actual CREATE TABLE identifiers. Reference at call sites via
 *  `TableName.Accounts` so a typo is a compile error. */
export enum TableName {
  Users = "users",
  Sessions = "sessions",
  Items = "items",
  Institutions = "institutions",
  Accounts = "accounts",
  Holdings = "holdings",
  Securities = "securities",
  Transactions = "transactions",
  InvestmentTransactions = "investment_transactions",
  SplitTransactions = "split_transactions",
  TransactionPairs = "transaction_pairs",
  Recurrings = "recurrings",
  Budgets = "budgets",
  Sections = "sections",
  Categories = "categories",
  Snapshots = "snapshots",
  Charts = "charts",
  ApiKeys = "api_keys",
  RejectedCategories = "rejected_categories",
  CpiSnapshots = "cpi_snapshots",
  SharingMembers = "sharing_members",
  SharingInvitations = "sharing_invitations",
  SharingEmailInvitations = "sharing_email_invitations",
}

export const ACCOUNTS = TableName.Accounts;
export const HOLDINGS = TableName.Holdings;
export const TRANSACTIONS = TableName.Transactions;
export const BUDGETS = TableName.Budgets;
export const SNAPSHOTS = TableName.Snapshots;

/**
 * Id prefix of the holding snapshots the client derives from a holding's
 * transactions. They exist only in memory; every stored holding snapshot is a
 * position someone entered.
 */
export const DERIVED_HOLDING_SNAPSHOT_PREFIX = "derived-holding-";

/** Id prefix of investment transactions imported from a plan statement. */
export const PLAN_STATEMENT_ID_PREFIX = "plan-";

/**
 * Key on the `raw` of a reinvestment the plan-statement import inferred for a
 * restated holding, recording `{ ex_date, cash_amount_per_share, shares_held }`.
 */
export const REINVESTED_DISTRIBUTION = "reinvested_distribution";

/**
 * The account anyone can sign in to on a public demo instance. It takes no
 * part in data sharing: whatever it could read, every visitor could.
 */
export const DEMO_USERNAME = "demo";

export const BUDGET_NAME_REQUIRED_MESSAGE = "Budget name cannot be empty.";
export const SECTION_NAME_REQUIRED_MESSAGE = "Section name cannot be empty.";
export const CATEGORY_NAME_REQUIRED_MESSAGE = "Category name cannot be empty.";

/** The index fund the Investment Performance widget compares an account against until it picks one. */
export const BENCHMARK_TICKER = "VOO";

/** The index funds an account can compare its returns against. */
export const BENCHMARK_TICKERS = ["VOO", "SPY", "QQQ", "VTI", "AGG"] as const;

export type BenchmarkTicker = (typeof BENCHMARK_TICKERS)[number];

/** The last row of every benchmark's static daily history (`<ticker>_price_history.csv`). */
export const BENCHMARK_HISTORY_THROUGH = "2026-10-13";

/** The query parameter that brings a failed single sign-on back to the sign-in page. */
export const SSO_ERROR_PARAM = "sso_error";

/** Why a single sign-on came back to the sign-in page, as `SSO_ERROR_PARAM` carries it. */
export enum SsoError {
  /** The username is taken by a local account that is not linked to this person. */
  AccountExists = "account_exists",
  /** The identity provider grants this person no access to the app. */
  NoAccess = "no_access",
  /** The sign-in took too long, or started in another browser. */
  Expired = "expired",
  /** The identity provider could not be reached. */
  Unavailable = "unavailable",
  /** The identity provider's answer did not check out. */
  Failed = "failed",
}
