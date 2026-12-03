/**
 * Test-side helpers for undoing a process-global stub.
 *
 * A bare `globalThis.fetch =` in one test file is seen by every file that
 * runs after it in the same `bun test` process, and there is no unmock API.
 * `restoreFetch()` puts it back to the snapshot the preload captured
 * (`globalThis.__REAL_FETCH`) before any test file ran, so the next file
 * starts from a known baseline.
 */

interface RealLeaves {
  __REAL_FETCH: typeof fetch;
}

const realLeaves = (): RealLeaves => {
  const g = globalThis as unknown as Partial<RealLeaves>;
  if (!g.__REAL_FETCH) {
    throw new Error(
      "test-helpers: real leaf snapshots missing on globalThis. " +
        "Run tests via `bun test` (which preloads `scripts/test-preload.ts`).",
    );
  }
  return g as RealLeaves;
};

/**
 * Put `globalThis.fetch` back to the runtime's own, for a file that
 * stubbed it.
 *
 * Restore from the preload's snapshot rather than from a value the file
 * read on the way in: `const original = globalThis.fetch` captures
 * whatever the PREVIOUS file left behind, so one file's leak survives
 * every well-behaved restore after it. The snapshot is the only value
 * known to predate every test file.
 */
export const restoreFetch = (): void => {
  globalThis.fetch = realLeaves().__REAL_FETCH;
};
