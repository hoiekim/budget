# Getting Started

## Prerequisites

- [Bun](https://bun.sh) (v1.0 or higher) — JavaScript runtime and package manager
- [Rust](https://rustup.rs) — builds the server (`rustup` installs the version `rust-toolchain.toml` names)
- Docker and Docker Compose (optional, for containerized setup)
- A [hoie-database](https://github.com/hoiekim/database) server (local or remote), with a database for the app

## Option 1: Docker

Use `docker-compose.yml` to start the app in one command:

```bash
docker-compose up -d
```

The app will be available at http://localhost:3005.

## Option 2: From source

Clone the repository:

```bash
git clone https://github.com/hoiekim/budget.git
cd budget
```

Copy the example environment file and configure it:

```bash
cp .env.example .env.local
```

Start a database server and make the app's database in it (the Docker setup
above does this by itself). The password you give `database create` is the
one `DATABASE_URL` carries:

```bash
docker run -d --name budget-database -p 127.0.0.1:5454:5454 \
  -e DATABASE_ADMIN_PASSWORD=admin -v budget-database:/data hoie/database:0.1.5
docker exec -e DATABASE_PASSWORD=budget budget-database database create budget
```

The server makes and updates its tables itself when it starts.

Install dependencies:

```bash
bun install
```

Start the app. The server reads its settings from the environment, not from
`.env.local` itself, so export them first:

```bash
set -a; . ./.env.local; set +a
bun run start
```

The app will be available at http://localhost:3005.

## HTTPS

The server runs one way, wherever it runs: the session cookie carries `Secure`, responses carry `Strict-Transport-Security`, and the log is one JSON line per entry. There is no development mode to switch to.

Chrome and Firefox treat `http://localhost` as a secure context, so signing in at http://localhost:3005 works over plain HTTP. On any other host, serve the app over HTTPS: over plain HTTP there, Chrome drops the `Secure` cookie, so signing in succeeds but the next request is not signed in.

## Environment Variables

Copy `.env.example` to `.env.local` and fill in values. `Required` means the value must be set for the deployment to work as described — a `No` row works unset via the documented default or fallback:

| Variable | Required | Description |
|---|---|---|
| `ADMIN_PASSWORD` | Yes | Password for the admin user. Unset falls back to the literal `budget`, the credential published for the public demo instance, so a private deployment must set it. |
| `DEMO_PASSWORD` | Yes | Password for the `demo` user, which is created on every startup alongside `admin`. Unset falls back to the literal `budget`, the credential published for the public demo instance, so a private deployment must set it. |
| `DATABASE_URL` | Yes | Where the app keeps its data: `database://<database>:<password>@<host>:5454`, a database on a hoie-database server. `?pool=N` sets how many connections the server keeps (default 20, at least 2). The server refuses to start without it. |
| `PLAID_CLIENT_ID` | For Plaid | Plaid API client ID |
| `PLAID_SECRET_PRODUCTION` | For Plaid | Plaid API secret for the production environment |
| `PLAID_SECRET_DEVELOPMENT` | For Plaid | Plaid API secret for the development environment, used when `PLAID_SECRET_PRODUCTION` is unset |
| `PLAID_SECRET_SANDBOX` | For Plaid | Plaid API secret for the sandbox environment. The `demo` user is pinned to sandbox, so this is needed even on a deployment that only serves real accounts. |
| `HOST_NAME` | No | Domain name for hosting (required for Plaid OAuth) |
| `POLYGON_API_KEY` | For Polygon | Polygon.io API key (for investment metadata) |
| `POLYGON_RATE_LIMIT_PER_MIN` | No | Cap on outbound Polygon requests per minute (default: 5, which matches the free tier). `0` disables the gate. |
| `BLS_API_KEY` | No | Bureau of Labor Statistics registration key for the CPI history behind the projection chart's auto inflation rate. Without it the keyless v1 API is used (the job spends at most 10 of its 25 requests/day); with it, v2 (at most 50 of 500/day). |
| `PORT` | No | HTTP port the server listens on (default: 3005) |
| `CLIENT_DIR` | No | Directory the built client is served from (default: `../client` beside the directory holding the executable, which is `build/client` for `build/server/budget-server`) |
| `LOG_LEVEL` | No | Log verbosity, one of `debug`, `info`, `warn` or `error` (default: `info`) |
| `RUST_LIB_BACKTRACE`, `RUST_BACKTRACE` | No | Rust's backtrace switches. With neither set, the server sets `RUST_LIB_BACKTRACE=1`, so a logged error's `stack` lists where it was raised; `RUST_LIB_BACKTRACE=0` turns that off, and `RUST_BACKTRACE=1` adds a backtrace to panics too |
| `DISCORD_ALARM_WEBHOOK` | No | Discord webhook URL for server error alerts. With `MONITOR_EVENTS_URL` set up, it gets only the alerts the monitor cannot take |
| `MONITOR_EVENTS_URL` | No | A monitor's event endpoint, which takes alerts as events over `POST /events` (e.g. `https://monitor.example.com/events`). Set with `MONITOR_EVENTS_TOKEN`, every alert goes there first, and to `DISCORD_ALARM_WEBHOOK` when the push fails, times out or is answered anything but a 2xx; no answer or a 5xx, such as the 503 of a monitor over its limits that will not post the alert, is retried once a second later. Every alert is pushed with the threshold `">0"`, so the monitor alarms on each one. After a 429, nothing is pushed until its `Retry-After` has passed, and alerts go to the webhook meanwhile, as each is `">0"`. With either unset or empty, alerts go to the webhook only |
| `MONITOR_EVENTS_TOKEN` | With `MONITOR_EVENTS_URL` | The token the monitor knows budget by, sent as `Authorization: Bearer`. Mint it with `openssl rand -hex 32`, list it in the monitor's `EVENT_SOURCES` as `budget:<token>`, and set the same value in budget's environment, next to `DISCORD_ALARM_WEBHOOK`. It is never logged |
| `AUTH_ISSUER` | No | Issuer URL of an OpenID Connect identity provider. Set, it turns on single sign-on; unset or empty, budget signs in with its own passwords only. |
| `AUTH_CLIENT_ID` | With `AUTH_ISSUER` | OAuth client id registered for budget |
| `AUTH_CLIENT_SECRET` | With `AUTH_ISSUER` | That client's secret |
| `AUTH_REDIRECT_URI` | With `AUTH_ISSUER`, when `HOST_NAME` is unset | Callback URL registered for the client (default: `https://$HOST_NAME/api/auth/callback`) |
| `AUTH_BACKCHANNEL_URL` | No | Private-network URL of the same issuer, for server-to-server calls |
| `AUTH_AUDIENCE` | No | The service name in tokens' `aud`, when it differs from the client id |
| `AUTH_LOCAL_LOGIN` | No | `true` keeps password sign-in next to single sign-on (default: `false`) |
| `AUTH_LINK_USERS` | No | `<local username>=<SSO username>` pairs, comma-separated, linking existing accounts on their first SSO sign-in |

> **Plaid is all-or-nothing.** The integration turns on only when `PLAID_CLIENT_ID` and `PLAID_SECRET_SANDBOX` are both set **and** at least one of `PLAID_SECRET_PRODUCTION` or `PLAID_SECRET_DEVELOPMENT` is set. Any other combination leaves Plaid off for every user, with one `Plaid is not configured` warning at startup and every authenticated link-token request failing with `Plaid integration is not configured on this server.`

> **Single sign-on is optional.** See [Single sign-on (optional)](../README.md#single-sign-on-optional) for what it changes, what to register with the identity provider, and how existing accounts are linked.
