/**
 * The server's header policy, and the check the harness's HTTP clients
 * (`client.ts`, `sse.ts`) run on every answer they receive. An answer that
 * breaks it fails the request that got it, so the test that made it fails
 * whatever it asserts.
 *
 * The policy is read from where the server sets headers, not from what it
 * answers today. `HEADER_POLICY` has a row per kind of answer: the headers it
 * carries and their values, the headers it must not carry, the headers it may
 * carry, and the cookies it may set. `answerKind` says which row an answer
 * falls under. An answer a route produced is the rule; every other kind is an
 * exception, named with the server code that makes it so. Where the server's
 * own choice looks like a gap (no security headers, no HSTS), the row says
 * so: the policy records it rather than hiding it.
 *
 * Every header an answer carries must be one its row names, a cookie its row
 * allows, or one of the `TRANSPORT` headers the HTTP stack adds on its own.
 * Any other header fails the test too: a header the server starts sending is
 * as much a change in what clients are promised as one it stops sending.
 *
 * A change to this file is a change to what clients are promised: make it on
 * purpose, with the server change that needs it.
 */

/** `SECURITY_HEADERS`, src/server/src/server/security_headers.rs. */
const SECURITY: Record<string, string> = {
  "x-content-type-options": "nosniff",
  "x-frame-options": "DENY",
  "x-xss-protection": "1; mode=block",
  "referrer-policy": "strict-origin-when-cross-origin",
  "content-security-policy":
    "default-src 'self'; script-src 'self' https://cdn.plaid.com; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' https://*.plaid.com; frame-src https://cdn.plaid.com; font-src 'self' data:; object-src 'none'; base-uri 'self'",
};

/** `text` as a pattern that matches it exactly. */
const escapeRegExp = (text: string): string => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** What `response_security_headers` (security_headers.rs) adds to `SECURITY_HEADERS`. */
const HSTS: Record<string, string> = { "strict-transport-security": "max-age=31536000; includeSubDomains" };

/**
 * The headers hyper, the server's HTTP stack, adds on its own, to any answer
 * and with any value: no row names them. Nothing else is let through
 * unnamed. Hyper sends no `Server` or `Keep-Alive` header, so neither is here:
 * one the server starts sending fails like any other unknown header.
 */
const TRANSPORT = new Set([
  // Every answer: hyper's server writes the date unless the response has one.
  "date",
  // A body of known size; `read_static` and a HEAD answer (start.rs `handle`) also set it by hand.
  "content-length",
  // A body of unknown size, sent chunked: `Reply::Stream`, the event stream.
  "transfer-encoding",
  // `close` when hyper means to close the connection after this answer (the
  // event stream and a body too large set it themselves: their rows say so).
  "connection",
]);

/** Any value, as long as the header is there. */
const PRESENT = /^.+$/;
/** The header must not be there. */
const ABSENT = null;

type Expected = string | RegExp | typeof ABSENT;

/**
 * The cookies the server sets, by name, and the only shapes each may take.
 *
 * `session_id`: `build_session_cookie` (src/server/src/server/session.rs),
 * a session's UUID for seven days, or empty with `Max-Age=0` when it ends.
 * `__Host-login`: the single sign-on login cookie (`start_login` and
 * `finish_login` in src/server/src/server/auth_client_impl.rs), carried for
 * five minutes, or cleared.
 * `__Host-mcp_allow`: an Allow pressed on the connector's consent page while
 * no one was signed in, carried for fifteen minutes through the sign-in: the
 * access picked and the SHA-256 of the request (`allow_cookie` and
 * `clear_allow_cookie` in src/server/src/server/mcp/oauth.rs), or cleared
 * once the consent page reads it.
 */
const COOKIES: Record<string, RegExp> = {
  session_id:
    /^session_id=(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}; Max-Age=604800|; Max-Age=0); Path=\/; HttpOnly; SameSite=Strict; Secure$/,
  "__Host-login": /^__Host-login=(?:[A-Za-z0-9_-]+; Path=\/; Secure; HttpOnly; SameSite=Lax; Max-Age=300|; Path=\/; Secure; HttpOnly; SameSite=Lax; Max-Age=0)$/,
  "__Host-mcp_allow":
    /^__Host-mcp_allow=(?:(?:read|write)\.[0-9a-f]{64}; Path=\/; Secure; HttpOnly; SameSite=Lax; Max-Age=900|; Path=\/; Secure; HttpOnly; SameSite=Lax; Max-Age=0)$/,
};

export type AnswerKind =
  | "routed"
  | "routed, no body"
  | "before routing"
  | "event stream"
  | "redirect"
  | "client file"
  | "connector"
  | "body too large"
  | "internal error";

export interface KindPolicy {
  /** Where the server builds this kind of answer. */
  source: string;
  /** Each header's value (or a pattern it matches), or `ABSENT`. Names are lower case. */
  headers: Record<string, Expected>;
  /** Headers it may carry, and the pattern each matches when it does. */
  optional?: Record<string, RegExp>;
  /** The cookies it may set (`COOKIES`). */
  cookies: string[];
}

export const HEADER_POLICY: Record<AnswerKind, KindPolicy> = {
  // The rule: what a route's answer is sent with. The session cookie goes
  // with it as `sessionCookieRule` says.
  routed: {
    source: "start.rs handle_api_request, final_response_headers (Reply::Api, Reply::Stream)",
    headers: { ...SECURITY, ...HSTS, "content-type": "application/json" },
    cookies: ["session_id"],
  },
  // A route that answered nothing (an unhandled Plaid webhook): no body, so no type.
  "routed, no body": {
    source: "start.rs final_response_headers (Reply::None, e.g. routes/webhooks/post_plaid_hook.rs)",
    headers: { ...SECURITY, ...HSTS, "content-type": ABSENT },
    cookies: ["session_id"],
  },
  // Shed before any route ran: the pre-session rate limits, an API key that
  // cannot be checked, the authentication gate, no route for the method and
  // path. Deliberately without HSTS, and the session is not touched.
  "before routing": {
    source: "start.rs json_response",
    headers: { ...SECURITY, "strict-transport-security": ABSENT, "content-type": "application/json" },
    cookies: [],
  },
  // `GET /events` builds its own headers: `SECURITY_HEADERS` and the
  // stream's. A route produced it, yet it has no HSTS, unlike every other
  // routed answer: recorded here, not required. Passed through as is, so no
  // session cookie.
  "event stream": {
    source: "routes/events/get_events.rs sse_headers; start.rs (Reply::Raw)",
    headers: {
      ...SECURITY,
      "content-type": "text/event-stream",
      "cache-control": "no-cache, no-transform",
      connection: "keep-alive",
      "x-accel-buffering": "no",
    },
    cookies: [],
  },
  // The single sign-on redirects: no body, no type, the cookies they are given.
  redirect: {
    source: "server/sso/http.rs redirect; start.rs (Reply::Raw)",
    headers: { ...SECURITY, ...HSTS, location: PRESENT, "content-type": ABSENT },
    cookies: ["__Host-login", "session_id"],
  },
  // Every client file, the app shell included; `content_type_of` labels it by
  // its extension. A `Range` request is answered in part (206), or refused
  // (416), with the range headers.
  "client file": {
    source: "start.rs serve_static, read_static",
    headers: { ...SECURITY, ...HSTS, "content-type": PRESENT },
    optional: { "accept-ranges": /^bytes$/, "content-range": /^bytes (?:\d+-\d+|\*)\/\d+$/ },
    cookies: [],
  },
  // The MCP connector's answers, while `HOST_NAME` turns it on: its
  // discovery documents, client registration, consent page, token endpoint
  // and the JSON-RPC endpoint itself. Each sets its own type and its OAuth
  // headers (`Cache-Control: no-store` on what carries a code, a token or a
  // client, `Allow` on a 405, a `WWW-Authenticate` challenge on a 401, the
  // `Location` of a redirect back to the client, `Retry-After` on a
  // registration refused for the load it would add); the HTTP server adds the
  // baseline and HSTS it did not set. Its pages set a policy of their own
  // instead of the app's: no script, nothing loaded, never framed, a form
  // that may lead only back here or to the client's redirect URI. No
  // session cookie: the connector reads the session, never writes it. An
  // Allow pressed before signing in rides through the sign-in in a cookie of
  // its own, cleared once the consent page reads it back.
  connector: {
    source: "server/mcp (oauth.rs, server.rs); start.rs handle_mcp, mcp_response",
    headers: {
      ...SECURITY,
      ...HSTS,
      "content-security-policy": new RegExp(
        `^(?:${escapeRegExp(SECURITY["content-security-policy"])}|default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'(?: [a-z][a-z0-9+.-]*:(?://[^\\s;]+)?)?)$`,
      ),
    },
    optional: {
      "content-type": /^(?:application\/json|text\/html; charset=utf-8)$/,
      "cache-control": /^no-store$/,
      allow: /^(?:GET|POST|GET, POST)$/,
      "www-authenticate": /^(?:Bearer resource_metadata="https:\/\/[^"]+\/\.well-known\/oauth-protected-resource", scope="mcp:read mcp:write"(?:, error="invalid_token")?|Basic realm="Budget")$/,
      location: PRESENT,
      "retry-after": /^3600$/,
    },
    cookies: ["__Host-mcp_allow"],
  },
  // Refused by its size before anything reads it. It carries none of the
  // security headers: recorded here as the server answers it.
  "body too large": {
    source: "start.rs payload_too_large",
    headers: { "content-type": ABSENT, connection: "close" },
    cookies: [],
  },
  // A pre-dispatch fault (`handle` or a handler panic) answered through
  // `json_response`: the baseline security headers without HSTS, and no cookies.
  "internal error": {
    source: "start.rs internal_error",
    headers: { ...SECURITY, "strict-transport-security": ABSENT, "content-type": "application/json" },
    cookies: [],
  },
};

/**
 * Paths a route runs on without a user, by method (`undefined`: any):
 * `PUBLIC_PATH_METHODS` in start.rs, and the single sign-on routes of
 * `sso_public_path_methods` (server/sso/state.rs), public while it is on.
 */
const PUBLIC_ROUTES: Record<string, string | undefined> = {
  "/login": undefined,
  "/plaid-hook": "POST",
  "/health": "GET",
  "/auth/login": "GET",
  "/auth/callback": "GET",
  "/auth/events": "POST",
};

/**
 * The single sign-on routes, which exist whether or not it is on: while it is
 * off they answer the 404 an unknown route gets, from inside the route
 * (`unknown_route`, server/sso/http.rs).
 */
const SSO_ROUTES = new Set(["GET /auth/login", "GET /auth/callback", "POST /auth/events"]);

/** `PRE_SESSION_RATE_LIMITS` (server/rate_limit.rs): what `pre_session_shed_message` sheds, with its message. */
const SHED_BEFORE_ROUTING = new Set([
  "POST /login Too many login attempts, try again later",
  "POST /client-error Too many client error reports, try again later",
]);

/** One answer, as the client saw it. */
export interface Exchange {
  method: string;
  url: string;
  /** The headers the request was sent with. */
  requestHeaders: Record<string, string>;
  status: number;
  headers: Headers;
  /** The body as text; `undefined` for an event stream, which stays open. */
  text?: string;
  /** Opened as an event stream (`sse.ts`). */
  eventStream?: boolean;
}

/** `is_mcp_path` (server/mcp/mod.rs): the paths the connector answers while it is on. */
const CONNECTOR_PATHS = new Set([
  "/.well-known/oauth-protected-resource",
  "/.well-known/oauth-protected-resource/mcp",
  "/.well-known/oauth-authorization-server",
  "/oauth/register",
  "/oauth/authorize",
  "/oauth/token",
  "/mcp",
]);

/**
 * Whether the connector answered: one of its paths, and not the app shell
 * the same path loads while it is off. Its only HTML is its own pages, which
 * carry their own policy, never the app's.
 */
const isConnectorAnswer = (path: string, exchange: Exchange): boolean => {
  const lower = path.toLowerCase();
  const normalized = lower.length > 1 && lower.endsWith("/") ? lower.slice(0, -1) : lower;
  if (!CONNECTOR_PATHS.has(normalized)) return false;
  const shell = exchange.headers.get("content-type")?.startsWith("text/html") && exchange.headers.get("content-security-policy") === SECURITY["content-security-policy"];
  return !shell;
};

/** `is_api_path` in start.rs. */
const isApiPath = (path: string): boolean => path === "/api" || path.startsWith("/api/");

const parseJson = (text: string | undefined): { status?: unknown; message?: unknown } | undefined => {
  try {
    return text === undefined ? undefined : JSON.parse(text);
  } catch {
    return undefined;
  }
};

/** Whether a JSON answer is one `json_response` gave before any route ran (start.rs `handle_api_request`). */
const shedBeforeRouting = (method: string, route: string, exchange: Exchange): boolean => {
  const json = parseJson(exchange.text);
  if (!json) return false;
  const { status } = exchange;
  // The authentication gate.
  if (status === 401 && json.status === "failed" && json.message === "Not authenticated.") return true;
  // An API key that cannot be checked just now.
  if (status === 503 && json.status === "failed" && json.message === "Cannot check the API key right now. Try again later.") return true;
  // No route for the method and path; the single sign-on routes give the same answer themselves.
  if (status === 404 && json.status === "error" && json.message === "Not Found") return !SSO_ROUTES.has(`${method} ${route}`);
  // A pre-session rate limit. `POST /login` asks it again inside its route
  // (routes/users/login.rs) and gives the same 429 from there when a
  // concurrent attempt took the last slot; that one is routed, with HSTS.
  if (status === 429 && json.status === "failed" && SHED_BEFORE_ROUTING.has(`${method} ${route} ${String(json.message)}`)) {
    return !(route === "/login" && exchange.headers.has("strict-transport-security"));
  }
  return false;
};

/** Which row of `HEADER_POLICY` an answer falls under. */
export const answerKind = (exchange: Exchange): AnswerKind => {
  const path = new URL(exchange.url).pathname;
  const { method, status, text } = exchange;
  // start.rs `handle`: a body over the limit is refused before anything else looks at the request.
  if (status === 413) return "body too large";
  // start.rs `internal_error`: a pre-dispatch fault (`handle` or a handler panic)
  // answers with the same JSON 500 body a route gives, without HSTS.
  if (status === 500 && !exchange.headers.has("strict-transport-security")) {
    const json = parseJson(text);
    if (json?.status === "error" && json.message === "Internal server error") return "internal error";
  }
  if (isConnectorAnswer(path, exchange)) return "connector";
  if (!isApiPath(path)) return "client file";
  // No route declares HEAD (src/server/src/routes/), so a HEAD under /api is
  // always answered before routing, without its body (start.rs `handle`).
  if (method === "HEAD") return "before routing";
  if (status >= 300 && status < 400) return "redirect";
  if (exchange.eventStream && status === 200) return "event stream";
  const route = path.slice(4) || "/";
  if (shedBeforeRouting(method, route, exchange)) return "before routing";
  return text === "" ? "routed, no body" : "routed";
};

/**
 * Whether a routed answer must carry the session cookie. `persist_session`
 * (start.rs) writes it back whenever the session has a user once the route
 * has run, and never for a caller an API key signed in. A route that is not
 * public runs only with a user: without an `Authorization` header that user
 * came from the session, so the cookie must come back; with one and no
 * session cookie it came from the key, so it must not. A public route runs
 * with or without a user, so either is right there.
 */
const sessionCookieRule = (exchange: Exchange): "required" | "forbidden" | "either" => {
  const route = new URL(exchange.url).pathname.slice(4) || "/";
  const methods = Object.hasOwn(PUBLIC_ROUTES, route) ? [PUBLIC_ROUTES[route]] : [];
  if (methods.some((method) => method === undefined || method === exchange.method)) return "either";
  const authorization = exchange.requestHeaders.authorization !== undefined;
  if (!authorization) return "required";
  return /(?:^|;)\s*session_id\s*=/.test(exchange.requestHeaders.cookie ?? "") ? "either" : "forbidden";
};

const describe = (value: string | null): string => (value === null ? "missing" : JSON.stringify(value));

/** Every way `exchange` breaks the policy for its kind; empty when it keeps it. */
export const headerViolations = (exchange: Exchange): string[] => {
  const kind = answerKind(exchange);
  const policy = HEADER_POLICY[kind];
  const problems: string[] = [];
  for (const [name, expected] of Object.entries(policy.headers)) {
    const actual = exchange.headers.get(name);
    if (expected === ABSENT) {
      if (actual !== null) problems.push(`${name}: must not be sent, got ${describe(actual)}`);
    } else if (typeof expected === "string" ? actual !== expected : actual === null || !expected.test(actual)) {
      problems.push(`${name}: expected ${typeof expected === "string" ? JSON.stringify(expected) : expected}, got ${describe(actual)}`);
    }
  }

  for (const [name, pattern] of Object.entries(policy.optional ?? {})) {
    const actual = exchange.headers.get(name);
    if (actual !== null && !pattern.test(actual)) problems.push(`${name}: expected ${pattern} when sent, got ${describe(actual)}`);
  }
  // Every other header is one the HTTP stack adds, or one the server should
  // not send. A cookie is held to the cookie rules below instead.
  const known = new Set([...Object.keys(policy.headers), ...Object.keys(policy.optional ?? {}), ...TRANSPORT, "set-cookie"]);
  exchange.headers.forEach((value, name) => {
    if (!known.has(name)) problems.push(`${name}: not a header this kind of answer carries, got ${describe(value)}`);
  });

  const cookies = exchange.headers.getSetCookie();
  const named = new Map<string, number>();
  for (const cookie of cookies) {
    const name = cookie.slice(0, Math.max(0, cookie.indexOf("=")));
    named.set(name, (named.get(name) ?? 0) + 1);
    if (!policy.cookies.includes(name)) problems.push(`set-cookie: this kind of answer sets no ${JSON.stringify(name)} cookie, got ${JSON.stringify(cookie)}`);
    else if (!COOKIES[name].test(cookie)) problems.push(`set-cookie: expected ${COOKIES[name]}, got ${JSON.stringify(cookie)}`);
  }
  for (const [name, count] of named) if (count > 1) problems.push(`set-cookie: ${JSON.stringify(name)} is set ${count} times`);

  if (kind === "routed" || kind === "routed, no body") {
    const rule = sessionCookieRule(exchange);
    const sent = named.has("session_id");
    if (rule === "required" && !sent) problems.push("set-cookie: a route that is not public ran with the session's user, so the session cookie must come back");
    if (rule === "forbidden" && sent) problems.push("set-cookie: an API key signed this request in, so no session cookie may come back");
  }
  return problems.map((problem) => `${kind} answer (${policy.source}): ${problem}`);
};

export class HeaderPolicyError extends Error {
  constructor(exchange: Exchange, problems: string[]) {
    const { pathname, search } = new URL(exchange.url);
    super(
      `${exchange.method} ${pathname}${search} was answered ${exchange.status} against the header policy (conformance/harness/headers.ts):\n` +
        problems.map((problem) => `  - ${problem}`).join("\n"),
    );
    this.name = "HeaderPolicyError";
  }
}

/** Throws a `HeaderPolicyError` naming every way `exchange` breaks the policy. */
export const assertHeaderPolicy = (exchange: Exchange): void => {
  const problems = headerViolations(exchange);
  if (problems.length > 0) throw new HeaderPolicyError(exchange, problems);
};

const lowerCased = (headers: Record<string, string>): Record<string, string> =>
  Object.fromEntries(Object.entries(headers).map(([name, value]) => [name.toLowerCase(), value]));

/**
 * The check for an answer a test read with `fetch` instead of the clients:
 * the URL and request it sent, and the body as text when it read it whole.
 */
export const assertFetchedHeaderPolicy = (
  url: string,
  request: { method?: string; headers?: Record<string, string> },
  response: Response,
  text?: string,
): void =>
  assertHeaderPolicy({
    method: request.method ?? "GET",
    url,
    requestHeaders: lowerCased(request.headers ?? {}),
    status: response.status,
    headers: response.headers,
    text,
  });

/** A chunked body (`Transfer-Encoding: chunked`) as one string; a cut-off one as far as it goes. */
const dechunk = (body: string): string => {
  let text = "";
  let rest = body;
  for (;;) {
    const lineEnd = rest.indexOf("\r\n");
    const size = lineEnd === -1 ? 0 : Number.parseInt(rest.slice(0, lineEnd), 16);
    if (!size) return text;
    text += rest.slice(lineEnd + 2, lineEnd + 2 + size);
    rest = rest.slice(lineEnd + 4 + size);
  }
};

/**
 * The check for an answer a test read off a raw connection (`net.connect`):
 * the request as written, and the answer as read, both as latin1 text.
 */
export const assertRawHeaderPolicy = (origin: string, request: string, answer: string): void => {
  const [requestLine, ...requestLines] = request.slice(0, request.indexOf("\r\n\r\n")).split("\r\n");
  const [method, target] = requestLine.split(" ");
  const requestHeaders: Record<string, string> = {};
  for (const line of requestLines) {
    const colon = line.indexOf(":");
    requestHeaders[line.slice(0, colon).trim().toLowerCase()] = line.slice(colon + 1).trim();
  }
  const headEnd = answer.indexOf("\r\n\r\n");
  const [statusLine, ...lines] = (headEnd === -1 ? answer : answer.slice(0, headEnd)).split("\r\n");
  const headers = new Headers();
  for (const line of lines) {
    const colon = line.indexOf(":");
    headers.append(line.slice(0, colon).trim(), line.slice(colon + 1).trim());
  }
  const body = headEnd === -1 ? "" : answer.slice(headEnd + 4);
  assertHeaderPolicy({
    method,
    url: new URL(target, origin).href,
    requestHeaders,
    status: Number(statusLine.split(" ")[1]),
    headers,
    text: headers.get("transfer-encoding") === "chunked" ? dechunk(body) : body,
  });
};
