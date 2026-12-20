// Copies budget's data from Postgres (SOURCE_POSTGRES_URL) into
// hoie-database (TARGET_DATABASE_URL) at the cutover, in one of three modes:
//
//   bun scripts/migrate-from-postgres.ts             the whole copy, the server stopped
//   bun scripts/migrate-from-postgres.ts live STATE  the whole copy, the server still on Postgres
//   bun scripts/migrate-from-postgres.ts sync STATE  then, the server stopped, what changed since
//
// with both URLs set:
//
//   SOURCE_POSTGRES_URL=postgres://budget:...@127.0.0.1:5432/budget \
//   TARGET_DATABASE_URL=database://budget:...@127.0.0.1:5454 \
//   bun scripts/migrate-from-postgres.ts live budget.state
//
// The cutover in two phases, so the server is down only for the sync:
// `budget-server migrate` on a new, empty TARGET_DATABASE_URL (not the
// server, whose jobs would write rows of their own); `live STATE` while the
// server runs on Postgres; stop every copy of the server; `sync STATE`;
// point the server at hoie-database and start it. With no mode the copy is
// the whole cutover: stop every copy of the server before it, so the source
// doesn't change while it is read.
//
// What it copies is read from the target's schema, so it follows the schema:
// every table but those in NEW_SINCE_POSTGRES (a table added after the
// Postgres release goes there, as no source has it), every column but those
// in NEW_COLUMNS_SINCE_POSTGRES (likewise, for a column added to a table
// after the release: the target fills it with its default), parents
// before the tables whose foreign keys point at them. A column that points at its own
// table is written in a second pass. Each value is read from Postgres in a
// form that keeps it exactly: integers and decimals as their digits,
// timestamps to the microsecond, uuids and dates as text, bytea as hex,
// arrays and jsonb as JSON. Postgres is read through a cursor, in one
// REPEATABLE READ transaction, so every table is read as of one moment, a
// large table is neither held in memory nor read again page after page,
// and writes made meanwhile aren't seen. Rows already in the target are
// left as they are, so a run that stopped part way can be run again while
// Postgres hasn't changed.
//
// Then it checks every table: the same number of rows on both sides, and the
// same rows, by a digest of their values that doesn't depend on their order.
//
// `live` also reads each row's xmin, in the same SELECT, so from the same
// snapshot as its values: the id of the transaction that last inserted or
// updated it. Before copying anything it checks that each of the target's
// foreign keys is one in Postgres too (the same columns, to the same table
// and columns, whatever it does on delete): the sync relies on Postgres
// having removed or re-pointed the children of every row it removed. It
// removes an earlier STATE when it starts, and opens STATE.tmp (mode 0600),
// so a path it can't write stops it before it copies. When every table
// matches, and only then, it writes STATE there and renames it into place:
//
//   {"version":1,"schema":"<sha256>","tables":{"<table>":[[<key>,<xmin>],...],...}}
//
// `schema` is a digest of the target's tables, columns, types, nullability,
// primary keys and foreign keys; <key> a row's primary key as a JSON array,
// each value in the form the digest gives it (`canonical` below); <xmin> a
// number. STATE holds every row's key, session ids among them: keep it as
// private as the database, and delete it after the cutover.
//
// `sync`, also in one REPEATABLE READ transaction, reads every row's key and
// xmin. A key STATE doesn't have is new; one whose xmin differs has changed
// (perhaps to the same values); one STATE has and Postgres doesn't was
// removed. It reads the new and changed rows by key and upserts them,
// parents first, then deletes the removed ones, children first, without a
// transaction on the target; a write a unique index or foreign key refuses
// is put aside and tried again until a pass makes no progress, since a
// removal or a later write can free what it needs. Then it checks each
// table: the target has exactly Postgres's keys, and each row it wrote is
// Postgres's. The rows it didn't touch, `live` checked. A failed sync leaves
// the target part way: drop it, make it again, and start again from `live`.
//
// It exits 0 when every table matches; 1 when one doesn't, or a change
// couldn't be applied; 2 when it can't start (settings, arguments, a STATE
// that is missing, invalid, from another schema or can't be written, schemas
// that differ). It changes nothing in Postgres.

import {
  Bound,
  CalendarDate,
  Client,
  type Db,
  DbError,
  Decimal,
  Delete,
  ErrorCode,
  Insert,
  Json,
  json,
  KeyRange,
  PRIMARY,
  Query,
  type Rows,
  Timestamp,
  Update,
  Uuid,
  type Value,
} from "@hoie/database-client";
import type { ast } from "@hoie/database-client";
import { SQL } from "bun";
import { createHash } from "node:crypto";
import { closeSync, fsyncSync, openSync, readFileSync, renameSync, rmSync, writeSync } from "node:fs";

// Tables Postgres had that hoie-database doesn't, on purpose.
export const LEFT_BEHIND: string[] = [];

// Tables added after the Postgres release, which no source has: the copy
// and the sync leave them to the target. Nothing else points at them.
export const NEW_SINCE_POSTGRES: string[] = ["mcp_clients", "mcp_codes"];

// Columns added to a table after the Postgres release, which no source has
// either: the copy, the checks and the sync leave them out, and the target
// fills each with its default, so each must have one (or take null), and
// none may be in a key.
export const NEW_COLUMNS_SINCE_POSTGRES: Record<string, string[]> = {
  recurrings: ["excluded_transaction_ids"],
};

// Rows read from Postgres at a time, and written to hoie-database at a time.
const PAGE = 1000;
const BATCH = 100;
// Keys a sync reads from Postgres, or back from hoie-database, at a time.
const KEYS = 500;

export const STATE_VERSION = 1;

export type SourceRow = Record<string, unknown>;

export interface Source {
  // Runs a statement on Postgres; its rows as objects.
  query(sql: string): Promise<SourceRow[]>;
  // The rows of a statement, `size` at a time.
  pages(sql: string, size: number): AsyncIterable<SourceRow[]>;
}

export interface Output {
  out(line: string): void;
  err(line: string): void;
}

type Table = ast.TableSpec;
type Column = ast.ColumnSpec;
type Type = ast.Type;

const ident = (name: string) => `"${name.replace(/"/g, '""')}"`;

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

// The target's tables that a source has, with the columns it has, in the
// order they are copied.
export function copiedTables(described: Table[]): Table[] {
  return copyOrder(
    described
      .filter((t) => !NEW_SINCE_POSTGRES.includes(t.name))
      .map((t) => {
        const added = NEW_COLUMNS_SINCE_POSTGRES[t.name] ?? [];
        return added.length ? { ...t, columns: t.columns.filter((c) => !added.includes(c.name)) } : t;
      }),
  );
}

// The tables in an order that puts each after the tables its foreign keys
// point at; ties by name, so the order is the same every run.
export function copyOrder(tables: Table[]): Table[] {
  const out: Table[] = [];
  const placed = new Set<string>();
  let left = [...tables].sort((a, b) => (a.name < b.name ? -1 : 1));
  while (left.length) {
    const ready = left.filter((t) => t.foreignKeys.every((fk) => fk.refTable === t.name || placed.has(fk.refTable)));
    if (!ready.length) throw new Error(`the foreign keys of ${left.map((t) => t.name).join(", ")} form a cycle`);
    for (const t of ready) {
      out.push(t);
      placed.add(t.name);
    }
    left = left.filter((t) => !placed.has(t.name));
  }
  return out;
}

// The columns of `table` that point at the table itself: written after
// every row is in.
export function selfReferences(table: Table): string[] {
  return table.foreignKeys.filter((fk) => fk.refTable === table.name).flatMap((fk) => fk.columns);
}

// How a value of this type is read from Postgres, as text where the driver
// would lose something (a bigint's or a decimal's digits, a timestamp's
// microseconds), so that `parse` below rebuilds it exactly.
function sourceForm(c: string, type: Type): string {
  switch (type.kind) {
    case "int":
    case "float":
    case "decimal":
    case "uuid":
    case "json":
      return `${c}::text`;
    case "date":
      return `to_char(${c}, 'YYYY-MM-DD')`;
    case "timestamp":
      return `(extract(epoch FROM ${c}) * 1000000)::numeric(20, 0)::text`;
    case "bytes":
      return `encode(${c}, 'hex')`;
    case "text":
    case "bool":
      return c;
    case "list":
      if (type.of.kind === "list") throw new Error("lists of lists can't be read");
      // Each item as text, the array as JSON.
      return `to_json(${c}::text[])::text`;
  }
}

export function sourceExpression(table: string, column: Column, as = column.name): string {
  try {
    return `${sourceForm(ident(column.name), column.type)} AS ${ident(as)}`;
  } catch (e) {
    throw new Error(`${table}.${column.name}: ${message(e)}`);
  }
}

// A value as sourceForm read it, as the target stores it.
function parse(type: Type, raw: unknown): Value {
  if (raw === null || raw === undefined) return null;
  switch (type.kind) {
    case "int":
      return BigInt(raw as string);
    case "float":
      return Number(raw);
    case "decimal":
      return Decimal.parse(raw as string);
    case "uuid":
      return Uuid.parse(raw as string);
    case "date":
      return CalendarDate.parse(raw as string);
    case "timestamp":
      return new Timestamp(BigInt(raw as string));
    case "bytes":
      return Buffer.from(raw as string, "hex");
    case "json":
      return json(JSON.parse(raw as string));
    case "list":
      return (JSON.parse(raw as string) as unknown[]).map((item) => parse(type.of, item));
    case "bool":
      return Boolean(raw);
    case "text":
      return String(raw);
  }
}

export function targetValue(column: Column, raw: unknown): Value {
  // A NULL array where the column now has none holds no items.
  if ((raw === null || raw === undefined) && column.type.kind === "list" && !column.nullable) return [];
  return parse(column.type, raw);
}

// A decimal's digits without the zeros its scale adds: 1.50 and 1.5 are one
// value.
function decimalText(d: Decimal): string {
  const text = d.toString();
  if (!text.includes(".")) return text === "-0" ? "0" : text;
  const trimmed = text.replace(/0+$/, "").replace(/\.$/, "");
  return trimmed === "-0" ? "0" : trimmed;
}

// A value in one form whichever side it came from, for the digest.
function canonical(value: unknown): unknown {
  if (value === null || value === undefined) return null;
  if (value instanceof Timestamp) return `t${value.micros}`;
  if (value instanceof CalendarDate) return `d${value.toString()}`;
  if (value instanceof Uuid) return `u${value.toString()}`;
  if (value instanceof Decimal) return `m${decimalText(value)}`;
  if (value instanceof Uint8Array) return `b${Buffer.from(value).toString("hex")}`;
  if (typeof value === "bigint" || typeof value === "number") return `n${value}`;
  if (value instanceof Json) return canonical(value.value);
  if (Array.isArray(value)) return value.map(canonical);
  if (typeof value === "object") {
    const entries = Object.entries(value as Record<string, unknown>).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return Object.fromEntries(entries.map(([k, v]) => [k, canonical(v)]));
  }
  return value;
}

// A row's identity across the two runs: its key's values, as the target
// stores them, in the digest's form. The same from a row of Postgres and
// from a row of the target.
export function keyOf(key: unknown[]): string {
  return JSON.stringify(key.map(canonical));
}

// A digest of a table's rows that doesn't depend on their order.
export class Digest {
  #rows: string[] = [];

  add(values: unknown[]): void {
    this.#rows.push(createHash("sha256").update(JSON.stringify(values.map(canonical))).digest("hex"));
  }

  get count(): number {
    return this.#rows.length;
  }

  get value(): string {
    return createHash("sha256").update(this.#rows.sort().join("\n")).digest("hex");
  }
}

// What the source has that the target's schema doesn't, or lacks: either
// would leave data behind or fail the copy, so nothing is copied.
async function compareSchemas(source: Source, tables: Table[]): Promise<string[]> {
  const rows = await source.query(
    "SELECT c.table_name, c.column_name FROM information_schema.columns c JOIN information_schema.tables t USING (table_schema, table_name) WHERE c.table_schema = current_schema() AND t.table_type = 'BASE TABLE'",
  );
  const sourceColumns = new Map<string, Set<string>>();
  for (const r of rows) {
    const table = String(r.table_name);
    if (!sourceColumns.has(table)) sourceColumns.set(table, new Set());
    sourceColumns.get(table)!.add(String(r.column_name));
  }
  const problems: string[] = [];
  for (const name of [...sourceColumns.keys()].sort()) {
    if (!tables.some((t) => t.name === name) && !LEFT_BEHIND.includes(name)) problems.push(`the source has a table ${name} the target doesn't`);
  }
  for (const table of tables) {
    const have = sourceColumns.get(table.name);
    if (!have) {
      problems.push(`the source has no table ${table.name}`);
      continue;
    }
    const want = new Set(table.columns.map((c) => c.name));
    for (const c of [...have].sort()) if (!want.has(c)) problems.push(`the source has a column ${table.name}.${c} the target doesn't`);
    for (const c of [...want].sort()) if (!have.has(c)) problems.push(`the source has no column ${table.name}.${c}`);
  }
  return problems;
}

// A foreign key as the two databases can both say it: its table, the table
// it points at, and its columns paired with theirs.
const foreignKeyShape = (table: string, columns: string[], refTable: string, refColumns: string[]) =>
  JSON.stringify([table, refTable, columns.map((c, i) => [c, refColumns[i] ?? null]).sort(([a], [b]) => (a! < b! ? -1 : 1))]);

// The target's foreign keys that Postgres doesn't have: the same columns, to
// the same table and columns, whatever either does on delete. Without one, a
// removal the sync makes could cascade, or set NULL, in rows it doesn't check.
async function missingForeignKeys(source: Source, tables: Table[]): Promise<string[]> {
  const rows = await source.query(
    `SELECT src.relname AS table_name, ref.relname AS ref_table,
       (SELECT json_agg(a.attname ORDER BY k.i)::text FROM unnest(c.conkey) WITH ORDINALITY AS k(n, i) JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.n) AS columns,
       (SELECT json_agg(a.attname ORDER BY k.i)::text FROM unnest(c.confkey) WITH ORDINALITY AS k(n, i) JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.n) AS ref_columns
     FROM pg_constraint c JOIN pg_class src ON src.oid = c.conrelid JOIN pg_class ref ON ref.oid = c.confrelid
     WHERE c.contype = 'f' AND src.relnamespace = (SELECT oid FROM pg_namespace WHERE nspname = current_schema()) AND ref.relnamespace = src.relnamespace`,
  );
  const have = new Set(rows.map((r) => foreignKeyShape(String(r.table_name), JSON.parse(String(r.columns)), String(r.ref_table), JSON.parse(String(r.ref_columns)))));
  const problems: string[] = [];
  for (const table of tables) {
    for (const fk of table.foreignKeys) {
      const refColumns = fk.refColumns.length ? fk.refColumns : (tables.find((t) => t.name === fk.refTable)?.primaryKey ?? []);
      if (!have.has(foreignKeyShape(table.name, fk.columns, fk.refTable, refColumns))) {
        problems.push(`the source has no foreign key ${table.name}(${fk.columns.join(", ")}) to ${fk.refTable}(${refColumns.join(", ")}) (${fk.name})`);
      }
    }
  }
  return problems;
}

// A digest of what the sync relies on in the target's schema: its tables,
// columns, types, nullability, primary keys and foreign keys.
export function schemaFingerprint(tables: Table[]): string {
  const byName = (a: { name: string }, b: { name: string }) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
  const shape = [...tables].sort(byName).map((t) => ({
    name: t.name,
    columns: t.columns.map((c) => ({ name: c.name, type: c.type, nullable: c.nullable })),
    primaryKey: t.primaryKey,
    foreignKeys: [...t.foreignKeys]
      .sort(byName)
      .map((fk) => ({ name: fk.name, columns: fk.columns, refTable: fk.refTable, refColumns: fk.refColumns, onDelete: fk.onDelete })),
  }));
  return createHash("sha256").update(JSON.stringify(canonical(shape))).digest("hex");
}

// A transaction id as Postgres gives xmin's text.
function xid(raw: unknown): number {
  const n = Number(raw);
  if (typeof raw !== "string" || !Number.isInteger(n) || n < 0 || n > 0xffffffff) throw new Error(`an xmin that isn't a transaction id: ${String(raw)}`);
  return n;
}

// Each row's key and xmin, as `live` read them: all a sync needs of a row.
export class KeyLog {
  readonly keys: string[] = [];
  readonly xmins: number[] = [];

  add(key: string, xmin: unknown): void {
    this.keys.push(key);
    this.xmins.push(xid(xmin));
  }
}

async function copyTable(source: Source, target: Db, table: Table, io: Output, log?: KeyLog): Promise<{ read: number; inserted: number; digest: Digest }> {
  const columns = table.columns;
  const names = columns.map((c) => c.name);
  const deferred = selfReferences(table);
  const key = table.primaryKey.map((k) => names.indexOf(k));
  const later: { key: Value[]; values: Value[] }[] = [];
  const digest = new Digest();
  // No column of a Postgres table can be called xmin.
  const select = `SELECT ${columns.map((c) => sourceExpression(table.name, c)).join(", ")}${log ? ", xmin::text AS xmin" : ""} FROM ${ident(table.name)} ORDER BY ${table.primaryKey.map(ident).join(", ")}`;
  let read = 0;
  let inserted = 0;
  for await (const rows of source.pages(select, PAGE)) {
    for (let start = 0; start < rows.length; start += BATCH) {
      let insert = Insert.into(table.name).columns(names);
      for (const row of rows.slice(start, start + BATCH)) {
        const values = columns.map((c) => targetValue(c, row[c.name]));
        digest.add(values);
        log?.add(keyOf(key.map((i) => values[i])), row.xmin);
        if (deferred.some((c) => values[names.indexOf(c)] !== null)) {
          later.push({ key: table.primaryKey.map((k) => values[names.indexOf(k)]!), values: deferred.map((c) => values[names.indexOf(c)]!) });
          for (const c of deferred) values[names.indexOf(c)] = null;
        }
        insert = insert.values(values);
      }
      inserted += (await target.insert(insert.onConflictDoNothing())).affected;
    }
    read += rows.length;
    if (rows.length === PAGE) io.out(`  ${table.name}: ${read} rows read`);
  }
  for (const { key, values } of later) {
    let update = Update.table(table.name).key(key);
    deferred.forEach((c, i) => (update = update.set(c, values[i]!)));
    await target.update(update);
  }
  return { read, inserted, digest };
}

// The target's rows of `table`, these columns of them (the primary key's
// among them), a page at a time in key order.
async function* targetPages(target: Db, table: Table, names: string[]): AsyncIterable<Rows> {
  let after: Value[] | null = null;
  for (;;) {
    const query = (
      after
        ? Query.table(table.name).range(KeyRange.of(Bound.excluded(after), Bound.Unbounded))
        : Query.table(table.name).range(KeyRange.all())
    )
      .columns(names)
      .limit(PAGE);
    const rows = await target.query(query);
    yield rows;
    if (rows.length < PAGE) return;
    const last = rows.rows[rows.length - 1]!;
    after = table.primaryKey.map((k) => last.get(k) as Value);
  }
}

// The target's rows of `table`, digested as copyTable digests the source's;
// or only their keys, with `names` the primary key.
async function targetDigest(target: Db, table: Table, names = table.columns.map((c) => c.name)): Promise<Digest> {
  const digest = new Digest();
  for await (const rows of targetPages(target, table, names)) for (const row of rows) digest.add(names.map((n) => row.get(n)));
  return digest;
}

export interface Check {
  table: string;
  source: number;
  target: number;
  same: boolean;
}

function report(io: Output, check: Check): void {
  const line = `check ${check.table}: ${check.source} rows in Postgres, ${check.target} in hoie-database, ${check.same ? "the same" : "DIFFERENT"}`;
  if (check.same) io.out(line);
  else io.err(line);
}

// What `live` leaves for the sync: the target's schema, and each table's
// keys and xmins.
export interface Snapshot {
  schema: string;
  logs: Map<string, KeyLog>;
}

// Copies every table, then checks each. True when every table matches.
// `live` also checks the foreign keys and reads what the sync needs.
export async function migrateFromPostgres(source: Source, target: Db, io: Output, live = false): Promise<{ ok: boolean; checks: Check[]; snapshot: Snapshot | null }> {
  const described = await target.describe();
  if (!described.length) throw new Error("the target has no tables: run `budget-server migrate` on it first");
  const tables = copiedTables(described);
  const problems = await compareSchemas(source, tables);
  if (live) problems.push(...(await missingForeignKeys(source, tables)));
  if (problems.length) throw new Error(`the schemas differ, so nothing was copied:\n  - ${problems.join("\n  - ")}`);

  const digests = new Map<string, Digest>();
  const logs = new Map<string, KeyLog>();
  for (const table of tables) {
    const log = live ? new KeyLog() : undefined;
    const { read, inserted, digest } = await copyTable(source, target, table, io, log);
    digests.set(table.name, digest);
    if (log) logs.set(table.name, log);
    io.out(`copied ${table.name}: ${read} rows read, ${inserted} written`);
  }

  const checks: Check[] = [];
  for (const table of tables) {
    const from = digests.get(table.name)!;
    const to = await targetDigest(target, table);
    const check = { table: table.name, source: from.count, target: to.count, same: from.count === to.count && from.value === to.value };
    checks.push(check);
    report(io, check);
  }
  return { ok: checks.every((c) => c.same), checks, snapshot: live ? { schema: schemaFingerprint(described), logs } : null };
}

// write(2) may write less than it was given.
function writeAll(fd: number, text: string): void {
  const bytes = Buffer.from(text);
  for (let at = 0; at < bytes.length; ) at += writeSync(fd, bytes, at);
}

// STATE as `live` writes it. Made before the copy: an earlier run's STATE
// goes, so a run that fails leaves none, and `<path>.tmp` is made, readable
// by its owner only, so a path that can't be written stops the run before it
// copies anything. Renamed over `path` once whole.
export class StateFile {
  readonly #tmp: string;
  #fd: number | null;

  constructor(readonly path: string) {
    this.#tmp = `${path}.tmp`;
    try {
      rmSync(path, { force: true });
      rmSync(this.#tmp, { force: true });
      this.#fd = openSync(this.#tmp, "wx", 0o600);
    } catch (e) {
      throw new Error(`STATE ${path} can't be written (${message(e)})`);
    }
  }

  // A row at a time, so the state is never all in one string.
  write(snapshot: Snapshot): void {
    const fd = this.#fd!;
    let text = `{"version":${STATE_VERSION},"schema":${JSON.stringify(snapshot.schema)},"tables":{`;
    let first = true;
    for (const [name, log] of snapshot.logs) {
      text += `${first ? "" : ","}\n${JSON.stringify(name)}:[`;
      first = false;
      for (let i = 0; i < log.keys.length; i++) {
        text += `${i ? "," : ""}\n[${log.keys[i]},${log.xmins[i]}]`;
        if (text.length >= 1 << 20) {
          writeAll(fd, text);
          text = "";
        }
      }
      text += "]";
    }
    writeAll(fd, `${text}\n}}\n`);
    fsyncSync(fd);
    closeSync(fd);
    this.#fd = null;
    renameSync(this.#tmp, this.path);
  }

  // Once written, `<path>.tmp` is gone already; otherwise it goes now.
  close(): void {
    if (this.#fd !== null) closeSync(this.#fd);
    this.#fd = null;
    rmSync(this.#tmp, { force: true });
  }
}

// STATE as a sync reads it: each table's xmin by key.
export interface State {
  schema: string;
  tables: Map<string, Map<string, number>>;
}

export function readState(path: string): State {
  let text: string;
  try {
    text = readFileSync(path, "utf8");
  } catch (e) {
    throw new Error(`STATE ${path} can't be read (${message(e)}): run live first`);
  }
  const invalid = new Error(`STATE ${path} isn't one live wrote: run live again`);
  let doc: unknown;
  try {
    doc = JSON.parse(text);
  } catch {
    throw invalid;
  }
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) throw invalid;
  const { version, schema, tables } = doc as Record<string, unknown>;
  if (version !== STATE_VERSION) throw new Error(`STATE ${path} is of version ${JSON.stringify(version)}, not ${STATE_VERSION}: run live again`);
  if (typeof schema !== "string" || !tables || typeof tables !== "object" || Array.isArray(tables)) throw invalid;
  const state: State = { schema, tables: new Map() };
  for (const [name, rows] of Object.entries(tables)) {
    if (!Array.isArray(rows)) throw invalid;
    const xmins = new Map<string, number>();
    for (const row of rows) {
      if (!Array.isArray(row) || row.length !== 2 || !Array.isArray(row[0]) || !Number.isInteger(row[1])) throw invalid;
      xmins.set(JSON.stringify(row[0]), row[1]);
    }
    state.tables.set(name, xmins);
  }
  return state;
}

// Sorts a table's rows as Postgres has them now against the keys and xmins
// `live` saw. Takes `before` over: each key seen leaves it, so what is left
// at the end was removed.
export class KeyDiff<T> {
  readonly added: T[] = [];
  readonly changed: T[] = [];
  readonly #before: Map<string, number>;

  constructor(before: Map<string, number>) {
    this.#before = before;
  }

  see(key: string, xmin: number, item: T): void {
    const was = this.#before.get(key);
    if (was === undefined) {
      this.added.push(item);
      return;
    }
    this.#before.delete(key);
    if (was !== xmin) this.changed.push(item);
  }

  // The keys `live` saw that Postgres no longer has. Call once every row is seen.
  removed(): string[] {
    return [...this.#before.keys()];
  }
}

// A string as a Postgres literal: E'...', with backslashes and quotes doubled.
export function textLiteral(text: string): string {
  return `E'${text.replace(/\\/g, "\\\\").replace(/'/g, "''")}'`;
}

// The rows of `table` with these keys, each key given as the text Postgres
// gives its columns. The literals are untyped, so Postgres reads each as its
// column's type, and the primary key's index serves the query.
export function selectByKeys(table: Table, keys: string[][]): string {
  const columns = table.columns.map((c) => sourceExpression(table.name, c)).join(", ");
  const rows = keys.map((key) => `(${key.map(textLiteral).join(", ")})`).join(", ");
  return `SELECT ${columns} FROM ${ident(table.name)} WHERE (${table.primaryKey.map(ident).join(", ")}) IN (${rows})`;
}

// What changed in a table since `live`: the new and changed rows' keys, as
// Postgres's text of their columns; the removed rows' keys; and a digest of
// every key Postgres has now.
interface Changes {
  added: string[][];
  changed: string[][];
  removed: string[];
  keys: Digest;
}

// Reads only the key and xmin of each row, so no wide value is read.
async function changesOf(source: Source, table: Table, before: Map<string, number>): Promise<Changes> {
  const key = table.primaryKey.map((k) => table.columns.find((c) => c.name === k)!);
  const select = `SELECT ${key.map((c, i) => sourceExpression(table.name, c, `k${i}`)).join(", ")}, ${key.map((c, i) => `${ident(c.name)}::text AS "t${i}"`).join(", ")}, xmin::text AS xmin FROM ${ident(table.name)}`;
  const diff = new KeyDiff<string[]>(before);
  const keys = new Digest();
  for await (const rows of source.pages(select, PAGE)) {
    for (const row of rows) {
      const values = key.map((c, i) => targetValue(c, row[`k${i}`]));
      keys.add(values);
      diff.see(keyOf(values), xid(row.xmin), key.map((_, i) => String(row[`t${i}`])));
    }
  }
  return { added: diff.added, changed: diff.changed, removed: diff.removed(), keys };
}

// A sync that stopped while writing: the target is part way.
export class ApplyError extends Error {}

const isConflict = (e: unknown): e is DbError =>
  e instanceof DbError && (e.code === ErrorCode.UniqueViolation || e.code === ErrorCode.ForeignKeyViolation);

// A write a unique index or a foreign key refused, which another write of
// the sync may yet make possible.
interface Refused<T> {
  item: T;
  error: DbError;
}

// Writes the items together; when a unique index or a foreign key refuses
// that, each alone. The items still refused, with why.
async function writeEach<T>(items: T[], write: (items: T[]) => Promise<unknown>): Promise<Refused<T>[]> {
  try {
    await write(items);
    return [];
  } catch (e) {
    if (!isConflict(e)) throw e;
    if (items.length === 1) return [{ item: items[0]!, error: e }];
  }
  const refused: Refused<T>[] = [];
  for (const item of items) {
    try {
      await write([item]);
    } catch (e) {
      if (!isConflict(e)) throw e;
      refused.push({ item, error: e });
    }
  }
  return refused;
}

// Inserts the rows, or, where the key is taken, makes the row there these
// values. Never a delete and an insert, which would cascade to its children.
function upsert(table: Table, rows: Value[][]): Insert {
  const names = table.columns.map((c) => c.name);
  const rest = names.filter((n) => !table.primaryKey.includes(n));
  let insert = Insert.into(table.name).columns(names);
  for (const row of rows) insert = insert.values(row);
  return rest.length ? insert.onConflictUpdate(PRIMARY).updateExcluded(rest) : insert.onConflictDoNothingOn(PRIMARY);
}

const show = (value: unknown) => (typeof value === "string" ? JSON.stringify(value) : String(value));

const rowName = (table: Table, key: Value[]) => `${table.name} (${table.primaryKey.map((k, i) => `${k} ${show(key[i])}`).join(", ")})`;

// The keys of `table`'s rows in the target that are among `wanted`, as the
// target holds them.
async function targetKeys(target: Db, table: Table, wanted: Set<string>): Promise<Value[][]> {
  const found: Value[][] = [];
  for await (const rows of targetPages(target, table, table.primaryKey)) {
    for (const row of rows) {
      const key = table.primaryKey.map((k) => row.get(k) as Value);
      if (wanted.has(keyOf(key))) found.push(key);
    }
  }
  return found;
}

export interface SyncResult {
  ok: boolean;
  checks: Check[];
  added: number;
  changed: number;
  removed: number;
  // Each change the target still refused, by table and key, with why.
  refused: string[];
}

// Applies to the target what changed in Postgres since `live`, then checks
// it. True when every table matches.
export async function syncFromPostgres(source: Source, target: Db, state: State, io: Output): Promise<SyncResult> {
  const described = await target.describe();
  if (!described.length) throw new Error("the target has no tables: run `budget-server migrate` on it first");
  if (schemaFingerprint(described) !== state.schema) throw new Error("STATE is from another schema: run live again");
  const tables = copiedTables(described);
  const problems = [...(await compareSchemas(source, tables)), ...(await missingForeignKeys(source, tables))];
  if (problems.length) throw new Error(`the schemas differ, so nothing was changed:\n  - ${problems.join("\n  - ")}`);
  const missing = tables.filter((t) => !state.tables.has(t.name));
  if (missing.length) throw new Error(`STATE has no rows of ${missing.map((t) => t.name).join(", ")}: run live again`);

  const changes = new Map<string, Changes>();
  for (const table of tables) {
    const c = await changesOf(source, table, state.tables.get(table.name)!);
    changes.set(table.name, c);
    io.out(`sync ${table.name}: ${c.added.length} new, ${c.changed.length} changed, ${c.removed.length} removed`);
  }
  try {
    return await apply(source, target, tables, changes, io);
  } catch (e) {
    throw e instanceof ApplyError ? e : new ApplyError(`the changes couldn't all be applied: ${message(e)}`);
  }
}

async function apply(source: Source, target: Db, tables: Table[], changes: Map<string, Changes>, io: Output): Promise<SyncResult> {
  // The rows upserted: their keys, and a digest of them as Postgres has them.
  const written = new Map<string, { keys: Value[][]; digest: Digest }>();
  // The values of the columns that point at their own table, set at the end.
  const later: { table: Table; key: Value[]; values: Value[] }[] = [];
  const upserts = new Map<string, Refused<Value[]>[]>();
  for (const table of tables) {
    const { added, changed } = changes.get(table.name)!;
    const wanted = [...added, ...changed];
    const names = table.columns.map((c) => c.name);
    const keyAt = table.primaryKey.map((k) => names.indexOf(k));
    const deferred = selfReferences(table).map((c) => names.indexOf(c));
    const done = { keys: [] as Value[][], digest: new Digest() };
    written.set(table.name, done);
    const refused: Refused<Value[]>[] = [];
    for (let at = 0; at < wanted.length; at += KEYS) {
      const rows = (await source.query(selectByKeys(table, wanted.slice(at, at + KEYS)))).map((row) => {
        const values = table.columns.map((c) => targetValue(c, row[c.name]));
        done.digest.add(values);
        const key = keyAt.map((i) => values[i]!);
        done.keys.push(key);
        // Written as NULL, new and changed rows alike, as the copy does.
        if (deferred.some((i) => values[i] !== null)) later.push({ table, key, values: deferred.map((i) => values[i]!) });
        for (const i of deferred) values[i] = null;
        return values;
      });
      for (let start = 0; start < rows.length; start += BATCH) {
        refused.push(...(await writeEach(rows.slice(start, start + BATCH), (batch) => target.insert(upsert(table, batch)))));
      }
    }
    if (refused.length) upserts.set(table.name, refused);
  }

  const deletes = new Map<string, Refused<Value[]>[]>();
  for (const table of [...tables].reverse()) {
    const { removed } = changes.get(table.name)!;
    if (!removed.length) continue;
    const keys = await targetKeys(target, table, new Set(removed));
    const refused: Refused<Value[]>[] = [];
    for (let start = 0; start < keys.length; start += BATCH) {
      refused.push(...(await writeEach(keys.slice(start, start + BATCH), (batch) => target.delete(Delete.rows(Query.table(table.name).keys(batch))))));
    }
    if (refused.length) deletes.set(table.name, refused);
  }

  // What was put aside, again, until a pass changes nothing.
  const retry = async (aside: Map<string, Refused<Value[]>[]>, table: Table, write: (item: Value[]) => Promise<unknown>) => {
    const left = aside.get(table.name);
    if (!left) return false;
    const still: Refused<Value[]>[] = [];
    for (const { item } of left) still.push(...(await writeEach([item], ([one]) => write(one!))));
    if (still.length) aside.set(table.name, still);
    else aside.delete(table.name);
    return still.length < left.length;
  };
  for (let progress = true; progress && (upserts.size || deletes.size); ) {
    progress = false;
    for (const table of tables) if (await retry(upserts, table, (row) => target.insert(upsert(table, [row])))) progress = true;
    for (const table of [...tables].reverse()) if (await retry(deletes, table, (key) => target.delete(Delete.from(table.name).key(key)))) progress = true;
  }
  const refused: string[] = [];
  const why = (e: DbError) => `${e.message}${e.constraint ? ` (${e.constraint})` : ""}`;
  for (const table of tables) {
    const keyAt = table.primaryKey.map((k) => table.columns.findIndex((c) => c.name === k));
    for (const { item, error } of upserts.get(table.name) ?? []) refused.push(`writing ${rowName(table, keyAt.map((i) => item[i]!))}: ${why(error)}`);
    for (const { item, error } of deletes.get(table.name) ?? []) refused.push(`removing ${rowName(table, item)}: ${why(error)}`);
  }
  const counts = (pick: (c: Changes) => number) => [...changes.values()].reduce((n, c) => n + pick(c), 0);
  const totals = { added: counts((c) => c.added.length), changed: counts((c) => c.changed.length), removed: counts((c) => c.removed.length) };
  if (refused.length) return { ok: false, checks: [], ...totals, refused };

  for (const { table, key, values } of later) {
    let update = Update.table(table.name).key(key);
    selfReferences(table).forEach((c, i) => (update = update.set(c, values[i]!)));
    try {
      await target.update(update);
    } catch (e) {
      throw new ApplyError(`writing ${rowName(table, key)}: ${message(e)}`);
    }
  }

  const checks: Check[] = [];
  for (const table of tables) {
    const now = changes.get(table.name)!.keys;
    const there = await targetDigest(target, table, table.primaryKey);
    const { keys, digest } = written.get(table.name)!;
    const names = table.columns.map((c) => c.name);
    const back = new Digest();
    for (let at = 0; at < keys.length; at += KEYS) {
      for (const row of await target.query(Query.table(table.name).keys(keys.slice(at, at + KEYS)).columns(names))) back.add(names.map((n) => row.get(n)));
    }
    const same = now.count === there.count && now.value === there.value && back.count === digest.count && back.value === digest.value;
    const check = { table: table.name, source: now.count, target: there.count, same };
    checks.push(check);
    report(io, check);
  }
  return { ok: checks.every((c) => c.same), checks, ...totals, refused };
}

// A Source over one Postgres connection, inside a transaction the caller
// has begun: each statement's rows come through a cursor of their own.
export function postgresSource(pg: SQL): Source {
  let cursors = 0;
  return {
    query: async (sql) => (await pg.unsafe(sql)) as SourceRow[],
    async *pages(sql, size) {
      const name = `copy_${++cursors}`;
      await pg.unsafe(`DECLARE ${name} NO SCROLL CURSOR FOR ${sql}`);
      try {
        for (;;) {
          const rows = (await pg.unsafe(`FETCH FORWARD ${size} FROM ${name}`)) as SourceRow[];
          if (rows.length) yield [...rows];
          if (rows.length < size) return;
        }
      } finally {
        await pg.unsafe(`CLOSE ${name}`);
      }
    },
  };
}

export const USAGE = "usage: bun scripts/migrate-from-postgres.ts [live STATE | sync STATE]";

export type Mode = { mode: "copy" } | { mode: "live" | "sync"; state: string };

// The mode the arguments ask for; null when they ask for none.
export function parseArguments(args: string[]): Mode | null {
  if (!args.length) return { mode: "copy" };
  const [mode, state, ...rest] = args;
  if ((mode === "live" || mode === "sync") && state && !rest.length) return { mode, state };
  return null;
}

async function main(args: string[]): Promise<number> {
  const run = parseArguments(args);
  if (!run) {
    console.error(USAGE);
    return 2;
  }
  const sourceUrl = process.env.SOURCE_POSTGRES_URL;
  const targetUrl = process.env.TARGET_DATABASE_URL;
  if (!sourceUrl || !targetUrl) {
    console.error("SOURCE_POSTGRES_URL and TARGET_DATABASE_URL must both be set");
    return 2;
  }
  const pg = new SQL(sourceUrl, { max: 1 });
  const target = Client.lazy(targetUrl);
  const io: Output = { out: (l) => console.log(l), err: (l) => console.error(l) };
  let stateFile: StateFile | null = null;
  try {
    const state = run.mode === "sync" ? readState(run.state) : null;
    if (run.mode === "live") stateFile = new StateFile(run.state);
    // One transaction, so every table is read as of the same moment, and
    // the cursors live in it.
    await pg.unsafe("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY");
    if (state) {
      const result = await syncFromPostgres(postgresSource(pg), target, state, io);
      if (result.refused.length) {
        console.error(`${result.refused.length} changes couldn't be applied, so the target is part way:`);
        for (const line of result.refused) console.error(`  - ${line}`);
        return 1;
      }
      if (!result.ok) {
        console.error(`${result.checks.filter((c) => !c.same).length} of ${result.checks.length} tables differ`);
        return 1;
      }
      console.log(`every change copied and the same: ${result.checks.length} tables, ${result.added} new, ${result.changed} changed, ${result.removed} removed`);
      return 0;
    }
    const { ok, checks, snapshot } = await migrateFromPostgres(postgresSource(pg), target, io, run.mode === "live");
    if (!ok) {
      console.error(`${checks.filter((c) => !c.same).length} of ${checks.length} tables differ`);
      return 1;
    }
    if (stateFile) {
      stateFile.write(snapshot!);
      console.log(`state written to ${stateFile.path}`);
    }
    console.log(`every table copied and the same: ${checks.length} tables, ${checks.reduce((n, c) => n + c.target, 0)} rows`);
    return 0;
  } catch (e) {
    console.error(message(e));
    return e instanceof ApplyError ? 1 : 2;
  } finally {
    stateFile?.close();
    await pg.close();
    target.close();
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));
