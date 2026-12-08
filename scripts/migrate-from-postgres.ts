// Copies budget's data from Postgres (SOURCE_POSTGRES_URL) into
// hoie-database (TARGET_DATABASE_URL), once, at the cutover.
//
//   SOURCE_POSTGRES_URL=postgres://budget:...@127.0.0.1:5432/budget \
//   TARGET_DATABASE_URL=database://budget:...@127.0.0.1:5454 \
//   bun scripts/migrate-from-postgres.ts
//
// The target's schema must be in place and its tables empty: run
// `budget-server migrate` on TARGET_DATABASE_URL first, and not the server,
// whose jobs would write rows of their own. Stop every copy of the server
// before: the source must not change while it is read.
//
// What it copies is read from the target's schema, so it follows the schema
// without a list of its own: every table, every column, parents before the
// tables whose foreign keys point at them. A column that points at its own
// table is written in a second pass. Each value is read from Postgres in a
// form that keeps it exactly: integers and decimals as their digits,
// timestamps to the microsecond, uuids and dates as text, bytea as hex,
// arrays and jsonb as JSON. Postgres is read through a cursor, in one
// transaction, so a large table is neither held in memory nor read again
// page after page. Rows already in the target are left as they are, so a
// run that stopped part way can be run again.
//
// Then it checks every table: the same number of rows on both sides, and the
// same rows, by a digest of their values that doesn't depend on their order.
// It exits 0 when every table matches, 1 when one doesn't, 2 when it can't
// start, and changes nothing in Postgres.

import {
  Bound,
  CalendarDate,
  Client,
  type Db,
  Decimal,
  Insert,
  Json,
  json,
  KeyRange,
  Query,
  Timestamp,
  Update,
  Uuid,
  type Value,
} from "@hoie/database-client";
import type { ast } from "@hoie/database-client";
import { SQL } from "bun";
import { createHash } from "node:crypto";

// Tables Postgres had that hoie-database doesn't, on purpose.
export const LEFT_BEHIND: string[] = [];

// Rows read from Postgres at a time, and written to hoie-database at a time.
const PAGE = 1000;
const BATCH = 100;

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

export function sourceExpression(table: string, column: Column): string {
  const c = ident(column.name);
  try {
    return `${sourceForm(c, column.type)} AS ${c}`;
  } catch (e) {
    throw new Error(`${table}.${column.name}: ${e instanceof Error ? e.message : String(e)}`);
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

async function copyTable(source: Source, target: Db, table: Table, io: Output): Promise<{ read: number; inserted: number; digest: Digest }> {
  const columns = table.columns;
  const names = columns.map((c) => c.name);
  const deferred = selfReferences(table);
  const later: { key: Value[]; values: Value[] }[] = [];
  const digest = new Digest();
  const select = `SELECT ${columns.map((c) => sourceExpression(table.name, c)).join(", ")} FROM ${ident(table.name)} ORDER BY ${table.primaryKey.map(ident).join(", ")}`;
  let read = 0;
  let inserted = 0;
  for await (const rows of source.pages(select, PAGE)) {
    for (let start = 0; start < rows.length; start += BATCH) {
      let insert = Insert.into(table.name).columns(names);
      for (const row of rows.slice(start, start + BATCH)) {
        const values = columns.map((c) => targetValue(c, row[c.name]));
        digest.add(values);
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

// The target's rows of `table`, digested as copyTable digests the source's,
// read a page at a time in key order.
async function targetDigest(target: Db, table: Table): Promise<Digest> {
  const digest = new Digest();
  const names = table.columns.map((c) => c.name);
  let after: Value[] | null = null;
  for (;;) {
    let query = Query.table(table.name).columns(names).limit(PAGE);
    if (after) query = query.range(KeyRange.of(Bound.excluded(after), Bound.Unbounded));
    const rows = await target.query(query);
    for (const row of rows) digest.add(names.map((n) => row.get(n)));
    if (rows.length < PAGE) return digest;
    const last = rows.rows[rows.length - 1]!;
    after = table.primaryKey.map((k) => last.get(k) as Value);
  }
}

export interface Check {
  table: string;
  source: number;
  target: number;
  same: boolean;
}

// Copies every table, then checks each. True when every table matches.
export async function migrateFromPostgres(source: Source, target: Db, io: Output): Promise<{ ok: boolean; checks: Check[] }> {
  const described = await target.describe();
  if (!described.length) throw new Error("the target has no tables: run `budget-server migrate` on it first");
  const tables = copyOrder(described);
  const problems = await compareSchemas(source, tables);
  if (problems.length) throw new Error(`the schemas differ, so nothing was copied:\n  - ${problems.join("\n  - ")}`);

  const digests = new Map<string, Digest>();
  for (const table of tables) {
    const { read, inserted, digest } = await copyTable(source, target, table, io);
    digests.set(table.name, digest);
    io.out(`copied ${table.name}: ${read} rows read, ${inserted} written`);
  }

  const checks: Check[] = [];
  for (const table of tables) {
    const from = digests.get(table.name)!;
    const to = await targetDigest(target, table);
    const check = { table: table.name, source: from.count, target: to.count, same: from.count === to.count && from.value === to.value };
    checks.push(check);
    const line = `check ${table.name}: ${check.source} rows in Postgres, ${check.target} in hoie-database, ${check.same ? "the same" : "DIFFERENT"}`;
    if (check.same) io.out(line);
    else io.err(line);
  }
  return { ok: checks.every((c) => c.same), checks };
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

async function main(): Promise<number> {
  const sourceUrl = process.env.SOURCE_POSTGRES_URL;
  const targetUrl = process.env.TARGET_DATABASE_URL;
  if (!sourceUrl || !targetUrl) {
    console.error("SOURCE_POSTGRES_URL and TARGET_DATABASE_URL must both be set");
    return 2;
  }
  const pg = new SQL(sourceUrl, { max: 1 });
  const target = Client.lazy(targetUrl);
  const io: Output = { out: (l) => console.log(l), err: (l) => console.error(l) };
  try {
    // One transaction, so every table is read as of the same moment, and
    // the cursors live in it.
    await pg.unsafe("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY");
    const { ok, checks } = await migrateFromPostgres(postgresSource(pg), target, io);
    if (!ok) {
      console.error(`${checks.filter((c) => !c.same).length} of ${checks.length} tables differ`);
      return 1;
    }
    console.log(`every table copied and the same: ${checks.length} tables, ${checks.reduce((n, c) => n + c.target, 0)} rows`);
    return 0;
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    return 2;
  } finally {
    await pg.close();
    target.close();
  }
}

if (import.meta.main) process.exit(await main());
