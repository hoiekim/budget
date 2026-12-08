// The copy the cutover runs once (scripts/migrate-from-postgres.ts).
//
// The pure parts are tested here on their own. The copy itself runs against
// a Postgres made from scripts/postgres-schema.sql (TEST_POSTGRES_URL, a
// URL whose user may create databases) and a hoie-database
// (TEST_DATABASE_URL, the administrator's URL), whose schema the server
// binary makes (`budget-server migrate`; BUDGET_SERVER_BIN, default
// target/debug/budget-server). Without both URLs those tests are skipped.

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import {
  CalendarDate,
  Client,
  Decimal,
  json,
  Query,
  Timestamp,
  Update,
  Uuid,
  type ast,
  type Db,
  type Value,
} from "@hoie/database-client";
import { SQL } from "bun";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import {
  copyOrder,
  Digest,
  migrateFromPostgres,
  selfReferences,
  sourceExpression,
  targetValue,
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
    await pgAdmin.unsafe(`CREATE DATABASE "${NAME}"`);
    // The schema on a connection of its own: it would leave its session settings behind.
    const loader = new SQL(sourceUrl, { max: 1 });
    try {
      await loader.unsafe(readFileSync(path.join(ROOT, "scripts", "postgres-schema.sql"), "utf8"));
    } finally {
      await loader.close();
    }
    pg = new SQL(sourceUrl, { max: 1 });

    admin = Client.lazy(DATABASE_URL!);
    await admin.admin.createDatabase(NAME, password);
    const migrated = await migrate(targetUrl);
    expect(migrated.stderr).toBe("");
    expect(migrated.code).toBe(0);
    target = Client.lazy(targetUrl);
    tables = copyOrder(await target.describe());

    const lengths = new Map<string, number | null>();
    for (const r of await pg.unsafe(
      "SELECT table_name, column_name, character_maximum_length FROM information_schema.columns WHERE table_schema = current_schema()",
    )) {
      lengths.set(`${r.table_name}.${r.column_name}`, r.character_maximum_length ?? null);
    }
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
        let n = 0;
        const params: unknown[] = [];
        const exprs = seeded.map((s) =>
          s.sql.replace(/\$/g, () => {
            params.push(s.param);
            return `$${++n}`;
          }),
        );
        await pg.unsafe(`INSERT INTO "${t.name}" (${t.columns.map((c) => `"${c.name}"`).join(", ")}) VALUES (${exprs.join(", ")})`, params);
        rows.push(seeded.map((s) => s.value));
      }
      keys.set(t.name, rows);
      expected.set(t.name, rows);
    }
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
    for (const row of await db.query(Query.table(t.name).columns(names))) d.add(names.map((n) => row.get(n)));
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
