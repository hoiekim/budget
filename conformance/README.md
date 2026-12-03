# Conformance suite

The tests for the app's HTTP API, run against the server (`src/server`). The
tests drive a real server process over HTTP against a real PostgreSQL
database, with every outside service (Plaid, SimpleFin, Polygon, Yahoo, BLS,
Discord, the identity provider) replaced by a fake. The server has no
test-only code: it is started the way production starts it.

```bash
bun run test:conformance                 # builds the server, runs every file, compares with the fixtures
bun run test:conformance:update-fixtures # the same, writing the fixtures instead of comparing
bun conformance/run.ts tests/login.test.ts --tz America/Los_Angeles
cd conformance && bun test --timeout 30000 tests/login.test.ts   # one file, directly (after `cargo build`), not compared
```

It needs a PostgreSQL the run may create databases in (default
`postgres:postgres@127.0.0.1:5432`; override with `CONFORMANCE_PG_HOST`,
`_PORT`, `_USER`, `_PASSWORD`), with `max_connections` of a few hundred since
each started server keeps a pool of 20, and the `openssl` command.
`CONFORMANCE_VERBOSE=1` echoes each server's log. `CONFORMANCE_SERVER_BIN`
names a server binary to test in place of `target/debug/budget-server`.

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
  is asked first and may pass. Every call is logged in `hub.requests`.
- **`harness/client.ts`** — an HTTP client that keeps cookies like a browser
  tab and never follows redirects. Paths are under `/api` unless written with
  a leading `//`.
- **`harness/postgres.ts`** — `stack.db.query/one/insert/rows` on the
  server's own database: seed what no endpoint creates, assert what a request
  stored.
- **`harness/transcript.ts`, `harness/normalize.ts`** — every exchange, and
  every upstream call the server made, is recorded per test file into
  `conformance/.transcripts/<file>.json` (git-ignored), with generated values
  masked. See [Fixtures](#fixtures).
- **`fixtures.ts`** — compares each transcript with the file's committed
  fixture, `fixtures/transcripts/<file>.json`, and writes the fixtures on
  `--update-fixtures`. `run.ts` runs it after the tests.
- **`fixtures/schema.json`** — the schema a server start creates, which
  `tests/schema.test.ts` compares the database with. `--update-fixtures`
  writes it too.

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
  (`expect.stringMatching`, `expect.any(String)`).
- Do not assume a time zone or today's date. The run sets `TZ` for the
  servers and the test process alike; compute dates from `new Date()` with
  local-time methods, as the servers do.
- Give requests that touch a rate limit their own address
  (`headers: { "X-Real-IP": "10.x.y.z" }`); limits are per address and live
  for the server process.
- Do not write down the test process's own address. Where the host has IPv6
  the servers see `::ffff:127.0.0.1`, where it has not `127.0.0.1`; ask
  `loopbackAddress()`.
- Mark an exchange whose answer is inherently different per run with
  `noCompare: true` so it is left out of the transcript; say why in a comment.
- Wrap a request whose upstream calls the server starts at once, and which
  reach the upstream in no fixed order, in `stack.upstream.hub.unordered(() => …)`:
  the calls that arrived meanwhile are then compared as a set, per host. Use
  it only where the order is racy, and say why in a comment.
- Wait for background effects with `stack.waitFor(() => …)` or
  `stack.waitForLog(…)`, never with a fixed sleep.
- Run a new or changed test file with `--update-fixtures`, and read its
  fixture's diff before committing it: it is everything the server answered,
  including what no assertion checks.

## Fixtures

`fixtures/transcripts/<file>.json` holds what the server answered to one test
file: each request (`"METHOD /path"`, and which of the file's servers it went
to), the answer's status, headers and body, and, per server and upstream
host, every call the server made. A run compares its transcripts with them
and fails on any difference, printed field by field with the fixture's value
and the run's. A test file without a fixture fails, and so does a fixture
without a test file.

So a fixture is a record of behaviour, like an assertion that covers every
field: **a change to one is a change in what the server answers, and is
reviewed as one.** When it is meant, write the fixtures again and commit them
with the change:

```bash
bun run test:conformance:update-fixtures                     # every file; also removes fixtures of deleted files
bun conformance/run.ts tests/login.test.ts --update-fixtures # one file's fixture only
bun conformance/run.ts --tz America/Los_Angeles --update-fixtures
```

Fixtures are written only from a run whose tests pass, and only where an
answer changed: the rest of the file keeps its bytes. A run with a test name
filter (`-t`) is neither compared nor written, since it records part of a
file.

What is normalized, so a fixture holds the same bytes on any machine:

- values the run generates, as before: UUIDs, `…Z` timestamps, API keys,
  tokens and JWTs, ports, epoch milliseconds within three days of the request
  (`<epoch-ms>`), and epoch seconds, kept only to the day (`<epoch-s:day N>`);
- the test process's address as the server reads it (`<loopback>`);
- order: object keys, arrays of objects (sorted by what they hold besides
  their dates, then by the rest), and the calls of one `unordered` window.

The ids the seed helpers give rows (`tx-1`, `acc-2`, `plan-anon-1`, …) are
kept as they are: they count from 1 in each test file, because `run.ts` runs
every file with a fresh module registry (`bun test --isolate`). So a file's
answers do not depend on which files ran before it, or on whether the whole
suite ran. Running a file with plain `bun test` alongside others numbers them
differently, which is one reason such a run is not compared.

Dates are kept, with the day the fixture was recorded (`"day"`, in the run's
zone and in UTC; an exchange recorded after midnight carries its own). The
tests mix dates they write literally with dates derived from the day they
run (yesterday, the 15th of three months ago, January six years ago), in the
same fields and even one URL, so no placeholder could tell them apart. The
comparison reads both days instead: a date in the run matches the fixture's
when it is equal, or the fixture's moved by exactly the days, months or years
between the fixture's day and the run's (in the run's zone or in UTC). On the
day a fixture was written only equality is left, and a date that is off by
anything else still fails. A test whose answers would differ by the day in
any other way, such as a rate computed from a series that ends last month,
is written so they do not (see `monthsThroughLastMonth` in
`tests/refresh-jobs.test.ts`).

Some answers differ by time zone: the server names the day of an instant in
its local time, so one given at UTC midnight (`2026-03`, `…T00:00:00Z`) falls
on the day before in Los Angeles, and with it a snapshot's id or a day it asks
prices for. CI runs the suite in UTC and in America/Los_Angeles, so where a file's answers in
Los Angeles differ from its UTC fixture, that zone has its own fixture under
`fixtures/transcripts/zones/America/Los_Angeles/`. `--update-fixtures` writes
those for the zone it runs in, so a change that reaches them is written in
both zones. It writes a zone's fixtures only while the zone's date is UTC's
(in Los Angeles, before 4 pm in winter and 5 pm in summer), and refuses
otherwise: the zone's answers are told from UTC's allowing for the days
between the two recordings, and while the dates differ those days include
the zone's own, so a date the zone answers a day apart from UTC would pass
for one that moved with the day.

## Pinned behaviours

The fixtures were recorded from this server, and checked to be the answers
the Bun server (the reference this one was ported from) gave to the same
tests, but for two 500 answers that Bun worded its own way (a malformed
cookie escape in `http.test.ts`, and a refused introspection in
`sso-api-keys.test.ts`). Since then the server always runs as Bun did in
its production mode, so the session cookie carries `Secure` and route
responses carry `Strict-Transport-Security`, which the Bun answers they were
checked against, given outside that mode, did not. Otherwise they pin what
clients have always been answered; together with the assertions, they are
what a change to the server is measured against.

Where the server does something that looks like a bug, the suite pins what
it does too, so the behaviour clients see changes only on purpose. Each test
that pins one says so in a comment above it. Fixing one means changing the
server, that test and its fixture together.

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
