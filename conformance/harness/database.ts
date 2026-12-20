/**
 * One empty database per started server, made on the hoie-database server
 * the run points at (`CONFORMANCE_DATABASE_URL`, `harness/config.ts`) with a
 * password of its own, and dropped when the server stops. Tests read and seed
 * it directly, so they can assert on what a request stored and set up rows no
 * endpoint creates.
 *
 * The helpers take and give the values the suite was written against, the
 * ones Bun's SQL driver gave for Postgres:
 *
 * - **In**, a value is written as its column's declared type, as Postgres
 *   read an untyped parameter: text into a uuid, date, timestamp or decimal
 *   column is parsed (a timestamp's text into a date keeps its day), a number
 *   into a decimal or text column is its JavaScript text, an object or array
 *   into a json column is that JSON and a string is JSON text, an array into
 *   a list column is a list. `null` is NULL; in a `where`, `null` is `IS NULL`.
 * - **Out**, `insert`, `rows`, `one` and `query` give a uuid as its text, a
 *   decimal as its text with the column's scale (`"10.00"`), a 64-bit integer
 *   column as its text, a date as a `Date` at UTC midnight, a timestamp as a
 *   `Date`, json parsed, a list as an array. `stored` gives a row the way
 *   Postgres' `to_jsonb` wrote it instead: decimals and integers as numbers,
 *   a date as `YYYY-MM-DD`, a timestamp as `2026-03-04T10:00:00.123+00:00`.
 */
import {
  CalendarDate,
  Client,
  ColumnDef,
  Decimal,
  Delete,
  Expr,
  IndexDef,
  Insert,
  Json,
  NULL,
  Order,
  Query,
  TableDef,
  Timestamp,
  Type,
  Update,
  Uuid,
  col,
  configFromUrl,
  count,
  float,
  json,
  val,
  type ReadValue,
  type Value,
  type ast,
} from "@hoie/database-client";
import { DATABASE_URL } from "./config";

/** The client's builders tests use beside the helpers, for a read or a write they do not cover. */
export { Query, Timestamp, call, col, days, hours, minutes, now, seconds } from "@hoie/database-client";

export type Row = Record<string, unknown>;

/**
 * A condition on one column, for a `where` that equality cannot say:
 * `{ transaction_id: oneOf(ids), is_deleted: distinctFrom(true) }`. The
 * values it is given are written as the column's type.
 */
export class Match {
  constructor(readonly build: (column: Expr, typed: (value: unknown) => Value) => Expr) {}
}

/** The column holds one of `values` (`= ANY($1)`). */
export const oneOf = (values: readonly unknown[]): Match => new Match((column, typed) => column.inList(values.map(typed)));
/** The column is not `value`, counting NULL as a value (`IS DISTINCT FROM`, so `distinctFrom(true)` is `IS NOT TRUE`). */
export const distinctFrom = (value: unknown): Match => new Match((column, typed) => column.isDistinctFrom(typed(value)));
/** The text column matches a `LIKE` pattern. */
export const like = (pattern: string): Match => new Match((column) => column.like(pattern));
/** The column sorts before / after `value`. */
export const before = (value: unknown): Match => new Match((column, typed) => column.lt(typed(value)));
export const after = (value: unknown): Match => new Match((column, typed) => column.gt(typed(value)));

/**
 * Which rows: equality per column (`null` is `IS NULL`, `undefined` is
 * `= NULL`, which no row matches, as a missing parameter did), a `Match`
 * per column, or any condition written with the client's builders.
 */
export type Where = Row | Expr;

/** An order: `"date DESC, transaction_id"` as SQL wrote it, or the client's `Order`s. */
export type OrderBy = string | Order | Expr | readonly (Order | Expr)[];

/**
 * The message the database fails a write with that `refuseWrites` refuses:
 * the error a broken write reports, as the server logs and alarms it.
 */
export const WRITE_REFUSED = '"conformance: refused" is not an integer';

const ADMIN = configFromUrl(DATABASE_URL);
if (ADMIN.database !== "") {
  throw new Error(`CONFORMANCE_DATABASE_URL must be an administrator's URL (database://:<password>@<host>:<port>), not one naming the database "${ADMIN.database}"`);
}

const admin = async <T>(work: (client: Client) => Promise<T>): Promise<T> => {
  const client = Client.lazy({ ...ADMIN, poolSize: 1 });
  try {
    return await work(client);
  } finally {
    client.close();
  }
};

/** The URL a server is given for `database`, with the database's own password. */
export const databaseUrl = (database: string, password: string): string =>
  `database://${encodeURIComponent(database)}:${encodeURIComponent(password)}@${ADMIN.host.includes(":") ? `[${ADMIN.host}]` : ADMIN.host}:${ADMIN.port}`;

// ------------------------------------------------------------------ values in

const DAY_MICROS = 86_400_000_000n;

/**
 * Text Postgres read as a `timestamptz` (in the session's zone, UTC):
 * `2026-03-04`, `2026-03-04T10:00:00Z`, `2024-06-01 12:00:00.001+00:00`.
 * `undefined` for text it does not have the shape of; the database then
 * reads it, or refuses it.
 */
const parseTimestamp = (text: string): Timestamp | undefined => {
  const parts =
    /^(\d{4,})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?)?\s*(?:[Zz]|([+-])(\d{2})(?::?(\d{2}))?)?$/.exec(text.trim());
  if (!parts) return undefined;
  const [, y, mo, d, h = "0", mi = "0", s = "0", fraction = "", sign, oh = "0", om = "0"] = parts;
  let day: bigint;
  try {
    day = BigInt(CalendarDate.fromYmd(Number(y), Number(mo), Number(d)).days);
  } catch {
    return undefined;
  }
  // Postgres keeps microseconds, rounding what is finer.
  const micros = BigInt(Math.round(Number(`${fraction}0000000`.slice(0, 7)) / 10));
  const offsetMinutes = (sign === "-" ? -1 : 1) * (Number(oh) * 60 + Number(om));
  const seconds = BigInt(Number(h) * 3600 + Number(mi) * 60 + Number(s) - offsetMinutes * 60);
  return new Timestamp(day * DAY_MICROS + seconds * 1_000_000n + micros);
};

const describeType = (type: ast.Type): string =>
  type.kind === "decimal"
    ? type.precision === null
      ? "decimal"
      : `decimal(${type.precision},${type.scale})`
    : type.kind === "list"
      ? `list(${describeType(type.of)})`
      : type.kind;

/** `value` written as a column of `type`, as Postgres read an untyped parameter. */
export const toValue = (type: ast.Type, value: unknown, where = "value"): Value => {
  if (value === null || value === undefined) return null;
  if (value instanceof Expr) throw new TypeError(`${where}: an expression where a value is expected`);
  const refuse = (): never => {
    throw new TypeError(`${where}: ${JSON.stringify(value) ?? String(value)} is not a ${describeType(type)}`);
  };
  switch (type.kind) {
    case "uuid":
      if (value instanceof Uuid) return value;
      if (typeof value !== "string") return refuse();
      try {
        return Uuid.parse(value.trim());
      } catch {
        return refuse();
      }
    case "text":
      if (typeof value === "string") return value;
      if (typeof value === "number" || typeof value === "bigint" || typeof value === "boolean") return String(value);
      return refuse();
    case "decimal":
      if (value instanceof Decimal) return value;
      if (typeof value === "number" || typeof value === "bigint" || typeof value === "string") {
        try {
          return Decimal.parse(String(value));
        } catch {
          return refuse();
        }
      }
      return refuse();
    case "int":
      if (typeof value === "bigint") return value;
      if (typeof value === "number") return Number.isSafeInteger(value) ? value : BigInt(Math.round(value));
      if (typeof value === "string" && /^\s*[+-]?\d+\s*$/.test(value)) return BigInt(value.trim());
      return refuse();
    case "float":
      if (typeof value === "number") return float(value);
      if (typeof value === "string" && value.trim() !== "" && !Number.isNaN(Number(value))) return float(Number(value));
      return refuse();
    case "bool":
      if (typeof value === "boolean") return value;
      if (typeof value === "string") {
        const text = value.trim().toLowerCase();
        if (["t", "true", "y", "yes", "on", "1"].includes(text)) return true;
        if (["f", "false", "n", "no", "off", "0"].includes(text)) return false;
      }
      return refuse();
    case "date": {
      if (value instanceof CalendarDate) return value;
      if (value instanceof Date) return CalendarDate.fromDate(value);
      if (value instanceof Timestamp) return new CalendarDate(Number(value.micros / DAY_MICROS - (value.micros % DAY_MICROS < 0n ? 1n : 0n)));
      if (typeof value !== "string") return refuse();
      // A timestamp's text read as a date keeps its day. A year may have more than four digits.
      const day = /^\s*(\d{4,})-(\d{2})-(\d{2})(?!\d)/.exec(value);
      if (!day) return refuse();
      try {
        return CalendarDate.fromYmd(Number(day[1]), Number(day[2]), Number(day[3]));
      } catch {
        return refuse();
      }
    }
    case "timestamp":
      if (value instanceof Timestamp || value instanceof Date) return value;
      if (typeof value !== "string") return refuse();
      return parseTimestamp(value) ?? value;
    case "json":
      if (value instanceof Json) return value;
      // Text into a json column is read as JSON text.
      if (typeof value === "string") {
        try {
          return json(JSON.parse(value));
        } catch {
          return refuse();
        }
      }
      return json(value);
    case "list":
      if (!Array.isArray(value)) return refuse();
      return value.map((item, i) => toValue(type.of, item, `${where}[${i}]`));
    case "bytes":
      if (value instanceof Uint8Array) return value;
      return refuse();
  }
};

// ----------------------------------------------------------------- values out

/** A value as Bun's driver decoded the Postgres type the column had. */
const asDriverRead = (value: ReadValue, type?: ast.Type): unknown => {
  if (value === null) return null;
  if (value instanceof Uuid) return value.toString();
  if (value instanceof Decimal) return value.toString();
  if (value instanceof Timestamp) return value.toDate();
  if (value instanceof CalendarDate) return value.toDate();
  // `BIGINT` came back as text.
  if (typeof value === "bigint") return value.toString();
  if (typeof value === "number" && type?.kind === "int") return String(value);
  if (Array.isArray(value) && type?.kind !== "json") return value.map((item) => asDriverRead(item, type?.kind === "list" ? type.of : undefined));
  return value;
};

/** `2026-03-04T10:00:00.12+00:00`: a timestamp as `to_jsonb` wrote it in a UTC session. */
const pgTimestamp = (timestamp: Timestamp): string => {
  const [whole, fraction] = timestamp.toISOString().replace(/Z$/, "").split(".");
  const kept = (fraction ?? "").replace(/0+$/, "");
  return `${whole}${kept ? `.${kept}` : ""}+00:00`;
};

/** A value as Postgres' `to_jsonb` wrote it. */
const asJsonb = (value: ReadValue, type?: ast.Type): unknown => {
  if (value === null) return null;
  if (value instanceof Uuid) return value.toString();
  if (value instanceof Decimal) return Number(value.toString());
  if (value instanceof Timestamp) return pgTimestamp(value);
  if (value instanceof CalendarDate) return value.toString();
  if (typeof value === "bigint") return Number(value);
  if (Array.isArray(value) && type?.kind !== "json") return value.map((item) => asJsonb(item, type?.kind === "list" ? type.of : undefined));
  return value;
};

// --------------------------------------------------------------------- orders

const parseOrderBy = (orderBy: OrderBy): (Order | Expr)[] => {
  if (typeof orderBy !== "string") return Array.isArray(orderBy) ? [...orderBy] : [orderBy as Order | Expr];
  return orderBy
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean)
    .map((part) => {
      const words = part.split(/\s+/);
      const column = col(words[0].replace(/^t\./, ""));
      const rest = words.slice(1).join(" ").toUpperCase();
      let order = rest.startsWith("DESC") ? column.desc() : column.asc();
      if (rest.endsWith("NULLS FIRST")) order = order.nullsFirst();
      if (rest.endsWith("NULLS LAST")) order = order.nullsLast();
      return order;
    });
};

let breaks = 0;

export class Database {
  private readonly tables = new Map<string, ast.TableSpec>();

  private constructor(
    readonly name: string,
    private readonly password: string,
    /** The suite's own client on the database, for what the helpers do not cover. */
    readonly client: Client,
  ) {}

  /** A new, empty database with a password of its own, named after `label`. */
  static async create(label: string): Promise<Database> {
    const suffix = `${Date.now().toString(36)}${Math.floor(Math.random() * 1e9).toString(36)}`;
    const name = `conf_${label.replace(/[^a-z0-9]+/gi, "_").toLowerCase().slice(0, 24)}_${suffix}`;
    const password = Buffer.from(crypto.getRandomValues(new Uint8Array(18))).toString("hex");
    await admin((client) => client.admin.createDatabase(name, password));
    return new Database(name, password, Client.lazy({ ...configFromUrl(databaseUrl(name, password)), poolSize: 4 }));
  }

  /** What the server under test is given as `DATABASE_URL`. */
  get url(): string {
    return databaseUrl(this.name, this.password);
  }

  /** A table as the database describes it. Throws for one it does not have. */
  async table(table: string): Promise<ast.TableSpec> {
    let spec = this.tables.get(table);
    if (!spec) {
      for (const described of await this.client.describe()) this.tables.set(described.name, described);
      spec = this.tables.get(table);
    }
    if (!spec) throw new Error(`the database has no table ${table}`);
    return spec;
  }

  private async columnType(table: string, column: string): Promise<ast.Type> {
    const found = (await this.table(table)).columns.find((c) => c.name === column);
    if (!found) throw new Error(`${table} has no column ${column}`);
    return found.type;
  }

  /** `value` as `table.column` holds it: what to compare the column with in a builder. */
  async value(table: string, column: string, value: unknown): Promise<Value> {
    return toValue(await this.columnType(table, column), value, `${table}.${column}`);
  }

  /** `where` as a condition on `table`'s rows; `null` for one that holds for every row. */
  async condition(table: string, where: Where = {}): Promise<Expr | null> {
    if (where instanceof Expr) return where;
    const parts: Expr[] = [];
    for (const [column, wanted] of Object.entries(where)) {
      const type = await this.columnType(table, column);
      const typed = (value: unknown) => toValue(type, value, `${table}.${column}`);
      if (wanted === null) parts.push(col(column).isNull());
      else if (wanted === undefined) parts.push(col(column).eq(NULL));
      else if (wanted instanceof Match) parts.push(wanted.build(col(column), typed));
      else parts.push(col(column).eq(typed(wanted)));
    }
    return parts.reduce<Expr | null>((all, part) => (all ? all.and(part) : part), null);
  }

  /**
   * A query of the rows of `table` that `where` matches, in `orderBy` order
   * (else the primary key's), to select expressions from and run with `query`.
   */
  async from(table: string, where: Where = {}, orderBy?: OrderBy): Promise<Query> {
    return this.select(table, where, orderBy);
  }

  private async select(table: string, where: Where, orderBy?: OrderBy): Promise<Query> {
    let query = Query.table(table).whole();
    const condition = await this.condition(table, where);
    if (condition) query = query.filter(condition);
    const orders = orderBy ? parseOrderBy(orderBy) : (await this.table(table)).primaryKey.map((column) => col(column).asc());
    for (const order of orders) query = query.orderBy(order);
    return query;
  }

  private async decode<T>(table: string, rows: Iterable<{ toObject(): Record<string, ReadValue> }>, as: typeof asDriverRead): Promise<T[]> {
    const { columns } = await this.table(table);
    const types = new Map(columns.map((c) => [c.name, c.type]));
    return Array.from(rows, (row) => Object.fromEntries(Object.entries(row.toObject()).map(([name, value]) => [name, as(value, types.get(name))])) as T);
  }

  /**
   * Inserts one row and returns it, every column. A key whose value is
   * `undefined` is left out, so the column takes its default.
   */
  async insert<T extends Row = Row>(table: string, row: Row): Promise<T> {
    let insert = Insert.into(table);
    for (const [column, value] of Object.entries(row)) {
      if (value === undefined) continue;
      insert = insert.set(column, value instanceof Expr ? value : await this.value(table, column, value));
    }
    const result = await this.client.insert(insert.returningAll());
    return (await this.decode<T>(table, result, asDriverRead))[0];
  }

  /** Inserts rows in one statement. Every row names the same columns. */
  async insertMany(table: string, rows: Row[]): Promise<number> {
    if (rows.length === 0) return 0;
    const columns = Object.keys(rows[0]);
    let insert = Insert.into(table).columns(columns);
    for (const row of rows) {
      if (Object.keys(row).length !== columns.length || !columns.every((column) => column in row)) {
        throw new Error(`insertMany(${table}): every row must name the columns ${columns.join(", ")}`);
      }
      const values: Value[] = [];
      for (const column of columns) values.push(await this.value(table, column, row[column]));
      insert = insert.values(values);
    }
    return (await this.client.insert(insert)).affected;
  }

  /** The rows of `table` that `where` matches, in `orderBy` order (else the primary key's), every column. */
  async rows<T extends Row = Row>(table: string, where: Where = {}, orderBy?: OrderBy): Promise<T[]> {
    return this.decode<T>(table, await this.client.query(await this.select(table, where, orderBy)), asDriverRead);
  }

  /** `rows`, each with only `columns`: what `SELECT <columns> FROM <table>` read. */
  async pick<T extends Row = Row>(table: string, columns: readonly string[], where: Where = {}, orderBy?: OrderBy): Promise<T[]> {
    for (const column of columns) await this.columnType(table, column);
    return (await this.rows(table, where, orderBy)).map((row) => Object.fromEntries(columns.map((column) => [column, row[column]])) as T);
  }

  /** The first of `rows`, or `undefined`. */
  async one<T extends Row = Row>(table: string, where: Where = {}, orderBy?: OrderBy): Promise<T | undefined> {
    return (await this.rows<T>(table, where, orderBy))[0];
  }

  /**
   * `rows`, each the way Postgres' `to_jsonb(row)` wrote it: a decimal or an
   * integer as a number, a date as `YYYY-MM-DD`, a timestamp as text
   * (`2026-03-04T10:00:00.123+00:00`), json as stored.
   */
  async stored(table: string, where: Where = {}, orderBy?: OrderBy): Promise<Row[]> {
    return this.decode<Row>(table, await this.client.query(await this.select(table, where, orderBy)), asJsonb);
  }

  /** How many rows of `table` `where` matches. */
  async count(table: string, where: Where = {}): Promise<number> {
    return (await this.client.queryOne((await this.select(table, where)).select("n", count()))).int("n");
  }

  /**
   * Sets columns of the rows `where` matches; answers how many it changed. A
   * value is written as its column's type, or an expression as it is
   * (`now().sub(hours(23))`).
   */
  async update(table: string, where: Where, set: Row): Promise<number> {
    let update = Update.rows(await this.select(table, where));
    for (const [column, value] of Object.entries(set)) {
      update = update.set(column, value instanceof Expr ? value : await this.value(table, column, value));
    }
    return (await this.client.update(update)).affected;
  }

  /** Deletes the rows `where` matches; answers how many. */
  async remove(table: string, where: Where): Promise<number> {
    return (await this.client.delete(Delete.rows(await this.select(table, where)))).affected;
  }

  /**
   * Runs a query written with the client's builders, its rows as `rows`
   * gives them. A column of the query's own table is decoded by its type;
   * anything else by what it is (an int as a number).
   */
  async query<T extends Row = Row>(query: Query): Promise<T[]> {
    const result = await this.client.query(query);
    const { table, select } = query.spec;
    const own = table ? (await this.table(table)).columns : [];
    const types = new Map<string, ast.Type>();
    if (select.length === 0) for (const c of own) types.set(c.name, c.type);
    for (const item of select) {
      if (item.expr.kind !== "column") continue;
      const { name } = item.expr;
      const found = own.find((c) => c.name === name);
      if (found) types.set(item.name, found.type);
    }
    return result.rows.map(
      (row) => Object.fromEntries(Object.entries(row.toObject()).map(([name, value]) => [name, asDriverRead(value, types.get(name))])) as T,
    );
  }

  /**
   * While `run` runs, every write (insert, update or upsert) of a row of
   * `table` that `where` matches fails with `WRITE_REFUSED`: a broken write.
   * Rows already there are left alone until written.
   *
   * The database has no triggers. A write is refused by an index made for
   * the while, whose key cannot be computed (text read as an integer), over
   * only the rows that match `where` and were written since it was made (the
   * column each write stamps with the time: `updated`, or the table's own).
   */
  async refuseWrites<T>(table: string, where: Where, run: () => Promise<T>): Promise<T> {
    const spec = await this.table(table);
    const stamp =
      spec.columns.find((c) => c.name === "updated") ??
      spec.columns.find((c) => c.type.kind === "timestamp" && c.default?.kind === "call" && c.default.func === "now");
    if (!stamp) throw new Error(`refuseWrites: ${table} has no column a write stamps with the time`);
    const condition = await this.condition(table, where);
    const since = await this.client.now();
    const written = col(stamp.name).gt(since);
    const index = `conformance_refuse_${++breaks}`;
    await this.client.createIndex(
      table,
      new IndexDef(index).onExpr(val("conformance: refused").cast(Type.Int)).filter(condition ? written.and(condition) : written),
    );
    try {
      return await run();
    } finally {
      await this.client.dropIndex(table, index);
    }
  }

  /**
   * While `run` runs, deleting a row of `table` whose primary key is one of
   * `keys` (each a value, or the values of a composite key) fails: a table
   * made for the while holds a row pointing at each, and a row pointed at
   * cannot be deleted.
   */
  async refuseDeletes<T>(table: string, keys: readonly unknown[], run: () => Promise<T>): Promise<T> {
    const spec = await this.table(table);
    const holder = `conformance_hold_${++breaks}`;
    let def = new TableDef(holder);
    for (const name of spec.primaryKey) def = def.column(new ColumnDef(name, spec.columns.find((c) => c.name === name)!.type));
    def = def.primaryKey(spec.primaryKey).foreignKey(spec.primaryKey, table, "restrict");
    if (spec.volatile) def = def.volatile();
    await this.client.createTable(def);
    try {
      for (const key of keys) {
        const parts = Array.isArray(key) ? key : [key];
        const values: Value[] = [];
        for (const [i, name] of spec.primaryKey.entries()) values.push(await this.value(table, name, parts[i]));
        await this.client.insert(Insert.into(holder).columns(spec.primaryKey).values(values));
      }
      return await run();
    } finally {
      await this.client.dropTable(holder);
    }
  }

  async drop(): Promise<void> {
    this.client.close();
    await admin((client) => client.admin.dropDatabaseIfExists(this.name));
  }
}
