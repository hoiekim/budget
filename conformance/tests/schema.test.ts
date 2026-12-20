/**
 * The database a server start leaves behind: every table, as the database
 * describes it (columns with their types, nullability and defaults, the
 * primary key, indexes, foreign keys, checks), compared with the schema
 * checked in as `fixtures/schema.json`. After a deliberate schema change,
 * write it again, in the same commit, with
 *
 *   bun conformance/run.ts tests/schema.test.ts --update-schema
 *
 * Types and expressions (defaults, index keys and filters, checks) are
 * written out as text so the fixture reads like a schema; the wording is this
 * file's own (`render`), not the database's.
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import fs from "node:fs";
import path from "node:path";
import { CalendarDate, Decimal, Timestamp, Uuid, type ast } from "@hoie/database-client";
import { REPO_ROOT, UPDATE_SCHEMA, startStack, type Stack } from "../harness";

const FIXTURE = path.join(REPO_ROOT, "conformance", "fixtures", "schema.json");

interface Column {
  name: string;
  type: string;
  nullable: boolean;
  default: string | null;
  autoIncrement: boolean;
}

interface Index {
  name: string;
  keys: string[];
  unique: boolean;
  filter: string | null;
  /** `ordered`, or `full_text <config>` with its weighted fields as the keys. */
  kind: string;
}

interface ForeignKey {
  name: string;
  columns: string[];
  refTable: string;
  refColumns: string[];
  onDelete: string;
}

interface Table {
  name: string;
  columns: Column[];
  primaryKey: string[];
  indexes: Index[];
  foreignKeys: ForeignKey[];
  checks: { name: string; expr: string }[];
  volatile: boolean;
}

interface Schema {
  tables: Table[];
}

// ------------------------------------------------------------------ text

const typeText = (type: ast.Type): string => {
  switch (type.kind) {
    case "decimal":
      return type.precision === null ? "decimal" : `decimal(${type.precision}, ${type.scale})`;
    case "list":
      return `list(${typeText(type.of)})`;
    default:
      return type.kind;
  }
};

const quote = (text: string): string => `'${text.replace(/'/g, "''")}'`;

const valueText = (value: ast.ExprNode & { kind: "value" }): string => {
  const wire = value.value;
  switch (wire.kind) {
    case "null":
      return "NULL";
    case "bool":
    case "int":
    case "float":
      return String(wire.value);
    case "decimal":
      return new Decimal(wire.mantissa, wire.scale).toString();
    case "text":
      return quote(wire.value);
    case "bytes":
      return `'\\x${Buffer.from(wire.value).toString("hex")}'`;
    case "uuid":
      return `${quote(new Uuid(wire.value).toString())}::uuid`;
    case "timestamp":
      return `${quote(new Timestamp(wire.micros).toISOString())}::timestamp`;
    case "date":
      return `${quote(new CalendarDate(wire.days).toString())}::date`;
    case "json":
      return `${quote(wire.text)}::json`;
    case "list":
      return `[${wire.items.map((item) => valueText({ kind: "value", value: item })).join(", ")}]`;
  }
};

const CMP: Record<ast.CmpOp, string> = {
  eq: "=",
  ne: "<>",
  lt: "<",
  le: "<=",
  gt: ">",
  ge: ">=",
  is_distinct_from: "IS DISTINCT FROM",
  is_not_distinct_from: "IS NOT DISTINCT FROM",
};
const ARITH: Record<ast.ArithOp, string> = { add: "+", sub: "-", mul: "*", div: "/", mod: "%" };

/** Kinds that read as one word, needing no parentheses inside another expression. */
const ATOMS = new Set(["value", "column", "excluded", "old", "depth", "rank", "call", "cast", "list", "agg", "case", "subquery", "param"]);

/** An expression as SQL-like text. */
const render = (node: ast.ExprNode): string => {
  switch (node.kind) {
    case "value":
      return valueText(node);
    case "column":
      return node.table ? `${node.table}.${node.name}` : node.name;
    case "excluded":
      return `excluded.${node.name}`;
    case "old":
      return `old.${node.name}`;
    case "depth":
      return "depth()";
    case "rank":
      return "rank()";
    case "not":
      return `NOT ${inner(node.expr)}`;
    case "and":
      return node.parts.map(inner).join(" AND ");
    case "or":
      return node.parts.map(inner).join(" OR ");
    case "cmp":
      return `${inner(node.left)} ${CMP[node.op]} ${inner(node.right)}`;
    case "is_null":
      return `${inner(node.expr)} IS ${node.negated ? "NOT " : ""}NULL`;
    case "in":
      return `${inner(node.expr)} ${node.negated ? "NOT " : ""}IN ${inner(node.list)}`;
    case "like":
      return `${inner(node.expr)} ${node.negated ? "NOT " : ""}${node.caseInsensitive ? "ILIKE" : "LIKE"} ${inner(node.pattern)}`;
    case "arith":
      return `${inner(node.left)} ${ARITH[node.op]} ${inner(node.right)}`;
    case "neg":
      return `-${inner(node.expr)}`;
    case "call":
      return `${node.func}(${node.args.map(render).join(", ")})`;
    case "case":
      return `CASE ${node.branches.map(({ when, then }) => `WHEN ${render(when)} THEN ${render(then)}`).join(" ")}${node.otherwise ? ` ELSE ${render(node.otherwise)}` : ""} END`;
    case "cast":
      return `${node.lenient ? "TRY_CAST" : "CAST"}(${render(node.expr)} AS ${typeText(node.to)})`;
    case "list":
      return `[${node.items.map(render).join(", ")}]`;
    case "agg":
      return `${node.func}(${node.distinct ? "DISTINCT " : ""}${node.arg ? render(node.arg) : "*"})${node.filter ? ` FILTER (WHERE ${render(node.filter)})` : ""}`;
    case "subquery":
      return `${node.subquery}(${JSON.stringify(node.query, (_, value) => (typeof value === "bigint" ? String(value) : value))})`;
    case "param":
      return `$${node.n}`;
  }
};

/** `expr` as text inside another expression: in parentheses unless it reads as one word. */
const inner = (expr: ast.ExprNode): string => (ATOMS.has(expr.kind) ? render(expr) : `(${render(expr)})`);

const byName = <T extends { name: string }>(items: T[]): T[] => [...items].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));

/** A table as the fixture holds it. Columns keep their order; indexes, keys and checks go by name. */
const tableOf = (spec: ast.TableSpec): Table => ({
  name: spec.name,
  columns: spec.columns.map((column) => ({
    name: column.name,
    type: typeText(column.type),
    nullable: column.nullable,
    default: column.default ? render(column.default) : null,
    autoIncrement: column.autoIncrement,
  })),
  primaryKey: [...spec.primaryKey],
  indexes: byName(
    spec.indexes.map((index) => ({
      name: index.name,
      keys:
        index.index.kind === "full_text"
          ? index.index.fields.map(({ expr, weight }) => `${render(expr)} WEIGHT ${weight}`)
          : index.keys.map(({ expr, desc, each }) => `${each ? `EACH ${inner(expr)}` : render(expr)}${desc ? " DESC" : ""}`),
      unique: index.unique,
      filter: index.filter ? render(index.filter) : null,
      kind: index.index.kind === "full_text" ? `full_text ${index.index.config}` : "ordered",
    })),
  ),
  foreignKeys: byName(
    spec.foreignKeys.map((key) => ({
      name: key.name,
      columns: [...key.columns],
      refTable: key.refTable,
      refColumns: [...key.refColumns],
      onDelete: key.onDelete,
    })),
  ),
  checks: byName(spec.checks.map((check) => ({ name: check.name, expr: render(check.expr) }))),
  volatile: spec.volatile,
});

/** Every table, by name (bytewise). */
const readSchema = async (stack: Stack): Promise<Schema> => ({ tables: byName((await stack.db.client.describe()).map(tableOf)) });

// ----------------------------------------------------------------- tests

let stack: Stack;
let actual: Schema;
let expected: Schema;

beforeAll(async () => {
  stack = await startStack();
  actual = await readSchema(stack);
  if (UPDATE_SCHEMA) fs.writeFileSync(FIXTURE, `${JSON.stringify(actual, null, 2)}\n`);
  expected = JSON.parse(fs.readFileSync(FIXTURE, "utf8"));
});
afterAll(() => stack?.stop());

/** For each table, `pick` of it: one assertion per aspect, with the table named in a failure. */
const each = <T>(schema: Schema, pick: (table: Table) => T): [string, T][] => schema.tables.map((table) => [table.name, pick(table)]);

describe("the schema a server start creates", () => {
  test("has the tables the fixture names", () => {
    expect(actual.tables.map((table) => table.name)).toEqual(expected.tables.map((table) => table.name));
  });

  test("has the same columns, in the same order, of the same types, nullability and defaults", () => {
    expect(each(actual, (table) => table.columns)).toEqual(each(expected, (table) => table.columns));
  });

  test("has the same primary keys", () => {
    expect(each(actual, (table) => table.primaryKey)).toEqual(each(expected, (table) => table.primaryKey));
  });

  test("has the same indexes", () => {
    expect(each(actual, (table) => table.indexes)).toEqual(each(expected, (table) => table.indexes));
  });

  test("has the same foreign keys", () => {
    expect(each(actual, (table) => table.foreignKeys)).toEqual(each(expected, (table) => table.foreignKeys));
  });

  test("has the same checks, and the same tables whose rows need not survive a restart", () => {
    expect(each(actual, (table) => [table.checks, table.volatile])).toEqual(each(expected, (table) => [table.checks, table.volatile]));
  });

  // The second start finds every table there and runs the column migration
  // over it: it must accept each column's type as it is and add nothing.
  test("is left as it is by a restart", async () => {
    await stack.restart();
    expect(await readSchema(stack)).toEqual(expected);
  });
});
