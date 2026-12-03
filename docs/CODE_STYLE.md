# Code Style

## Module Imports

**Always import through the `client` alias, from the highest barrel** (`client` or `client/common`). Do not use relative import paths.

```typescript
// Good
import { Account, useAppContext, GraphInput } from "client";
import { LocalDate, ViewDate } from "client/common";

// Bad
import { Account } from "../../models/Account";
import { useAppContext } from "../context";
```

## TypeScript

- Avoid `any` — use proper types or `unknown` with type guards
- Use explicit return types for exported functions
- Prefer interfaces over type aliases for objects

## Error Handling

**Route handlers should not catch their own errors for the purpose of returning 500.** The route layer (`Route` in `src/server/src/server/route.rs`) centralizes that — it logs the error, fires a Discord alarm, sets status 500, and returns `{ status: "error", message: "Internal server error" }`. Let errors propagate with `?` and only handle them when you can recover or want to convert them into a `failed`/`success` response.

```rust
// Good — let the route layer handle unexpected failures
async fn my_route(ctx: &mut Ctx) -> HandlerResult {
    let result = do_work(&ctx.req).await?;
    Ok(ApiResponse::success_with(result).into())
}

// Good — handle the error when you want a non-500 outcome
match do_work(&ctx.req).await {
    Ok(result) => Ok(ApiResponse::success_with(result).into()),
    Err(error) if error.is::<ValidationError>() => Ok(ApiResponse::failed(error.to_string()).into()),
    Err(error) => Err(error),
}
```

**Don't swallow errors with `.catch(console.error)`.** This pattern silently hides failures:

```typescript
// Bad — error is logged but not propagated
await doSomething().catch(console.error);

// Good — log and re-throw
await doSomething().catch((error) => {
  console.error("Operation failed:", error);
  throw error;
});

// Good — let caller handle it
await doSomething();
```

This is especially important in scheduled tasks where failures need to be tracked.

## Structured Logging

**In the server, use the logger module (`src/server/src/server/logger.rs`) instead of printing directly.**

```rust
use crate::server::logger;

logger::info("Sync completed", Some(&crate::ctx! { "userId": user.user_id, "itemCount": 42 }));
logger::warn("Rate limit approaching", Some(&crate::ctx! { "endpoint": "/api/sync", "remaining": 5 }), None);
logger::error("Sync failed", Some(&crate::ctx! { "userId": user.user_id }), Some(&error));
logger::debug("Processing item", Some(&crate::ctx! { "itemId": item_id }));
```

Each entry is one JSON line, the same wherever the server runs: `timestamp`, `level`, `message`, and `context` and `error` when given. `warn` and `error` go to stderr, the rest to stdout.

Log levels: `debug` < `info` < `warn` < `error`. Set the minimum with the `LOG_LEVEL` env var (default `info`).

## Time Constants

Use named constants from `client/common/utils/date.ts`:

```typescript
import { ONE_DAY, THIRTY_DAYS } from "client/common";
```

## Component className Convention

### Root className matches component name

Every component renders a root `<div>` (or other element) whose class name matches the component identifier exactly:

```tsx
// AccountDetailPage/index.tsx
const AccountDetailPage = () => (
  <div className="AccountDetailPage">
    <AccountProperties ... />
  </div>
);

// AccountProperties/index.tsx
const AccountProperties = () => (
  <div className="AccountProperties Properties">
    {/* ... */}
  </div>
);
```

CSS selectors target the same name (`div.AccountDetailPage > div { ... }`), making it easy to jump from a class in DevTools to the component file. Never reuse another component's class name on a different component (e.g. `<div className="ConfigPage">` inside `ConnectionDetailPage` is wrong).

### Generic shared classes co-exist with the specific class

When a component conforms to a shared visual contract, append the generic class after the specific one:

```tsx
<div className="AccountProperties Properties">      {/* shared layout from div.Properties */}
<div className="TransactionProperties Properties">
<div className="BudgetProperties Properties">
```

The generic class (`Properties`) carries shared rules (`div.Properties > .property { ... }` defined in `App/index.css`). The specific class (`AccountProperties`) carries component-specific overrides. Order: **specific first, then generic**.

### `…Page` components have a standard padding rule

Page components live under `src/client/pages/<Name>Page/` and render the routed view. Their CSS always defines:

```css
div.AccountDetailPage > div {
  padding: 0 10px;
}
```

This gives all direct children a consistent horizontal inset. Use the same `div.<PageName> > div { padding: 0 10px; }` block in every new `…Page`'s `index.css`.

## Accessibility

### Interactive Elements

Use semantic HTML for interactive elements:

```tsx
// Bad — not keyboard-accessible
<div className="AccountRow" onClick={onClickAccount}>

// Good
<button className="AccountRow" onClick={onClickAccount}>

// Acceptable when button styling is impractical
<div role="button" tabIndex={0} onClick={onClickAccount}
  onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') onClickAccount(); }}>
```

### Form Inputs

Every `<input>` must have an associated label:

```tsx
// Explicit label
<label htmlFor="budget-name">Budget Name</label>
<input id="budget-name" value={name} onChange={onChange} />

// aria-label when visual label exists nearby
<input aria-label="Budget capacity amount" value={amount} onChange={onChange} />
```

## Timer Cleanup in React

Every `setTimeout`/`setInterval` in a `useEffect` must be cleaned up on unmount:

```tsx
// Bad — timer fires after unmount
useEffect(() => {
  const id = setTimeout(() => setSomething(true), 500);
}, [dep]);

// Good
useEffect(() => {
  const id = setTimeout(() => setSomething(true), 500);
  return () => clearTimeout(id);
}, [dep]);
```

For recursive polling patterns, use a cancellation flag:

```tsx
useEffect(() => {
  let cancelled = false;
  const poll = () => {
    if (cancelled) return;
    if (!ref.current) { setTimeout(poll, 100); return; }
    // ... use ref
  };
  const id = setTimeout(poll, 100);
  return () => { cancelled = true; clearTimeout(id); };
}, [deps]);
```
