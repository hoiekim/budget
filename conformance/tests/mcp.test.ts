/**
 * The MCP connector: an AI agent signs in through OAuth (discovery, dynamic
 * client registration, the consent page, the token endpoint) and reads the
 * user's budget through the JSON-RPC endpoint at `/mcp`. Off unless
 * `MCP_SECRET` is set, refused at boot when its settings are wrong.
 *
 * Paths here start with "//": exactly that path, outside /api.
 */
import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test";
import { createHash, randomBytes } from "node:crypto";
import { HOST_NAME, createUser, createUserClient, startStack, type ApiClient, type ApiResult, type SeededUser, type Stack } from "../harness";
import { startExpectingFailure } from "../harness/boot";
import { seedApiKey, seedBudget, seedCategory, seedSection } from "../harness/seed/budgets";
import { seedHolding, seedSecurity } from "../harness/seed/snapshots";
import { seedAccount, seedSplit, seedTransaction, shareData } from "../harness/seed/transactions";

// Tests here start, restart and wait on real server processes: give each the suite's 30 seconds
// rather than the runner's default of five.
setDefaultTimeout(30_000);

const SECRET = "conformance-connector-secret-0123456789";
const BASE = `https://${HOST_NAME}`;
const RESOURCE = `${BASE}/mcp`;
const CALLBACK = "https://claude.ai/api/mcp/auth_callback";
const PAGE_POLICY = (formAction: string) =>
  `default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action ${formAction}`;
const SIGNED = /^mcp1\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{43}$/;
const API_KEY = /^bk_[A-Za-z0-9_-]{43}$/;
const DAY_MS = 24 * 60 * 60 * 1000;

let stack: Stack;
beforeAll(async () => {
  stack = await startStack({ env: { MCP_SECRET: SECRET } });
});
afterAll(() => stack.stop());

let users = 0;
const newUser = () => createUserClient(stack, `mcp-user-${++users}`);

const pkce = (): { verifier: string; challenge: string } => {
  const verifier = randomBytes(32).toString("base64url");
  return { verifier, challenge: createHash("sha256").update(verifier).digest("base64url") };
};

const form = (fields: Record<string, string>): string => new URLSearchParams(fields).toString();
const postForm = (client: ApiClient, path: string, fields: Record<string, string>, headers: Record<string, string> = {}) =>
  client.request("POST", path, { rawBody: form(fields), headers: { "Content-Type": "application/x-www-form-urlencoded", ...headers } });

interface Registered {
  client_id: string;
  client_secret?: string;
}

const register = async (body: Record<string, unknown> = {}): Promise<Registered> => {
  const result = await stack.anonymous().post<never>("//oauth/register", { client_name: "Claude", redirect_uris: [CALLBACK], ...body });
  expect(result.status).toBe(201);
  return result.json as unknown as Registered;
};

/** The query of an authorization request, as the client builds it. */
const authorizeQuery = (client_id: string, challenge: string, extra: Record<string, string> = {}): Record<string, string> => ({
  response_type: "code",
  client_id,
  redirect_uri: CALLBACK,
  state: "state-123",
  code_challenge: challenge,
  code_challenge_method: "S256",
  scope: "mcp:read",
  resource: RESOURCE,
  ...extra,
});

/** The consent form's post, from the consent page, with the browser's cookies. */
const decide = (browser: ApiClient, query: Record<string, string>, decision: string, headers: Record<string, string> = { Origin: BASE }) =>
  postForm(browser, "//oauth/authorize", { ...query, decision }, headers);

/** The query of a redirect's `Location`, which must be to `CALLBACK`. */
const callbackParams = (result: ApiResult): Record<string, string> => {
  const location = new URL(result.headers.get("location") ?? "");
  expect(`${location.origin}${location.pathname}`).toBe(CALLBACK);
  return Object.fromEntries(location.searchParams);
};

/** The parts of a connector page a person reads, and its form's fields, in order. */
const pageOf = (html: string) => {
  const main = /<main>([\s\S]*)<\/main>/.exec(html)?.[1] ?? "";
  const texts = [...main.matchAll(/<(h1|p)[^>]*>([\s\S]*?)<\/\1>/g)].map((match) => match[2].replace(/<[^>]+>/g, ""));
  const fields = [...main.matchAll(/<input type="hidden" name="([^"]*)" value="([^"]*)">/g)].map((match) => [match[1], match[2]]);
  const buttons = [...main.matchAll(/<button[^>]*value="([^"]*)">([^<]*)<\/button>/g)].map((match) => [match[1], match[2]]);
  return { title: /<title>([^<]*)<\/title>/.exec(html)?.[1], texts, fields, buttons };
};

const consentTexts = (client: string, destination: string, error?: string): string[] => [
  `Allow ${client} to read your budget?`,
  "It will be able to read your accounts and balances, transactions, budgets and investment holdings, including those shared with you. It cannot change anything.",
  `Access goes to ${destination}. Allow only if you started connecting from there: an app can give itself any name.`,
  ...(error ? [error] : []),
  "Allow uses your Budget sign-in in this browser. If you are not signed in, open Budget, sign in, then come back here.",
  "Access lasts 30 days. It is listed under API keys in Settings, where you can revoke it sooner.",
];

/** A code for `browser`'s signed-in user, issued to a newly registered client. */
const authorize = async (browser: ApiClient, extra: Record<string, string> = {}, registration: Record<string, unknown> = {}) => {
  const registered = await register(registration);
  const { verifier, challenge } = pkce();
  const query = authorizeQuery(registered.client_id, challenge, extra);
  const allowed = await decide(browser, query, "allow");
  expect(allowed.status).toBe(303);
  return { registered, verifier, query, code: callbackParams(allowed).code };
};

const redeem = (fields: Record<string, string>, headers: Record<string, string> = {}) => postForm(stack.anonymous(), "//oauth/token", fields, headers);

/** The whole sign-in, as a client goes through it: an access token for `browser`'s user. */
const connect = async (browser: ApiClient): Promise<string> => {
  const { registered, verifier, code } = await authorize(browser);
  const result = await redeem({ grant_type: "authorization_code", code, redirect_uri: CALLBACK, code_verifier: verifier, client_id: registered.client_id });
  expect(result.status).toBe(200);
  return result.json.access_token as string;
};

let rpcIds = 0;
const rpc = (token: string | undefined, method: string, params?: unknown, options: { id?: unknown; headers?: Record<string, string> } = {}) =>
  stack.anonymous().request("POST", "//mcp", {
    body: { jsonrpc: "2.0", id: options.id ?? ++rpcIds, method, ...(params === undefined ? {} : { params }) },
    headers: { ...(token === undefined ? {} : { Authorization: `Bearer ${token}` }), ...options.headers },
  });

/** A tool's structured result, which must be a success. */
const callTool = async (token: string, name: string, args: Record<string, unknown> = {}): Promise<Record<string, unknown>> => {
  const result = await rpc(token, "tools/call", { name, arguments: args });
  expect(result.status).toBe(200);
  const answer = (result.json as { result: { content: { type: string; text: string }[]; structuredContent: Record<string, unknown>; isError: boolean } }).result;
  expect(answer.isError).toBe(false);
  expect(answer.content).toEqual([{ type: "text", text: JSON.stringify(answer.structuredContent, null, 2) }]);
  return answer.structuredContent;
};

/** A tool's refusal: the message the model reads. */
const toolRefusal = async (token: string, name: string, args: unknown) => {
  const result = await rpc(token, "tools/call", { name, arguments: args });
  expect(result.status).toBe(200);
  return (result.json as { result: unknown }).result;
};

describe("discovery", () => {
  const RESOURCE_METADATA = {
    resource: RESOURCE,
    authorization_servers: [BASE],
    scopes_supported: ["mcp:read"],
    bearer_methods_supported: ["header"],
    resource_name: "Budget",
  };

  test("the protected resource names this server as its authorization server, at both paths a client tries", async () => {
    for (const path of ["//.well-known/oauth-protected-resource", "//.well-known/oauth-protected-resource/mcp", "//.well-known/OAuth-Protected-Resource/"]) {
      const result = await stack.anonymous().get(path);
      expect(result.status).toBe(200);
      expect(result.headers.get("content-type")).toBe("application/json");
      expect(result.json).toEqual(RESOURCE_METADATA);
      expect(result.setCookies).toEqual([]);
    }
  });

  test("the authorization server lists its endpoints and what it supports", async () => {
    const result = await stack.anonymous().get("//.well-known/oauth-authorization-server");
    expect(result.status).toBe(200);
    expect(result.json).toEqual({
      issuer: BASE,
      authorization_endpoint: `${BASE}/oauth/authorize`,
      token_endpoint: `${BASE}/oauth/token`,
      registration_endpoint: `${BASE}/oauth/register`,
      scopes_supported: ["mcp:read"],
      response_types_supported: ["code"],
      response_modes_supported: ["query"],
      grant_types_supported: ["authorization_code"],
      token_endpoint_auth_methods_supported: ["none", "client_secret_post", "client_secret_basic"],
      code_challenge_methods_supported: ["S256"],
      authorization_response_iss_parameter_supported: true,
    });
  });

  test("HEAD answers the same headers with no body; other methods are not allowed", async () => {
    const head = await stack.anonymous().request("HEAD", "//.well-known/oauth-authorization-server");
    expect(head.status).toBe(200);
    expect(head.text).toBe("");
    const post = await stack.anonymous().post("//.well-known/oauth-protected-resource", {});
    expect(post.status).toBe(405);
    expect(post.headers.get("allow")).toBe("GET");
    expect(post.json).toEqual({ error: "invalid_request", error_description: "Method not allowed." });
  });
});

describe("client registration", () => {
  test("a public client gets a signed client id and no secret", async () => {
    const keysBefore = await stack.db.count("api_keys");
    const result = await stack.anonymous().post("//oauth/register", {
      client_name: "Claude",
      redirect_uris: [CALLBACK],
      grant_types: ["authorization_code"],
      response_types: ["code"],
      token_endpoint_auth_method: "none",
    });
    expect(result.status).toBe(201);
    expect(result.headers.get("cache-control")).toBe("no-store");
    const { client_id, client_id_issued_at } = result.json as { client_id: string; client_id_issued_at: number };
    expect(client_id).toMatch(SIGNED);
    expect(Math.abs(client_id_issued_at - Date.now() / 1000)).toBeLessThan(60);
    expect(result.json).toEqual({
      client_id,
      client_id_issued_at,
      client_name: "Claude",
      redirect_uris: [CALLBACK],
      grant_types: ["authorization_code"],
      response_types: ["code"],
      token_endpoint_auth_method: "none",
      scope: "mcp:read",
    });
    // Nothing is stored for a client: the id is the registration.
    expect(await stack.db.count("api_keys")).toBe(keysBefore);
  });

  test("a confidential client also gets a secret that never expires", async () => {
    const result = await stack.anonymous().post("//oauth/register", { redirect_uris: [CALLBACK], token_endpoint_auth_method: "client_secret_post" });
    expect(result.status).toBe(201);
    const { client_id, client_id_issued_at, client_secret } = result.json as { client_id: string; client_id_issued_at: number; client_secret: string };
    expect(client_secret).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(result.json).toEqual({
      client_id,
      client_id_issued_at,
      client_secret,
      client_secret_expires_at: 0,
      client_name: "An MCP client",
      redirect_uris: [CALLBACK],
      grant_types: ["authorization_code"],
      response_types: ["code"],
      token_endpoint_auth_method: "client_secret_post",
      scope: "mcp:read",
    });
  });

  test("loopback and app-scheme redirect URIs are taken; ones a code must not reach are refused", async () => {
    for (const uri of ["http://127.0.0.1:33418/callback", "http://localhost/cb", "cursor://anysphere.cursor-mcp/oauth/callback"]) {
      expect((await stack.anonymous().post("//oauth/register", { redirect_uris: [uri] })).status).toBe(201);
    }
    const refused = { error: "invalid_redirect_uri", error_description: "This server does not send authorization codes to that redirect URI." };
    for (const uri of ["http://claude.ai/callback", "javascript:alert(1)", "https://user:pass@claude.ai/cb", "https://claude.ai/cb#frag", "relative/path"]) {
      const result = await stack.anonymous().post("//oauth/register", { redirect_uris: [CALLBACK, uri] });
      expect(result.status).toBe(400);
      expect(result.json).toEqual(refused);
    }
  });

  test("a registration that is not a JSON object with redirect URIs is refused", async () => {
    const cases: [RequestInit["body"], string, Record<string, string>][] = [
      ["{}", "application/json", { error: "invalid_redirect_uri", error_description: "redirect_uris must list at least one URI." }],
      ['{"redirect_uris":[]}', "application/json", { error: "invalid_redirect_uri", error_description: "redirect_uris must list one to ten URIs." }],
      ["[]", "application/json", { error: "invalid_client_metadata", error_description: "The registration must be a JSON object." }],
      [`{"redirect_uris":["${CALLBACK}"]}`, "text/plain", { error: "invalid_client_metadata", error_description: "The registration must be a JSON object." }],
      [`{"redirect_uris":["${CALLBACK}"],"grant_types":["refresh_token"]}`, "application/json", { error: "invalid_client_metadata", error_description: "Only the authorization_code grant is supported." }],
      [`{"redirect_uris":["${CALLBACK}"],"token_endpoint_auth_method":"private_key_jwt"}`, "application/json", { error: "invalid_client_metadata", error_description: "Unsupported token_endpoint_auth_method." }],
    ];
    for (const [body, type, expected] of cases) {
      const result = await stack.anonymous().request("POST", "//oauth/register", { rawBody: body as string, headers: { "Content-Type": type } });
      expect(result.status).toBe(400);
      expect(result.json).toEqual(expected);
    }
  });
});

describe("the consent page", () => {
  test("names the client and where access goes, and carries the request to its form", async () => {
    const { client_id } = await register();
    const { challenge } = pkce();
    const query = authorizeQuery(client_id, challenge);
    // Opened from the client's site: the browser leaves the SameSite=Strict session cookie off.
    const result = await stack.anonymous().get("//oauth/authorize", { query });
    expect(result.status).toBe(200);
    expect(result.headers.get("content-type")).toBe("text/html; charset=utf-8");
    expect(result.headers.get("cache-control")).toBe("no-store");
    expect(result.headers.get("content-security-policy")).toBe(PAGE_POLICY("'self' https://claude.ai"));
    expect(result.headers.get("x-frame-options")).toBe("DENY");
    expect(pageOf(result.text)).toEqual({
      title: "Connect to Budget",
      texts: consentTexts("Claude", "claude.ai"),
      fields: Object.entries(query),
      buttons: [
        ["allow", "Allow"],
        ["deny", "Cancel"],
      ],
    });
  });

  test("escapes what the client named itself, and names an app's scheme as where access goes", async () => {
    const { client_id } = await register({ client_name: '<script>alert("x")</script>', redirect_uris: ["cursor://anysphere.cursor-mcp/oauth/callback"] });
    const result = await stack.anonymous().get("//oauth/authorize", {
      query: authorizeQuery(client_id, pkce().challenge, { redirect_uri: "cursor://anysphere.cursor-mcp/oauth/callback" }),
    });
    expect(result.status).toBe(200);
    expect(result.text).not.toContain("<script>");
    expect(result.headers.get("content-security-policy")).toBe(PAGE_POLICY("'self' cursor:"));
    expect(pageOf(result.text).texts.slice(0, 3)).toEqual(
      consentTexts('&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;', "the app that opens cursor:// links (cursor://anysphere.cursor-mcp)").slice(0, 3),
    );
  });

  test("a client or redirect URI it cannot send the browser back to gets a page of its own", async () => {
    const { client_id } = await register();
    const { challenge } = pkce();
    const cases: [Record<string, string>, string][] = [
      [authorizeQuery("not-a-client", challenge), "This client is not registered here. Remove the connector and add it again."],
      [authorizeQuery(client_id, challenge, { redirect_uri: "https://evil.example/cb" }), "The redirect URI is not one this client registered."],
      [{ ...authorizeQuery(client_id, challenge), client_id: "" }, "The request names no client."],
    ];
    for (const [query, message] of cases) {
      const result = await stack.anonymous().get("//oauth/authorize", { query });
      expect(result.status).toBe(400);
      expect(result.headers.get("location")).toBeNull();
      expect(result.headers.get("content-security-policy")).toBe(PAGE_POLICY("'self'"));
      expect(pageOf(result.text)).toEqual({ title: "Cannot connect", texts: ["This connection request is not valid", message], fields: [], buttons: [] });
    }
    const repeated = await stack.anonymous().get("//oauth/authorize", { query: { ...authorizeQuery(client_id, challenge), state: ["a", "b"] } as never });
    expect(repeated.status).toBe(400);
    expect(pageOf(repeated.text).texts).toEqual(["This connection request is not valid", "The request repeats state."]);
  });

  test("any other bad request goes back to the client with an error, its state and the issuer", async () => {
    const { client_id } = await register();
    const { challenge } = pkce();
    const cases: [Record<string, string>, Record<string, string>][] = [
      [{ code_challenge_method: "plain" }, { error: "invalid_request", error_description: "PKCE with the S256 method is required." }],
      [{ code_challenge: "short" }, { error: "invalid_request", error_description: "PKCE with the S256 method is required." }],
      [{ response_type: "token" }, { error: "unsupported_response_type", error_description: "Only the code response type is supported." }],
      [{ scope: "mcp:read admin" }, { error: "invalid_scope", error_description: "The only scope is mcp:read." }],
      [{ resource: "https://elsewhere.example/mcp" }, { error: "invalid_target", error_description: "This server issues tokens for its own MCP endpoint only." }],
    ];
    for (const [extra, error] of cases) {
      const result = await stack.anonymous().get("//oauth/authorize", { query: authorizeQuery(client_id, challenge, extra) });
      expect(result.status).toBe(302);
      expect(result.headers.get("cache-control")).toBe("no-store");
      expect(callbackParams(result)).toEqual({ ...error, state: "state-123", iss: BASE });
    }
  });
});

describe("the consent decision", () => {
  test("Allow sends the browser back with a code for the signed-in user", async () => {
    const { client } = await newUser();
    const { client_id } = await register();
    const query = authorizeQuery(client_id, pkce().challenge);
    const result = await decide(client, query, "allow");
    expect(result.status).toBe(303);
    expect(result.text).toBe("");
    expect(result.setCookies).toEqual([]);
    const params = callbackParams(result);
    expect(params.code).toMatch(SIGNED);
    expect(params).toEqual({ code: params.code, state: "state-123", iss: BASE });
  });

  test("a browser that sends Sec-Fetch-Site rather than Origin is taken the same way", async () => {
    const { client } = await newUser();
    const { client_id } = await register();
    const result = await decide(client, authorizeQuery(client_id, pkce().challenge), "allow", { "Sec-Fetch-Site": "same-origin" });
    expect(result.status).toBe(303);
    expect(callbackParams(result).code).toMatch(SIGNED);
  });

  test("Cancel sends the browser back with access_denied", async () => {
    const { client } = await newUser();
    const { client_id } = await register();
    const result = await decide(client, authorizeQuery(client_id, pkce().challenge), "deny");
    expect(result.status).toBe(303);
    expect(callbackParams(result)).toEqual({ error: "access_denied", error_description: "The user did not allow access.", state: "state-123", iss: BASE });
  });

  test("not signed in, the page comes back saying so, and no code is issued", async () => {
    const { client_id } = await register();
    const query = authorizeQuery(client_id, pkce().challenge);
    const result = await decide(stack.anonymous(), query, "allow");
    expect(result.status).toBe(401);
    expect(result.headers.get("location")).toBeNull();
    expect(pageOf(result.text)).toEqual({
      title: "Connect to Budget",
      texts: consentTexts("Claude", "claude.ai", "You are not signed in to Budget in this browser. Open Budget, sign in, then press Allow again."),
      fields: Object.entries(query),
      buttons: [
        ["allow", "Allow"],
        ["deny", "Cancel"],
      ],
    });
  });

  test("a post that did not come from this site's page is refused, signed in or not", async () => {
    const { client } = await newUser();
    const { client_id } = await register();
    const query = authorizeQuery(client_id, pkce().challenge);
    for (const headers of [{}, { Origin: "https://claude.ai" }, { "Sec-Fetch-Site": "cross-site", Origin: BASE }, { Origin: "null" }]) {
      const result = await decide(client, query, "allow", headers);
      expect(result.status).toBe(403);
      expect(result.headers.get("location")).toBeNull();
      expect(pageOf(result.text).texts).toEqual(["This connection request is not valid", "The request did not come from this site's consent page."]);
    }
  });

  test("a form with no decision, or not a form, is refused", async () => {
    const { client } = await newUser();
    const { client_id } = await register();
    const query = authorizeQuery(client_id, pkce().challenge);
    const unanswered = await postForm(client, "//oauth/authorize", query, { Origin: BASE });
    expect(unanswered.status).toBe(400);
    expect(pageOf(unanswered.text).texts).toEqual(["This connection request is not valid", "The form was not answered."]);
    const json = await client.post("//oauth/authorize", { ...query, decision: "allow" }, { headers: { Origin: BASE } });
    expect(json.status).toBe(415);
    expect(json.json).toEqual({ error: "invalid_request", error_description: "Expected a form body." });
  });
});

describe("the token endpoint", () => {
  test("a code is redeemed once for an API key holding the connector's scope, for 30 days", async () => {
    const { user, client } = await newUser();
    const { registered, verifier, code } = await authorize(client);
    const before = Date.now();
    const result = await redeem({ grant_type: "authorization_code", code, redirect_uri: CALLBACK, code_verifier: verifier, client_id: registered.client_id });
    expect(result.status).toBe(200);
    expect(result.headers.get("cache-control")).toBe("no-store");
    const token = result.json.access_token as string;
    expect(token).toMatch(API_KEY);
    expect(result.json).toEqual({ access_token: token, token_type: "Bearer", expires_in: 2592000, scope: "mcp:read" });

    const keys = await stack.db.rows<{ name: string; scopes: string[]; expires_at: Date; key_prefix: string; revoked_at: Date | null }>("api_keys", { user_id: user.user_id });
    expect(keys.map(({ name, scopes, key_prefix, revoked_at }) => ({ name, scopes, key_prefix, revoked_at }))).toEqual([
      { name: "Claude (connector)", scopes: ["mcp:read"], key_prefix: token.slice(0, 11), revoked_at: null },
    ]);
    const expires = new Date(keys[0].expires_at).getTime();
    expect(expires).toBeGreaterThanOrEqual(before + 30 * DAY_MS - 1000);
    expect(expires).toBeLessThanOrEqual(Date.now() + 30 * DAY_MS + 1000);

    // It is listed with the user's other keys, where they can revoke it.
    const listed = await client.get<{ name: string; scopes: string[] }[]>("/api-keys");
    expect(listed.body.map(({ name, scopes }) => ({ name, scopes }))).toEqual([{ name: "Claude (connector)", scopes: ["mcp:read"] }]);

    const again = await redeem({ grant_type: "authorization_code", code, redirect_uri: CALLBACK, code_verifier: verifier, client_id: registered.client_id });
    expect(again.status).toBe(400);
    expect(again.json).toEqual({ error: "invalid_grant", error_description: "The code has already been used." });
  });

  test("the verifier, the redirect URI and the client must be the code's", async () => {
    const { client } = await newUser();
    const { registered, verifier, code } = await authorize(client);
    const other = await register();
    const valid = { grant_type: "authorization_code", code, redirect_uri: CALLBACK, code_verifier: verifier, client_id: registered.client_id };
    const cases: [Record<string, string>, string][] = [
      [{ code_verifier: pkce().verifier }, "The PKCE code verifier does not match."],
      [{ code_verifier: "" }, "The PKCE code verifier does not match."],
      [{ redirect_uri: "https://claude.ai/other" }, "redirect_uri does not match the authorization request."],
      [{ client_id: other.client_id }, "The code was issued to another client."],
      [{ code: "mcp1.e30.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" }, "The code is not valid or has expired."],
    ];
    for (const [change, description] of cases) {
      const result = await redeem({ ...valid, ...change });
      expect(result.status).toBe(400);
      expect(result.json).toEqual({ error: "invalid_grant", error_description: description });
    }
    const { redirect_uri: _, ...withoutRedirect } = valid;
    const missing = await redeem(withoutRedirect);
    expect(missing.json).toEqual({ error: "invalid_grant", error_description: "redirect_uri is required: the authorization request named one." });
    // None of those spent the code.
    expect((await redeem(valid)).status).toBe(200);
  });

  test("a confidential client authenticates with its secret, in the form or with Basic", async () => {
    const { client } = await newUser();
    for (const method of ["client_secret_post", "client_secret_basic"]) {
      const { registered, verifier, code } = await authorize(client, {}, { token_endpoint_auth_method: method });
      const secret = registered.client_secret as string;
      const fields = { grant_type: "authorization_code", code, redirect_uri: CALLBACK, code_verifier: verifier };

      const without = await redeem({ ...fields, client_id: registered.client_id });
      expect(without.status).toBe(401);
      expect(without.json).toEqual({ error: "invalid_client", error_description: "Client authentication failed." });
      const wrongBasic = await redeem(fields, { Authorization: `Basic ${Buffer.from(`${registered.client_id}:wrong`).toString("base64")}` });
      expect(wrongBasic.status).toBe(401);
      expect(wrongBasic.headers.get("www-authenticate")).toBe('Basic realm="Budget"');

      const result =
        method === "client_secret_post"
          ? await redeem({ ...fields, client_id: registered.client_id, client_secret: secret })
          : await redeem(fields, { Authorization: `Basic ${Buffer.from(`${encodeURIComponent(registered.client_id)}:${encodeURIComponent(secret)}`).toString("base64")}` });
      expect(result.status).toBe(200);
      expect(result.json.access_token).toMatch(API_KEY);
    }
  });

  test("anything but the authorization_code grant, or not a form, is refused", async () => {
    const { client_id } = await register();
    const unsupported = await redeem({ grant_type: "refresh_token", refresh_token: "x", client_id });
    expect(unsupported.status).toBe(400);
    expect(unsupported.json).toEqual({ error: "unsupported_grant_type", error_description: "Only authorization_code is supported." });
    const unknown = await redeem({ grant_type: "authorization_code", code: "x", client_id: "nobody" });
    expect(unknown.status).toBe(401);
    expect(unknown.json).toEqual({ error: "invalid_client", error_description: "Client authentication failed." });
    const json = await stack.anonymous().post("//oauth/token", { grant_type: "authorization_code", client_id });
    expect(json.status).toBe(415);
    expect(json.json).toEqual({ error: "invalid_request", error_description: "Expected a form body." });
    const get = await stack.anonymous().get("//oauth/token");
    expect(get.status).toBe(405);
    expect(get.headers.get("allow")).toBe("POST");
  });

  test("a user whose account is gone gets no token", async () => {
    const { user, client } = await newUser();
    const { registered, verifier, code } = await authorize(client);
    await stack.db.remove("users", { user_id: user.user_id });
    const result = await redeem({ grant_type: "authorization_code", code, redirect_uri: CALLBACK, code_verifier: verifier, client_id: registered.client_id });
    expect(result.status).toBe(400);
    expect(result.json).toEqual({ error: "invalid_grant", error_description: "The account is no longer available." });
  });
});

describe("the MCP endpoint's sign-in", () => {
  const challenge = (invalid: boolean) =>
    `Bearer resource_metadata="${BASE}/.well-known/oauth-protected-resource", scope="mcp:read"${invalid ? ', error="invalid_token"' : ""}`;

  test("without a token, it points the client at discovery", async () => {
    const result = await rpc(undefined, "initialize");
    expect(result.status).toBe(401);
    expect(result.headers.get("www-authenticate")).toBe(challenge(false));
    expect(result.json).toEqual({ jsonrpc: "2.0", id: null, error: { code: -32600, message: "Authorization required." } });
  });

  test("a signed-in browser's session is not a token", async () => {
    const { client } = await newUser();
    const result = await client.request("POST", "//mcp", { body: { jsonrpc: "2.0", id: 1, method: "initialize" } });
    expect(result.status).toBe(401);
    expect(result.headers.get("www-authenticate")).toBe(challenge(false));
  });

  test("a token that is not a live key holding the connector's scope is refused as invalid", async () => {
    const { user, client } = await newUser();
    const token = await connect(client);
    const otherScope = await seedApiKey(stack, user.user_id, ["transactions:suggest"]);
    for (const bad of ["bk_not-a-real-key", otherScope, "not-even-a-key"]) {
      const result = await rpc(bad, "ping");
      expect(result.status).toBe(401);
      expect(result.headers.get("www-authenticate")).toBe(challenge(true));
      expect(result.json).toEqual({ jsonrpc: "2.0", id: null, error: { code: -32600, message: "The access token is not valid." } });
    }
    expect((await rpc(token, "ping")).status).toBe(200);

    // Revoked under API keys, it stops working.
    const [key] = await stack.db.rows<{ key_id: string }>("api_keys", { user_id: user.user_id, name: "Claude (connector)" });
    expect((await client.delete(`/api-keys/${key.key_id}`)).status).toBe(200);
    const revoked = await rpc(token, "ping");
    expect(revoked.status).toBe(401);
    expect(revoked.headers.get("www-authenticate")).toBe(challenge(true));
  });

  test("an expired grant is refused", async () => {
    const { user, client } = await newUser();
    const token = await connect(client);
    await stack.db.update("api_keys", { user_id: user.user_id }, { expires_at: new Date(Date.now() - 1000) });
    expect((await rpc(token, "ping")).status).toBe(401);
  });

  test("the connector's key opens nothing under /api", async () => {
    const { client } = await newUser();
    const token = await connect(client);
    const result = await stack.anonymous().get("/accounts", { headers: { Authorization: `Bearer ${token}` } });
    expect(result.status).toBe(401);
    expect(result.json).toEqual({ status: "failed", message: "Not authenticated." });
  });
});

describe("the MCP endpoint", () => {
  let token: string;
  beforeAll(async () => {
    token = await connect((await newUser()).client);
  });

  test("initialize answers the protocol version the client speaks, or the newest", async () => {
    const result = await rpc(token, "initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "test", version: "1" } }, { id: "init" });
    expect(result.status).toBe(200);
    const { version } = (result.json as { result: { serverInfo: { version: string } } }).result.serverInfo;
    expect(result.json).toEqual({
      jsonrpc: "2.0",
      id: "init",
      result: {
        protocolVersion: "2025-06-18",
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "budget", title: "Budget", version },
        instructions: expect.stringContaining("Read-only access to the user's budget app"),
      },
    });
    const newest = await rpc(token, "initialize", { protocolVersion: "1999-01-01" });
    expect((newest.json as { result: { protocolVersion: string } }).result.protocolVersion).toBe("2025-11-25");
  });

  test("a notification is accepted with no answer", async () => {
    const result = await stack.anonymous().request("POST", "//mcp", {
      body: { jsonrpc: "2.0", method: "notifications/initialized" },
      headers: { Authorization: `Bearer ${token}` },
    });
    expect(result.status).toBe(202);
    expect(result.text).toBe("");
    expect(result.headers.get("content-type")).toBeNull();
  });

  test("it lists four read-only tools", async () => {
    const result = await rpc(token, "tools/list");
    const tools = (result.json as { result: { tools: { name: string; annotations: unknown; inputSchema: { type: string } }[] } }).result.tools;
    expect(tools.map(({ name, annotations, inputSchema }) => ({ name, annotations, type: inputSchema.type }))).toEqual(
      ["list_accounts", "list_transactions", "list_budgets", "list_holdings"].map((name) => ({
        name,
        annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
        type: "object",
      })),
    );
  });

  test("it takes only POST, and only one JSON-RPC message as JSON", async () => {
    const get = await stack.anonymous().get("//mcp", { headers: { Authorization: `Bearer ${token}` } });
    expect(get.status).toBe(405);
    expect(get.headers.get("allow")).toBe("POST");
    expect(get.json).toEqual({ jsonrpc: "2.0", id: null, error: { code: -32600, message: "Method not allowed: this endpoint takes POST only." } });

    const send = (rawBody: string, type = "application/json") =>
      stack.anonymous().request("POST", "//mcp", { rawBody, headers: { Authorization: `Bearer ${token}`, "Content-Type": type } });
    const cases: [ApiResult, number, number, string][] = [
      [await send('{"jsonrpc":"2.0","id":1,"method":"ping"}', "text/plain"), 415, -32700, "Expected a JSON body."],
      [await send("{not json"), 400, -32700, "The body is not JSON."],
      [await send('[{"jsonrpc":"2.0","id":1,"method":"ping"}]'), 400, -32600, "Batches are not supported."],
      [await send('{"jsonrpc":"1.0","id":1,"method":"ping"}'), 400, -32600, "Not a JSON-RPC 2.0 request."],
    ];
    for (const [result, status, code, message] of cases) {
      expect(result.status).toBe(status);
      expect(result.json).toEqual({ jsonrpc: "2.0", id: null, error: { code, message } });
    }
  });

  test("an unknown method or tool is a JSON-RPC error", async () => {
    expect((await rpc(token, "resources/list", undefined, { id: 7 })).json).toEqual({
      jsonrpc: "2.0",
      id: 7,
      error: { code: -32601, message: "Method not found: resources/list" },
    });
    expect((await rpc(token, "tools/call", { name: "delete_account" }, { id: 8 })).json).toEqual({
      jsonrpc: "2.0",
      id: 8,
      error: { code: -32602, message: "Unknown tool: delete_account" },
    });
  });
});

describe("the tools", () => {
  let me: SeededUser;
  let partner: SeededUser;
  let token: string;
  let ids: Record<string, string>;

  beforeAll(async () => {
    const signedIn = await newUser();
    me = signedIn.user;
    partner = await createUser(stack, `mcp-partner-${++users}`);
    const stranger = await createUser(stack, `mcp-stranger-${++users}`);
    await shareData(stack, me.user_id, partner.user_id);

    await stack.db.insert("institutions", { institution_id: "ins-mcp", name: "Harbor Bank", raw: { institution_id: "ins-mcp", name: "Harbor Bank" } });
    const checking = await seedAccount(stack, me.user_id, {
      institution_id: "ins-mcp",
      name: "PLAID CHECKING",
      custom_name: "Everyday",
      official_name: "Harbor Everyday Checking",
      subtype: "checking",
      mask: "1234",
      balances_current: "1500.25",
      balances_available: "1400",
      balances_iso_currency_code: "USD",
    });
    const card = await seedAccount(stack, partner.user_id, { institution_id: "ins-mcp", name: "Partner Card", type: "credit", subtype: "credit card", hide: true });
    const brokerage = await seedAccount(stack, me.user_id, { institution_id: "ins-unknown", name: "Brokerage", type: "investment", archived: true });
    const strangers = await seedAccount(stack, stranger.user_id, { name: "Not yours" });

    const budget = await seedBudget(stack, me.user_id, { name: "Household", iso_currency_code: "USD", capacities: [{ capacity_id: "b1", month: 5000 }] });
    const section = await seedSection(stack, me.user_id, budget, {
      name: "Living",
      roll_over: true,
      capacities: [{ capacity_id: "s1", month: 3000, is_synced: true }],
    });
    const groceries = await seedCategory(stack, me.user_id, section, {
      name: "Groceries",
      capacities: [
        { capacity_id: "c1", month: 600 },
        { capacity_id: "c2", month: 700, active_from: "2026-02-01" },
      ],
    });
    const dining = await seedCategory(stack, me.user_id, section, { name: "Dining" });
    await seedBudget(stack, stranger.user_id, { name: "Stranger's budget" });

    const coffee = await seedTransaction(stack, me.user_id, {
      account_id: checking,
      name: "BLUE BOTTLE #12",
      merchant_name: "Blue Bottle",
      amount: "6.5",
      iso_currency_code: "USD",
      date: "2026-03-10",
      label_category_id: dining,
      label_memo: "Team offsite",
    });
    const market = await seedTransaction(stack, me.user_id, { account_id: checking, name: "FARMERS MARKET", amount: "80", date: "2026-03-05", label_category_id: groceries });
    const payroll = await seedTransaction(stack, me.user_id, { account_id: checking, name: "PAYROLL", amount: "-2500", date: "2026-03-01", pending: true });
    const cardPayment = await seedTransaction(stack, partner.user_id, { account_id: card, name: "CARD PAYMENT", amount: "-200", date: "2026-03-05" });
    const outOfRange = await seedTransaction(stack, me.user_id, { account_id: checking, name: "LAST MONTH", amount: "1", date: "2026-02-28" });
    await seedTransaction(stack, stranger.user_id, { account_id: strangers, name: "STRANGER", amount: "3", date: "2026-03-07" });
    const split = await seedSplit(stack, me.user_id, {
      transaction_id: market,
      account_id: checking,
      amount: "20",
      custom_name: "Flowers",
      label_category_id: dining,
      label_memo: "For the table",
    });
    await stack.db.insert("transaction_pairs", { user_id: partner.user_id, transaction_id_a: market, transaction_id_b: cardPayment, status: "confirmed" });

    const fund = await seedSecurity(stack, "sec-mcp-fund", { name: "Total Market Fund", ticker_symbol: "TMF", type: "mutual fund" });
    await seedHolding(stack, me.user_id, brokerage, fund, {
      quantity: "10",
      institution_price: "101.5",
      institution_price_as_of: "2026-03-09",
      institution_value: "1015",
      cost_basis: "900",
      iso_currency_code: "USD",
    });

    ids = { checking, card, brokerage, budget, section, groceries, dining, coffee, market, payroll, cardPayment, outOfRange, split };
    token = await connect(signedIn.client);
  });

  test("list_accounts gives the user's and their group's accounts, under the names they show in the app", async () => {
    const { accounts } = (await callTool(token, "list_accounts")) as { accounts: { account_id: string }[] };
    const byId = Object.fromEntries(accounts.map((account) => [account.account_id, account]));
    expect(Object.keys(byId).sort()).toEqual([ids.checking, ids.card, ids.brokerage].sort());
    expect(byId[ids.checking]).toEqual({
      account_id: ids.checking,
      name: "Everyday",
      official_name: "Harbor Everyday Checking",
      institution: "Harbor Bank",
      type: "depository",
      subtype: "checking",
      mask: "1234",
      balances: { current: 1500.25, available: 1400, limit: null, iso_currency_code: "USD" },
      hidden: false,
      archived: false,
    });
    expect(byId[ids.card]).toMatchObject({ name: "Partner Card", institution: "Harbor Bank", type: "credit", hidden: true, archived: false });
    expect(byId[ids.brokerage]).toMatchObject({ name: "Brokerage", institution: null, type: "investment", hidden: false, archived: true });
  });

  test("list_transactions gives a range's transactions newest first, with splits, categories and transfers", async () => {
    const page = await callTool(token, "list_transactions", { start_date: "2026-03-01", end_date: "2026-03-31" });
    expect(page).toEqual({
      start_date: "2026-03-01",
      end_date: "2026-03-31",
      total: 4,
      next_offset: null,
      transactions: [
        {
          transaction_id: ids.coffee,
          date: "2026-03-10",
          name: "BLUE BOTTLE #12",
          merchant_name: "Blue Bottle",
          amount: 6.5,
          iso_currency_code: "USD",
          pending: false,
          account_id: ids.checking,
          account_name: "Everyday",
          category: "Dining",
          memo: "Team offsite",
          is_transfer: false,
          splits: [],
        },
        ...[ids.market, ids.cardPayment].sort().reverse().map((id) => expect.objectContaining({ transaction_id: id })),
        expect.objectContaining({ transaction_id: ids.payroll, amount: -2500, pending: true, category: null, memo: null, is_transfer: false }),
      ],
    });
    const market = (page.transactions as { transaction_id: string }[]).find((transaction) => transaction.transaction_id === ids.market);
    expect(market).toEqual({
      transaction_id: ids.market,
      date: "2026-03-05",
      name: "FARMERS MARKET",
      merchant_name: null,
      amount: 80,
      iso_currency_code: null,
      pending: false,
      account_id: ids.checking,
      account_name: "Everyday",
      category: "Groceries",
      memo: null,
      is_transfer: true,
      splits: [{ split_transaction_id: ids.split, name: "Flowers", amount: 20, category: "Dining", memo: "For the table" }],
    });
    const cardPayment = (page.transactions as { transaction_id: string }[]).find((transaction) => transaction.transaction_id === ids.cardPayment);
    expect(cardPayment).toMatchObject({ account_name: "Partner Card", is_transfer: true });
  });

  test("list_transactions filters by account and text, and pages", async () => {
    const range = { start_date: "2026-02-01", end_date: "2026-03-31" };
    const byAccount = (await callTool(token, "list_transactions", { ...range, account_id: ids.card })) as { total: number; transactions: { transaction_id: string }[] };
    expect(byAccount.transactions.map((t) => t.transaction_id)).toEqual([ids.cardPayment]);
    const byText = (await callTool(token, "list_transactions", { ...range, query: "  OFFSITE " })) as { transactions: { transaction_id: string }[] };
    expect(byText.transactions.map((t) => t.transaction_id)).toEqual([ids.coffee]);
    const byMerchant = (await callTool(token, "list_transactions", { ...range, query: "blue bottle" })) as { transactions: { transaction_id: string }[] };
    expect(byMerchant.transactions.map((t) => t.transaction_id)).toEqual([ids.coffee]);

    const first = (await callTool(token, "list_transactions", { ...range, limit: 2 })) as { total: number; next_offset: number; transactions: { transaction_id: string }[] };
    expect(first.total).toBe(5);
    expect(first.next_offset).toBe(2);
    const rest = (await callTool(token, "list_transactions", { ...range, limit: 2, offset: 4 })) as { next_offset: number | null; transactions: { transaction_id: string }[] };
    expect(rest.transactions.map((t) => t.transaction_id)).toEqual([ids.outOfRange]);
    expect(rest.next_offset).toBeNull();
  });

  test("list_transactions refuses arguments it cannot use, telling the model why", async () => {
    const refusal = (text: string) => ({ content: [{ type: "text", text }], isError: true });
    const cases: [unknown, string][] = [
      [{ start_date: "2026-3-1" }, "start_date must be a date as YYYY-MM-DD."],
      [{ start_date: "2026-04-01", end_date: "2026-03-01" }, "start_date must not be after end_date."],
      [{ start_date: "2025-01-01", end_date: "2026-03-01" }, "The range can be at most 366 days: ask for a year at a time."],
      [{ limit: 0 }, "limit must be an integer from 1 to 200."],
      [{ limit: "10" }, "limit must be an integer from 1 to 200."],
      [{ account_id: "acc-of-a-stranger" }, "account_id is not one of the user's accounts: list_accounts gives them."],
      [{ query: "x".repeat(201) }, "query can be at most 200 characters."],
      ["all of them", "arguments must be an object."],
    ];
    for (const [args, message] of cases) expect(await toolRefusal(token, "list_transactions", args)).toEqual(refusal(message));
  });

  test("list_budgets gives each budget's sections and categories with their capacities", async () => {
    expect(await callTool(token, "list_budgets")).toEqual({
      budgets: [
        {
          budget_id: ids.budget,
          name: "Household",
          iso_currency_code: "USD",
          roll_over: false,
          capacities: [{ month: 5000, active_from: null, synced: false }],
          sections: [
            {
              section_id: ids.section,
              name: "Living",
              roll_over: true,
              capacities: [{ month: 3000, active_from: null, synced: true }],
              categories: expect.arrayContaining([
                {
                  category_id: ids.groceries,
                  name: "Groceries",
                  roll_over: false,
                  capacities: [
                    { month: 600, active_from: null, synced: false },
                    { month: 700, active_from: "2026-02-01", synced: false },
                  ],
                },
                { category_id: ids.dining, name: "Dining", roll_over: false, capacities: [] },
              ]),
            },
          ],
        },
      ],
    });
  });

  test("list_holdings gives each holding with its security and account", async () => {
    expect(await callTool(token, "list_holdings")).toEqual({
      holdings: [
        {
          account_id: ids.brokerage,
          account_name: "Brokerage",
          security_id: "sec-mcp-fund",
          ticker: "TMF",
          security_name: "Total Market Fund",
          security_type: "mutual fund",
          quantity: 10,
          price: 101.5,
          price_as_of: "2026-03-09",
          value: 1015,
          cost_basis: 900,
          iso_currency_code: "USD",
        },
      ],
    });
  });

  test("by default list_transactions reads the 30 days ending today", async () => {
    const day = (offset: number) => new Date(Date.now() + offset * DAY_MS).toISOString().slice(0, 10);
    const recent = await seedTransaction(stack, me.user_id, { account_id: ids.checking, name: "RECENT", date: day(-2) });
    await seedTransaction(stack, me.user_id, { account_id: ids.checking, name: "OLD", date: day(-45) });
    const page = (await callTool(token, "list_transactions")) as { start_date: string; end_date: string; transactions: { transaction_id: string }[] };
    expect(page.start_date).toBe(day(-30));
    expect(page.end_date).toBe(day(0));
    expect(page.transactions.map((t) => t.transaction_id)).toEqual([recent]);
  });

  test("nothing is logged of a request's query, and every request is logged", async () => {
    const before = stack.logCount("Connector request");
    await stack.anonymous().get("//oauth/authorize", { query: { client_id: "secret-looking-client-id", code_challenge: "x" } });
    await stack.waitFor(() => stack.logCount("Connector request") > before, { what: "the request's log line" });
    expect(stack.logs.join("\n")).not.toContain("secret-looking-client-id");
    expect(stack.logs.join("\n")).not.toContain(token);
  });
});

describe("while it is off", () => {
  let off: Stack;
  beforeAll(async () => {
    off = await startStack();
  });
  afterAll(() => off.stop());

  test("its paths load the app as any client route does, and it says nothing of itself", async () => {
    const shell = await off.anonymous().get("//some/client/route");
    expect(shell.status).toBe(200);
    for (const [method, path] of [
      ["GET", "//.well-known/oauth-protected-resource"],
      ["GET", "//.well-known/oauth-authorization-server"],
      ["GET", "//oauth/authorize"],
      ["POST", "//oauth/token"],
      ["POST", "//mcp"],
    ]) {
      const result = await off.anonymous().request(method, path);
      expect(result.status).toBe(200);
      expect(result.headers.get("content-type")).toBe(shell.headers.get("content-type"));
      expect(result.text).toBe(shell.text);
    }
    expect(off.logCount("The MCP connector is on")).toBe(0);
    expect(stack.loggedContext("The MCP connector is on")).toEqual({ resource: RESOURCE });
  });
});

describe("a configuration that is wrong", () => {
  test("stops the start, listing every problem, and never prints the secret", async () => {
    const failed = await startExpectingFailure({ MCP_SECRET: "too-short-a-secret", HOST_NAME: "https://budget.example.test/", MCP_REDIRECT_URIS: `${CALLBACK}, javascript:alert(1)` });
    expect(failed.exitCode).toBe(1);
    const lines = failed.text.split("\n");
    const at = lines.findIndex((line) => line.includes("The MCP connector is misconfigured:"));
    expect(at).not.toBe(-1);
    expect(lines.slice(at + 1, at + 4)).toEqual([
      "- MCP_SECRET must be at least 32 characters",
      "- HOST_NAME must be a bare host name when MCP_SECRET is set",
      "- MCP_REDIRECT_URIS lists a URI codes cannot be sent to: javascript:alert(1)",
    ]);
    expect(failed.output).not.toContain("too-short-a-secret");
    expect(failed.output).not.toContain("Budget app server is up");
    expect(failed.output).not.toContain("conformance_never_created");
  });

  test("needs HOST_NAME, which every URL it hands out starts with", async () => {
    const failed = await startExpectingFailure({ MCP_SECRET: SECRET, HOST_NAME: undefined });
    expect(failed.exitCode).toBe(1);
    expect(failed.text).toContain("The MCP connector is misconfigured:\n- HOST_NAME is required when MCP_SECRET is set");
  });
});
