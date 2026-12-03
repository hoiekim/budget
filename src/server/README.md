# Server

`budget-server` serves the app's HTTP API against its PostgreSQL schema, and
the built client beside it. `conformance/` tests it over HTTP.

```bash
cargo build --release            # target/release/budget-server
bun run build-server             # the same, copied to build/server/
bun run start-server             # serves build/client beside it
cargo test                       # unit tests
bun run test:conformance         # the HTTP suite (conformance/README.md)
```

It reads the environment `.env.example` describes.
`src/server/env-example.test.ts` (run by `bun run test`) fails when a
variable the server reads is missing from it, or when it names one nothing
reads.

## Layout

| What | Where |
|---|---|
| The HTTP server | `src/start.rs` |
| Libraries the routes use | `src/server/<name>.rs` |
| Data access | `src/server/postgres/…` |
| Endpoints | `src/routes/<group>/<file>.rs` |
| The part of `src/client/common/…` the server uses | `src/common/…` |
| JavaScript value semantics | `src/js.rs` |

The crate is a port of the TypeScript (Bun) server the app ran before, made
module for module: file and function names are the snake_case of the
TypeScript ones. That server is in the repository's history; comments that
compare with "the TypeScript" name what it did.

## Conventions

These keep the API's answers the TypeScript server's on edge cases, not only
on the happy path: the client and the stored data depend on them. A change
that reads more idiomatic but answers differently is a bug.

**JSON stays dynamic.** Request bodies, database rows and responses are
`serde_json::Value` (`js::Json`, objects as `js::Obj` in insertion order). A
key that is absent is JavaScript's `undefined`; `Json::Null` is `null`. The
API distinguishes the two everywhere (a partial update skips `undefined` and
writes `null`). Do not introduce typed structs for rows or bodies.

**Use `js.rs` wherever JavaScript semantics show.** `js::truthy` for `||`,
`!x` and `if (x)`; a plain null/absent check for `??`. `js::num(f64)` to build
a number (integral values print as `5`, not `5.0`). `js::number_to_string`
for `String(n)` and template literals, never `format!("{}", f64)`, wherever
the text is stored, hashed or compared. `js::to_fixed`, `js::math_round`,
`js::parse_float`, `js::parse_int` for their JavaScript namesakes.
`js::js_length` for `string.length`.

**Dates are `js::JsDate`.** `JsDate::parse` is `new Date(text)` /
`Date.parse`; the `get_*` methods are local time in the process time zone
(`TZ`), `get_utc_*` are UTC; `JsDate::from_local(y, m, d, …)` is
`new Date(y, m, d, …)`. `common::date` has `local_date` (`new LocalDate`),
`get_date_string`, `get_squashed_date_string`, `get_date_time_string`. Never
reach for `chrono` directly in ported logic.

**Database values are JSON values.** `pool().query(sql, &[json!(…)])` binds
JSON values the way the TypeScript server's Bun driver did (see the header of
`server/postgres/client.rs`): numbers and booleans go typed, everything else
untyped. Pass a `Date` as its ISO string (`date.to_json()`), an array as
a JSON array, an object as a JSON object. Rows come back as `Obj`:
`NUMERIC`/`BIGINT` as numbers, `DATE` as `YYYY-MM-DD`, `TIMESTAMPTZ` as an ISO
string, json parsed.

**Tables and repositories.** A table is a `static TABLE: Table`
(`server/postgres/models/<name>.rs`) with the generic statements as methods
(`query`, `query_one`, `insert`, `update`, `upsert`, `upsert_many`,
`soft_delete`, …); `filters! { "col" => value }` builds a filter list and
`UpdateArgs { user_id: Some(…), ..Default::default() }` carries `update`'s
optional arguments. `Table::query*` validates every row it reads. A
repository function answers with a row's JSON as `to_json(&row)` gives it.
`with_transaction(|client| Box::pin(async move { … }))` runs its statements
in one transaction.

**Routes.** A handler is `async fn(ctx: &mut Ctx) -> HandlerResult`. Return
`ApiResponse::success()`, `::success_with(body)`, `::failed(message)`; set
`ctx.status` for any other status; return `Err` on a failure (the route layer
answers 500 and alarms). Each route file exports `pub fn routes() ->
Vec<Route>` built with `route!("POST", "/path", handler)` (add `scope = "…"`
for a required API-key scope). Validation goes through
`server/validation.rs`. Keep the order of checks: when two things are wrong
with a request, the answer names the one it always named.

**Messages and logs are kept verbatim**: response messages, log messages and
their context keys, alarm titles. Tests and operators both read them.

**Outbound HTTP goes through `server::alarm::http_client()`**, one shared
`reqwest` client that honours `HTTPS_PROXY` and the system certificate store.
It answers an error, never a panic, when no client can be built
(`alarm::build_client`): send that down the path a failed call takes.
Keep each request as it is sent: method, URL, query order, headers and body.
The conformance suite's fakes check the upstream calls.

**Fire-and-forget is `tokio::spawn`.** Work the answer does not wait for runs
in a task of its own; work it waits for is awaited.

**No panics on request data.** No `unwrap()`/`expect()`/indexing on anything
derived from a request, the database or an upstream answer.

**Comments say what the code is for**, in the present tense.

## Testing

Pure logic gets unit tests beside it (`#[cfg(test)]`). Everything reachable
over HTTP is covered by `conformance/` instead: see `conformance/README.md`.
Its tests assert whole answers; the harness also checks every answer's
headers against the server's header policy (`conformance/harness/headers.ts`),
which names every header each kind of answer may carry, and its fakes of the outside services refuse, and fail the test for, any
request the real service would refuse. So a change in what the server answers
or sends fails a test, and a change to the header policy is made in that file,
on purpose, with the server change that needs it.

## Where it differs from the TypeScript server

Everything the conformance suite exercises answered the same on both servers
while they ran side by side, and the suite's tests pin those answers. The
differences below were known and left in place. Each is either something
Rust's types or libraries cannot express, or a quirk of Bun's runtime rather
than of the TypeScript.

- **Numbers past the double range in a request body** (`1e999`). Bun's
  `JSON.parse` reads them as `Infinity`; `serde_json::Value` cannot hold a
  non-finite number, so Rust treats the whole body as unreadable, as if none
  was sent. Matching it would need a JavaScript value type in place of
  `serde_json::Value`.
- **An unreachable Plaid host.** Bun's axios, sent through an HTTPS proxy,
  never settles, and the request hangs until Bun's idle timeout resets the
  connection. Rust answers 500 and alarms at once.
- **Wording of transport and parse errors** from upstream calls (reqwest
  against axios or `fetch`, JSON parse errors, `TypeError`s for malformed
  answers) is close to Bun's, not identical. It shows in logs and alarm text,
  and in an item's `last_sync_error` after a failed sync, which is stored and
  answered with the item by `GET /accounts` (the client does not show it).
- **Plaid webhook signatures** are verified for ES256 (P-256) only, the one
  algorithm Plaid signs with; `jose` would also accept others.
- **Time-zone data.** Rust reads the system tz database, Bun the copy inside
  its ICU. Where the two versions disagree, local times differ too: for
  example Europe/Dublin in 1925, Asia/Tehran in 1979, and Africa/Casablanca's
  predicted changes from 2027.
- **Date text with a vertical tab and non-ASCII Latin-1 characters.**
  JavaScriptCore turns the vertical tab into a space only in strings it keeps
  as 16-bit, which depends on where the string came from; Rust treats such
  text as 8-bit.
- **Unicode tables.** Merchant-name keys fold case and classify letters, and
  the address of an invitation to share data is lower-cased and checked for
  white space, with Rust's Unicode tables, which can disagree with
  JavaScriptCore's for characters added in recent Unicode versions.
- **Concurrent upstream calls.** Where the TypeScript runs calls with
  `Promise.all`, Rust sends them one at a time in Bun's usual order: the
  detail and price lookups of `POST /validate-ticker`, and the Plaid calls
  of an item's sync (`plaid::util::in_call_order`). Bun's own order was
  fixed in the first case and racy in the second; this server's is fixed in
  both, and the conformance tests pin it (`expectPhases` in
  `sync-plaid.test.ts`). Only latency differs.
- **When one of two concurrent branches fails.** `Promise.all` rejects at
  the first failure and leaves the other branch running in the background;
  Rust waits for both and reports the first failure in branch order. The
  upstream calls and database writes come out the same; the timing of the
  answer and of log lines does not.
- **`undefined` in log context.** Bun's logger prints a context of only
  undefined values as `{}`; Rust has no `undefined` and prints nothing. It
  shows on one webhook log line, for a body without an `item_id`.
- **One posture.** The TypeScript server took a production mode from the
  environment, and outside it sent the session cookie without `Secure`, sent
  no `Strict-Transport-Security`, and logged coloured text. This one always
  runs as that server did in production.
- **Error stacks in logs.** A logged error's `stack` lists the Rust functions
  it passed through, not TypeScript files, and its `message` includes the
  context Rust adds on the way up (`outer: inner`). Its `name` is the
  TypeScript error class where Rust has a matching error type (`AxiosError`
  for Plaid, `error` for one Postgres reported, `ModelValidationError`, the
  identity provider's errors), and `Error` otherwise.
- **When an idle connection closes.** Both close a connection 10 seconds after
  its last byte (90 for an event stream). Bun checks its deadlines on a coarse
  timer and closes up to about 4 seconds later.
- **Shutdown.** On `SIGTERM` both stop taking connections. Rust then waits up
  to 10 seconds for the requests it is still handling before closing the
  database pool. Bun closes the pool once no query is running and exits, so a
  request waiting on an upstream between two writes stops there.

## Running it in production

There is no other way to run it: the session cookie carries `Secure`,
responses a route produced and the client files carry
`Strict-Transport-Security`, and the log is one JSON line per entry (warnings
and errors on stderr, the rest on stdout). Serve it over HTTPS
(`docs/GETTING_STARTED.md`, "HTTPS").

The image is built from `Dockerfile`: the client and this server, on Debian.
It listens on `PORT` (3005 by default) and answers its own health check
(`budget-healthcheck`: the API answers and the client is served). Its builder
runs the client's checks, then Clippy and the unit tests here; the
conformance suite needs a database, so only CI runs it. The server migrates
the schema at start.

CI builds this image for every pull request and starts it beside Postgres
(the `image` job in `.github/workflows/ci.yml`). CD builds it again from
`main` (`.github/workflows/cd.yml`) and pushes it.
