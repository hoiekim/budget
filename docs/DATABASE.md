# Database

## Connection

Configure via environment variables:

| Variable | Default | Description |
|---|---|---|
| `POSTGRES_HOST` | — | PostgreSQL server address |
| `POSTGRES_PORT` | 5432 | PostgreSQL port |
| `POSTGRES_USER` | — | PostgreSQL user |
| `POSTGRES_PASSWORD` | — | PostgreSQL password |
| `POSTGRES_DATABASE` | `budget` | PostgreSQL database name |

## Table Class Methods

**Use `Table` class methods instead of direct SQL/pool operations.**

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

// Avoid — direct pool().query
let rows = pool().query("SELECT * FROM users WHERE user_id = $1", &[json!(user_id)]).await?;
```

Use direct SQL for: complex joins or aggregations, performance-critical bulk operations, one-off migrations.

### Owner scope

A data table's rows belong to a user (`user_id`) and are readable and writable by that user and by whoever shares data with them (see SECURITY.md, "Data Sharing"). Say so with `shared_with(user)` wherever a Table method takes the owner, and with `shared_with_sql` in SQL written by hand (both in `src/server/src/server/postgres/database.rs`):

```rust
account::TABLE.query(filters! { "user_id" => shared_with(user) }, SearchFilters::default(), None).await?;
chart::TABLE.update(&json!(chart_id), &updates, UpdateArgs { user_id: Some(shared_with(user)), ..Default::default() }).await?;
transaction::TABLE.bulk_soft_delete(&ids, &[("user_id", shared_with(user))], None).await?;

let sql = format!("SELECT … FROM holdings h WHERE {}", shared_with_sql("h.user_id", "$1"));
pool().query(&sql, &[json!(user.user_id)]).await?;
```

Both render `user_id = ANY(sharing_user_ids($n))`. The bound value is still the user's own id, and `sharing_user_ids` (a SQL function created at every start, beside the tables) widens it to their sharing group inside the statement. A bare `user.user_id` in an owner slot means "this user's own rows only": right for `api_keys`, and for the sync, auto-suggest and recurring-detection jobs, which work one owner at a time. Transfer detection works one sharing group at a time and binds the group's ids as `ANY($n::uuid[])`, read once under the membership lock so they hold for the whole run.

A new row's `user_id` is a value, not a scope: write the owner of the row's parent there (`get_row_owner`), never whoever in the group made the request.

## Schema Changes

Tables are created from the schemas in `src/server/src/server/postgres/models/` at every start (`initialize.rs`). A column added to a schema is added to the existing table by `run_migrations` (`migration.rs`), which never drops or changes a column (a type mismatch stops the start instead), so the previous release keeps working against the new schema while both run. Indexes are created after the migrations, so an index may cover a column added in the same release.

A table's `indexes` entries name a column, columns, or an expression (with a `name`, e.g. `lower(email)`), and may be `unique` and partial (`where`). Before creating a unique index, the start looks for rows that already share a key and, if any do, stops with a message listing those keys and nothing else of the rows; Postgres alone would refuse the index naming only the first. The users table has one: `users.email` is unique ignoring letter case, which single sign-on relies on to link accounts by email (see SECURITY.md).

## Repository Pattern

Higher-level helpers live in `src/server/src/server/postgres/repositories/` and wrap the tables (e.g. `search_user`, `write_user`, `get_user_by_id`):

```rust
use crate::server::postgres::repositories::users::{search_user, write_user};
```

## Transaction Atomicity

Multi-step database operations must be wrapped in transactions. Prefer the `with_transaction` helper from `src/server/src/server/postgres/client.rs` — it handles `BEGIN` / `COMMIT` / `ROLLBACK` and the connection automatically:

```rust
with_transaction(|client| Box::pin(async move {
    account::TABLE.update(&json!(account_id), &updates, UpdateArgs { client: Some(client), ..Default::default() }).await?;
    snapshot::TABLE.bulk_soft_delete(&ids, &[("user_id", shared_with(&user))], Some(client)).await?;
    Ok(())
})).await?;
```

Most `Table` methods accept an optional `client: Option<&dyn Executor>` so the same statement can run inside or outside a transaction.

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
