/**
 * Accounts, securities, holdings, snapshots and sharing groups written
 * straight to the database, and the stored rows read back: for what no
 * endpoint creates, and for asserting what a request stored.
 */
import type { Row } from "../database";
import type { Stack } from "../stack";

/** A row as plain JSON (`stack.db.stored`): a timestamp as text, a decimal as a number, json as stored. */
export type StoredRow = Record<string, unknown>;

const PRIMARY_KEYS: Record<string, string> = {
  accounts: "account_id",
  securities: "security_id",
  holdings: "holding_id",
  snapshots: "snapshot_id",
};

/** Every row of `table` matching `where` (`null` is `IS NULL`), as plain JSON, in primary-key order. */
export const storedRows = async (stack: Stack, table: string, where: Row = {}): Promise<StoredRow[]> =>
  stack.db.stored(table, where, PRIMARY_KEYS[table]);

/** The row of `table` whose primary key is `id`, as plain JSON; `undefined` when there is none. */
export const storedRow = async (stack: Stack, table: string, id: string): Promise<StoredRow | undefined> =>
  (await storedRows(stack, table, { [PRIMARY_KEYS[table]]: id }))[0];

/** Leaves out the columns every write stamps, so rows compare by what was written. */
export const withoutStamps = (row: StoredRow | undefined): StoredRow | undefined => {
  if (!row) return row;
  const { updated: _updated, ...rest } = row;
  return rest;
};

export const softDelete = async (stack: Stack, table: string, id: string): Promise<void> => {
  await stack.db.update(table, { [PRIMARY_KEYS[table]]: id }, { is_deleted: true });
};

/** An account of `user_id`, with the columns no default fills. Returns its id. */
export const seedAccount = async (stack: Stack, user_id: string, account_id: string, row: Row = {}): Promise<string> => {
  await stack.db.insert("accounts", {
    account_id,
    user_id,
    item_id: `item-${account_id}`,
    institution_id: `ins-${account_id}`,
    name: `Account ${account_id}`,
    type: "investment",
    ...row,
  });
  return account_id;
};

export const seedSecurity = async (stack: Stack, security_id: string, row: Row = {}): Promise<string> => {
  await stack.db.insert("securities", { security_id, ...row });
  return security_id;
};

export const seedHolding = async (
  stack: Stack,
  user_id: string,
  account_id: string,
  security_id: string,
  row: Row = {},
): Promise<string> => {
  const holding_id = (row.holding_id as string | undefined) ?? `${account_id}-${security_id}`;
  await stack.db.insert("holdings", { holding_id, user_id, account_id, security_id, ...row });
  return holding_id;
};

/** One snapshot row, of any type; `snapshot_date` and the amounts are written as given. */
export const seedSnapshot = async (stack: Stack, row: Row & { snapshot_id: string; snapshot_type: string; snapshot_date: string }) => {
  await stack.db.insert("snapshots", row);
  return row.snapshot_id;
};

/**
 * `count` account-balance snapshots of one account, one per day back from
 * `lastDay`, ids `<account_id>-<YYYYMMDD>`, balances 1000, 1001, … from the
 * last day back, in one statement.
 */
export const seedAccountSnapshots = async (
  stack: Stack,
  user_id: string,
  account_id: string,
  count: number,
  lastDay = "2026-01-31",
): Promise<void> => {
  const last = new Date(`${lastDay}T00:00:00Z`);
  await stack.db.insertMany(
    "snapshots",
    Array.from({ length: count }, (_, n) => {
      const day = new Date(last.getTime() - n * 86_400_000).toISOString().slice(0, 10);
      return {
        snapshot_id: `${account_id}-${day.replace(/-/g, "")}`,
        user_id,
        snapshot_type: "account_balance",
        snapshot_date: `${day}T00:00:00Z`,
        account_id,
        balances_current: 1000 + n,
        balances_iso_currency_code: "USD",
      };
    }),
  );
};

/** Puts the users in one sharing group, as accepting an invitation does. */
export const shareData = async (stack: Stack, ...user_ids: string[]): Promise<string> => {
  const group_id = crypto.randomUUID();
  for (const user_id of user_ids) await stack.db.insert("sharing_members", { user_id, group_id });
  return group_id;
};

/** Every snapshot row of a security's price, oldest first: its date to the second in UTC, its price as a number. */
export const storedSecuritySnapshots = async (
  stack: Stack,
  security_id: string,
): Promise<{ snapshot_id: string; snapshot_date: string; close_price: number | null }[]> =>
  (
    await stack.db.rows<{ snapshot_id: string; snapshot_date: Date; close_price: string | null }>(
      "snapshots",
      { snapshot_type: "security", security_id },
      "snapshot_date, snapshot_id",
    )
  ).map(({ snapshot_id, snapshot_date, close_price }) => ({
    snapshot_id,
    snapshot_date: snapshot_date.toISOString().slice(0, 19),
    close_price: close_price === null ? null : Number(close_price),
  }));

const pad = (n: number) => String(n).padStart(2, "0");

/** `YYYY-MM-DD` of a date's local day, as `getDateString` gives it. */
export const localDay = (date: Date): string => `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;

/** `YYYYMMDD` of a date's local day, as `getSquashedDateString` gives it. */
export const squashedDay = (date: Date): string => localDay(date).replace(/-/g, "");

/** `new LocalDate(day)`: midnight of a `YYYY-MM-DD` day in the local zone. */
export const localMidnight = (day: string): Date => new Date(`${day}T00:00:00`);
