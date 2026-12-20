// rescue-dismissed-recurrings.ts
//
// One-off rescue for the "Mark as Non-Recurring" bug: brings back the
// confirmed recurrings that button dismissed whole when it was meant to take
// one transaction out of them.
//
// Background
// ----------
// On a transaction's detail page, "Mark as Non-Recurring" sat under a
// confirmed recurring and called `DELETE /api/recurrings?id=<recurring_id>`,
// the route "Dismiss Suggestion" uses. That sets the whole recurring to
// `status = 'dismissed'`: every other transaction in the group stopped being
// recurring with it, the client evicted the recurring from its cache, and the
// detection job took the dismissal as the user's "this merchant doesn't
// recur" and stopped collecting its charges. The fix sends the transaction
// along (`DELETE /api/recurrings?id=…&transaction_id=…`): only that one
// leaves, into the recurring's `excluded_transaction_ids`, so detection never
// puts it back.
//
// A dismissal leaves the row as it was apart from `status` and `updated`:
// its `transaction_ids`, default label and splits are still there, and its
// transactions kept their labels. So the group comes back by setting
// `status` back to `confirmed`.
//
// What it can't know is which dismissed rows the button made. "Dismiss
// Suggestion" dismisses a suggestion on purpose, and the row keeps no record
// of the status it had before. So it writes only the recurrings named with
// `--recurring`, after the maintainer has picked them from its listing. The
// listing shows what tells the two apart: only a confirmed recurring could be
// dismissed by the bug, and confirming one starts its default label from its
// members' confirmed labels ("default label" below); a suggestion gets one
// only if the user set it by hand. Members are counted too: detection
// suggests a merchant from three charges on, while "Mark as Recurring" makes
// a confirmed one from a single charge.
//
// What it writes, for each named recurring
// ----------------------------------------
// - `status = 'confirmed'`, `updated = now()`: the next delta sync brings it
//   back to every client (they evicted it on the dismissal), and the next
//   detection run collects the charges it missed while dismissed, labeling
//   them with its default.
// - `transaction_ids` without the members another active recurring took
//   while this one was dismissed (a transaction is in at most one active
//   recurring), and without each `--non-recurring` transaction: the one the
//   user meant to take out when they pressed the button. Those go into
//   `excluded_transaction_ids`, as the fixed button does.
// No transaction's label is touched.
//
// How to run (the maintainer runs this on prod; never run blind)
// --------------------------------------------------------------
// DATABASE_URL is budget's own, as the server is given it. Deploy the fix
// first: its start adds `excluded_transaction_ids`, which this script writes
// and refuses to run without, and until it is deployed the button keeps
// dismissing whole recurrings.
// 1. List every dismissed recurring, most recently dismissed first, and pick
//    the ones the bug dismissed:
//      DATABASE_URL=database://<database>:<password>@<host>:5454 \
//        bun scripts/rescue-dismissed-recurrings.ts
// 2. Preview what each would become, naming every recurring to bring back
//    and, if known, the transaction the user meant to take out of it:
//      … bun scripts/rescue-dismissed-recurrings.ts \
//        --recurring <recurring_id> [--recurring <recurring_id> …] \
//        [--non-recurring <transaction_id> …]
// 3. Run step 2 again with `--apply`: in one transaction, the database's
//    only writer while it runs, it plans again, writes, checks every
//    rescued recurring reads back confirmed with its planned members and
//    that none of those is in another active recurring, and rolls
//    everything back if one doesn't.
//
// Idempotency: a named recurring that is no longer dismissed (rescued
// already, or confirmed again by hand) is reported and left alone, and a
// `--non-recurring` transaction already among its exclusions counts as taken
// out. So running it again writes nothing. No application code is added or
// changed by this script.
//
// It exits 0 when it is done (or, without `--apply`, has listed or planned);
// 1 when a named recurring can't be rescued or the check after writing
// fails, with nothing written; 2 when it can't start (settings, arguments,
// a schema without the fix).

import { all, Client, col, type Db, KeyRange, now, Query, type ReadValue, Timestamp, Update, Uuid } from "@hoie/database-client";

export const USAGE =
  "usage: DATABASE_URL=database://<database>:<password>@<host>:5454 bun scripts/rescue-dismissed-recurrings.ts [--recurring <recurring_id>]… [--non-recurring <transaction_id>]… [--apply]";

export interface Output {
  out(line: string): void;
  err(line: string): void;
}

/** A dismissed recurring as the listing shows it. */
export interface Dismissed {
  recurringId: string;
  ownerId: string;
  username: string | null;
  merchantName: string;
  cadence: string;
  isIncome: boolean;
  dismissedAt: Timestamp | null;
  members: string[];
  liveMembers: string[];
  /** Members another active recurring of the owner holds now. */
  heldElsewhere: string[];
  hasDefaultLabel: boolean;
  splits: number;
}

/** What a named recurring becomes. */
export interface Plan {
  recurring: Dismissed;
  /** Its `transaction_ids` once rescued. */
  keep: string[];
  /** Its `excluded_transaction_ids` once rescued. */
  excluded: string[];
  /** The `--non-recurring` transactions it takes out. */
  takenOut: string[];
}

/** A named recurring left alone: no longer dismissed. */
export interface Skipped {
  recurringId: string;
  status: string;
}

export interface Arguments {
  apply: boolean;
  recurringIds: string[];
  nonRecurring: string[];
}

const live = () => col("is_deleted").isNotTrue();

const text = (value: ReadValue): string | null => (value === null ? null : String(value));
const ids = (value: ReadValue): string[] => (Array.isArray(value) ? value.map(String) : []);
const plural = (n: number, noun: string) => `${n} ${noun}${n === 1 ? "" : "s"}`;

/** Reads the arguments, or answers why it can't. */
export function parse(argv: string[]): Arguments | string {
  const args: Arguments = { apply: false, recurringIds: [], nonRecurring: [] };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === "--apply") {
      args.apply = true;
      continue;
    }
    if (arg !== "--recurring" && arg !== "--non-recurring") return `unknown argument ${arg}`;
    const value = argv[++i];
    if (value === undefined || value.startsWith("--")) return `${arg} needs a value`;
    if (arg === "--recurring") {
      // Kept in the form the database gives ids (lowercase), so an id typed
      // in capitals still finds its row and counts once.
      let id: string;
      try {
        id = Uuid.parse(value).toString();
      } catch {
        return `--recurring ${value} is not a recurring id (a UUID)`;
      }
      if (!args.recurringIds.includes(id)) args.recurringIds.push(id);
    } else if (!args.nonRecurring.includes(value)) {
      args.nonRecurring.push(value);
    }
  }
  if (args.recurringIds.length === 0 && (args.apply || args.nonRecurring.length > 0)) {
    return `${args.apply ? "--apply" : "--non-recurring"} needs the recurrings to rescue, each named with --recurring`;
  }
  return args;
}

/**
 * The live dismissed recurrings: those `recurringIds` names, or every one,
 * most recently dismissed first.
 */
export async function dismissed(db: Db, recurringIds?: string[]): Promise<Dismissed[]> {
  const base = recurringIds
    ? Query.table("recurrings").keys(recurringIds.map((id) => [Uuid.parse(id)]))
    : Query.table("recurrings").whole();
  const rows = await db.query(
    base
      .filter(all([live(), col("status").eq("dismissed")]))
      .columns(["recurring_id", "user_id", "merchant_name", "cadence", "is_income", "updated", "transaction_ids", "label_budget_id", "label_category_id", "splits"]),
  );
  const found: Dismissed[] = [];
  for (const row of rows) {
    const owner = row.get("user_id") as Uuid;
    const recurringId = String(row.get("recurring_id"));
    const members = ids(row.get("transaction_ids"));
    const splits = row.get("splits");
    found.push({
      recurringId,
      ownerId: owner.toString(),
      username: await username(db, owner),
      merchantName: String(row.get("merchant_name")),
      cadence: String(row.get("cadence")),
      isIncome: row.get("is_income") === true,
      dismissedAt: row.get("updated") as Timestamp | null,
      members,
      liveMembers: await liveTransactions(db, owner, members),
      heldElsewhere: await heldElsewhere(db, owner, recurringId, members),
      hasDefaultLabel: row.get("label_budget_id") !== null || row.get("label_category_id") !== null,
      splits: Array.isArray(splits) ? splits.length : 0,
    });
  }
  const at = (d: Dismissed) => d.dismissedAt?.micros ?? -1n;
  return found.sort((a, b) => (at(a) === at(b) ? (a.recurringId < b.recurringId ? -1 : 1) : at(a) > at(b) ? -1 : 1));
}

async function username(db: Db, owner: Uuid): Promise<string | null> {
  const row = await db.queryOpt(Query.table("users").key([owner]).columns(["username"]));
  return row && text(row.get("username"));
}

/** Those of `transactionIds` that are live transactions of `owner`, in that order. */
async function liveTransactions(db: Db, owner: Uuid, transactionIds: string[]): Promise<string[]> {
  if (transactionIds.length === 0) return [];
  const rows = await db.query(
    Query.table("transactions")
      .keys([...new Set(transactionIds)].map((id) => [id]))
      .filter(all([col("user_id").eq(owner), live()]))
      .columns(["transaction_id"]),
  );
  const found = new Set([...rows].map((row) => String(row.get("transaction_id"))));
  return transactionIds.filter((id) => found.has(id));
}

/** Those of `transactionIds` that another live, not dismissed recurring of `owner` holds. */
async function heldElsewhere(db: Db, owner: Uuid, recurringId: string, transactionIds: string[]): Promise<string[]> {
  if (transactionIds.length === 0) return [];
  const rows = await db.query(
    Query.table("recurrings")
      .index("idx_recurrings_user_id_updated", KeyRange.eq([owner]))
      .filter(all([live(), col("status").ne("dismissed"), col("recurring_id").ne(Uuid.parse(recurringId)), col("transaction_ids").listOverlaps(transactionIds)]))
      .columns(["transaction_ids"]),
  );
  const held = new Set([...rows].flatMap((row) => ids(row.get("transaction_ids"))));
  return transactionIds.filter((id) => held.has(id));
}

export type Planned = { plans: Plan[]; skipped: Skipped[] } | { refusal: string };

/**
 * What each named recurring becomes, or why one can't be rescued: it is
 * missing or deleted, a `--non-recurring` transaction is in none of them, or
 * it would keep no live member.
 */
export async function plan(db: Db, args: Arguments): Promise<Planned> {
  const found = new Map((await dismissed(db, args.recurringIds)).map((d) => [d.recurringId, d]));
  const skipped: Skipped[] = [];
  const excludedBefore = new Map<string, string[]>();
  for (const id of args.recurringIds) {
    const row = await db.queryOpt(Query.table("recurrings").key([Uuid.parse(id)]).columns(["status", "is_deleted", "excluded_transaction_ids"]));
    if (!row || row.get("is_deleted") === true) return { refusal: `recurring ${id} is missing or deleted: nothing to rescue` };
    excludedBefore.set(id, ids(row.get("excluded_transaction_ids")));
    if (!found.has(id)) skipped.push({ recurringId: id, status: String(row.get("status")) });
  }
  for (const tx of args.nonRecurring) {
    const named = args.recurringIds.some((id) => found.get(id)?.members.includes(tx) || excludedBefore.get(id)!.includes(tx));
    if (!named) return { refusal: `--non-recurring ${tx} is in none of the recurrings named` };
  }
  const plans: Plan[] = [];
  for (const id of args.recurringIds) {
    const recurring = found.get(id);
    if (!recurring) continue;
    const takenOut = recurring.members.filter((tx) => args.nonRecurring.includes(tx));
    const keep = recurring.members.filter((tx) => !takenOut.includes(tx) && !recurring.heldElsewhere.includes(tx));
    if (!keep.some((tx) => recurring.liveMembers.includes(tx))) {
      return { refusal: `recurring ${id} (${recurring.merchantName}) would keep no live member: nothing to rescue` };
    }
    const excluded = [...excludedBefore.get(id)!];
    for (const tx of takenOut) if (!excluded.includes(tx)) excluded.push(tx);
    plans.push({ recurring, keep, excluded, takenOut });
  }
  return { plans, skipped };
}

/** Rescues each planned recurring: answers how many rows it wrote. */
export async function rescue(db: Db, plans: Plan[]): Promise<number> {
  let written = 0;
  for (const p of plans) {
    const row = Query.table("recurrings")
      .key([Uuid.parse(p.recurring.recurringId)])
      .filter(all([live(), col("status").eq("dismissed")]));
    const result = await db.update(
      Update.rows(row).set("status", "confirmed").set("transaction_ids", p.keep).set("excluded_transaction_ids", p.excluded).set("updated", now()),
    );
    written += result.affected;
  }
  return written;
}

/** What is wrong with the rescued recurrings as they now read, if anything. */
export async function check(db: Db, plans: Plan[]): Promise<string[]> {
  const problems: string[] = [];
  for (const p of plans) {
    const id = p.recurring.recurringId;
    const row = await db.queryOpt(Query.table("recurrings").key([Uuid.parse(id)]).columns(["status", "is_deleted", "transaction_ids"]));
    if (!row || row.get("is_deleted") === true || row.get("status") !== "confirmed") {
      problems.push(`recurring ${id} is not a live confirmed recurring`);
      continue;
    }
    if (JSON.stringify(ids(row.get("transaction_ids"))) !== JSON.stringify(p.keep)) problems.push(`recurring ${id} does not hold the planned members`);
    const held = await heldElsewhere(db, Uuid.parse(p.recurring.ownerId), id, p.keep);
    if (held.length > 0) problems.push(`recurring ${id} shares ${held.join(", ")} with another active recurring`);
  }
  return problems;
}

const describe = (d: Dismissed) =>
  [
    `  ${d.recurringId}`,
    d.username ?? d.ownerId,
    d.merchantName,
    `${d.cadence} ${d.isIncome ? "income" : "expense"}`,
    `dismissed ${d.dismissedAt ? d.dismissedAt.toDate().toISOString() : "-"}`,
    `members ${d.liveMembers.length} live of ${d.members.length}`,
    `held elsewhere ${d.heldElsewhere.length}`,
    d.hasDefaultLabel ? "default label" : "no default label",
    plural(d.splits, "default split"),
  ].join("  ");

function listCandidates(output: Output, rows: Dismissed[]) {
  output.out(`Step 0 — dismissed recurrings, most recently dismissed first: ${plural(rows.length, "row")}`);
  for (const row of rows) output.out(describe(row));
  output.out("Name the ones \"Mark as Non-Recurring\" dismissed with --recurring <recurring_id> to preview their rescue; nothing was written.");
}

function listPlans(output: Output, plans: Plan[], skipped: Skipped[]) {
  output.out(`Step 1 — the recurrings to bring back as confirmed: ${plural(plans.length, "row")}`);
  for (const p of plans) {
    output.out(describe(p.recurring));
    output.out(`    keeps ${p.keep.join(", ")}`);
    if (p.recurring.heldElsewhere.length > 0) output.out(`    leaves to the recurrings now holding them ${p.recurring.heldElsewhere.join(", ")}`);
    if (p.takenOut.length > 0) output.out(`    takes out as non-recurring ${p.takenOut.join(", ")}`);
  }
  for (const s of skipped) output.out(`  ${s.recurringId}  left alone: it is ${s.status}, not dismissed`);
}

/**
 * Lists the dismissed recurrings or, given `--recurring`, plans their rescue
 * and with `--apply` writes it, all in one transaction; a refusal or a
 * failed check writes nothing. Answers the exit code.
 */
export async function run(client: Client, args: Arguments, output: Output): Promise<number> {
  const recurrings = await client.read((tx) => tx.describeTable("recurrings"));
  if (!recurrings?.columns.some((c) => c.name === "excluded_transaction_ids")) {
    output.err("recurrings has no excluded_transaction_ids column: deploy the fix first (the server's start adds it)");
    return 2;
  }
  if (args.recurringIds.length === 0) {
    listCandidates(output, await client.read((tx) => dismissed(tx)));
    return 0;
  }

  class Refused extends Error {
    constructor(readonly reason: string) {
      super(reason);
    }
  }
  const work = async (tx: Db) => {
    const planned = await plan(tx, args);
    if ("refusal" in planned) throw new Refused(planned.refusal);
    if (!args.apply) return { ...planned, written: 0 };
    const written = await rescue(tx, planned.plans);
    const problems = await check(tx, planned.plans);
    if (problems.length > 0) throw new Refused(`the check after writing failed: ${problems.join("; ")}`);
    return { ...planned, written };
  };
  try {
    const { plans, skipped, written } = args.apply ? await client.exclusive(work) : await client.read(work);
    listPlans(output, plans, skipped);
    if (!args.apply) {
      output.out("Preview only: nothing was written. Run again with --apply to bring the recurrings above back.");
      return 0;
    }
    output.out(`Step 2 — brought back ${plural(written, "recurring")}`);
    output.out("Step 3 — checked: each reads back confirmed with the members above, none of them in another active recurring");
    return 0;
  } catch (e) {
    if (!(e instanceof Refused)) throw e;
    output.err(`${e.reason}${args.apply ? ": rolled back, nothing written" : ""}`);
    return 1;
  }
}

/** The script, given its arguments and DATABASE_URL: answers the exit code. */
export async function main(argv: string[], url: string | undefined, output: Output = { out: console.log, err: console.error }): Promise<number> {
  const args = parse(argv);
  if (typeof args === "string") {
    output.err(args);
    output.err(USAGE);
    return 2;
  }
  if (!url) {
    output.err("DATABASE_URL is not set");
    output.err(USAGE);
    return 2;
  }
  let client: Client;
  try {
    client = await Client.connect(url);
  } catch (e) {
    output.err(`can't connect to DATABASE_URL: ${e instanceof Error ? e.message : String(e)}`);
    return 2;
  }
  try {
    return await run(client, args, output);
  } finally {
    client.close();
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2), process.env.DATABASE_URL));
