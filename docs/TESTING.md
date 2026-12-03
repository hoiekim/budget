# Testing

## Running Tests

```bash
bun run test           # All TypeScript tests
bun run test:coverage  # Same, with lcov coverage + check-coverage gate
bun test src/path/to/file.test.ts   # Single file (preload is wired via bunfig.toml)
cargo test             # The server's unit tests
```

Native `bun:test`. `bunfig.toml` registers `scripts/test-preload.ts`, which
runs once before any test file and:

1. Registers happy-dom as the global DOM at a 390×844 viewport — the phone
   viewport the app is designed against — so client-side env detection
   resolves to "unknown" instead of "server" (without a `window`,
   `Dictionary.set()` no-ops and client-side calc tests fail) and
   components have a document to render into. It then restores the
   runtime's native network globals (`fetch`, `Request`, `Response`, …):
   happy-dom's network stack does not carry the runtime's semantics, so a
   test covering a static-asset route would assert against happy-dom's
   `[object Blob]` instead of the real file.
2. Captures the real `fetch` on `globalThis.__REAL_FETCH` so
   `restoreFetch()` (`scripts/test-helpers.ts`) can put it back between
   test files.

`bun run test` also checks `.env.example` against the code
(`src/server/env-example.test.ts`, with the scanner in
`scripts/env-scan.ts`): every variable the server reads is documented there,
every variable documented there is read somewhere, and every environment
read names its variable in a way the scan can follow (a literal, a string
constant, or a helper's parameter whose callers pass literals). A new
variable goes into `.env.example`, and into the table in
`GETTING_STARTED.md`, in the same change.

## Conformance Suite

`bun run test` and `cargo test` cover units with mocks. What the API does
over HTTP is covered by `conformance/`: one suite that starts a real server
(`src/server`) against a real PostgreSQL database, with every outside service
faked.

```bash
bun run test:conformance                # builds the server and runs the suite
bun run test:conformance:update-schema  # the same, writing the schema snapshot (conformance/fixtures/schema.json)
```

Its tests assert whole response bodies, what was stored and what the server
asked its upstreams. Besides those assertions, the harness checks every
answer's headers against the server's header policy
(`conformance/harness/headers.ts`), which names every header each kind of
answer may carry, so one the server stops or starts sending fails, and each fake of an outside service
refuses, and fails the test for, a request the real service would refuse
(`conformance/harness/upstreams/`). A field no assertion names is a field
nothing checks: assert whole bodies.

It needs a local PostgreSQL and is not part of `bun run test`. See
`conformance/README.md` for how it works, how answers are checked, how to add
a header rule or a fake's rule, and how to write its tests.

## Writing Tests

```typescript
import { describe, it, expect } from "bun:test";

describe("featureName", () => {
  it("does something", () => {
    expect(actual).toBe(expected);
  });
});
```

### Mocking sibling source modules (the snapshot-and-restore pattern)

Two pitfalls when mocking a sibling source module:

1. **Process-global leak.** The mock outlives the file unless explicitly
   restored.
2. **Barrel re-export partial-module crash.** When a test mocks a leaf
   module with only the function under test, any barrel that re-exports
   `*` from it now resolves to a partial namespace. Sibling tests that
   transitively import through the barrel crash with
   `Export named '<other-fn>' not found in module`.

Fix both by snapshotting the real namespace first, spreading it into the
mock factory, and re-mocking back to the snapshot in `afterAll`:

```typescript
import * as realCache from "../indexed-db/service";
const realCacheSnap = { ...realCache };

mock.module("../indexed-db/service", () => ({
  ...realCacheSnap,
  loadAllData: async () => cached,
}));

const { useSync } = await import("./sync");

afterAll(() => {
  mock.module("../indexed-db/service", () => realCacheSnap);
});
```

The `import *` is a real ESM static import — when the file's `mock.module`
runs at module-eval time, the static import has already resolved, so the
namespace snapshot is real.

### Rendering client components

Page components read everything they need from `AppContext`, so rendering
one in isolation means supplying a real `ContextType`.
`scripts/test-render.tsx` is the harness for that — it is what the
`*.test.tsx` files under `src/client/` use:

- `buildContext(overrides?)` assembles a real context out of the real
  models (`new Data()`, `new Calculations()`, a pinned `ViewDate`), so a
  test exercises production code paths rather than a parallel fake.
- `renderWithContext(ui, context)` renders under a `Context.Provider`; the
  returned `rerenderWithContext` re-wraps with a fresh context, which is
  how a test reproduces the re-render a data sync causes in the running app.
- `buildRouter(path, params?)` is a recording `ClientRouter` — navigation a
  page asked for, in call order, instead of performed.
- `stubFetch(routes)` replaces `globalThis.fetch` for one test and throws
  on an unstubbed path, so a page can never reach the real network;
  `client/lib/call` runs for real on top of it. Run its `restore` from
  `afterEach`, not from the end of the test body, or an assertion that
  throws mid-test leaves every later file talking to this stub.

Every render test needs this `afterEach`:

```typescript
import { cleanup } from "@testing-library/react";
import { renderWithContext, resetDom } from "test-render";

afterEach(() => {
  cleanup();
  resetDom();
});
```

`cleanup()` alone is not enough: happy-dom registers one `localStorage`
and one `sessionStorage` for the whole process, and `cleanup()` leaves
both standing — a key a page's mount effect writes (the router's `"path"`,
a cached order) is still there for whichever file bun runs next.

## Test Requirements

**Always write unit tests for new code files and lines.** This is a
project rule, not a suggestion.

- New files: create a corresponding `*.test.ts` file
- New functions: add cases covering expected behavior and edge cases
- Bug fixes: add a regression test that would have caught the bug

Write additional tests for existing uncovered lines when feasible.

## Test Location

Tests are co-located with source files:

```
src/client/common/utils/date.ts
src/client/common/utils/date.test.ts
src/client/lib/models/Data.ts
src/client/lib/models/Data.test.ts
```

The server's unit tests sit in the module they test, under `#[cfg(test)]`.
