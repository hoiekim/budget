# Conformance suite

The tests for the app's HTTP API, run against the server (`src/server`). The
tests drive a real server process over HTTP against a real hoie-database
server, with every outside service (Plaid, SimpleFin, Polygon, Yahoo, BLS,
Discord, the monitor, the identity provider) replaced by a fake. The server has no
test-only code: it is started the way production starts it.

```bash
bun run test:conformance                # builds the server and runs every file
bun run test:conformance:update-schema  # the same, writing fixtures/schema.json from the run
bun conformance/run.ts tests/login.test.ts --tz America/Los_Angeles
cd conformance && bun test --timeout 30000 tests/login.test.ts   # one file, directly (after `cargo build`)
```

It needs a running hoie-database server, named by an administrator's URL in
`CONFORMANCE_DATABASE_URL` (default `database://:admin@127.0.0.1:5454`: no
database name, the administrator's password), and the `openssl` command. Each
started server gets a database of its own, made with a password of its own
and dropped when the server stops; the server is given it as
`DATABASE_URL=database://<name>:<password>@<host>:<port>`.
`CONFORMANCE_VERBOSE=1` echoes each server's log. `CONFORMANCE_SERVER_BIN`
names a server binary to test in place of `target/debug/budget-server`.

## How answers are checked

Three things check what the server does, and a test fails on any of them:

- **The tests' assertions.** Each test asserts whole response bodies, what
  was stored (through `stack.db`), and what the server asked its upstreams
  (through `stack.upstream.<fake>.seen()`). A field no assertion names is a
  field nothing checks, so assert the whole body (see
  [Writing tests](#writing-tests)).
- **The header guard** (`harness/headers.ts`). The test client checks every
  answer it receives against the server's header policy: the security
  headers, HSTS, `Content-Type` and the cookies each kind of answer carries,
  and that it carries no other header than those and the few the HTTP stack
  adds on its own. An answer that breaks it throws from the request, failing
  the test that made it, whatever it asserts.
- **Strict fakes** (`harness/upstreams/`). Each fake states the contract of
  the service it stands for: what the real service requires of every request
  (method, `Content-Type`, credentials, required fields). A request that
  breaks it gets the real service's refusal and is recorded as a contract
  violation, which fails the test even when the server copes with the
  refusal.

### The header policy

`HEADER_POLICY` in `harness/headers.ts` has a row per kind of answer, each
naming the server code that builds it:

| Kind | Carries | Cookies |
|---|---|---|
| routed (`final_response_headers`) | `SECURITY_HEADERS`, HSTS, `Content-Type: application/json` | the session cookie: required when a route that is not public ran without an `Authorization` header, refused for an API key's caller |
| routed, no body (`Reply::None`) | `SECURITY_HEADERS`, HSTS, no `Content-Type` | as routed |
| before routing (`json_response`: rate limits, the API key check, the authentication gate, no route, so every HEAD under `/api`) | `SECURITY_HEADERS`, no HSTS, `Content-Type: application/json` | none |
| event stream (`GET /events`) | `SECURITY_HEADERS`, `text/event-stream`, `Cache-Control`, `Connection: keep-alive`, `X-Accel-Buffering` | none |
| redirect (single sign-on) | `SECURITY_HEADERS`, HSTS, `Location`, no `Content-Type` | the login cookie, the session cookie |
| client file (`serve_static`) | `SECURITY_HEADERS`, HSTS, a `Content-Type`; `Accept-Ranges` and `Content-Range` on a range request | none |
| body too large (`payload_too_large`) | `Connection: close`, no `Content-Type` | none |
| internal error (`internal_error`) | `SECURITY_HEADERS`, no HSTS, `Content-Type: application/json` | none |

A cookie the server sets must have the exact shape `build_session_cookie`,
the sign-in's login cookie or the connector's consent cookie gives it. Every other header an answer carries
must be one its row names, or one of the headers hyper, the server's HTTP
stack, adds on its own (`TRANSPORT`: `Date`, `Content-Length`,
`Transfer-Encoding`, `Connection`, each with what adds it). Any other header
fails the test: one the server starts sending (`Access-Control-Allow-Origin`,
`Vary`, `Server`, …) changes what clients are promised as much as one it
stops sending. A header the row pins to a value fails too when it is sent
twice, since its two values, read together, are not that value. Two rows record what looks like a
gap in the server rather than hide it: the event stream has no HSTS, and a
body too large carries none of the security headers.

Answers a test reads some other way are held to the policy as well: those
read with `fetch` (client files compared byte for byte, a streamed body that
is cut off, the stack's health probe while a server starts) through
`assertFetchedHeaderPolicy`, and those read off a raw connection
(`net.connect`, for requests `fetch` will not send) through
`assertRawHeaderPolicy`. A test that reads an answer another way calls one of
them. Nothing is left unchecked but what has no answer: the request
`connections.test.ts` aborts before it is answered, and its connection that
never sends a request.

`answerKind` says which row an answer falls under, from the request and the
answer's status and body (never from the headers being checked, but for the
429 and 500 that are given both before and inside a route). A change to the policy is
a change to what clients are promised: make it on purpose, with the server
change that needs it.

- **A new header on a kind of answer:** add it to that row, under `headers`
  with its value when the answer always carries it, or under `optional` with
  the pattern its value matches when only some do. A header hyper adds on its
  own, whatever the answer, goes in `TRANSPORT`, with a comment saying what
  adds it.
- **A new kind of answer, or a change to one:** add or change its row, with
  the server code that builds it as `source`, and teach `answerKind` to tell
  it apart. A test of the new answer asserts its headers too.
- **An answer the policy deliberately does not describe:** pass
  `skipHeaderPolicy: "<why>"` with that one request. Keep these rare; no test
  needs one today.

### The fakes' contracts

Each fake registers its contract with `hub.contract(host, check)`
(`harness/upstreams/hub.ts`). The check runs before any handler, including
those a test registers, and answers a request that breaks it with the real
service's refusal:

| Service (fake) | What every request needs |
|---|---|
| Plaid (`plaid.ts`), every environment | a POST of a JSON object (`Content-Type: application/json`); the client id and secret (`PLAID-CLIENT-ID` / `PLAID-SECRET`, or `client_id` / `secret` in the body); the endpoint's required fields (`access_token`, `public_token`, `institution_id` and `country_codes`, `key_id`, the dates of `/investments/transactions/get`, `/link/token/create`'s `user`, `client_name`, `language`, `country_codes`, and `products` outside update mode) |
| SimpleFin bridge and claim (`simplefin.ts`) | a claim is a POST; `/accounts` is a GET with Basic credentials |
| Polygon (`polygon.ts`) | a GET with the API key (`apiKey`, or `Authorization: Bearer`) |
| Yahoo (`yahoo.ts`) | a GET with a browser `User-Agent` |
| BLS (`bls.ts`) | a POST of JSON (`Content-Type: application/json`) naming `seriesid`, and a `registrationkey` on v2 |
| Discord (`discord.ts`) | a POST of JSON (`Content-Type: application/json`) with `content` or `embeds`, an embed's title at most 256 characters and its description at most 4096 |
| The monitor's event API (`monitor.ts`), pushed to only when a test sets `MONITOR_ENV` | a POST to `/events` with the source's token (`Authorization: Bearer`), a body of at most 64 KiB, and one event or a list of 1 to 50 the monitor can read: `kind`, `severity` (`info`, `warning`, `error`) and a `title`; `detail`, `key` and `id` strings; a `threshold` of `>0` or `>N/<window>` (no `notify`, which it refuses); `fields` at most 20 names with a string, number, boolean or null each |
| The identity provider (`issuer.ts`), over the back channel and at its own host | discovery and the key set are GETs; the token, introspection and revocation endpoints take a POST of a form; the token endpoint needs `grant_type` and the client's credentials, with `code`, `redirect_uri` and `code_verifier` for a code (every authorization request the server makes carries a PKCE challenge) and `refresh_token` for a refresh; introspection needs `token` and the caller's Basic credentials; revocation needs `token` and the client's credentials |

A violation is recorded on the hub. The global `afterEach` in
`harness/preload.ts` fails the test after which any is left, and
`Stack.stop()` fails the file's `afterAll` for one that came after the last
test. A test that means the server to send a refused request says so, with a
comment saying why:

```ts
stack.upstream.hub.expectViolation({ host: PLAID_PRODUCTION_HOST, path: "/item/remove", rule: /access_token/ });
```

- **A new outbound call:** check what the real service requires of it (its
  API reference, and what the server sends: `src/server/src/server/…`), add
  the rules to that fake's contract, and answer a refused request the way
  the service does. Do not invent rules the service does not have: a
  parameter it treats as optional is no violation.
- **A new outside service:** a fake of its own under `harness/upstreams/`,
  registered with `hub.on`, with its contract registered with
  `hub.contract`, and a row in the table above.

## How it works

- **`harness/stack.ts`** — `startStack(options)` makes an empty database,
  starts the fakes, and starts the server on a free port. It returns a `Stack`: clients
  (`stack.anonymous()`, `stack.login()`), the database (`stack.db`), the fakes
  (`stack.upstream`), the server's log, and `stack.restart()`. A file starts
  one stack in `beforeAll` and stops it in `afterAll`; a file that needs other
  settings (single sign-on on, no Polygon key) starts its own with `env`.
- **`harness/log.ts`** — the server prints one JSON object per log entry
  (`stack.logs`, as printed; `stack.entries`, parsed). Tests match text
  against each entry read the way a person would write it, `message`, a
  space and the context as JSON, then the error's message on a line of its
  own: `stack.logCount('Sync holdings failed {"itemId":"x"}')`,
  `stack.waitForLog("Scheduled sync completed")`, and
  `stack.loggedContext(text)` for the context of the latest entry that
  matches.
- **`harness/upstreams/hub.ts`** — the server calls its upstreams at fixed
  `https://` hosts. Each one started is given `HTTPS_PROXY` pointing at a
  local proxy that hands every connection to one TLS server holding a
  throwaway certificate the server is told to trust (`harness/certs.ts`). Fakes
  register handlers per host with `hub.on(host, handler)`; the newest handler
  is asked first and may pass. Every call is logged in `hub.requests`, and
  every contract violation in `hub.violations`.
- **`harness/client.ts`** — an HTTP client that keeps cookies like a browser
  tab and never follows redirects, and checks each answer's headers
  (`harness/headers.ts`). Paths are under `/api` unless written with a
  leading `//`. `harness/sse.ts` reads `GET /events` the way a tab's
  `EventSource` does, with the same check.
- **`harness/database.ts`** — `stack.db`, the server's own database: seed
  what no endpoint creates, assert what a request stored. `insert(table, row)`
  (answers the row), `insertMany`, `rows(table, where, orderBy)`, `one`,
  `pick(table, columns, where, orderBy)`, `stored` (rows as plain JSON),
  `count`, `update(table, where, set)` and `remove(table, where)`; a `where`
  is `{ column: value }`, with `null` for IS NULL and `oneOf`, `distinctFrom`,
  `like`, `before` and `after` for the rest. Values are written as their
  column's type (text into a uuid, date, timestamp or decimal column is
  parsed) and read back as Bun's driver read Postgres' (a uuid or decimal as
  text, a timestamp or date as a `Date`). Anything else is written with the
  client's builders (`Query`, `col`, `call`, `now().sub(hours(1))`) through
  `stack.db.from(table, where)` and `stack.db.query(query)`. The database has
  no triggers: `refuseWrites(table, where, run)` makes every write of the
  matching rows fail while `run` runs (the error `WRITE_REFUSED`), and
  `refuseDeletes(table, keys, run)` every delete of those rows.
- **`fixtures/schema.json`** — the schema a server start creates, every
  table as the database describes it (columns, types, nullability, defaults,
  primary key, indexes, foreign keys, checks), which `tests/schema.test.ts`
  compares the database with. After a deliberate
  schema change, write it again with `--update-schema` and commit it with the
  change.

## Writing tests

A test file covers one group of endpoints, **every branch of each**: read the
route and the repository functions it calls, and write a case for every
`return`, every thrown error, and every condition that changes what is stored
or answered. In particular:

- every validation message, with each wrong type, `null`, absent, empty, out
  of bounds, and the boundary value itself;
- every kind of data the endpoint handles (each account type, transaction
  shape, snapshot type, provider, nullable column set and unset);
- ownership: another user's row, a row that does not exist, a soft-deleted row;
- anonymous access (401) and, where it applies, API-key access;
- the stored result, read back through `stack.db`, not only the response;
- what the server asked its upstreams, through `stack.upstream.<fake>.seen()`.

Rules that keep the suite the same on any machine:

- Assert whole response bodies with `toEqual`, building the expected value
  from what the test created. Match generated values by shape
  (`expect.stringMatching`, `expect.any(String)`). A new route's tests assert
  the whole body of each kind of answer it gives.
- Do not assume a time zone or today's date. The run sets `TZ` for the
  servers and the test process alike; compute dates from `new Date()` with
  local-time methods, as the servers do. CI runs the suite in UTC and in
  America/Los_Angeles: the server names the day of an instant in its local
  time, so an instant at UTC midnight falls on the day before in Los
  Angeles.
- Give requests that touch a rate limit their own address
  (`headers: { "X-Real-IP": "10.x.y.z" }`); limits are per address and live
  for the server process.
- Do not write down the test process's own address. Where the host has IPv6
  the servers see `::ffff:127.0.0.1`, where it has not `127.0.0.1`; ask
  `loopbackAddress()`.
- Where the server makes upstream calls at once and they arrive in no fixed
  order, compare them sorted, and say why in a comment.
- Wait for background effects with `stack.waitFor(() => …)` or
  `stack.waitForLog(…)`, never with a fixed sleep.

## Pinned behaviours

The tests pin what clients have always been answered.

Where the server does something that looks like a bug, a test pins what it
does too, so the behaviour clients see changes only on purpose. Each test
that pins one says so in a comment above it. Fixing one means changing the
server and that test together.

| Behaviour | Pinned in |
|---|---|
| `GET /recurrings` with a `start-date` the database cannot read answers 500 and alarms, instead of a validation message | `recurrings.test.ts` |
| `POST /recurrings` with a `recurring_id`, and `DELETE /recurrings` with an `id`, that is not a UUID answer 500 and alarm | `recurrings.test.ts` |
| Pairing a suggested pair again with `status: "confirmed"` leaves it suggested | `transfers.test.ts` |
| A transaction can be paired with itself | `transfers.test.ts` |
| Transfer detection counts a suggestion it does not store when a deleted pair holds the same transactions, and a stranger's pair for them makes its insert fail ("Failed to insert transfer pair") | `detect-transfers.test.ts` |
| A plan-statement row whose id someone else's row holds is counted as written but not stored | `plan-statement.test.ts` |
| A plan-statement answer naming deleted rows still sends all three change events, though nothing was written | `plan-statement-effects.test.ts` |
| One failed price backfill after a plan-statement import stops the pricing of every later security | `plan-statement-effects.test.ts` |
| A Plaid `ITEM_LOGIN_REQUIRED` during sync marks the item bad, yet records the sync as a success | `sync-plaid.test.ts` |
| The `PENDING_EXPIRATION` webhook marks an item bad whatever its provider | `plaid-webhook.test.ts` |
| The `ITEM_UPDATED` webhook on a SimpleFin item asks Plaid's `/item/get` with the SimpleFin URL as access token, and answers 500 | `plaid-webhook.test.ts` |
| A pending SimpleFin transaction is stored as posted | `sync-simple-fin.test.ts` |
| An invitation to an address the demo account has is sent, though one to its username is refused; the demo account sees and can decline it, and only accepting is refused | `sharing-email.test.ts` |

One more is worked around rather than pinned: each SimpleFin sync gives every
holding's security a new random id; tests read the id back instead of naming
it.
