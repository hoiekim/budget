# API Patterns

## Route Definition

Each route file in `src/server/src/routes/` has a handler and the `routes()` that names it, built with the `route!` macro:

```rust
use crate::server::route::{ApiResponse, Ctx, HandlerResult, Route};

async fn my_route(ctx: &mut Ctx) -> HandlerResult {
    Ok(ApiResponse::success_with(data).into())
}

pub fn routes() -> Vec<Route> {
    vec![crate::route!("POST", "/path", my_route)]
}
```

A `scope = "…"` argument to `route!` enables API-key bearer auth for that route — see [Authentication](#authentication).

## Response Format

All API responses follow this structure (`ApiResponse` in `src/client/common/api.ts`):

```typescript
interface ApiResponse<T> {
  status: "loading" | "streaming" | "success" | "failed" | "error";
  body?: T;
  message?: string;
}
```

| Status | Meaning |
|---|---|
| `success` | Request completed successfully |
| `failed` | Business logic failure (e.g. wrong password) |
| `error` | Server error (500) |

## Authentication

All API routes require an authenticated session by default. Authentication is enforced in the request path in `src/server/src/start.rs`, before any route runs — individual routes do **not** need to check `ctx.session.user`.

Public routes are explicitly allowlisted with optional method scoping:

```rust
const PUBLIC_PATH_METHODS: [(&str, Option<&str>); 3] =
    [("/login", None), ("/plaid-hook", Some("POST")), ("/health", Some("GET"))];
```

When adding a new public endpoint, add an entry to `PUBLIC_PATH_METHODS`. Pass `None` to allow all HTTP methods, or `Some(method)` to scope the exemption to that method. All other routes automatically return 401 if no session exists.

The single sign-on routes (`/auth/login`, `/auth/callback`, `/auth/events`) are public only while single sign-on is on, and answer like unknown routes while it is off. `GET /login` tells the sign-in page which way to sign in, before anyone has: its body carries `sso: { enabled, localLogin }` (`{ enabled: false, localLogin: true }` while single sign-on is off), and `DELETE /login` answers a single sign-on session with `body.logoutUrl`, the identity provider's sign-out page. See `docs/SECURITY.md#single-sign-on`.

### Opting a route into API-key bearer auth

For routes that need to accept calls from an external client (e.g. a daily-cron LLM agent labelling transactions), give `route!` the scope:

```rust
pub fn routes() -> Vec<Route> {
    vec![crate::route!("POST", "/suggest-category", post_suggest_category, scope = "transactions:suggest")]
}
```

Behaviour:

- Cookie-session auth is still accepted (and remains more privileged).
- `Authorization: Bearer <api_key>` is consulted **only** as a fallback, and only on routes that declare a scope. The presented key's `scopes` array must contain the declared scope.
- Bearer-authenticated requests are stateless — no session cookie is written back.
- With single sign-on on, a key budget did not issue is checked with the identity provider; the provider being unreachable answers `503`.

See `docs/SECURITY.md` for the full bearer-auth contract.

## Whose Data a Route Serves

`ctx.session.user` is who signed in. The data a route reads and writes is that user's and that of everyone sharing data with them, which the repositories state with `shared_with(user)` (see `docs/DATABASE.md`, "Owner scope"). A route that creates a row under an existing one first asks who owns the parent and creates the row as that owner:

```rust
let Some(owner) = get_row_owner(&user, &account::TABLE, &account_id).await? else {
    return Ok(ApiResponse::failed("Account not found.").into());
};
let created = create_manual_transaction(&owner, input).await?;
```

`get_row_owner` answers `None` for a row outside the user's reach, so it doubles as the ownership check on the caller-supplied id.

## Security Headers

Security response headers are defined in `src/server/src/server/security_headers.rs` and stamped on every response — API responses and the static client files, including the SPA document, which is the response a browser enforces CSP and `X-Frame-Options` from:

- **Content-Security-Policy** — `'self'` by default, with Plaid Link's script/frame/connect origins allowlisted
- **X-Content-Type-Options: nosniff** — prevents MIME type sniffing
- **X-Frame-Options: DENY** — prevents clickjacking
- **X-XSS-Protection** — legacy XSS filter (defense-in-depth)
- **Referrer-Policy: strict-origin-when-cross-origin**
- **Strict-Transport-Security: max-age=31536000; includeSubDomains** — on route responses and static files

When adding frontend features that load external resources (fonts, images, scripts), update the CSP directives in `security_headers.rs` rather than disabling CSP.

## Input Validation

Use validation helpers from `src/server/src/server/validation.rs`:

```rust
use crate::server::validation::{require_body_object, require_string_field, validation_error};

let body = match require_body_object(&ctx.req) {
    Ok(body) => body.clone(),
    Err(message) => return Ok(validation_error(message).into()),
};
let field = match require_string_field(&body, "fieldName") {
    Ok(field) => field,
    Err(message) => return Ok(validation_error(message).into()),
};
```

- Always validate the request body is an object before accessing fields
- Use `require_string_field` / `require_query_string` for required parameters
- Return structured validation errors, not raw error messages

## External API Graceful Degradation

When calling external APIs (Plaid, Polygon), handle unavailability gracefully:

- **Service not configured:** return 503 with a clear message
- **API failure:** log the error, return partial results or fallback values — don't crash the request
- **Rate limiting:** implement backoff, notify user if sync is delayed

Return external API results as a `Result` whose error names the failure, instead of failing the request:

```rust
pub type PolygonResult<T> = Result<T, PolygonFailure>;

pub struct PolygonFailure {
    pub error: PolygonErrorKind, // NoApiKey, ApiError, NoData, …
    pub message: String,
}
```

This forces callers to handle all failure modes explicitly. See `PolygonResult<T>` in `src/server/src/server/polygon.rs` and `BlsResult<T>` in `src/server/src/server/bls.rs`.

**Quota-limited APIs stay off the request path.** When an API's limit is per day (BLS: 25 keyless), a route must not call it on behalf of a client. Store the data from a scheduled job and serve it from the database — `GET /api/inflation` reads `cpi_snapshots`, which only `refresh_cpi_snapshots` writes.

Always validate HTTP responses before parsing:

```rust
let response = http_client()?.get(url).send().await?;
let status = response.status().as_u16();
if !(200..300).contains(&status) {
    return Err(PolygonFailure::new(PolygonErrorKind::ApiError, format!("HTTP {status}")));
}
let data: Json = response.json().await?;
```
