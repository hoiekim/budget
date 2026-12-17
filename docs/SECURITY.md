# Security

## Centralized Authentication

Authentication is enforced in the request path in `src/server/src/start.rs` (`handle_api_request`), not per-route. All API endpoints require an authenticated session by default.

```rust
const PUBLIC_PATH_METHODS: [(&str, Option<&str>); 3] =
    [("/login", None), ("/plaid-hook", Some("POST")), ("/health", Some("GET"))];

// inside handle_api_request():
if !is_public(&method, api_path) && session.user.is_none() {
    return Ok(json_response(&ApiResponse::failed("Not authenticated.").to_json(), 401));
}
```

- New routes are protected automatically — no per-route auth checks needed
- To make a route public, add an entry to `PUBLIC_PATH_METHODS`. The second tuple element scopes the exemption to one HTTP method (`None` means all methods)
- Public routes must have external verification (e.g., `/plaid-hook` verifies Plaid signatures)
- While single sign-on is on, `sso_public_path_methods()` (`src/server/src/server/sso/state.rs`) adds `GET /auth/login`, `GET /auth/callback` and `POST /auth/events`. While it is off they are not public, and answer exactly like unknown routes (401 anonymous, 404 signed in)

### API-Key Bearer Auth (opt-in)

Cookie sessions are the privileged default. A route may additionally accept `Authorization: Bearer <api_key>` by declaring a scope in its `route!`:

```rust
crate::route!("POST", "/my-path", my_handler, scope = "transactions:suggest")
```

Rules enforced in `start.rs`:

- Bearer auth is only attempted when the matched route declares a scope, and only as a fallback when no cookie session is present.
- The presented key must verify (via `verify_api_key`) **and** its `scopes` array must contain the route's scope.
- Bearer-authenticated requests are stateless — `bearer` is flagged on the session so `persist_session` skips writing a session cookie back.
- With single sign-on on, a key `verify_api_key` does not know is checked with the identity provider's introspection endpoint instead (`resolve_introspected_key` in `src/server/src/server/bearer_auth.rs`). It authenticates only when the provider answers active, its `scopes` contain the route's scope, and its owner's `sub` is linked to a local user. A provider that can't be reached answers `503`, not `401`.

Keys are minted in the UI ("API Keys" section on the Config page) and shown plaintext once at creation. Storage is SHA-256 hex with a `UNIQUE` index; verification uses indexed lookup + a constant-time comparison. Keys carry `name`, `key_prefix`, `scopes[]`, `created_at`, `last_used_at`, `revoked_at`, `expires_at`. Revocation is a one-way bit; revoked keys fail `verify_api_key`.

## Single Sign-On

Optional, and off unless `AUTH_ISSUER` is set; the README's "Single sign-on (optional)" section is the operator's guide. The pieces:

- **Configuration** is parsed and checked at boot (`src/server/src/server/sso/config.rs`); a bad value stops the start with every problem listed. Nothing contacts the identity provider at boot.
- **The client** is `src/server/src/server/auth_client.rs` (with `auth_client_impl.rs`), a port of the client the auth project publishes.
- **Sign-in** (`src/server/src/routes/auth/`): `/auth/login` redirects to the provider with a short-lived `__Host-login` cookie; `/auth/callback` verifies the answer, finds, links or creates the local user (`src/server/src/server/sso/users.rs`), and starts the app's ordinary `session_id` session, with the provider's `sid`, refresh token and next re-check time in the row's `auth_*` columns. Every failure sends the browser back to `/login?sso_error=<reason>` (`SsoError` in `src/client/common/constants.ts`), keeping a way back to the connector's consent page when the sign-in started with one (below). The callback's query, which carries a one-time code, is kept out of the access log.
- **Linking** never guesses: a username held by an unlinked account (`admin` and `demo` included) is refused. An existing, unlinked account is linked when `AUTH_LINK_USERS` names it or, failing that, when its `email` equals the ID token's `email` ignoring letter case, verified or not. That is as trustworthy as `AUTH_LINK_USERS` because the operator filled in those addresses and the auth identity service sets an address a person chose only after they confirm it; a provider that lets people claim unconfirmed addresses must not be used with emails filled in. `users.email` is unique ignoring letter case (`idx_users_lower_email` on `lower(email)`), and the start stops, naming the shared addresses, while two accounts share one. Writes are race-safe: each link is an `UPDATE … WHERE auth_sub IS NULL`, and the create is an `INSERT … ON CONFLICT DO NOTHING`, retried without the email when another account holds it, followed by a re-read.
- **Re-check (pull).** `recheck_session` in `src/server/src/server/session.rs` refreshes a session's sign-in with the provider once its `auth_recheck_at` has passed, at most once at a time per session. `invalid_grant` ends the session. An unreachable provider leaves it served until an hour past its re-check. A session whose re-check is not due costs no query beyond the session read every request already makes. Once single sign-on is turned off, a session it started ends at its next request.
- **Events (push).** `POST /auth/events` verifies the provider's security event token and `handle_auth_event` (`src/server/src/server/sso/events.rs`) deletes the sessions it names and closes this process's event streams for them. Each handler is idempotent, since delivery is at least once. Other copies of the app find out within a minute: with single sign-on on, every `/events` stream re-reads its session every 60 s (`watch_session`) and closes once the session is gone.
- **Writes after an event.** With single sign-on on, a request writes back a session it read with an `UPDATE` rather than an upsert (`save_session`), so a session an event deleted mid-request stays deleted.
- **Password sign-in** answers `403` unless `AUTH_LOCAL_LOGIN` is true. Users created by single sign-on have no password, and an account linked to the provider signs in only through it, so both fail password sign-in the same way an unknown user does. A provider-side disable therefore can't be undone with a local password.
- **Access-ending events** (`access.changed` with no role, `user.disabled`, `user.deleted`) also revoke the API keys budget itself issued to the account, which never ask the provider. Giving access back doesn't restore them.

## MCP Connector

On whenever `HOST_NAME` is a bare host name; the README's "Connecting an AI agent" section is the operator's guide. Code in `src/server/src/server/mcp/`. The pieces:

- **Configuration** is read at boot (`config.rs`): the connector is on when `HOST_NAME` is a bare host name, and off, with a warning, when it is set to anything else. A `MCP_REDIRECT_URIS` entry a code may not be sent to stops the start with every problem listed. `MCP_SECRET`, which older versions needed, is no longer read; a warning says so while it is set.
- **Sign-in state in the database.** A registered client (dynamic registration, RFC 7591) is a row of `mcp_clients` under a random id of 32 bytes, and a granted authorization code a row of `mcp_codes` (`repositories/mcp_oauth.rs`), found by id as a session is. A confidential client's secret and every code are random too and stored only as their SHA-256, so the table alone signs nothing in. Codes last five minutes, are bound to the client, the user, the redirect URI and a PKCE S256 challenge, and are redeemed once: redeeming deletes the row, and of two requests with the same code only the one whose delete took it gets a token. A code past its time is refused where it is used.
- **Open registration, bounded.** An address may register 20 clients an hour, checked and counted before the request does any work, so registrations sent at once are held to it too. The address is the one the sign-in limit uses, `X-Real-IP` before the socket's, so a caller that can reach the server without the proxy setting that header picks its own. The rows stay bounded anyway: at most 1,000 clients that were never signed in through are kept, and a new one removes the oldest of them (each only while it is still unused, and a client is noted as used before its code is taken), under a lock held from the count to the insert, so a flood replaces older registrations rather than closing registration for everyone. A sign-in that is under way when its client is removed this way fails, and the agent registers again. An hourly sweep removes expired codes, clients never signed in through a day after they registered, and clients not signed in through for a year. Removing a client removes its codes; the API keys its grants made are kept, as they are the user's.
- **Redirect URIs.** A client may register https URIs, loopback http ones, and app schemes, never `javascript:`, `data:`, `file:` and the like, nor a URI with a fragment or credentials. `MCP_REDIRECT_URIS` narrows the list. Registration is open, so the consent page names where access goes, and a request whose client or redirect URI is not one this site knows gets an error page instead of a redirect. For the same reason an invalid request is sent back to its client unasked (RFC 9700 §4.11.2) only when the redirect URI is loopback or listed in `MCP_REDIRECT_URIS`; any other gets a page that names where the client is and links there.
- **Consent** (`GET`/`POST /oauth/authorize`) uses the browser's ordinary session: the `SameSite=Strict` cookie is left off when another site opens the page but is sent with the page's own form. The post is accepted only from this origin (`Sec-Fetch-Site: same-origin`, or an `Origin` equal to `https://<HOST_NAME>`). The pages carry no script, under their own CSP (`default-src 'none'`, `frame-ancestors 'none'`, `form-action` limited to this origin and the redirect URI's).
- **Signing in from the consent page.** Allow with no one signed in issues no code: it redirects to `/login?returnTo=<consent page>` and sets `__Host-mcp_allow` (`Secure`, `HttpOnly`, `SameSite=Lax` so it survives a sign-in through the provider, 5 minutes, as long as single sign-on gives its own sign-in), holding the access picked and the SHA-256 of the request's own parameters. Only that same-origin post sets it. The redirect is always to this origin's page, because the browser checks the page's `form-action` on every redirect after the form and a provider may redirect anywhere. The way back is built by the server from the request's own parameters and held to the same local-path test single sign-on uses (`is_local_path`); one too long for it gets a message on the page instead. The sign-in page follows `returnTo` only to the consent page (`/oauth/authorize?…`), and only once it knows who is signed in; where single sign-on is the only way in it starts it at once, once, and not after a failure. Single sign-on started from the sign-in page comes back to `/login?returnTo=<consent page>`, not to the consent page itself: the provider's redirect ends a chain that started on another site, so the browser leaves the `SameSite=Strict` session cookie off it, while the sign-in page's own `location.replace` is a navigation from this site that carries it. A failure comes back to the same page with `sso_error`, so the way back to the consent page is kept; it rides in the 5-minute login cookie, so a sign-in that took longer comes back without it, to an ordinary sign-in page. The consent page grants without a second press only when it sees a session, the cookie's digest matches this exact request, and the request is this site loading the page itself (a `GET` with `Sec-Fetch-Site: same-origin`, `Sec-Fetch-Mode: navigate` and `Sec-Fetch-Dest: document`, each where the browser sends it), so a `HEAD`, a `fetch` or an image cannot; changing is granted only when this request offered it. Every consent page shown clears the cookie, and so does Cancel, so it is used once; on any mismatch the page is shown as usual, with the pick kept when the digest matched. A request the page refuses leaves the cookie to expire, harmlessly, since its digest names another request. Another site's link to the consent page never carries the session, so it cannot finish an Allow, and a different request has another digest. A link to the sign-in page with that same request as its way back can: within the 5 minutes, an Allow pressed and then left at the sign-in page finishes for the request it was pressed for once the browser signs in, or at once if it already is, since the sign-in page's step to the consent page comes from this site. Only the client that made the request knows it, and the user pressed Allow for it; the short lifetime keeps that window small. When the page can see the session, it names the account signed in.
- **Scopes, chosen on the consent page** (`scopes.rs`). `mcp:read` opens the tools that read; `mcp:write` opens the tools that change something too (`WRITE_TOOLS` in `tools.rs`: `update_transaction`, the split, transfer and recurring tools, `create_budget_item` and `update_budget_item`; only `delete_split` deletes, and a split is soft-deleted as in the app), and implies reading. A client that asks for `mcp:write` gets a choice on the page, **Read only** picked to start, or **Read and change**; any other request offers reading alone. The decision takes only what was offered, the code carries what was picked, and an unknown scope is refused with `invalid_scope`.
- **Access tokens are API keys.** Redeeming a code creates an API key holding `mcp:read`, or `mcp:read` and `mcp:write` when the user picked changing, named after the client and expiring after 30 days, with no refresh token. It is listed, revoked and expired like any key, and no route under `/api` declares a connector scope, so it opens nothing there.
- **The endpoint** (`POST /mcp`, JSON-RPC) checks the key as bearer auth does (`resolve_bearer_scopes`, accepting a key that holds either connector scope); without one it answers `401` with a `WWW-Authenticate` challenge pointing at the discovery documents. A key without `mcp:write` is not offered the tools that change something, and a call to one is answered with an error the model reads, changing nothing. Every tool goes through the repositories, scoped as the routes' are (`user_id` with `shared_with`), so it sees the user's data and their sharing group's, never anyone else's.
- **The writes.** `update_transaction` sets a transaction's category, budget or memo through the same code as `POST /transaction` (`transaction_label.rs`): the category is confirmed (or, cleared, the app stops suggesting one for that transaction, and a suggestion cleared is recorded as turned down), the user's and their sharing group's open tabs are told to re-sync, the update covers only transactions the user can see and not deleted ones, and a budget or category must be the user's or their sharing group's. The tool first checks the ids against what `list_budgets` gives, which leaves out deleted ones, so the model is told which id is wrong. Each change is logged with the user, the transaction and the fields set, never their values. That code mirrors a category change into the turned-down categories only after an update that changed the row (`200`), so a refused change to a deleted or unseen transaction touches nothing.
- **Budget edits.** `create_budget_item` adds a budget, section or category and `update_budget_item` changes one's name, currency, roll over or planned amounts, through the same repository functions as the app's budget routes: a section or category goes only in a live budget or section the user can see (and takes its owner, as in the app), and a change reaches only live items the user or their sharing group own. Arguments are checked before anything is written (names at most 255 characters, at most 100 capacities, amounts within the app's no-limit value, one capacity per start day, unknown fields refused). Nothing deletes: the app's deletes cascade through sections and categories. Each change tells open tabs to re-sync and is logged with the user, the item and the field names, never their values.
- **Splits, transfers and recurrings** (`splits.rs`, `transfers.rs`, `recurrings.rs`) go through the repository functions behind the app's split, transfer and recurring routes, with the same checks: ids that name columns of type UUID are checked before any query; a split's transaction, a pair's transactions and a recurring must be ones the user's sharing group can see, and a split or recurring is written as its owner (`get_row_owner`), as the routes do; a split's amount takes its transaction's sign and the splits may not add up to more than the transaction; category and budget ids must be ones `list_budgets` gives. `replace_splits` writes a transaction's whole set of splits through `replace_split_transactions`, which re-reads the transaction, checks the total, soft-deletes the old splits and writes the new ones in one exclusive transaction, so a refusal or failure leaves the old splits as they were. Confirming a transfer runs the app's collision check (a transaction is in at most one confirmed pair). Rejecting a transfer or dismissing a recurring is the app's own soft "no", which the detection jobs remember; neither deletes a row. Each change tells open tabs to re-sync and is logged with the user and the id, never amounts or names.
- **History reads** (`history.rs`): `list_balance_history` reads account-balance snapshots of the sharing group by `snapshot_date` (a day either side of the range, then each kept by its local day), and `list_investment_transactions` pages investment transactions as the app's route does.
- **The budget summary** (`budget_summary.rs`): `get_budget_summary` works out the app's budget bars on the server, with the Rust port of the client's calculations (`src/server/src/calculation`), from the same rows the app's caches hold for the user and their sharing group. Those rows are kept in memory per user (`calculation_inputs.rs`, at most 32 users, each for at most 15 minutes) and read again after any write to a table they come from, so a change, or a sharing group that changes, shows in the next answer; the cache holds nothing a call by that user could not read anyway. Loading is logged with the user and a row count, never amounts or names.
- **Logging.** Each request is logged by method, path, status and duration, never its query or body, which carry codes and tokens.

## Session Fixation Prevention

On successful login, the session ID is regenerated to prevent session fixation attacks:

```rust
ctx.session.regenerate().await?;
ctx.session.user = Some(masked.clone());
```

## One Posture

The server has no development mode, and no setting switches any of this:

- The session cookie is `session_id=…; Max-Age=604800; Path=/; HttpOnly; SameSite=Strict; Secure` (`build_session_cookie` in `src/server/src/server/session.rs`), and its row stores `cookie_secure` as true.
- Responses a route produced and the client files carry `Strict-Transport-Security: max-age=31536000; includeSubDomains` (`response_security_headers` in `src/server/src/server/security_headers.rs`). Answers the server gives before any route runs, such as the authentication gate's `401` or an unknown path's `404`, and the `/events` stream carry the other security headers but not HSTS.
- The log is one JSON line per entry (`src/server/src/server/logger.rs`). The access log line names a request body's fields, never their values.

A diff that makes any of these depend on the environment is a finding (`docs/agents/budget-reviewer.md`). Serve the app over HTTPS; see [HTTPS](GETTING_STARTED.md#https) for plain HTTP on `localhost`.

## Anti-Enumeration on Login

Login endpoints must not reveal whether a username exists.

**Always run the password comparison even when the user is not found**, using a pre-computed dummy hash to prevent timing attacks:

```rust
const DUMMY_HASH: &str = "$2b$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";
let matches = match &user {
    Some(user) => verify_password(&password, &user.password).await?,
    None => {
        verify_password(&password, DUMMY_HASH).await?;
        false
    }
};
```

Always return the same generic error message regardless of failure reason:

```rust
// Good — same message for both cases
return Ok(ApiResponse::failed("Invalid username or password.").into());

// Bad — reveals whether username exists
return Ok(ApiResponse::failed("User is not found.").into());
return Ok(ApiResponse::failed("Wrong password.").into());
```

## Data Sharing

Users who accept each other's invitation form a sharing group (`sharing_members`: one row per user, so a user is in at most one group; `sharing_invitations` and `sharing_email_invitations` hold the unanswered offers). Members read and write each other's rows as their own. Nobody else's access changes.

- **Rows keep their owner.** Sharing never rewrites `user_id`. A row created under a parent takes the parent's owner, not the requester's: an account its item's, a transaction, split, snapshot or holding its account's, a section its budget's, a category its section's, a recurring its transactions', a transfer pair one of its two transactions'. Routes read that owner with `get_row_owner(user, table, id)` and pass it to the repository (`pair_transactions` reads it off the transactions it locks). So when sharing ends, a connection or a budget leaves with everything under it, and nobody is left holding rows inside someone else's account.
- **The scope is resolved in SQL, per statement.** `sharing_user_ids($user)` (created at start, `models/sharing.rs`) answers the user and their group; an owner predicate written with `shared_with(user)` (Table methods) or `shared_with_sql(column, "$n")` (hand-written SQL) becomes `user_id = ANY(sharing_user_ids($n))`. `shared_with` is a filter only: a write that tries to store it as a column value fails. Nothing about the group is cached in the session, so leaving a group takes effect at the next query, on every copy of the app.
- **What is not shared:** sessions, API keys and the `users` row. An API key still acts as its owner, and so reaches what its owner shares. The sharing routes accept cookie sessions only.
- **Who may change a group.** Any member can invite, withdraw any invitation sent from the group, and remove any member; an invitee accepts or declines their own invitations. Members already read and write everything in the group, so none of this gives one more than they had. A user must leave their group before accepting an invitation into another: accepting never merges two groups, which would show one group's data to people its members never agreed to.
- **Invitations name an existing username**, and the answer says when there is none: a signed-in user can learn which usernames exist.
- **Invitations to an email address** are matched against `users.email` each time sharing is read or an invitation accepted, in lower case, so they reach whoever has the address then, including someone whose account single sign-on creates later. `users.email` is written only when single sign-on creates an account (the address the identity provider gives) and by the operator, so a user can't claim an address in budget to collect an invitation; whether an address is really theirs is the identity provider's to check. The answer to the inviter is the same whether anyone has the address, and so is the work behind it (the same statements run either way, so timing the request tells nothing either); the inviter's group sees the address, never the account behind it, until that person accepts. Only the user's own address and the addresses of people already in their group are refused, which tells them nothing new. An invitation lapses 30 days after it was last sent, so an address that changes hands later doesn't carry it to the next holder: the holder no longer sees or can accept it, while the inviter's group still sees it, as expired, to withdraw or send again. Since only the group removes them and every member reads them on every sync, a user keeps at most `EMAIL_INVITATIONS_PER_USER` (20) of them, open and lapsed together, counted under a per-user lock so concurrent sends can't pass it; sending to an address already invited renews it and doesn't count. The `demo` account, which anyone can sign in to on a public instance, can neither invite nor be invited (`DEMO_USERNAME`), so a visitor can use it neither to probe usernames nor to talk a real user into sharing with an account the public reads.
- **Transfer detection runs once per sharing group**, over every member's transactions, so a transfer between two people's accounts is suggested like one between a single person's (`run_transfer_detection`); someone who shares with nobody gets a run of their own, as before. The other jobs (sync, auto-suggest, recurring detection) still run one owner at a time. A pair belongs to the owner of its first transaction, whether detection or a person made it, so it leaves with that transaction when sharing ends; a pair with a side on each side of the split is soft-deleted, the way a pair is when one of its transactions is.
- **Membership changes wait for transfer-pair writes, and the other way round.** Joining or leaving holds `SHARING_MEMBERSHIP_LOCK_KEY` exclusively; detection, pairing and confirming hold it shared, then the group's own lock (`lock_transfer_pairs`, keyed with `sharing_lock_key_sql`). So no pair is written across people who have just stopped sharing, and no run reads a group that changes under it. Always take the shared membership lock first: the other order can deadlock against a waiting membership change.
- **Events** (`/events`) for a write go to every member's open tabs (`emit_to_sharing_group`). A membership change tells every former and current member, and each of their open tabs then starts over from nothing (`isSharingStale` in `client/lib/hooks/sync.ts`): a delta fetch would bring none of a newcomer's older rows and take away none of a leaver's. The cache and its cursor belong to the browser and what a tab shows belongs to the tab, so a tab checks both: one that finds the cache already refilled by another tab still drops the rows it holds in memory.

## Resource Ownership Verification

**Every delete/update route must verify the resource belongs to the authenticated user, or to someone who shares data with them.** Pass `shared_with(user)` where a data table's owner goes; pass the bare `user.user_id` only where the row must be the user's own (API keys, sessions).

Repository-level `soft_delete` by primary key alone is NOT sufficient:

```rust
// Dangerous — deletes any user's resource
snapshot::TABLE.soft_delete(&json!(snapshot_id), None).await?;

// Safe — verify ownership first
if get_row_owner(&user, &snapshot::TABLE, &snapshot_id).await?.is_none() {
    return Ok(ApiResponse::failed("Not found").into());
}
snapshot::TABLE.soft_delete(&json!(snapshot_id), None).await?;

// Better — scope the delete itself by user_id, through the Table method
// (`Table::soft_delete` takes the owner; see
// `repositories/snapshots.rs` `delete_snapshot_by_id`), so the ownership check
// lives in the write itself without raw SQL — matching DATABASE.md's
// "Use `Table` class methods instead of direct SQL/pool operations".
snapshot::TABLE.soft_delete(&json!(snapshot_id), Some(shared_with(user))).await?;
```
