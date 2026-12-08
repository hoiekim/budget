# Development

## Quick Start

```bash
bun install            # Install dependencies
bun run dev            # Start dev server (client + server)
bun run build          # Build for production
bun run start          # Build and start production server
bun run lint           # Run ESLint
bun run lint:fix       # Run ESLint with auto-fix
bun run typecheck      # Run TypeScript type checking
bun run lint:conformance       # Run ESLint on the conformance suite
bun run typecheck:conformance  # Type-check the conformance suite
```

## Dev Server

Run client and server together:

```bash
bun run dev
```

Or separately:

```bash
bun run dev-client     # Vite dev server on :3000 (proxies /api to :3005)
bun run dev-server     # Server on :3005 (`cargo run`; run it again after a change)
```

The server reads its settings from the environment, not from `.env.local`
itself: export them first (see [Getting Started](GETTING_STARTED.md)).

## Server

`src/server` is the server, in Rust:

```bash
cargo build                    # debug build at target/debug/budget-server
cargo test                     # its unit tests
cargo clippy --all-targets -- -D warnings   # its lints, as CI runs them
bun run test:conformance       # the HTTP suite against it (needs PostgreSQL)
```

See `src/server/README.md` for its conventions and `conformance/README.md`
for the suite.

## Build

```bash
bun run build          # Build server + client
bun run build-server   # Server only (release build, copied to build/server/)
bun run build-client   # Client only (Vite, outputs to build/client/)
```

## Common Tasks

### Adding a New API Route

1. Create route file in `src/server/src/routes/<domain>/`
2. Export its `routes()`, built with `route!("GET", "/path", handler)`
3. Add it to `src/server/src/routes/<domain>/mod.rs`
4. Define the response type the client reads in `src/client/common/api.ts`
5. Cover every branch of it in `conformance/tests/` (see
   `src/server/README.md` and `conformance/README.md`), asserting the whole
   body of each answer; give each upstream call it makes its service's rules
   in that service's fake (`conformance/harness/upstreams/`)

### Adding or Updating a Dependency

`bun.lock` pins every JavaScript package to an exact version, and CI and the
Docker build install from it with `bun install --frozen-lockfile`. Change a
dependency through Bun, which updates both files, then commit `package.json`
and `bun.lock` together:

```bash
bun add --dev <package>@<range>   # add one, or change its range
bun update <package>              # move it to the newest version its range allows
bun remove <package>
```

Every package is a dev dependency. The server is Rust, and Vite bundles what
the client uses into `build/client`, so nothing installs or loads these
packages at run time.

### Adding a New Component

1. Create folder in `src/client/components/`
2. Add `index.tsx` and optional `index.css`
3. Export from `src/client/components/index.ts`

### Adding Database Tables/Columns

Schema migrations run automatically on server startup. The migration system compares the table definitions with the actual database schema and adds missing columns.

1. Add the table in `src/server/src/server/postgres/models/`
2. Add repository in `src/server/src/server/postgres/repositories/`
3. Define the schema in the table's definition
4. Server startup will automatically add any missing columns
5. Write `conformance/fixtures/schema.json`, the schema the conformance suite expects, with `bun run test:conformance:update-schema`, and check its diff is the change you made

**What's automatic:**
- Adding new columns to existing tables
- Detecting type mismatches (logged as warnings)

**What requires manual migration:**
- Dropping columns
- Renaming columns
- Changing column types
- Creating new tables (add to `tables()` in `models/mod.rs`)

See `src/server/src/server/postgres/migration.rs` for implementation details.

### Dark Mode CSS

The app is dark-mode only. When adding grey/neutral colors, use the transformation:

```
dark = 1 - 0.9 × light
```

Common mappings (light → dark):

| Light | Dark |
|---|---|
| `#fff` | `#0d0d0d` |
| `#eee` | `#111` |
| `#ddd` | `#1f1f1f` |
| `#ccc` | `#2d2d2d` |
| `#bbb` | `#3b3b3b` |
| `#aaa` | `#494949` |
| `#888` | `#636363` |
| `#666` | `#7b7b7b` |
| `#555` | `#888` |
| `#333` | `#a3a3a3` |

**Exception:** Elements with the `.colored` class use their original light-mode colors unchanged.

## Scheduled Background Work

The server's hourly background job lives in `src/server/src/server/compute_tools/schedule.rs` (`scheduled_sync`). It runs, in order:

1. Plaid / SimpleFin sync for every connected item
2. `run_auto_suggestions` — applies per-merchant category suggestions (see [ARCHITECTURE.md — Transaction Categorization](ARCHITECTURE.md#transaction-categorization-auto-suggest))
3. `run_transfer_detection` — pairs cross-account transfers
4. `run_recurring_detection` — detects recurring transactions from repeat charges
5. `refresh_active_security_snapshots` — refreshes market-data-backed snapshots for active securities

Each lives in its own module under `compute_tools/`, with its unit tests beside it.
