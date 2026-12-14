# Architecture

## Tech Stack

- **Frontend**: React (TypeScript), built with Vite
- **Backend**: HTTP server in Rust (`src/server`)
- **Database**: [hoie-database](https://github.com/hoiekim/database)
- **Containerization**: Docker
- **External APIs**: Plaid, SimpleFin, Polygon, BLS

## Project Structure

```
budget/
├── src/
│   ├── client/               # Frontend React application
│   │   ├── components/       # Reusable UI components
│   │   ├── pages/            # Page components
│   │   ├── lib/              # Frontend utilities, hooks, models
│   │   ├── common/           # Data models, utilities, the API's response types
│   │   │   ├── models/       # Data models and types
│   │   │   ├── utils/        # Utilities
│   │   │   └── api.ts        # The API's response types
│   │   ├── public/           # Static assets (icons, manifest, splash screens)
│   │   ├── index.html        # HTML entry point
│   │   ├── start.tsx         # JS entry point
│   │   └── sw.ts             # Service worker
│   └── server/               # Backend server (Rust crate `budget-server`)
│       └── src/
│           ├── start.rs      # HTTP server
│           ├── server/       # Server utilities and integrations
│           │   ├── postgres/     # Database client, schema and operations
│           │   ├── plaid/        # Plaid API integration
│           │   ├── simple_fin/   # SimpleFin API integration
│           │   ├── sso/          # Optional single sign-on: settings, account linking, events
│           │   ├── mcp/          # MCP connector: OAuth sign-in and tools for AI agents to read, and if allowed change, the budget
│           │   └── compute_tools/  # Data processing utilities
│           ├── routes/       # API endpoints
│           │   ├── accounts/     # Account management
│           │   ├── api_keys/     # Scoped API key management
│           │   ├── auth/         # Single sign-on: sign-in, callback, identity provider events
│           │   ├── budgets/      # Budget management
│           │   ├── charts/       # Chart data
│           │   ├── client_error.rs  # Client-error reporting endpoint
│           │   ├── events/       # Event feed
│           │   ├── health.rs     # Health check endpoint
│           │   ├── recurrings/   # Recurring transaction management
│           │   ├── sharing/      # Invitations and membership of a data-sharing group
│           │   ├── transfers/    # Transfer pair management
│           │   ├── users/        # User management
│           │   └── webhooks/     # Webhook handlers
│           └── common/       # The part of src/client/common the server uses
├── conformance/              # HTTP test suite run against the server
├── docs/                     # Documentation
├── build/                    # Compiled output
└── scripts/                  # Development and maintenance scripts
```

## Data Models

Core models are defined in `src/client/common/models/`:

- **Account** — a financial account
- **Transaction** — a financial transaction
- **Budget / BudgetFamily** — budget plans and groupings
- **Item** — a connection to a financial institution
- **Snapshot** — point-in-time record of account balances, holdings, or security prices (discriminated by `snapshot_type`)
- **Chart** — visualization configuration
- **TransferPair** — pairs two transactions across accounts as a single transfer (suggested or confirmed)
- **CpiSnapshot** — one month of the BLS Consumer Price Index (global, not user-scoped; table `cpi_snapshots`)
- **Sharing** — who shares data with whom (`sharing_members`) and the invitations still open, to a user (`sharing_invitations`) or to an email address (`sharing_email_invitations`); server-side only, see below

### Data Sharing

Users who share data see one merged dataset: every route reads and writes the rows of the whole sharing group, while each row keeps the `user_id` of its owner. The owner shows in one place, the Configuration page, where each connection (`Item.user_id`) carries its owner's username. [SECURITY.md](SECURITY.md#data-sharing) has the access rules; [DATABASE.md](DATABASE.md#owner-scope) how a query states its scope.

On the client, `Data.sharing` (`GET /api/sharing`: the group's members and the open invitations) is fetched in Stage 1 of every sync and kept in memory. `useSharing` holds the actions; `SharingSection` on the Configuration page and `ShareDataProperties`, the page its Add User opens to send an invitation, are their only callers. The cache in IndexedDB and its delta cursor are valid for the group they were filled under, recorded beside the cursor in `localStorage`; what a tab holds in memory is valid for the members in its own `Data.sharing`. When a sync finds the group differs from either, it drops the cursor and restarts cold, so every open tab starts over and not only the first to notice. A `sharing_members-updated` event triggers that sync; a `sharing_invitations-updated` event refetches `Data.sharing` alone, unless the answer names other members, which it leaves to a whole sync.

### Projection Chart: Auto Goal Configuration

A projection chart's goal (living cost, its as-of date, tax rate, and yearly inflation) is either typed in, or — with `auto_goal_config` on — inferred on the client by `inferGoalConfig` (`src/client/lib/charts.ts`) through the `useGoalConfig` hook:

| Field | Source when auto | Fallback |
|---|---|---|
| Living cost | Sum of the monthly amounts of the budgets in `configuration.budget_ids` at today; income, zero and unlimited budgets add nothing (`getLivingCostAmount`, which the projection's budget picker also filters by, keeping selected rows so they can be turned off) | Stored manual value when no selected budget contributes |
| Living cost as of | Latest `active_from` among those budgets' active capacities ("periods"), walking into children for synced capacities | Start of the current month when no period is dated |
| YoY inflation | `Data.inflation`, synced from `GET /api/inflation` — compound annual CPI-U growth over the last 15 years of stored history (`src/server/src/server/inflation.rs`) | Stored manual value until the CPI backfill has a year of data, or while the fetch has not succeeded |
| Tax rate | Effective federal + state income tax rate on the gross income that leaves 12 × living cost (carried into the tax tables' dollars, the middle of `TAX_YEAR`, so a constant real living cost keeps its rate after that year) after tax, single filer, standard deduction (`client/common/utils/tax.ts`). The chart grosses living cost up by `1 / (1 - rate)`, which recovers that income | Federal only when no state can be inferred |

The residence state is the U.S. state that appears most often in `location.region` across the past 365 days of transactions (`inferResidenceState`). Tax tables live in `client/common/utils/tax-tables.ts` and are for one tax year (`TAX_YEAR`); local income taxes and payroll taxes are out of scope, and only the CT, UT and WI phase-outs are modeled. To roll forward a year, update `TAX_YEAR`, the federal table (the IRS Rev. Proc. for that year) and each state; the shape tests in `tax.test.ts` catch malformed entries. The manual values stay stored, so turning auto off restores them. In auto mode, the `?` icon beside the Goal Configuration label alerts `describeGoalInference`: how many selected budgets, which state and which CPI range each value came from, or why it fell back.

### Transaction Categorization (Auto-Suggest)

A transaction carries three correlated fields that together describe its current categorization state:

| Field | Type | Meaning |
|---|---|---|
| `label_category_id` | UUID \| null | The category the transaction is labeled under |
| `label_budget_id` | UUID \| null | The parent budget for `label_category_id` — written alongside it so the UI's category `<select>` (which filters options by budget) can render the value |
| `label_category_confidence` | number \| null | Confidence in [0, 1]; `null` means unlabeled |

The `label_category_confidence` field encodes four distinct states:

| Confidence | Meaning | UI signal |
|---|---|---|
| `null` | Unlabeled (`label_category_id IS NULL`) | Red dot in `TransactionRow` |
| `0` | User rejected a prior suggestion | Counted as a rejection signal for that merchant |
| `0 < c < 1` | Auto-suggest applied a label — user has not yet confirmed or rejected | Yellow dot in `TransactionRow` |
| `1` | User explicitly confirmed | No dot |

A prod backfill on 2026-05-13 set `label_category_confidence = 1` for every labeled row in `transactions`, so the `(category_id IS NOT NULL, confidence IS NULL)` combination is no longer expected in production data.

**Confirmation predicate.** Anywhere that distinguishes "user-confirmed" from "still suggested" uses:

```typescript
const isConfirmed = category_confidence === 1 && !!category_id;
```

Defined as `Transaction.isConfirmed()` in `src/client/lib/models/Transaction.ts`, called from `src/client/lib/hooks/calculation/budgets.ts` (budget-bar / unsorted-count) and `src/client/pages/TransactionsPage/filter.ts` (the `unsorted` filter). The `&& !!category_id` guard exists so a malformed `confidence=1, category_id=null` row goes to the unsorted bucket rather than into a `categories.get(null)` lookup that would silently drop it.

**Split transactions and confidence.** `split_transactions` carries `label_category_confidence` alongside `label_category_id` and `label_budget_id`, mirroring `transactions`. When budget calc folds splits into the family via `SplitTransaction.toTransaction()`, the split's own label flows through the `isConfirmed` check, so a user-confirmed split (`confidence === 1`) lands in the sorted bucket and an auto-suggested split (`0 < confidence < 1`) lands in unsorted. The route layer applies `infer_label_confidence` (see `src/server/src/server/infer_label_confidence.rs`) on `POST /split-transaction` to write `1` when the user explicitly sets a category and `0` when they clear it.

**Auto-suggest pipeline.** Suggestions are written by the hourly background job in `src/server/src/server/compute_tools/auto_suggest.rs` (`run_auto_suggestions`), scheduled from `schedule.rs`'s `scheduled_sync`. Per-merchant signal scoring (`evaluate_signal`) is documented in [DESIGN_PATTERNS.md](DESIGN_PATTERNS.md#auto-suggest-merchant-signal-scoring).

## External API Integrations

### Plaid

Connects to financial institutions to fetch account and transaction data. Integration lives in `src/server/src/server/plaid/`.

### SimpleFin

An alternative bank connection method using the [SimpleFin Bridge Protocol](https://www.simplefin.org/protocol.html):

1. **Setup token** → base64-decoded URL → POST exchange → access URL
2. **Access URL** → embedded credentials → Basic auth for data fetching
3. **Data translation** → SimpleFin types mapped to internal Plaid-compatible types

Key files:
- `src/server/src/server/simple_fin/tokens.rs` — token exchange and URL decoding
- `src/server/src/server/simple_fin/data.rs` — data fetching
- `src/server/src/server/simple_fin/translators.rs` — type mapping to internal models
- `src/server/src/server/compute_tools/sync_simple_fin.rs` — sync orchestration

### Polygon

Fetches metadata for investment items when not available from Plaid or SimpleFin. Integration in `src/server/src/server/polygon.rs`.

### BLS (Bureau of Labor Statistics)

Supplies CPI-U history (series `CUUR0000SA0`, not seasonally adjusted) for the projection chart's auto inflation rate. Integration in `src/server/src/server/bls.rs`; the job is `refresh_cpi_snapshots` in `src/server/src/server/compute_tools/refresh_cpi_snapshots.rs`, run from the hourly `scheduled_sync` after the security-snapshot refresh.

- **Never on the request path.** `GET /api/inflation` reads `cpi_snapshots` only. The client fetches it in Stage 1 of every `useSync` run into `Data.inflation` (in memory, not IndexedDB); a failed fetch keeps the previous value.
- **Storage.** A table of its own rather than `snapshots`: those rows are user-scoped (or keyed to a held security) and stream through `GET /api/snapshots`, whose JSON union has no member for a price index. The key is `${series_id}-${YYYY-MM}`, so re-fetching a month upserts the same row and re-stamps `updated`.
- **Backfill.** Any completed year in the 15-year window (+1 for the base month) with no stored month is requested — an empty table fills in one run (2 requests keyless, 1 with a key). Presence, not completeness, is tested, so a month BLS never published (October 2025) is not re-requested forever.
- **Refresh.** When the latest stored month is older than last month and nothing was written in the past 22 hours, the latest stored year through the current year is re-requested. Upserts re-stamp `updated`, which is the cadence gate, so it survives restarts.
- **Failures.** An API error ends the run and defers the rest of its plan, so while BLS is failing each run spends one request. A span BLS answers with no data is skipped.
- **Daily budget.** Every request draws on a rolling 24-hour budget — 10/day keyless (BLS cap 25), 50/day with `BLS_API_KEY` (cap 500). A run that hits it stops and leaves the rest to a later run; BLS's own "daily threshold" refusal also pauses this process's BLS requests for 24 hours. The budget and the pause are held in memory, so a restart starts fresh; the `updated` gate above is what holds across restarts, and it only advances on a successful write.
