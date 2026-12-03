/**
 * The servers' view of the internet during a conformance run.
 *
 * The server reaches its upstreams (Plaid, Polygon, Yahoo, BLS, Discord, a
 * SimpleFin bridge) over HTTPS at fixed host names. Rather than teach it a
 * test-only base URL, each server is started with `HTTPS_PROXY` pointing at
 * the proxy below and with the test certificate authority trusted. The proxy
 * accepts `CONNECT host:443` for any host and hands the connection to one
 * local TLS server, which answers from the handlers registered per host.
 *
 * A host nobody registered answers 502 and is listed in `unhandled`, so a
 * server that calls something unexpected fails loudly instead of reaching the
 * real service.
 *
 * Each fake also states the contract of the service it stands for
 * (`hub.contract(host, check)`): what the real service requires of every
 * request (method, `Content-Type`, credentials, required fields). The check
 * runs before any handler, test overrides included. A request that breaks it
 * gets the real service's refusal, and is recorded as a contract violation,
 * which fails the test (the global `afterEach` in `preload.ts`, and
 * `Stack.stop` for what arrives after the last test) even when the server
 * copes with the refusal. A test that means a violation to happen says so
 * with `hub.expectViolation(…)`.
 */
import net from "node:net";
import { ensureCerts } from "../certs";

export interface UpstreamRequest {
  host: string;
  method: string;
  path: string;
  /** The raw query string, without the leading `?`. */
  search: string;
  query: Record<string, string>;
  headers: Record<string, string>;
  body: string;
  /** The body parsed as JSON, when it is JSON. */
  json: unknown;
  form: URLSearchParams;
  /** Milliseconds since the epoch when it arrived. */
  at: number;
  /** The `unordered` window it arrived in, if any. */
  unordered?: number;
}

export type UpstreamHandler = (
  request: UpstreamRequest,
) => Response | undefined | void | Promise<Response | undefined | void>;

/** A request the real service refuses: the rule it breaks, and the service's answer to it. */
export interface Refusal {
  rule: string;
  answer: Response;
}

/** What a service requires of every request: the refusal of one that breaks it, or `undefined`. */
export type ContractCheck = (request: UpstreamRequest) => Refusal | undefined;

/** A request a contract refused. */
export interface ContractViolation {
  host: string;
  method: string;
  path: string;
  rule: string;
}

/** Which violations a test means to happen: every field given must match; `times` defaults to one. */
export interface ViolationMatch {
  host?: string;
  path?: string;
  rule?: string | RegExp;
  times?: number;
}

/** The media type of a `Content-Type` header, without its parameters, in lower case. */
export const mediaType = (request: UpstreamRequest): string =>
  (request.headers["content-type"] ?? "").split(";")[0].trim().toLowerCase();

/** The hubs of the stacks running now, wherever this module was loaded from (see `preload.ts`). */
const LIVE_HUBS: Set<UpstreamHub> = ((globalThis as { __conformanceLiveHubs?: Set<UpstreamHub> }).__conformanceLiveHubs ??= new Set());

/**
 * Ends a test for every running hub: the violations no test expected, taken
 * (each is reported once), and the test's expectations dropped.
 */
export const takeContractViolations = (): ContractViolation[] =>
  [...LIVE_HUBS].flatMap((hub) => {
    hub.dropExpectations();
    return hub.takeUnexpectedViolations();
  });

/** The message a test fails with for `violations`. */
export const describeViolations = (violations: ContractViolation[]): string =>
  "The server sent upstream requests the real services refuse (harness/upstreams/*: each fake's contract):\n" +
  violations.map((v) => `  - ${v.method} ${v.host}${v.path}: ${v.rule}`).join("\n") +
  "\nIf a test means this to happen, say so with stack.upstream.hub.expectViolation(…).";

export const jsonResponse = (status: number, body: unknown, headers: Record<string, string> = {}): Response =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });

const parseJson = (text: string): unknown => {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
};

export class UpstreamHub {
  /** Every request any upstream host received, oldest first. */
  readonly requests: UpstreamRequest[] = [];
  /** Requests to hosts or paths no handler answered. */
  readonly unhandled: UpstreamRequest[] = [];
  /** Every request a contract refused, oldest first, expected or not. */
  readonly violations: ContractViolation[] = [];
  private unexpected: ContractViolation[] = [];
  private expected: { match: ViolationMatch; remaining: number }[] = [];
  private readonly contracts = new Map<string, ContractCheck[]>();
  private readonly handlers = new Map<string, UpstreamHandler[]>();
  private readonly down = new Set<string>();
  private windows = 0;
  private openWindow: number | undefined;
  private readonly sockets = new Set<net.Socket>();
  private readonly tls: ReturnType<typeof Bun.serve>;
  private readonly proxy: net.Server;
  private proxyPort = 0;
  readonly caPath: string;

  private constructor() {
    const certs = ensureCerts();
    this.caPath = certs.caPath;
    this.tls = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      tls: { cert: Bun.file(certs.certPath), key: Bun.file(certs.keyPath) },
      fetch: (request) => this.answer(request, (request.headers.get("host") ?? "").replace(/:\d+$/, "")),
    });
    this.proxy = net.createServer((client) => this.tunnel(client));
  }

  static async start(): Promise<UpstreamHub> {
    const hub = new UpstreamHub();
    await new Promise<void>((resolve) => hub.proxy.listen(0, "127.0.0.1", resolve));
    hub.proxyPort = (hub.proxy.address() as net.AddressInfo).port;
    LIVE_HUBS.add(hub);
    return hub;
  }

  /** The value for the servers' `HTTPS_PROXY`. */
  get proxyUrl(): string {
    return `http://127.0.0.1:${this.proxyPort}`;
  }

  private tunnel(client: net.Socket): void {
    this.sockets.add(client);
    client.on("close", () => this.sockets.delete(client));
    client.on("error", () => client.destroy());
    client.once("data", (chunk: Buffer) => {
      const head = chunk.toString("latin1");
      const match = /^CONNECT ([^ :]+):(\d+) HTTP\/1\.[01]\r\n/.exec(head);
      if (!match) {
        client.end("HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n");
        return;
      }
      if (this.down.has(match[1])) {
        client.destroy();
        return;
      }
      const upstream = net.connect(this.tls.port!, "127.0.0.1", () => {
        client.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        const rest = chunk.subarray(head.indexOf("\r\n\r\n") + 4);
        if (rest.length > 0) upstream.write(rest);
        client.pipe(upstream);
        upstream.pipe(client);
      });
      this.sockets.add(upstream);
      upstream.on("close", () => {
        this.sockets.delete(upstream);
        client.destroy();
      });
      upstream.on("error", () => client.destroy());
      client.on("close", () => upstream.destroy());
    });
  }

  /** Answers one request for `host`; also how a plain-HTTP fake (the identity provider) shares the log. */
  async answer(request: Request, host: string): Promise<Response> {
    const url = new URL(request.url);
    const body = request.method === "GET" || request.method === "HEAD" ? "" : await request.text();
    const headers: Record<string, string> = {};
    request.headers.forEach((value, key) => {
      headers[key] = value;
    });
    const seen: UpstreamRequest = {
      host,
      method: request.method,
      path: url.pathname,
      search: url.search.replace(/^\?/, ""),
      query: Object.fromEntries(url.searchParams),
      headers,
      body,
      json: parseJson(body),
      form: new URLSearchParams(body),
      at: Date.now(),
      unordered: this.openWindow,
    };
    this.requests.push(seen);
    if (this.down.has(host)) return new Response(null, { status: 503 });
    for (const check of this.contracts.get(host) ?? []) {
      const refusal = check(seen);
      if (refusal) {
        this.violated({ host, method: seen.method, path: seen.path, rule: refusal.rule });
        return refusal.answer;
      }
    }
    for (const handler of this.handlers.get(host) ?? []) {
      const response = await handler(seen);
      if (response) return response;
    }
    this.unhandled.push(seen);
    return jsonResponse(502, { error: `conformance harness: nothing answers ${seen.method} ${host}${seen.path}` });
  }

  /**
   * States what the service at `hosts` requires of every request: `check`
   * runs before any handler, and a request it refuses is answered with its
   * refusal and recorded as a violation.
   */
  contract(hosts: string | readonly string[], check: ContractCheck): void {
    for (const host of typeof hosts === "string" ? [hosts] : hosts) {
      this.contracts.set(host, [...(this.contracts.get(host) ?? []), check]);
    }
  }

  private violated(violation: ContractViolation): void {
    this.violations.push(violation);
    const expected = this.expected.find(
      ({ match, remaining }) =>
        remaining > 0 &&
        (match.host === undefined || match.host === violation.host) &&
        (match.path === undefined || match.path === violation.path) &&
        (match.rule === undefined || (typeof match.rule === "string" ? match.rule === violation.rule : match.rule.test(violation.rule))),
    );
    if (expected) expected.remaining -= 1;
    else this.unexpected.push(violation);
  }

  /**
   * Says that the server is meant to send requests the service refuses:
   * the next `times` (one by default) violations that match, until the end
   * of the test, are not reported. Say why in a comment.
   */
  expectViolation(match: ViolationMatch): void {
    this.expected.push({ match, remaining: match.times ?? 1 });
  }

  /** Drops every expectation (the end of a test). */
  dropExpectations(): void {
    this.expected = [];
  }

  /** The violations not expected and not yet reported, taken. */
  takeUnexpectedViolations(): ContractViolation[] {
    return this.unexpected.splice(0);
  }

  /**
   * Registers a handler for `host`. The newest handler is asked first; one
   * that returns nothing passes the request on to the handlers before it, so
   * a test overrides one path and leaves the rest of a fake standing.
   * Returns the function that removes it.
   */
  on(host: string, handler: UpstreamHandler): () => void {
    const list = this.handlers.get(host) ?? [];
    list.unshift(handler);
    this.handlers.set(host, list);
    return () => {
      const at = list.indexOf(handler);
      if (at !== -1) list.splice(at, 1);
    };
  }

  /**
   * Runs `run`, marking the requests that arrive meanwhile as one window whose
   * order the transcript keeps sorted, so it is compared as a set, per host.
   * For a request answered with upstream calls the server starts at once
   * (`futures::join!`), which reach the upstream in no fixed order; every call
   * must have arrived by the time `run` resolves.
   */
  async unordered<T>(run: () => Promise<T>): Promise<T> {
    this.windows += 1;
    this.openWindow = this.windows;
    try {
      return await run();
    } finally {
      this.openWindow = undefined;
    }
  }

  /** Makes `host` unreachable (connections are dropped) until set back. */
  setDown(host: string, isDown: boolean): void {
    if (isDown) this.down.add(host);
    else this.down.delete(host);
  }

  /** The requests `host` received, optionally only those whose path starts with `pathPrefix`. */
  seen(host: string, pathPrefix = ""): UpstreamRequest[] {
    return this.requests.filter((r) => r.host === host && r.path.startsWith(pathPrefix));
  }

  /** Forgets the request log; handlers stay. */
  clearSeen(): void {
    this.requests.length = 0;
    this.unhandled.length = 0;
  }

  async stop(): Promise<void> {
    LIVE_HUBS.delete(this);
    for (const socket of this.sockets) socket.destroy();
    await new Promise<void>((resolve) => this.proxy.close(() => resolve()));
    await this.tls.stop(true);
  }
}
