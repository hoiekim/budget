import { describe, expect, it } from "bun:test";
import path from "node:path";

const SW_ENTRY = path.join(import.meta.dir, "sw.ts");
const ORIGIN = "https://budget.example";

type Listener = (event: unknown) => void;

interface FetchResult {
  respondedWith: Promise<Response> | undefined;
  waitedFor: Promise<unknown>[];
}

async function bundleServiceWorker(): Promise<string> {
  const result = await Bun.build({
    entrypoints: [SW_ENTRY],
    format: "iife",
    minify: true,
  });
  if (!result.success) {
    throw new Error(`Failed to bundle sw.ts: ${result.logs.map(String).join("\n")}`);
  }
  return result.outputs[0].text();
}

function evaluateServiceWorker(code: string) {
  const listeners = new Map<string, Listener[]>();
  const stored = new Map<string, Response>();
  const cache = {
    add: async () => {},
    match: async (req: Request | string) => stored.get(typeof req === "string" ? req : req.url),
    put: async (req: Request | string, res: Response) => {
      stored.set(typeof req === "string" ? req : req.url, res);
    },
  };
  const cachesStub = {
    open: async () => cache,
    keys: async () => [],
    delete: async () => true,
    match: async (req: Request | string) => stored.get(typeof req === "string" ? req : req.url),
  };
  const selfStub = {
    location: { origin: ORIGIN },
    skipWaiting: async () => {},
    clients: { claim: async () => {} },
    addEventListener: (type: string, listener: Listener) => {
      const list = listeners.get(type) ?? [];
      list.push(listener);
      listeners.set(type, list);
    },
  };
  const fetchStub = async () =>
    new Response("ok", {
      status: 200,
      headers: { "content-type": "text/plain", "set-cookie": "session=abc" },
    });

  // Evaluate in a local scope so globalThis is never mutated across test files.
  new Function("self", "caches", "fetch", "Response", "Headers", "URL", code)(
    selfStub,
    cachesStub,
    fetchStub,
    Response,
    Headers,
    URL
  );

  const dispatchFetch = (pathname: string, init?: { mode?: RequestMode }): FetchResult => {
    const fetchListeners = listeners.get("fetch") ?? [];
    let respondedWith: Promise<Response> | undefined;
    const waitedFor: Promise<unknown>[] = [];
    const request = {
      url: `${ORIGIN}${pathname}`,
      method: "GET",
      mode: init?.mode ?? "cors",
    };
    const event = {
      request,
      respondWith: (promise: Promise<Response>) => {
        respondedWith = promise;
      },
      waitUntil: (promise: Promise<unknown>) => {
        waitedFor.push(promise);
      },
    };
    for (const listener of fetchListeners) listener(event);
    return { respondedWith, waitedFor };
  };

  return { listeners, stored, dispatchFetch };
}

describe("service worker classic script bundle", () => {
  it("bundles without module imports, exports, or classic-script syntax errors", async () => {
    const code = await bundleServiceWorker();
    expect(code.length).toBeGreaterThan(0);

    const transpiler = new Bun.Transpiler({ loader: "js" });
    expect(transpiler.scanImports(code)).toEqual([]);
    expect(transpiler.scan(code).exports).toEqual([]);

    expect(() => new Function(code)).not.toThrow();
  });

  it("registers listeners and enforces API, connector, and shell routing when evaluated", async () => {
    const code = await bundleServiceWorker();
    const { listeners, stored, dispatchFetch } = evaluateServiceWorker(code);

    expect([...listeners.keys()].sort()).toEqual(["activate", "fetch", "install"]);

    const apiResult = dispatchFetch("/api/transactions", { mode: "navigate" });
    expect(apiResult.respondedWith).toBeUndefined();
    expect(apiResult.waitedFor).toEqual([]);

    const connectorResult = dispatchFetch("/oauth/authorize", { mode: "navigate" });
    expect(connectorResult.respondedWith).toBeUndefined();
    expect(connectorResult.waitedFor).toEqual([]);

    const spaApiPrefixResult = dispatchFetch("/api-key-detail", { mode: "navigate" });
    expect(spaApiPrefixResult.respondedWith).toBeDefined();
    await Promise.all([spaApiPrefixResult.respondedWith, ...spaApiPrefixResult.waitedFor]);
    expect(stored.has("/")).toBe(true);

    const loginResult = dispatchFetch("/api/login");
    expect(loginResult.respondedWith).toBeDefined();
    await Promise.all([loginResult.respondedWith, ...loginResult.waitedFor]);
    const cachedLogin = stored.get(`${ORIGIN}/api/login`);
    expect(cachedLogin).toBeDefined();
    expect(cachedLogin?.headers.get("set-cookie")).toBeNull();

    const assetResult = dispatchFetch("/assets/app-abc123.js");
    expect(assetResult.respondedWith).toBeDefined();
    await assetResult.respondedWith;
    expect(stored.has(`${ORIGIN}/assets/app-abc123.js`)).toBe(true);
  });
});
