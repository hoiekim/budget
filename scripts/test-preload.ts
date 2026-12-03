import { GlobalRegistrator } from "@happy-dom/global-registrator";

/**
 * Test preload — runs ONCE before any test file in `bun test`.
 *
 * Registers happy-dom as the global DOM. That gives `@testing-library/react`
 * a document to render React components into, and it makes client-side env
 * detection (`src/client/common/utils:environment`) resolve to "unknown" rather
 * than "server" — without a `window`, `Dictionary.set()` no-ops and the
 * holdings-calculation tests fail. Registration is process-wide and
 * reaches well past the DOM — see the note on the `register` call.
 *
 * The `globalThis.__REAL_FETCH` snapshot is used by tests' cleanup via the
 * `restoreFetch()` helper in `scripts/test-helpers.ts`.
 *
 * React render helpers built on top of this live in `scripts/test-render.tsx`.
 */

// `register` copies every own property of a happy-dom `GlobalWindow` onto
// `globalThis`, for every test file in the process.
// It replaces: fetch, Request, Response, Headers, Blob, File, FormData, URL,
// AbortController, AbortSignal, EventTarget, Event, WebSocket, setTimeout,
// setInterval, clearTimeout, clearInterval, queueMicrotask, atob, btoa.
//
// The DOM is what happy-dom is here for; its network stack is not, and that
// stack does not carry the runtime's semantics — happy-dom's
// `new Response(Bun.file(path))` produces the string "[object Blob]" where the
// runtime's produces the file, so a test covering a static-asset route would
// assert 200-and-non-empty while measuring nothing. Put the runtime's own
// network primitives back immediately after registering. `File` travels with
// `Blob` so that `instanceof` still holds between the two.
const NETWORK_GLOBALS = ["fetch", "Request", "Response", "Headers", "Blob", "File", "FormData"] as const;
const nativeNetworkGlobals = NETWORK_GLOBALS.map(
  (name) => [name, (globalThis as Record<string, unknown>)[name]] as const,
);

// Sized to the phone viewport the app is designed against, so a component
// that branches on window dimensions renders its narrow layout here too.
GlobalRegistrator.register({ width: 390, height: 844, url: "http://localhost/" });

for (const [name, value] of nativeNetworkGlobals) {
  (globalThis as Record<string, unknown>)[name] = value;
}

// A test that replaces `globalThis.fetch` does so for every file that runs
// after it, and there is no unmock API. Exposing the real one lets a file that
// needs the network — rather than a stub of it — install it for its own
// duration.
(globalThis as Record<string, unknown>).__REAL_FETCH = globalThis.fetch;

