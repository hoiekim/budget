# Database

## Connection

The server keeps its data in [hoie-database](https://github.com/hoiekim/database), a database server with a typed request API in place of SQL. It reads one setting:

| Variable | Default | Description |
|---|---|---|
| `DATABASE_URL` | — (required) | `database://<database>:<password>@<host>:5454`. `?pool=N` sets how many connections the server keeps: default 20, at least 2, since a transaction holds one while its work may still read through another. |

The server refuses to start without it, or with a URL that isn't `database://`, names no database (the administrator's URL), or asks for fewer than 2 connections. [DEPLOYMENT.md](DEPLOYMENT.md#database) says how to make the database, and how a deployment moved from PostgreSQL.

## Table Class Methods

**Use `Table` class methods instead of statements of your own.**

The `Table` type (`src/server/src/server/postgres/models/base.rs`) provides checked methods for common operations. Each table is a `static TABLE` in its model's module (e.g. `user::TABLE`, `account::TABLE`):

```rust
// Good — use Table methods
let users = user::TABLE.query(filters! { "user_id" => user_id }, SearchFilters::default(), None).await?;
let one_user = user::TABLE.query_one(filters! { "username" => username }).await?;
let some_by_ids = user::TABLE.query_by_ids(&[json!(id1), json!(id2)], &[]).await?;
user::TABLE.insert(&row, None, false).await?;
user::TABLE.update(&json!(user_id), &updates, UpdateArgs::default()).await?;
user::TABLE.upsert(&row, None, None, None).await?;
user::TABLE.soft_delete(&json!(user_id), None).await?;
user::TABLE.hard_delete(&json!(user_id)).await?;
session::TABLE.delete_by_condition("cookie_expires", "<=", &now, filters! { "user_id" => user_id }).await?;
user::TABLE.count(filters! { "email" => Json::Null }).await?;

// Avoid — a statement of your own for what a method does
let rows = pool().query(Query::table("users").filter(user::TABLE.eq("user_id", &json!(user_id))?)).await?;
```

Write a statement with the client's builders (`Query`, `Insert`, `Update`, `Delete` from `hoie_database_client`, run through an `Executor`) for what no method does: joins, aggregations, bulk operations. Give it values through the table, `TABLE.value(column, &json)`, `TABLE.eq`, `TABLE.in_list`, so each is written as the column's declared type. `src/server/src/server/postgres/client.rs` has the conversion rules both ways.

### Owner scope

A data table's rows belong to a user (`user_id`) and are readable and writable by that user and by whoever shares data with them (see SECURITY.md, "Data Sharing"). Say so with `shared_with(user)` wherever a Table method takes the owner, and with `sharing_ids` or `shared_with_expr` in a statement of your own (all in `src/server/src/server/postgres/database.rs`):

```rust
account::TABLE.query(filters! { "user_id" => shared_with(user) }, SearchFilters::default(), None).await?;
chart::TABLE.update(&json!(chart_id), &updates, UpdateArgs { user_id: Some(shared_with(user)), ..Default::default() }).await?;
transaction::TABLE.bulk_soft_delete(&ids, &[("user_id", shared_with(user))], None).await?;

// The group read first, then its rows found by index.
let owners = sharing_ids(pool(), &user.user_id).await?;
let query = Query::table("holdings").filter(holding::TABLE.in_list("user_id", &owners)?);

// Or in the statement itself, where it reaches its rows by key.
let update = Update::table("charts").key([chart::TABLE.value("chart_id", &json!(chart_id))?])
    .filter(shared_with_expr("user_id", &user.user_id)?);
```

The value given is still the user's own id; `sharing_user_ids(viewer)` widens it to their sharing group (the group's other members, then the viewer). `shared_with_expr` does so inside the statement, as a subquery: the server then reads the table whole unless the statement names its rows by key, so to find rows by their owner, read the group first with `sharing_ids`, which is what the `Table` methods do. A bare `user.user_id` in an owner slot means "this user's own rows only": right for `api_keys`, and for the sync, auto-suggest and recurring-detection jobs, which work one owner at a time. Transfer detection works one sharing group at a time, with the group's ids read once in the transaction that writes its pairs, so they hold for the whole run.

A new row's `user_id` is a value, not a scope: write the owner of the row's parent there (`get_row_owner`), never whoever in the group made the request.

## Schema Changes

Tables are declared in `src/server/src/server/postgres/models/` (each `TABLE`'s columns, keys and indexes) and made from those declarations at every start, and by `budget-server migrate` (`schema.rs`). The start adds what the database lacks: a missing table whole, with its indexes, foreign keys and checks; a missing column (a `NOT NULL` one without a default gets one inferred from its type); a missing index. It never drops or changes anything, so the previous release keeps working against the new schema while both run. A column whose type differs from its declaration stops the start; one the schema no longer declares is only warned about, as is a foreign key or check that a table already made lacks. It all happens in one transaction, under the named lock `budget.migrate`, so two copies starting at once don't both change the schema.

A table's `indexes` entries name a column, columns, or an expression (with a `name`, e.g. `lower(email)`), and may be `unique` and partial (`where`). Before creating a unique index, the start looks for rows that already share a key and, if any do, stops with a message listing those keys and nothing else of the rows. The users table has one: `users.email` is unique ignoring letter case, which single sign-on relies on to link accounts by email (see SECURITY.md).

A `VARCHAR(n)` column is text with a check that it holds at most `n` characters; a longer value is refused as Postgres refused it (`22001`).

## Repository Pattern

Higher-level helpers live in `src/server/src/server/postgres/repositories/` and wrap the tables (e.g. `search_user`, `write_user`, `get_user_by_id`):

```rust
use crate::server::postgres::repositories::users::{search_user, write_user};
```

## Transaction Atomicity

Multi-step database operations must be wrapped in transactions. Use the `with_transaction` helper from `src/server/src/server/postgres/client.rs`: it commits when the work succeeds and rolls back when it fails:

```rust
with_transaction(|tx| Box::pin(async move {
    account::TABLE.update(&json!(account_id), &updates, UpdateArgs { client: Some(tx), ..Default::default() }).await?;
    snapshot::TABLE.bulk_soft_delete(&ids, &[("user_id", shared_with(&user))], Some(tx)).await?;
    Ok(())
})).await?;
```

Most `Table` methods accept an optional `client: Option<&dyn Executor>` so the same statement can run inside or outside a transaction.

A transaction is the database's only writer while it runs: it waits for any other writer, and every other writer waits for it. So:

- **Inside one, every statement goes through `tx`.** A write through the pool (including a `Table` method given no `client`) waits for the transaction, which waits for the work: they wait on each other until the lock wait (30 s) gives up. A read through the pool doesn't wait, but doesn't see the transaction's writes.
- **Nothing else to lock.** Being the only writer serializes what Postgres's advisory locks and `SELECT … FOR UPDATE` serialized; there are neither.
- **Keep it short**, and await nothing but the database inside it: no HTTP call to Plaid in the middle of a transaction.

See `delete_accounts` in `src/server/src/server/postgres/repositories/accounts.rs` for a real example.

## Transaction Categorization Columns

A labeled transaction stores its category across three correlated columns. Both the `transactions` table and the `split_transactions` table carry all three (`label_category_id`, `label_budget_id`, `label_category_confidence`).

| Column | Type | On `transactions` | On `split_transactions` |
|---|---|---|---|
| `label_category_id` | UUID, nullable | ✓ | ✓ |
| `label_budget_id` | UUID, nullable | ✓ | ✓ |
| `label_category_confidence` | FLOAT, nullable | ✓ | ✓ (added by #344) |

**Write both `label_category_id` and `label_budget_id` together.** The UI category `<select>` filters options by the row's budget. Writing only `label_category_id` leaves the dropdown unable to render the value. See `apply_label` (and `apply_label_to_split` for splits) in `src/server/src/server/compute_tools/auto_suggest.rs` for the canonical pattern.

**The four states of `label_category_confidence`:**

| Value | Meaning |
|---|---|
| `NULL` | Row is unlabeled (`label_category_id IS NULL`) |
| `0` | User rejected an auto-suggestion |
| `0 < c < 1` | Auto-suggested, not yet confirmed by user |
| `1` | User confirmed |

**Prod backfill.** A backfill on 2026-05-13 set `label_category_confidence = 1` for every row with `label_category_id IS NOT NULL`. The application code's confirmation predicate (`Transaction.isConfirmed()` in `src/client/lib/models/Transaction.ts`, i.e. `category_confidence === 1 && !!category_id`) does not tolerate `NULL`, so this backfill is load-bearing — any new INSERT that sets `label_category_id` without also setting `label_category_confidence` would reintroduce the "labeled but counted as unsorted" miscount.

**Split transactions.** Splits inherit the same four-state encoding as transactions. `SplitTransaction.toTransaction()` rebuilds the label using the split's own `category_confidence`, so a user-confirmed split (`1`) lands in the sorted bucket and an auto-suggested split (`0 < c < 1`) lands in unsorted. The two-pass auto-suggest engine (#344) writes per-split suggestions; the `POST /split-transaction` route applies `infer_label_confidence` so FE-driven updates write `1` on user-set categories and `0` on user-cleared categories.

See [ARCHITECTURE.md — Transaction Categorization](ARCHITECTURE.md#transaction-categorization-auto-suggest) for the full data-model view and [DESIGN_PATTERNS.md — Auto-Suggest Merchant Signal Scoring](DESIGN_PATTERNS.md#auto-suggest-merchant-signal-scoring) for the suggestion engine itself.
