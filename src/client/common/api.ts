/**
 * The shapes the HTTP API answers with, as the client reads them. The server
 * (`src/server`, in Rust) sends these; the client's calls name them.
 */
import type {
  JSONAccount,
  JSONAverageInflation,
  JSONBudget,
  JSONCategory,
  JSONChart,
  JSONClientItem,
  JSONHolding,
  JSONInstitution,
  JSONInvestmentTransaction,
  JSONRecurringLabel,
  JSONRecurringSplit,
  JSONSection,
  JSONSecurity,
  JSONSnapshotData,
  JSONSplitTransaction,
  JSONTransaction,
  RecurringCadence,
  RecurringStatus,
  TransferPairStatus,
} from "./models";

export interface ApiResponse<T = undefined> {
  status: "loading" | "streaming" | "success" | "failed" | "error";
  body?: T;
  message?: string;
}

export interface MaskedUser {
  user_id: string;
  username: string;
}

/** How people sign in, as the sign-in page needs to know before anyone has. */
export interface SsoMode {
  enabled: boolean;
  /** The app's own password sign-in is offered. */
  localLogin: boolean;
}

export interface LoginGetResponse {
  user?: MaskedUser;
  app: { version: string };
  sso: SsoMode;
}

export type LoginPostResponse = MaskedUser;

export interface LoginDeleteResponse {
  /** For a single sign-on session: where the browser goes to sign out of the identity provider too. */
  logoutUrl?: string;
}

export type LinkTokenGetResponse = string;

export interface PublicTokenPostResponse {
  item: JSONClientItem;
}

export interface ApiKeyJSON {
  key_id: string;
  user_id: string;
  name: string;
  key_prefix: string;
  scopes: string[];
  created_at: string;
  last_used_at: string | null;
  revoked_at: string | null;
  expires_at: string | null;
}

export interface AccountsGetResponse {
  items: JSONClientItem[];
  accounts: JSONAccount[];
  holdings: JSONHolding[];
}

export interface AccountPostResponse {
  account_id: string;
}

export type NewAccountGetResponse = { account_id: string; name: string };

export type InstitutionsGetResponse = JSONInstitution[];

export type SecuritiesGetResponse = JSONSecurity[];

export interface ValidateTickerResponse {
  valid: boolean;
  security?: JSONSecurity;
  message?: string;
}

export interface TransactionsGetResponse {
  transactions: JSONTransaction[];
  investmentTransactions: JSONInvestmentTransaction[];
}

export type NewTransactionGetResponse = { transaction_id: string; name: string };

export type NewInvestmentTransactionGetResponse = {
  investment_transaction_id: string;
  name: string;
};

export type SplitTransactionsGetResponse = JSONSplitTransaction[];

export type NewSplitTransactionGetResponse = { split_transaction_id: string };

export type SnapshotsGetResponse = JSONSnapshotData[];

export interface SnapshotPostResponse {
  snapshot_id: string;
  /** The date actually persisted, as an ISO string. The id and the stored date
   *  are both derived from the server's local midnight, so a client that echoed
   *  its own `new LocalDate(input)` into the cache would disagree with the next
   *  sync whenever the browser and the server sit in different zones. */
  date: string;
}

export interface HoldingSnapshotPostResponse {
  snapshot_id: string;
  security_id: string;
  /** The price and value the route stored, so the client's copy matches. */
  institution_price?: number | null;
  institution_value?: number | null;
}

export interface BudgetsGetResponse {
  budgets: JSONBudget[];
  sections: JSONSection[];
  categories: JSONCategory[];
}

export type NewBudgetGetResponse = { budget: JSONBudget };

export type NewSectionGetResponse = { section: JSONSection };

export type NewCategoryGetResponse = { category: JSONCategory };

export type ChartsGetResponse = JSONChart[];

export type NewChartGetResponse = { chart_id: string };

/** `null` until the scheduled refresh has stored at least a year of CPI history. */
export type InflationGetResponse = JSONAverageInflation | null;

export interface TransferPair {
  pair_id: string;
  status: TransferPairStatus;
  transactions: JSONTransaction[];
  /** Bumped on every mutation (confirm/reject/cascade-delete). Lets the FE
   *  reduce over a delta by `updated` instead of replacing its cache
   *  wholesale — same role `updated` plays on transactions/snapshots.
   *  Optional because the FE's optimistic Mark-as-Transfer path mints a pair
   *  locally before the server's `updated` is known. */
  updated?: string | null;
}

export type TransfersGetResponse = TransferPair[];

export interface Recurring {
  recurring_id: string;
  merchant_key: string;
  merchant_name: string;
  cadence: RecurringCadence;
  is_income: boolean;
  status: RecurringStatus;
  transactions: JSONTransaction[];
  /** Default budget/category its transactions take while it's confirmed.
   *  Optional on the client: recurrings cached before this field existed
   *  come back from IndexedDB without it. */
  label?: JSONRecurringLabel;
  /** Splits each charge joining it takes. Optional on the client for the
   *  same reason as `label`. */
  splits?: JSONRecurringSplit[];
  /** Bumped on every mutation (confirm/dismiss/create/auto-attach). Lets
   *  the FE reduce over a delta by `updated` instead of replacing its
   *  cache wholesale — same role `updated` plays on transaction_pairs. */
  updated?: string | null;
}

export type RecurringsGetResponse = Recurring[];

export interface RecurringPostResponse {
  recurring_id: string;
  /** The recurring as it stands after a confirm, create, add, label
   *  change, or a transaction's removal (`DELETE` with `transaction_id`),
   *  members' labels included — the writing tab applies it directly, since
   *  it filters out its own realtime event. None when it no longer shows. */
  recurring?: Recurring;
}

/** Whom an invitation went to: a user, or an email address nobody may have signed in with yet. */
export type SharingInvitee = MaskedUser | { email: string };

export interface SharingInvitation {
  invitation_id: string;
  inviter: MaskedUser;
  /**
   * The user it was sent to. One sent to an email address names the address
   * to the inviter's group, and names the user it reached to that user.
   */
  invitee: SharingInvitee;
  /** When an invitation sent to an email address lapses. One sent to a user never does. */
  expires_at?: string;
}

export interface Sharing {
  /** Everyone in the user's sharing group, the user included. Empty while they share with nobody. */
  members: MaskedUser[];
  /**
   * Unanswered invitations sent to the user or to their email address, or
   * sent by the user or anyone in their group.
   */
  invitations: SharingInvitation[];
}

export type SharingGetResponse = Sharing;

export interface SharingInvitationPostResponse {
  invitation: SharingInvitation;
}
