# Deployment

## Production

Build and start the server:

```bash
bun run build
bun run start-server
```

The server listens on port 3005. Serve it over HTTPS: the session cookie
always carries `Secure`, and responses carry
`Strict-Transport-Security: max-age=31536000; includeSubDomains`, which asks
browsers to reach the host and every subdomain of it over HTTPS only, for a
year (see [HTTPS](GETTING_STARTED.md#https)). The log is one JSON line per
entry. There is nothing to set for any of this.

Before PR 1163 the server read `NODE_ENV`, and only `production` turned this
posture on; a deployment that still sets it needs no change, since nothing
reads it now. One that did not set it gets the `Secure` cookie, the header
and JSON logs from that version on.

## Database

The server keeps its data in [hoie-database](https://github.com/hoiekim/database),
in one database named by `DATABASE_URL`
(`database://<database>:<password>@<host>:5454`; see
[Getting Started](GETTING_STARTED.md#environment-variables)). Make the
database once, as the server's administrator, with the password the URL
carries:

```bash
DATABASE_PASSWORD=<password> database create budget
```

The server makes and updates its tables itself when it starts, under a
lock, so two copies starting at once (a rolling deploy) don't both change
the schema. `budget-server migrate` does only that and exits: run it to
make the tables without starting the server. Neither ever drops a table or
a column.

### Moving from Postgres

The server ran on PostgreSQL up to the release that moved it to
hoie-database. A deployment moves its data across once, with
`scripts/migrate-from-postgres.ts`; Postgres is only read, so going back is
the previous image with the previous settings.

1. Make the database (above), and its schema with the new image:

   ```bash
   DATABASE_URL=database://budget:<password>@<host>:5454 budget-server migrate
   ```

2. Stop every copy of the server, so nothing changes in Postgres while it is
   copied.
3. Copy, from a checkout of this repository after `bun install`, with the URL
   of the Postgres database the server used (its `POSTGRES_*` settings) and
   the new database's:

   ```bash
   SOURCE_POSTGRES_URL=postgres://<user>:<password>@<host>:5432/<database> \
   TARGET_DATABASE_URL=database://budget:<password>@<host>:5454 \
   bun scripts/migrate-from-postgres.ts
   ```

   It copies every table, then checks each: the same number of rows on both
   sides, and the same values. It exits 0 when every table matches, 1 when
   one doesn't, and 2 when it can't start (for instance, a target without
   the schema). A run that stopped part way can be run again.
4. Replace the `POSTGRES_*` settings with `DATABASE_URL`, and start the
   server.

Once no deployment needs to go back, Postgres (and its `pg_trgm` extension)
can go, and with it the script and `scripts/postgres-schema.sql`, which its
test uses.

## Docker

```bash
docker-compose up -d
```

The app will be available at http://localhost:3005.

## CI/CD

Merges to `main` trigger:

1. Docker image build from `Dockerfile` — its builder stages run `bun run lint`, `bun run typecheck`, `bun run test` and `bun run build-client`, then `cargo clippy`, `cargo test` and the server's release build (build fails if any of these fail)
2. Push to Docker Hub
3. Deployment webhook

### Pull Request Checks

`ci.yml`'s `test` job runs ESLint (`bun run lint`), TypeScript
(`bun run typecheck`) and the suite with coverage thresholds
(`bun run test:coverage`). A `build` job runs `bun run build-client` after
it (`needs: test`); the `conformance` job compiles and tests the server. The
`image` job builds the image from `Dockerfile`, starts it beside hoie-database,
waits for its health check to report `healthy`, fetches `/api/health` from the
runner, and checks that it exits 0 on `SIGTERM`. It pushes nothing.

### Where the checks actually gate

There are two independent places the checks run, and they cover different
risks:

| Trigger | Runs | Gates |
|---------|------|-------|
| `ci.yml` on `pull_request: [main]` | lint, typecheck, test **with coverage thresholds**, client build; Clippy, Rust unit tests, conformance suite; the image's build and start | Nothing mechanically — it is a visible signal on the PR. `main`'s ruleset requires a review and thread resolution, but has no required status check, so a red run does not block the merge button |
| `Dockerfile` builder stages, via `cd.yml` on `push: [main]` | lint, typecheck, test, client build; Clippy, Rust unit tests, server build | The deploy — `docker-push` fails, and `deploy` is `needs: docker-push`, so nothing ships |

**The image's builder stages are the only mechanical gate.** Every commit that reaches
`main` came from a PR that had the checks run against it — but not against
the merged result. `ci.yml` triggers only on `pull_request`, so it runs
against the PR's ephemeral merge ref, a different SHA from the squash commit
that lands, and different *content* whenever `main` advances between the last
PR run and the merge. Nothing enforces that those runs were green either.
What enforces correctness is the second row: the same TypeScript checks minus
the coverage threshold, and the server's Clippy and unit tests, re-run
against the merged commit inside the Docker build,
so a squash-merge that combines two individually-green PRs into a broken
result fails the image build and never reaches production.

Both install the JavaScript packages `bun.lock` pins, with
`bun install --frozen-lockfile`, so the PR run and the image build check the
same versions. The install fails when `package.json` and `bun.lock`
disagree.

The two sets are not quite identical. `ci.yml` runs `test:coverage`, which
also enforces the thresholds in `scripts/check-coverage.ts`; the builder
stage runs plain `test`. A coverage regression is therefore caught on the PR
only. So are the server's unit tests that need a database, and a failure of
the conformance suite: they need a database server, so only `ci.yml` runs
them. So is an image that builds but does not start: `cd.yml`
pushes the image without starting it.

### Decision: CI does not trigger on `push: [main]`

`ci.yml` deliberately has no `push: branches: [main]` trigger. **Do not add
one.** It has been proposed and rejected twice — #438, closed 2026-06-07,
and #560, implemented as #640 and pivoted away from. (#218 is adjacent but
distinct: it asked for branch protection, a `needs: ci` dependency, or
post-deploy rollback, not this trigger.) The reasoning:

- A `push` trigger fires *after* the commit is already on `main`, so it
  prevents nothing. It is a detector, not a gate.
- It would not block a bad deploy either: it runs in parallel with `cd.yml`,
  which does not depend on it.
- The failure mode it claims to catch — a squash-merge producing a state no
  PR run ever saw — is already caught by the image's builder stages, which
  run the full check set against exactly that merged commit and fail the
  deploy.
- It would newly cover nothing. The only pushes a `push: [main]` trigger adds
  over `pull_request` are direct pushes to `main`, and `main`'s ruleset
  (`protect_main`, `enforcement: active`, a `pull_request` rule and no bypass
  actors) forbids those for every actor, owner included.

Pre-merge enforcement, if it is ever wanted, is a repository setting — adding
the `test` / `build` contexts as required status checks on `main`'s ruleset,
or a merge queue — rather than a workflow change. It is a different change
from the one rejected here, and nothing currently tracks it: #218 asked for
it but was closed as completed by #221, which only bumped action versions, so
the required-status-check option was never actually implemented. Treat it as
untracked, not as a live item.
