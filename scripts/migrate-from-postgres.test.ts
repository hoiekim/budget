// The copy the cutover runs (scripts/migrate-from-postgres.ts): whole, or
// `live` and then `sync`.
//
// The pure parts are tested here on their own. The copy itself runs against
// a Postgres made from scripts/postgres-schema.sql (TEST_POSTGRES_URL, a
// URL whose user may create databases) and a hoie-database
// (TEST_DATABASE_URL, the administrator's URL), whose schema the server
// binary makes (`budget-server migrate`; BUDGET_SERVER_BIN, default
// target/debug/budget-server). Without both URLs those tests are skipped.
// Each database they make has a name of its own, and is dropped after.

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import {
  CalendarDate,
  Client,
  ColumnDef,
  Decimal,
  Insert,
  json,
  Query,
  TableDef,
  Timestamp,
  Type,
  Update,
  Uuid,
  type ast,
  type Db,
  type Value,
} from "@hoie/database-client";
import { SQL } from "bun";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  copiedTables,
  copyOrder,
  Digest,
  KeyDiff,
  KeyLog,
  keyOf,
  migrateFromPostgres,
  parseArguments,
  readState,
  schemaFingerprint,
  selectByKeys,
  selfReferences,
  sourceExpression,
  StateFile,
  STATE_VERSION,
  targetValue,
  textLiteral,
  USAGE,
  type Output,
  type Source,
  type SourceRow,
} from "./migrate-from-postgres";

const ROOT = path.resolve(import.meta.dir, "..");
const SCRIPT = path.join(ROOT, "scripts", "migrate-from-postgres.ts");

type Table = ast.TableSpec;
type Column = ast.ColumnSpec;

const column = (name: string, type: ast.Type, nullable = true): Column => ({ name, type, nullable, default: null, autoIncrement: false });

const table = (name: string, refs: string[] = [], columns: Column[] = [column("id", { kind: "uuid" }, false)]): Table => ({
  name,
  columns,
  primaryKey: ["id"],
  indexes: [],
  foreignKeys: refs.map((ref) => ({ name: `${name}_${ref}_fkey`, columns: [`${ref}_id`], refTable: ref, refColumns: ["id"], onDelete: "restrict" })),
  checks: [],
  volatile: false,
});

const quiet = (): Output & { lines: string[]; errors: string[] } => {
  const lines: string[] = [];
  const errors: string[] = [];
  return { lines, errors, out: (l) => lines.push(l), err: (l) => errors.push(l) };
};

describe("copyOrder", () => {
  test("puts each table after the tables it points at, ties by name", () => {
    const tables = [table("transactions", ["accounts", "users"]), table("users"), table("accounts", ["users"]), table("budgets", ["users"])];
    expect(copyOrder(tables).map((t) => t.name)).toEqual(["users", "accounts", "budgets", "transactions"]);
  });

  test("a table pointing at itself goes in, and the pointing column waits", () => {
    const tree = table("categories", ["categories"]);
    expect(copyOrder([tree]).map((t) => t.name)).toEqual(["categories"]);
    expect(selfReferences(tree)).toEqual(["categories_id"]);
    expect(selfReferences(table("users"))).toEqual([]);
  });

  test("leaves out the tables added since the Postgres release, which no source has", () => {
    const described = [table("mcp_codes", ["mcp_clients", "users"]), table("users"), table("mcp_clients"), table("accounts", ["users"])];
    expect(copiedTables(described).map((t) => t.name)).toEqual(["users", "accounts"]);
  });

  test("leaves out the columns added since the Postgres release, which no source has", () => {
    const columns = [column("id", { kind: "uuid" }, false), column("merchant_key", { kind: "text" }, false), column("excluded_transaction_ids", { kind: "text" }, false)];
    const recurrings = table("recurrings", [], columns);
    const users = table("users");
    const [copiedRecurrings, copiedUsers] = copiedTables([users, recurrings]);
    expect(copiedRecurrings!.columns.map((c) => c.name)).toEqual(["id", "merchant_key"]);
    expect(copiedUsers).toBe(users);
    // The target's description stays as it was.
    expect(recurrings.columns.map((c) => c.name)).toEqual(["id", "merchant_key", "excluded_transaction_ids"]);
  });

  test("refuses tables whose keys form a cycle", () => {
    expect(() => copyOrder([table("a", ["b"]), table("b", ["a"])])).toThrow("the foreign keys of a, b form a cycle");
  });
});

describe("sourceExpression", () => {
  test("reads each type in the form that keeps it", () => {
    const read = (type: ast.Type) => sourceExpression("t", column("c", type));
    expect(read({ kind: "decimal", precision: 15, scale: 2 })).toBe(`"c"::text AS "c"`);
    expect(read({ kind: "int" })).toBe(`"c"::text AS "c"`);
    expect(read({ kind: "date" })).toBe(`to_char("c", 'YYYY-MM-DD') AS "c"`);
    expect(read({ kind: "timestamp" })).toBe(`(extract(epoch FROM "c") * 1000000)::numeric(20, 0)::text AS "c"`);
    expect(read({ kind: "list", of: { kind: "text" } })).toBe(`to_json("c"::text[])::text AS "c"`);
    expect(read({ kind: "text" })).toBe(`"c" AS "c"`);
    expect(sourceExpression("t", column(`we"ird`, { kind: "bool" }))).toBe(`"we""ird" AS "we""ird"`);
  });

  test("names the column it can't read", () => {
    expect(() => sourceExpression("t", column("c", { kind: "list", of: { kind: "list", of: { kind: "int" } } }))).toThrow(
      "t.c: lists of lists can't be read",
    );
  });
});

describe("targetValue", () => {
  test("rebuilds each value exactly", () => {
    const value = (type: ast.Type, raw: unknown) => targetValue(column("c", type), raw);
    expect(value({ kind: "int" }, "9007199254740993")).toBe(9007199254740993n);
    expect(value({ kind: "float" }, "0.30000000000000004")).toBe(0.30000000000000004);
    expect(String(value({ kind: "decimal", precision: 15, scale: 2 }, "-1234.50"))).toBe("-1234.50");
    expect(String(value({ kind: "uuid" }, "6f1c8f5e-1c2b-4d3a-9e8f-0a1b2c3d4e5f"))).toBe("6f1c8f5e-1c2b-4d3a-9e8f-0a1b2c3d4e5f");
    expect(String(value({ kind: "date" }, "2024-02-29"))).toBe("2024-02-29");
    expect((value({ kind: "timestamp" }, "1709251199123456") as Timestamp).micros).toBe(1709251199123456n);
    expect(value({ kind: "bytes" }, "00ff")).toEqual(Buffer.from([0, 255]));
    expect(value({ kind: "json" }, `{"b":1,"a":[1.5,null]}`)).toEqual(json({ b: 1, a: [1.5, null] }));
    expect(value({ kind: "list", of: { kind: "text" } }, `["a","b,c"]`)).toEqual(["a", "b,c"]);
    expect(value({ kind: "bool" }, false)).toBe(false);
    expect(value({ kind: "text" }, "é")).toBe("é");
    expect(value({ kind: "text" }, null)).toBeNull();
  });

  test("a NULL array where the column takes none is an empty list", () => {
    expect(targetValue(column("c", { kind: "list", of: { kind: "text" } }, false), null)).toEqual([]);
    expect(targetValue(column("c", { kind: "list", of: { kind: "text" } }, true), null)).toBeNull();
  });
});

describe("Digest", () => {
  const digest = (rows: unknown[][]) => {
    const d = new Digest();
    for (const row of rows) d.add(row);
    return d;
  };

  test("doesn't depend on the rows' order", () => {
    const a = digest([[1n, "x"], [2n, "y"]]);
    const b = digest([[2n, "y"], [1n, "x"]]);
    expect(a.count).toBe(2);
    expect(a.value).toBe(b.value);
  });

  test("reads a decimal's value, not its scale, and json whatever its key order", () => {
    expect(digest([[Decimal.parse("1.50"), json({ a: 1, b: 2 })]]).value).toBe(digest([[Decimal.parse("1.5"), json({ b: 2, a: 1 })]]).value);
    expect(digest([[Decimal.parse("-0.00")]]).value).toBe(digest([[Decimal.parse("0")]]).value);
  });

  test("tells different values apart, and kinds that print alike", () => {
    expect(digest([[1n]]).value).not.toBe(digest([[2n]]).value);
    expect(digest([["1"]]).value).not.toBe(digest([[1n]]).value);
    expect(digest([[CalendarDate.parse("2024-01-01")]]).value).not.toBe(digest([["2024-01-01"]]).value);
    expect(digest([[new Timestamp(1n)]]).value).not.toBe(digest([[new Timestamp(2n)]]).value);
    expect(digest([[null]]).value).not.toBe(digest([[""]]).value);
  });
});

describe("keyOf", () => {
  test("names a row the same from Postgres's values and from the target's", () => {
    const id = "6f1c8f5e-1c2b-4d3a-9e8f-0a1b2c3d4e5f";
    expect(keyOf([Uuid.parse(id), 7n])).toBe(keyOf([Uuid.parse(id), 7]));
    expect(keyOf([Uuid.parse(id)])).toBe(`["u${id}"]`);
    expect(keyOf(["7"])).not.toBe(keyOf([7n]));
    expect(keyOf(["a", "b"])).not.toBe(keyOf(["a,b"]));
  });
});

describe("KeyDiff", () => {
  test("sorts the rows Postgres has now into new, changed and removed", () => {
    const diff = new KeyDiff<string>(
      new Map([
        ["a", 10],
        ["b", 11],
        ["c", 12],
      ]),
    );
    diff.see("a", 10, "row a");
    diff.see("b", 99, "row b");
    diff.see("d", 10, "row d");
    expect({ added: diff.added, changed: diff.changed, removed: diff.removed() }).toEqual({ added: ["row d"], changed: ["row b"], removed: ["c"] });
  });

  test("an xmin from before the one live saw is a change too", () => {
    const diff = new KeyDiff<string>(new Map([["a", 4_000_000_000]]));
    diff.see("a", 3, "row a");
    expect({ added: diff.added, changed: diff.changed, removed: diff.removed() }).toEqual({ added: [], changed: ["row a"], removed: [] });
  });
});

describe("textLiteral", () => {
  test("doubles backslashes and quotes, and nothing else", () => {
    expect(textLiteral("plain")).toBe("E'plain'");
    expect(textLiteral("it's")).toBe("E'it''s'");
    expect(textLiteral("a\\b")).toBe("E'a\\\\b'");
    expect(textLiteral("\\'")).toBe("E'\\\\'''");
    expect(textLiteral(`é"\n`)).toBe(`E'é"\n'`);
    expect(textLiteral("")).toBe("E''");
  });

  test("reads rows by key, each key's columns as literals", () => {
    const pairs: Table = { ...table("pairs"), primaryKey: ["a", "b"], columns: [column("a", { kind: "int" }, false), column("b", { kind: "text" }, false)] };
    expect(selectByKeys(pairs, [["1", "x'y"], ["2", "\\"]])).toBe(
      `SELECT "a"::text AS "a", "b" AS "b" FROM "pairs" WHERE ("a", "b") IN ((E'1', E'x''y'), (E'2', E'\\\\'))`,
    );
  });
});

describe("parseArguments", () => {
  test("no arguments are the whole copy; live and sync each take STATE and nothing else", () => {
    expect(parseArguments([])).toEqual({ mode: "copy" });
    expect(parseArguments(["live", "a.state"])).toEqual({ mode: "live", state: "a.state" });
    expect(parseArguments(["sync", "a.state"])).toEqual({ mode: "sync", state: "a.state" });
    for (const args of [["live"], ["sync"], ["sync", ""], ["sync", "a", "b"], ["copy"], ["nope", "a.state"], ["a.state"]]) {
      expect({ args, mode: parseArguments(args) }).toEqual({ args, mode: null });
    }
  });
});

describe("schemaFingerprint", () => {
  test("follows the tables, columns, keys and foreign keys, not the order of the tables", () => {
    const tables = [table("users"), table("accounts", ["users"])];
    const fingerprint = schemaFingerprint(tables);
    expect(schemaFingerprint([...tables].reverse())).toBe(fingerprint);
    const nullable = { ...tables[0]!, columns: [column("id", { kind: "uuid" }, true)] };
    expect(schemaFingerprint([nullable, tables[1]!])).not.toBe(fingerprint);
    const cascade = { ...tables[1]!, foreignKeys: tables[1]!.foreignKeys.map((fk) => ({ ...fk, onDelete: "cascade" as const })) };
    expect(schemaFingerprint([tables[0]!, cascade])).not.toBe(fingerprint);
    expect(schemaFingerprint([...tables, table("budgets", ["users"])])).not.toBe(fingerprint);
  });
});

describe("STATE", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "copy-state-test-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));

  test("is written for its owner alone, and read back key for key", () => {
    const users = new KeyLog();
    users.add(keyOf([Uuid.parse("6f1c8f5e-1c2b-4d3a-9e8f-0a1b2c3d4e5f")]), "4294967295");
    users.add(keyOf([`é'"\\`]), "3");
    const file = path.join(dir, "state");
    const out = new StateFile(file);
    expect(statSync(`${file}.tmp`).mode & 0o777).toBe(0o600);
    out.write({ schema: "abc", logs: new Map([["users", users], ["empty", new KeyLog()]]) });
    out.close();
    expect(statSync(file).mode & 0o777).toBe(0o600);
    expect(existsSync(`${file}.tmp`)).toBe(false);
    expect(JSON.parse(readFileSync(file, "utf8"))).toEqual({
      version: STATE_VERSION,
      schema: "abc",
      tables: { users: [[["u6f1c8f5e-1c2b-4d3a-9e8f-0a1b2c3d4e5f"], 4294967295], [[`é'"\\`], 3]], empty: [] },
    });
    const state = readState(file);
    expect(state.schema).toBe("abc");
    expect([...state.tables.get("users")!]).toEqual(users.keys.map((k, i) => [k, users.xmins[i]!]));
    expect(state.tables.get("empty")!.size).toBe(0);
  });

  test("made before the copy: an earlier STATE goes, and one never written leaves nothing", () => {
    const file = path.join(dir, "earlier");
    writeFileSync(file, "an earlier run's");
    new StateFile(file).close();
    expect({ state: existsSync(file), tmp: existsSync(`${file}.tmp`) }).toEqual({ state: false, tmp: false });
    expect(() => new StateFile(path.join(dir, "missing", "state"))).toThrow(`STATE ${path.join(dir, "missing", "state")} can't be written (`);
  });

  test("an xmin that isn't a transaction id is refused", () => {
    expect(() => new KeyLog().add("[]", "-1")).toThrow("an xmin that isn't a transaction id: -1");
    expect(() => new KeyLog().add("[]", 5)).toThrow("an xmin that isn't a transaction id: 5");
  });

  test("one that is missing, isn't JSON, is of another version or of another shape is refused", () => {
    const file = path.join(dir, "bad");
    expect(() => readState(path.join(dir, "none"))).toThrow(`STATE ${path.join(dir, "none")} can't be read`);
    for (const text of ["{", "null", "[]", `{"version":1,"schema":"x","tables":{"users":[["a",1]]}}`, `{"version":1,"schema":"x","tables":{"users":[[[],1.5]]}}`]) {
      writeFileSync(file, text);
      expect(() => readState(file)).toThrow(`STATE ${file} isn't one live wrote: run live again`);
    }
    writeFileSync(file, `{"version":2,"schema":"x","tables":{}}`);
    expect(() => readState(file)).toThrow(`STATE ${file} is of version 2, not 1: run live again`);
  });
});

// ---------------------------------------------------------------------------
// Against both databases.

const POSTGRES_URL = process.env.TEST_POSTGRES_URL;
const DATABASE_URL = process.env.TEST_DATABASE_URL;
const SERVER = process.env.BUDGET_SERVER_BIN ? path.resolve(process.env.BUDGET_SERVER_BIN) : path.join(ROOT, "target", "debug", "budget-server");

const suffix = `${Date.now().toString(36)}${Math.floor(Math.random() * 1e6).toString(36)}`;
const NAME = `copy_test_${suffix}`;

const urlFor = (admin: string, database: string, password?: string): string => {
  const url = new URL(admin);
  if (url.protocol === "postgres:" || url.protocol === "postgresql:") {
    url.pathname = `/${database}`;
    return url.toString();
  }
  // database://<database>:<password>@host:port
  return `database://${database}:${password}@${url.host}`;
};

const run = async (cmd: string[], env: Record<string, string>) => {
  const child = Bun.spawn({ cmd, cwd: ROOT, env: { PATH: process.env.PATH ?? "", HOME: process.env.HOME ?? "", ...env }, stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  return { stdout, stderr, code };
};

const migrate = (url: string) => run([SERVER, "migrate"], { DATABASE_URL: url });

const copy = (source: string, target: string) => run([process.execPath, SCRIPT], { SOURCE_POSTGRES_URL: source, TARGET_DATABASE_URL: target });

// Two rows for every table: the first with every column set, the second
// with every nullable column NULL. Each value is one that is easy to lose:
// an integer past 2^53, a decimal ending in zero, a timestamp's
// microseconds, a leap day, text with quotes, commas and non-ASCII, nested
// json, a list with an empty item.
interface Seeded {
  sql: string; // how Postgres is given it
  // A jsonb parameter takes the value itself: Bun sends its JSON.
  param: unknown;
  value: Value; // what hoie-database should hold
}

function seed(c: Column, row: number, maxLength: number | null): Seeded {
  if (row === 1 && c.nullable) {
    const cast = seed(c, 0, maxLength).sql;
    return { sql: cast, param: null, value: null };
  }
  const type = c.type;
  switch (type.kind) {
    case "uuid": {
      const id = crypto.randomUUID();
      return { sql: "$::uuid", param: id, value: Uuid.parse(id) };
    }
    case "text": {
      const text = `é'",✓${row}`.slice(0, maxLength ?? undefined);
      return { sql: "$::text", param: text, value: text };
    }
    case "decimal": {
      const scale = type.scale ?? 2;
      const digits = row === 0 ? `1234.${"5".padEnd(scale, "0")}` : `-0.${"0".repeat(Math.max(scale - 1, 0))}1`;
      const text = scale === 0 ? (row === 0 ? "1234" : "-1") : digits;
      return { sql: "$::numeric", param: text, value: Decimal.parse(text) };
    }
    case "int": {
      const text = row === 0 ? "9007199254740993" : "-42";
      return { sql: "$::bigint", param: text, value: BigInt(text) };
    }
    case "float": {
      const n = row === 0 ? 0.30000000000000004 : -1e-7;
      return { sql: "$::float8", param: String(n), value: n };
    }
    case "bool":
      return { sql: "$::boolean", param: String(row === 0), value: row === 0 };
    case "date": {
      const text = row === 0 ? "2024-02-29" : "1999-12-31";
      return { sql: "$::date", param: text, value: CalendarDate.parse(text) };
    }
    case "timestamp": {
      const micros = row === 0 ? 1709251199123456n : 946684799999999n;
      return { sql: "'epoch'::timestamptz + $::bigint * interval '1 microsecond'", param: String(micros), value: new Timestamp(micros) };
    }
    case "json": {
      const doc = row === 0 ? { b: 1, a: [1.5, "x", null], nested: { "é": "✓" } } : { k: "v" };
      return { sql: "$::jsonb", param: doc, value: json(doc) };
    }
    case "list": {
      const items = row === 0 ? ["a", "b,c", `"q"`, "", "é"] : [];
      return {
        sql: "CASE WHEN $::jsonb IS NULL THEN NULL ELSE ARRAY(SELECT jsonb_array_elements_text($::jsonb)) END",
        param: items,
        value: items,
      };
    }
    case "bytes": {
      const bytes = Buffer.from([0, 1, 254, 255, row]);
      return { sql: "decode($, 'hex')", param: bytes.toString("hex"), value: bytes };
    }
  }
}

const ROWS = 2;

// A Postgres database of its own, made from scripts/postgres-schema.sql.
async function makeSource(pgAdmin: SQL, name: string): Promise<SQL> {
  await pgAdmin.unsafe(`CREATE DATABASE "${name}"`);
  const url = urlFor(POSTGRES_URL!, name);
  // The schema on a connection of its own: it would leave its session settings behind.
  const loader = new SQL(url, { max: 1 });
  try {
    await loader.unsafe(readFileSync(path.join(ROOT, "scripts", "postgres-schema.sql"), "utf8"));
  } finally {
    await loader.close();
  }
  return new SQL(url, { max: 1 });
}

// Each column's character limit, by `table.column`.
async function limits(pg: SQL): Promise<Map<string, number | null>> {
  const lengths = new Map<string, number | null>();
  for (const r of await pg.unsafe(
    "SELECT table_name, column_name, character_maximum_length FROM information_schema.columns WHERE table_schema = current_schema()",
  )) {
    lengths.set(`${r.table_name}.${r.column_name}`, r.character_maximum_length ?? null);
  }
  return lengths;
}

// Inserts one row into Postgres, as seeded.
async function insertSeeded(pg: SQL, t: Table, seeded: Seeded[]): Promise<void> {
  let n = 0;
  const params: unknown[] = [];
  const exprs = seeded.map((s) =>
    s.sql.replace(/\$/g, () => {
      params.push(s.param);
      return `$${++n}`;
    }),
  );
  await pg.unsafe(`INSERT INTO "${t.name}" (${t.columns.map((c) => `"${c.name}"`).join(", ")}) VALUES (${exprs.join(", ")})`, params);
}

// Seeds ROWS rows into every table; what each table should then hold, as
// hoie values in column order.
async function seedTables(pg: SQL, tables: Table[]): Promise<Map<string, Value[][]>> {
  const lengths = await limits(pg);
  // Parents first, so each foreign key can name a row already in.
  const keys = new Map<string, Value[][]>();
  for (const t of tables) {
    const rows: Value[][] = [];
    for (let row = 0; row < ROWS; row++) {
      const seeded = t.columns.map((c) => seed(c, row, lengths.get(`${t.name}.${c.name}`) ?? null));
      for (const fk of t.foreignKeys) {
        fk.columns.forEach((name, k) => {
          const i = t.columns.findIndex((c) => c.name === name);
          if (seeded[i]!.param === null) return;
          const parent = tables.find((p) => p.name === fk.refTable)!;
          const refColumn = fk.refColumns[k] ?? parent.primaryKey[k]!;
          // Each row points at the parent's row of its own number, so rows
          // that are unique per parent stay unique.
          const parentRow = keys.get(fk.refTable)![row]!;
          const v = parentRow[parent.columns.findIndex((c) => c.name === refColumn)]!;
          seeded[i] = { ...seeded[i]!, param: String(v), value: v };
        });
      }
      await insertSeeded(pg, t, seeded);
      rows.push(seeded.map((s) => s.value));
    }
    keys.set(t.name, rows);
  }
  return keys;
}

describe.skipIf(!POSTGRES_URL || !DATABASE_URL)("a copy from Postgres", () => {
  const sourceUrl = POSTGRES_URL ? urlFor(POSTGRES_URL, NAME) : "";
  const password = crypto.randomUUID();
  const targetUrl = DATABASE_URL ? urlFor(DATABASE_URL, NAME, password) : "";
  let pgAdmin: SQL;
  let pg: SQL;
  let admin: Client;
  let target: Client;
  let tables: Table[] = [];
  // What each table should hold, as hoie values in column order.
  const expected = new Map<string, Value[][]>();

  beforeAll(async () => {
    if (!existsSync(SERVER)) throw new Error(`no server binary at ${SERVER}: build it first (cargo build -p budget-server)`);
    pgAdmin = new SQL(POSTGRES_URL!, { max: 1 });
    pg = await makeSource(pgAdmin, NAME);

    admin = Client.lazy(DATABASE_URL!);
    await admin.admin.createDatabase(NAME, password);
    const migrated = await migrate(targetUrl);
    expect(migrated.stderr).toBe("");
    expect(migrated.code).toBe(0);
    target = Client.lazy(targetUrl);
    tables = copiedTables(await target.describe());

    for (const [name, rows] of await seedTables(pg, tables)) expected.set(name, rows);
  }, 120_000);

  afterAll(async () => {
    target?.close();
    await admin?.admin.dropDatabaseIfExists(NAME).catch(() => {});
    admin?.close();
    await pg?.close();
    await pgAdmin?.unsafe(`DROP DATABASE IF EXISTS "${NAME}" WITH (FORCE)`).catch(() => {});
    await pgAdmin?.close();
  });

  const holds = async (db: Db, t: Table): Promise<Digest> => {
    const d = new Digest();
    const names = t.columns.map((c) => c.name);
    for (const row of await db.query(Query.table(t.name).whole().columns(names))) d.add(names.map((n) => row.get(n)));
    return d;
  };

  test("the schema has every table the server makes, each seeded", () => {
    expect(tables.length).toBeGreaterThan(20);
    expect(tables.map((t) => t.name)).toContain("transactions");
    for (const t of tables) expect(expected.get(t.name)?.length).toBe(ROWS);
  });

  test("copies every table, value for value, and says so", async () => {
    const { stdout, stderr, code } = await copy(sourceUrl, targetUrl);
    expect(stderr).toBe("");
    expect(code).toBe(0);
    const lines = stdout.trim().split("\n");
    for (const t of tables) {
      expect(lines).toContain(`copied ${t.name}: ${ROWS} rows read, ${ROWS} written`);
      expect(lines).toContain(`check ${t.name}: ${ROWS} rows in Postgres, ${ROWS} in hoie-database, the same`);
    }
    expect(lines.at(-1)).toBe(`every table copied and the same: ${tables.length} tables, ${tables.length * ROWS} rows`);
    // Against the values seeded, not only against Postgres read back.
    for (const t of tables) {
      const want = new Digest();
      for (const row of expected.get(t.name)!) want.add(row);
      expect({ table: t.name, digest: (await holds(target, t)).value }).toEqual({ table: t.name, digest: want.value });
    }
    // A column added since the Postgres release takes the target's default.
    const excluded = (await target.query(Query.table("recurrings").whole().columns(["excluded_transaction_ids"]))).objects();
    expect(excluded).toEqual(Array.from({ length: ROWS }, () => ({ excluded_transaction_ids: [] })));
  }, 60_000);

  test("a second run writes nothing and still finds every table the same", async () => {
    const { stdout, code } = await copy(sourceUrl, targetUrl);
    expect(code).toBe(0);
    for (const t of tables) expect(stdout).toContain(`copied ${t.name}: ${ROWS} rows read, 0 written`);
  }, 60_000);

  test("the server finds nothing to change in the copy", async () => {
    const { stdout, stderr, code } = await migrate(targetUrl);
    expect({ stdout, stderr, code }).toEqual({ stdout: "the schema is up to date\n", stderr: "", code: 0 });
  });

  test("a row that differs is reported, and the run exits 1", async () => {
    const t = tables.find((x) => x.columns.some((c) => c.type.kind === "text" && !x.primaryKey.includes(c.name)))!;
    const c = t.columns.find((x) => x.type.kind === "text" && !t.primaryKey.includes(x.name))!;
    const row = expected.get(t.name)![0]!;
    const key = t.primaryKey.map((k) => row[t.columns.findIndex((x) => x.name === k)]!);
    await target.update(Update.table(t.name).key(key).set(c.name, "changed"));
    try {
      const { stderr, code } = await copy(sourceUrl, targetUrl);
      expect(code).toBe(1);
      expect(stderr).toContain(`check ${t.name}: ${ROWS} rows in Postgres, ${ROWS} in hoie-database, DIFFERENT`);
      expect(stderr.trim().split("\n").at(-1)).toBe(`1 of ${tables.length} tables differ`);
    } finally {
      await target.update(Update.table(t.name).key(key).set(c.name, row[t.columns.indexOf(c)]!));
    }
  }, 60_000);

  test("a target without the schema is refused, and the run exits 2", async () => {
    const empty = `${NAME}_empty`;
    const emptyPassword = crypto.randomUUID();
    await admin.admin.createDatabase(empty, emptyPassword);
    try {
      const { stderr, code } = await copy(sourceUrl, urlFor(DATABASE_URL!, empty, emptyPassword));
      expect({ stderr, code }).toEqual({ stderr: "the target has no tables: run `budget-server migrate` on it first\n", code: 2 });
    } finally {
      await admin.admin.dropDatabaseIfExists(empty);
    }
  });

  test("schemas that differ stop it before anything is copied", async () => {
    const columns: SourceRow[] = await pg.unsafe(
      "SELECT c.table_name, c.column_name FROM information_schema.columns c JOIN information_schema.tables t USING (table_schema, table_name) WHERE c.table_schema = current_schema() AND t.table_type = 'BASE TABLE'",
    );
    const source = (rows: SourceRow[]): Source => ({
      query: async () => rows,
      async *pages() {
        throw new Error("nothing should be read");
      },
    });
    const io = quiet();
    const extra = [...columns, { table_name: "users", column_name: "nickname" }, { table_name: "old_table", column_name: "id" }];
    await expect(migrateFromPostgres(source(extra), target, io)).rejects.toThrow(
      "the schemas differ, so nothing was copied:\n  - the source has a table old_table the target doesn't\n  - the source has a column users.nickname the target doesn't",
    );
    const missing = columns.filter((r) => !(r.table_name === "users" && r.column_name === "username"));
    await expect(migrateFromPostgres(source(missing), target, io)).rejects.toThrow("the source has no column users.username");
    expect(io.lines).toEqual([]);
  });

  test("missing settings are refused, and the run exits 2", async () => {
    const { stderr, code } = await run([process.execPath, SCRIPT], {});
    expect({ stderr, code }).toEqual({ stderr: "SOURCE_POSTGRES_URL and TARGET_DATABASE_URL must both be set\n", code: 2 });
  });
});

// ---------------------------------------------------------------------------
// In two phases: `live` while the server runs on Postgres, then `sync`.

const phase = (mode: "live" | "sync", source: string, target: string, state: string) =>
  run([process.execPath, SCRIPT, mode, state], { SOURCE_POSTGRES_URL: source, TARGET_DATABASE_URL: target });

const lines = (text: string) => text.trim().split("\n");

describe("the arguments", () => {
  test("an unknown mode, a mode without STATE, or one argument too many: usage, and the run exits 2", async () => {
    for (const args of [["nope"], ["live"], ["sync"], ["sync", "a.state", "b.state"]]) {
      const { stdout, stderr, code } = await run([process.execPath, SCRIPT, ...args], {});
      expect({ args, stdout, stderr, code }).toEqual({ args, stdout: "", stderr: `${USAGE}\n`, code: 2 });
    }
  });
});

interface Target {
  name: string;
  url: string;
  client: Client;
}

describe.skipIf(!POSTGRES_URL || !DATABASE_URL)("a copy in two phases", () => {
  const name = `${NAME}_two`;
  const sourceUrl = POSTGRES_URL ? urlFor(POSTGRES_URL, name) : "";
  const dir = mkdtempSync(path.join(tmpdir(), "copy-two-phases-"));
  let pgAdmin: SQL;
  let pg: SQL;
  let admin: Client;
  let tables: Table[] = [];
  let seeded = new Map<string, Value[][]>();
  let lengths = new Map<string, number | null>();
  const targets: Target[] = [];
  // The target the first test copies into and doesn't change; STATE's tests use it after.
  let unchanged: Target;

  // A hoie-database of its own, its schema made by the server, empty.
  const freshTarget = async (): Promise<Target> => {
    const db = `${name}_${targets.length}`;
    const password = crypto.randomUUID();
    await admin.admin.createDatabase(db, password);
    const url = urlFor(DATABASE_URL!, db, password);
    const target = { name: db, url, client: Client.lazy(url) };
    targets.push(target);
    const migrated = await migrate(url);
    expect({ stderr: migrated.stderr, code: migrated.code }).toEqual({ stderr: "", code: 0 });
    return target;
  };

  beforeAll(async () => {
    if (!existsSync(SERVER)) throw new Error(`no server binary at ${SERVER}: build it first (cargo build -p budget-server)`);
    pgAdmin = new SQL(POSTGRES_URL!, { max: 1 });
    pg = await makeSource(pgAdmin, name);
    admin = Client.lazy(DATABASE_URL!);
    unchanged = await freshTarget();
    tables = copiedTables(await unchanged.client.describe());
    seeded = await seedTables(pg, tables);
    lengths = await limits(pg);
  }, 120_000);

  afterAll(async () => {
    for (const target of targets) {
      target.client.close();
      await admin?.admin.dropDatabaseIfExists(target.name).catch(() => {});
    }
    admin?.close();
    await pg?.close();
    await pgAdmin?.unsafe(`DROP DATABASE IF EXISTS "${name}" WITH (FORCE)`).catch(() => {});
    await pgAdmin?.close();
    rmSync(dir, { recursive: true, force: true });
  });

  const live = (target: Target, state: string) => phase("live", sourceUrl, target.url, state);
  const sync = (target: Target, state: string) => phase("sync", sourceUrl, target.url, state);

  // The whole comparison: a copy with no mode finds nothing to write, and
  // every table the same.
  const expectSame = async (target: Target) => {
    const { stdout, stderr, code } = await copy(sourceUrl, target.url);
    expect({ stderr, code }).toEqual({ stderr: "", code: 0 });
    const copied = lines(stdout).filter((l) => l.startsWith("copied "));
    expect(copied.length).toBe(tables.length);
    for (const line of copied) expect(line).toMatch(/^copied \S+: \d+ rows read, 0 written$/);
  };

  // A seeded row's value, as Postgres takes it.
  const at = (table: string, row: number, column: string) => {
    const t = tables.find((x) => x.name === table)!;
    return String(seeded.get(table)![row]![t.columns.findIndex((c) => c.name === column)]);
  };

  // Inserts a row of `table` seeded as row `row` (from 2 on, unlike the
  // seeded rows), with `set` in place of the seeded values; a foreign key not
  // in `set` is NULL. Its values as Postgres was given them.
  const insertRow = async (table: string, row: number, set: Record<string, string>): Promise<Record<string, unknown>> => {
    const t = tables.find((x) => x.name === table)!;
    const values = t.columns.map((c) => {
      const s = seed(c, row, lengths.get(`${t.name}.${c.name}`) ?? null);
      if (c.name in set) return { ...s, param: set[c.name] };
      return t.foreignKeys.some((fk) => fk.columns.includes(c.name)) ? { ...s, param: null } : s;
    });
    await insertSeeded(pg, t, values);
    return Object.fromEntries(t.columns.map((c, i) => [c.name, values[i]!.param]));
  };

  test("Postgres reads each key literal back as the text it was made from", async () => {
    for (const text of ["plain", "it's", "a\\b", "\\'", "\\x41", "\\n", "line\nbreak", `é"✓`, "''", ""]) {
      const [row] = await pg.unsafe(`SELECT ${textLiteral(text)}::text AS v`);
      expect({ text, read: row.v }).toEqual({ text, read: text });
    }
  });

  test("live, then sync with nothing changed: nothing new, changed or removed", async () => {
    const state = path.join(dir, "unchanged.state");
    const first = await live(unchanged, state);
    expect({ stderr: first.stderr, code: first.code }).toEqual({ stderr: "", code: 0 });
    expect(lines(first.stdout).slice(-2)).toEqual([
      `state written to ${state}`,
      `every table copied and the same: ${tables.length} tables, ${tables.length * ROWS} rows`,
    ]);
    expect(statSync(state).mode & 0o777).toBe(0o600);
    expect(existsSync(`${state}.tmp`)).toBe(false);

    const { stdout, stderr, code } = await sync(unchanged, state);
    expect({ stderr, code }).toEqual({ stderr: "", code: 0 });
    const out = lines(stdout);
    for (const t of tables) {
      expect(out).toContain(`sync ${t.name}: 0 new, 0 changed, 0 removed`);
      expect(out).toContain(`check ${t.name}: ${ROWS} rows in Postgres, ${ROWS} in hoie-database, the same`);
    }
    expect(out.length).toBe(2 * tables.length + 1);
    expect(out.at(-1)).toBe(`every change copied and the same: ${tables.length} tables, 0 new, 0 changed, 0 removed`);
  }, 60_000);

  test("live, then rows added, changed and removed in Postgres, then sync: the target is Postgres", async () => {
    const target = await freshTarget();
    const state = path.join(dir, "changes.state");
    expect((await live(target, state)).code).toBe(0);

    const [u0, u1] = [at("users", 0, "user_id"), at("users", 1, "user_id")];
    // User 1 goes with what is theirs: what would stop it first, children
    // first, and Postgres's cascades take the rest (an API key, sharing,
    // rejected categories).
    for (const t of [...tables].reverse()) {
      for (const fk of t.foreignKeys) {
        if (fk.refTable === "users" && fk.onDelete === "restrict") await pg.unsafe(`DELETE FROM "${t.name}" WHERE "${fk.columns[0]}" = $1`, [u1]);
      }
    }
    await pg.unsafe("DELETE FROM users WHERE user_id = $1", [u1]);
    // A new user takes user 1's name, with a new budget, section, category
    // and transaction of their own, the transaction's key one to escape.
    const u3 = String((await insertRow("users", 2, { username: at("users", 1, "username") })).user_id);
    const b3 = String((await insertRow("budgets", 2, { user_id: u3 })).budget_id);
    const s3 = String((await insertRow("sections", 2, { user_id: u3, budget_id: b3 })).section_id);
    await insertRow("categories", 2, { user_id: u3, section_id: s3 });
    await insertRow("transactions", 2, { user_id: u3, transaction_id: "t'3\\x" });
    // An API key goes, and a new one takes its hash.
    await pg.unsafe("DELETE FROM api_keys WHERE key_id = $1", [at("api_keys", 0, "key_id")]);
    await insertRow("api_keys", 2, { user_id: u3, key_hash: at("api_keys", 0, "key_hash") });
    // A section moves to a new budget, and its old budget goes.
    const b4 = String((await insertRow("budgets", 3, { user_id: u0 })).budget_id);
    await pg.unsafe("UPDATE sections SET budget_id = $1 WHERE section_id = $2", [b4, at("sections", 0, "section_id")]);
    await pg.unsafe("DELETE FROM budgets WHERE budget_id = $1", [at("budgets", 0, "budget_id")]);
    // Rows changed, one of them to the values it had.
    await pg.unsafe("UPDATE users SET email = 'changed@example.com' WHERE user_id = $1", [u0]);
    await pg.unsafe(`UPDATE transactions SET name = 'changed', raw = '{"changed": [1, 2.50]}' WHERE transaction_id = $1`, [
      at("transactions", 0, "transaction_id"),
    ]);
    await pg.unsafe("UPDATE institutions SET name = name WHERE institution_id = $1", [at("institutions", 0, "institution_id")]);

    const { stdout, stderr, code } = await sync(target, state);
    expect({ stderr, code }).toEqual({ stderr: "", code: 0 });
    const out = lines(stdout);
    for (const line of [
      "sync users: 1 new, 1 changed, 1 removed",
      "sync budgets: 2 new, 0 changed, 2 removed",
      "sync sections: 1 new, 1 changed, 1 removed",
      "sync categories: 1 new, 0 changed, 1 removed",
      "sync transactions: 1 new, 1 changed, 1 removed",
      "sync api_keys: 1 new, 0 changed, 2 removed",
      "sync institutions: 0 new, 1 changed, 0 removed",
      "sync rejected_categories: 0 new, 0 changed, 1 removed",
      "sync sharing_invitations: 0 new, 0 changed, 1 removed",
      "sync charts: 0 new, 0 changed, 0 removed",
    ]) {
      expect(out).toContain(line);
    }
    const totals = [0, 0, 0];
    for (const line of out) {
      const counts = /^sync \S+: (\d+) new, (\d+) changed, (\d+) removed$/.exec(line);
      if (counts) totals.forEach((_, i) => (totals[i]! += Number(counts[i + 1])));
    }
    expect(totals).toEqual([7, 4, 19]);
    for (const t of tables) expect(out.find((l) => l.startsWith(`check ${t.name}: `))).toEndWith(" in hoie-database, the same");
    expect(out.at(-1)).toBe(`every change copied and the same: ${tables.length} tables, 7 new, 4 changed, 19 removed`);
    await expectSame(target);
  }, 60_000);

  test("rows written while live runs are all synced after", async () => {
    const target = await freshTarget();
    const state = path.join(dir, "writes.state");
    // Rows live copies, each changed or removed at most once while it runs,
    // so a later change can't hide one live read the wrong xmin for.
    await pg.unsafe("INSERT INTO users (user_id, username) SELECT gen_random_uuid(), 'pool ' || n FROM generate_series(1, 2000) n");
    await pg.unsafe(
      "INSERT INTO transactions (transaction_id, user_id, account_id, date) SELECT username, user_id, 'account', '2024-01-01' FROM users WHERE username LIKE 'pool %'",
    );
    const pool = (await pg.unsafe("SELECT user_id::text AS id FROM users WHERE username LIKE 'pool %' ORDER BY username")).map((r: SourceRow) => String(r.id));
    const writer = new SQL(sourceUrl, { max: 1 });
    const u0 = at("users", 0, "user_id");
    let writes = 0;
    let stop = false;
    let failed: unknown = null;
    const writing = (async () => {
      for (let i = 0; !stop && 2 * i + 1 < pool.length; i++) {
        const user = crypto.randomUUID();
        await writer.unsafe("INSERT INTO users (user_id, username) VALUES ($1, $2)", [user, `writer ${i}`]);
        await writer.unsafe("INSERT INTO transactions (transaction_id, user_id, account_id, date) VALUES ($1, $2, 'account', '2024-01-01')", [
          `writer ${i}`,
          user,
        ]);
        await writer.unsafe("INSERT INTO api_keys (user_id, name, key_hash, key_prefix) VALUES ($1, 'key', $2, 'prefix')", [user, `writer ${i}`]);
        await writer.unsafe("UPDATE users SET email = $1 WHERE user_id = $2", [`writer${i}@example.com`, pool[2 * i]]);
        await writer.unsafe("UPDATE transactions SET name = $1 WHERE user_id = $2", [`writer ${i}`, pool[2 * i]]);
        await writer.unsafe("DELETE FROM transactions WHERE user_id = $1", [pool[2 * i + 1]]);
        await writer.unsafe("DELETE FROM users WHERE user_id = $1", [pool[2 * i + 1]]);
        // One row changed again and again, too.
        await writer.unsafe("UPDATE users SET updated = now() WHERE user_id = $1", [u0]);
        if (i >= 2) {
          // A user written while live ran, gone with its API key.
          await writer.unsafe("DELETE FROM transactions WHERE transaction_id = $1", [`writer ${i - 2}`]);
          await writer.unsafe("DELETE FROM users WHERE username = $1", [`writer ${i - 2}`]);
        }
        writes++;
      }
    })().catch((e) => {
      failed = e;
    });
    try {
      while (writes < 3 && !failed) await Bun.sleep(5);
      const before = writes;
      const first = await live(target, state);
      const during = writes - before;
      const ran = !stop && 2 * writes + 1 < pool.length;
      stop = true;
      await writing;
      if (failed) throw failed;
      expect({ stderr: first.stderr, code: first.code }).toEqual({ stderr: "", code: 0 });
      // The writes went on until live was done.
      expect({ during: during > 5, ran }).toEqual({ during: true, ran: true });
    } finally {
      stop = true;
      await writing;
      await writer.close();
    }
    const { stdout, stderr, code } = await sync(target, state);
    expect({ stderr, code }).toEqual({ stderr: "", code: 0 });
    expect(stdout).not.toContain("sync users: 0 new, 0 changed, 0 removed");
    await expectSame(target);
  }, 60_000);

  test("two rows that swap a unique value can't be synced: exit 1, naming both", async () => {
    const a = String((await insertRow("users", 4, { username: "swap a" })).user_id);
    const b = String((await insertRow("users", 5, { username: "swap b" })).user_id);
    const target = await freshTarget();
    const state = path.join(dir, "swap.state");
    expect((await live(target, state)).code).toBe(0);
    await pg.unsafe("UPDATE users SET username = 'swap' WHERE user_id = $1", [a]);
    await pg.unsafe("UPDATE users SET username = 'swap a' WHERE user_id = $1", [b]);
    await pg.unsafe("UPDATE users SET username = 'swap b' WHERE user_id = $1", [a]);

    const { stdout, stderr, code } = await sync(target, state);
    expect(code).toBe(1);
    expect(stdout).toContain("sync users: 0 new, 2 changed, 0 removed");
    expect(stdout).not.toContain("every change copied");
    const why = `: a row of "users" with this key already exists (users_username_key)`;
    const [first, ...rest] = lines(stderr);
    expect(first).toBe("2 changes couldn't be applied, so the target is part way:");
    expect(rest.sort()).toEqual([`  - writing users (user_id ${a})${why}`, `  - writing users (user_id ${b})${why}`].sort());
  }, 60_000);

  test("a STATE that is missing, isn't one, is of another version or is from another schema stops the sync: exit 2", async () => {
    const state = path.join(dir, "unchanged.state");
    for (const missing of [path.join(dir, "none.state"), dir]) {
      const { stdout, stderr, code } = await sync(unchanged, missing);
      expect({ stdout, code }).toEqual({ stdout: "", code: 2 });
      expect(stderr).toStartWith(`STATE ${missing} can't be read (`);
      expect(stderr).toEndWith("): run live first\n");
    }
    const garbage = path.join(dir, "garbage.state");
    writeFileSync(garbage, "not a state");
    expect(await sync(unchanged, garbage)).toEqual({ stdout: "", stderr: `STATE ${garbage} isn't one live wrote: run live again\n`, code: 2 });
    const older = path.join(dir, "older.state");
    writeFileSync(older, JSON.stringify({ ...JSON.parse(readFileSync(state, "utf8")), version: 2 }));
    expect(await sync(unchanged, older)).toEqual({ stdout: "", stderr: `STATE ${older} is of version 2, not 1: run live again\n`, code: 2 });
    await unchanged.client.addColumn("charts", new ColumnDef("added", Type.Text).nullable());
    expect(await sync(unchanged, state)).toEqual({ stdout: "", stderr: "STATE is from another schema: run live again\n", code: 2 });
  }, 60_000);

  test("a Postgres without one of the target's foreign keys stops live before it writes anything: exit 2", async () => {
    const target = await freshTarget();
    const state = path.join(dir, "foreign-key.state");
    writeFileSync(state, "an earlier run's");
    await pg.unsafe("ALTER TABLE sections DROP CONSTRAINT sections_budget_id_fkey");
    try {
      expect(await live(target, state)).toEqual({
        stdout: "",
        stderr: "the schemas differ, so nothing was copied:\n  - the source has no foreign key sections(budget_id) to budgets(budget_id) (sections_budget_id_fkey)\n",
        code: 2,
      });
    } finally {
      await pg.unsafe("ALTER TABLE sections ADD CONSTRAINT sections_budget_id_fkey FOREIGN KEY (budget_id) REFERENCES budgets (budget_id) ON DELETE RESTRICT");
    }
    for (const t of tables) expect({ table: t.name, rows: (await target.client.query(Query.table(t.name).whole())).length }).toEqual({ table: t.name, rows: 0 });
    expect(existsSync(state)).toBe(false);
  }, 60_000);

  test("a live run whose check fails exits 1 and writes no STATE", async () => {
    const target = await freshTarget();
    const state = path.join(dir, "different.state");
    const t = tables.find((x) => x.name === "institutions")!;
    const row = [...seeded.get(t.name)![0]!];
    row[t.columns.findIndex((c) => c.name === "name")] = "not Postgres's";
    await target.client.insert(Insert.into(t.name).columns(t.columns.map((c) => c.name)).values(row));
    const { stderr, code } = await live(target, state);
    expect(code).toBe(1);
    expect(stderr).toContain(`check institutions: `);
    expect(stderr.trim().split("\n").at(-1)).toBe(`1 of ${tables.length} tables differ`);
    expect(existsSync(state)).toBe(false);
  }, 60_000);
});

// budget's tables have no foreign key to their own table, no autoIncrement
// column and no table whose every column is in its key: these do.
describe.skipIf(!POSTGRES_URL || !DATABASE_URL)("a sync of a table that points at itself", () => {
  const name = `${NAME}_tree`;
  const sourceUrl = POSTGRES_URL ? urlFor(POSTGRES_URL, name) : "";
  const password = crypto.randomUUID();
  const targetUrl = DATABASE_URL ? urlFor(DATABASE_URL, name, password) : "";
  const dir = mkdtempSync(path.join(tmpdir(), "copy-tree-"));
  let pgAdmin: SQL;
  let pg: SQL;
  let admin: Client;
  let target: Client;

  beforeAll(async () => {
    pgAdmin = new SQL(POSTGRES_URL!, { max: 1 });
    await pgAdmin.unsafe(`CREATE DATABASE "${name}"`);
    pg = new SQL(sourceUrl, { max: 1 });
    await pg.unsafe(`
      CREATE TABLE folders (id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name text NOT NULL UNIQUE, parent_id bigint REFERENCES folders (id) ON DELETE CASCADE);
      CREATE TABLE folder_tags (folder_id bigint NOT NULL REFERENCES folders (id) ON DELETE CASCADE, tag text NOT NULL, PRIMARY KEY (folder_id, tag));
      CREATE TABLE notes (id bigint PRIMARY KEY, folder_id bigint NOT NULL REFERENCES folders (id) ON DELETE RESTRICT, title text NOT NULL UNIQUE);
      INSERT INTO folders (id, name, parent_id) VALUES (1, 'root', NULL), (2, 'a', 1), (3, 'b', 2), (4, 'c', 2), (5, 'e', NULL);
      INSERT INTO folder_tags VALUES (2, 'x'), (3, 'y'), (4, 'w');
      INSERT INTO notes VALUES (1, 5, 'n1'), (2, 1, 'x');
    `);
    admin = Client.lazy(DATABASE_URL!);
    await admin.admin.createDatabase(name, password);
    target = Client.lazy(targetUrl);
    await target.createTable(
      new TableDef("folders")
        .column(new ColumnDef("id", Type.Int).autoIncrement())
        .column(new ColumnDef("name", Type.Text))
        .column(new ColumnDef("parent_id", Type.Int).nullable())
        .primaryKey(["id"])
        .unique("folders_name_key", ["name"])
        .foreignKey(["parent_id"], "folders", "cascade"),
    );
    await target.createTable(
      new TableDef("folder_tags")
        .column(new ColumnDef("folder_id", Type.Int))
        .column(new ColumnDef("tag", Type.Text))
        .primaryKey(["folder_id", "tag"])
        .foreignKey(["folder_id"], "folders", "cascade"),
    );
    await target.createTable(
      new TableDef("notes")
        .column(new ColumnDef("id", Type.Int))
        .column(new ColumnDef("folder_id", Type.Int))
        .column(new ColumnDef("title", Type.Text))
        .primaryKey(["id"])
        .unique("notes_title_key", ["title"])
        .foreignKey(["folder_id"], "folders", "restrict"),
    );
  }, 60_000);

  afterAll(async () => {
    target?.close();
    await admin?.admin.dropDatabaseIfExists(name).catch(() => {});
    admin?.close();
    await pg?.close();
    await pgAdmin?.unsafe(`DROP DATABASE IF EXISTS "${name}" WITH (FORCE)`).catch(() => {});
    await pgAdmin?.close();
    rmSync(dir, { recursive: true, force: true });
  });

  test("a parent set to a new row, cascades, a row pointing at itself, freed values taken: the target is Postgres", async () => {
    const state = path.join(dir, "tree.state");
    const first = await phase("live", sourceUrl, targetUrl, state);
    expect({ stderr: first.stderr, code: first.code }).toEqual({ stderr: "", code: 0 });
    // Each write below needs one before it, so the target refuses some at
    // first: note 1 the title note 2 frees, folder 5's removal note 1's move
    // off it, folder 6 the name folder 5 frees, folder 6's tag folder 6. And
    // folder 3 must have left folder 2 before folder 2's removal cascades.
    await pg.unsafe(`
      DELETE FROM notes WHERE id = 2;
      UPDATE notes SET folder_id = 1, title = 'x' WHERE id = 1;
      DELETE FROM folders WHERE id = 5;
      INSERT INTO folders (id, name) VALUES (6, 'e');
      UPDATE folders SET parent_id = 6 WHERE id = 3;
      DELETE FROM folders WHERE id = 2;
      INSERT INTO folders (id, name, parent_id) VALUES (7, 'self', 7);
      UPDATE folders SET name = 'top' WHERE id = 1;
      INSERT INTO folders (id, name) VALUES (8, 'root');
      INSERT INTO folder_tags VALUES (6, 'z');
    `);

    const { stdout, stderr, code } = await phase("sync", sourceUrl, targetUrl, state);
    expect({ stderr, code }).toEqual({ stderr: "", code: 0 });
    expect(lines(stdout)).toEqual([
      "sync folders: 3 new, 2 changed, 3 removed",
      "sync folder_tags: 1 new, 0 changed, 2 removed",
      "sync notes: 0 new, 1 changed, 1 removed",
      "check folders: 5 rows in Postgres, 5 in hoie-database, the same",
      "check folder_tags: 2 rows in Postgres, 2 in hoie-database, the same",
      "check notes: 1 rows in Postgres, 1 in hoie-database, the same",
      "every change copied and the same: 3 tables, 4 new, 3 changed, 6 removed",
    ]);
    expect((await target.query(Query.table("folders").whole().columns(["id", "name", "parent_id"]))).objects()).toEqual([
      { id: 1, name: "top", parent_id: null },
      { id: 3, name: "b", parent_id: 6 },
      { id: 6, name: "e", parent_id: null },
      { id: 7, name: "self", parent_id: 7 },
      { id: 8, name: "root", parent_id: null },
    ]);
    expect((await target.query(Query.table("folder_tags").whole().columns(["folder_id", "tag"]))).objects()).toEqual([
      { folder_id: 3, tag: "y" },
      { folder_id: 6, tag: "z" },
    ]);
    expect((await target.query(Query.table("notes").whole().columns(["id", "folder_id", "title"]))).objects()).toEqual([{ id: 1, folder_id: 1, title: "x" }]);
    const whole = await copy(sourceUrl, targetUrl);
    expect({ stderr: whole.stderr, code: whole.code }).toEqual({ stderr: "", code: 0 });
    expect(lines(whole.stdout).filter((l) => l.startsWith("copied "))).toEqual([
      "copied folders: 5 rows read, 0 written",
      "copied folder_tags: 2 rows read, 0 written",
      "copied notes: 1 rows read, 0 written",
    ]);
    // The target numbers its next row past the rows the sync wrote.
    expect((await target.insert(Insert.into("folders").set("name", "next").returning(["id"]))).one().get("id")).toBe(9);
  }, 60_000);
});
