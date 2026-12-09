import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import { ADMIN_PASSWORD, CLIENT_DIR, startStack, type ApiClient, type Stack } from "../harness";
import { assertFetchedHeaderPolicy, assertRawHeaderPolicy } from "../harness/headers";

let stack: Stack;
let admin: ApiClient;
beforeAll(async () => {
  stack = await startStack();
  admin = await stack.login();
});
afterAll(() => stack.stop());

const SECURITY_HEADERS: Record<string, string> = {
  "x-content-type-options": "nosniff",
  "x-frame-options": "DENY",
  "x-xss-protection": "1; mode=block",
  "referrer-policy": "strict-origin-when-cross-origin",
  "content-security-policy":
    "default-src 'self'; script-src 'self' https://cdn.plaid.com; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' https://*.plaid.com; frame-src https://cdn.plaid.com; font-src 'self' data:; object-src 'none'; base-uri 'self'",
};

const HSTS = "max-age=31536000; includeSubDomains";

/** The headers of an answer the server gave before any route ran: the baseline set, without HSTS. */
const expectSecurityHeaders = (headers: Headers) => {
  for (const [name, value] of Object.entries(SECURITY_HEADERS)) expect(headers.get(name)).toBe(value);
  expect(headers.get("strict-transport-security")).toBeNull();
};

/** One raw HTTP/1.1 exchange, for what `fetch` will not send or show. Its answer is held to the header policy. */
const raw = (request: string): Promise<string> =>
  new Promise<string>((resolve, reject) => {
    const socket = net.connect(stack.port, "127.0.0.1");
    let response = "";
    socket.on("connect", () => socket.write(request));
    socket.on("data", (chunk) => {
      response += chunk.toString("latin1");
    });
    socket.on("end", () => resolve(response));
    socket.on("close", () => resolve(response));
    socket.on("error", reject);
    setTimeout(() => {
      socket.destroy();
      resolve(response);
    }, 4000);
  }).then((response) => {
    assertRawHeaderPolicy(stack.origin, request, response);
    return response;
  });

describe("the authentication gate", () => {
  test("refuses an anonymous caller on every path that is not public, whether or not a route serves it", async () => {
    const anonymous = stack.anonymous();
    for (const [method, path] of [
      ["GET", "/accounts"],
      ["GET", "/nope"],
      ["POST", "/nope"],
      ["DELETE", "/budget"],
      ["GET", "/"],
      ["GET", "/login/extra"],
      ["GET", "/Login"],
      ["POST", "/health"],
      ["HEAD", "/health"],
      ["GET", "/plaid-hook"],
      ["OPTIONS", "/accounts"],
      ["PUT", "/accounts"],
      ["PATCH", "/accounts"],
      ["GET", "/auth/login"],
      ["GET", "/auth/callback"],
      ["POST", "/auth/events"],
      ["POST", "/client-error"],
      ["GET", "/events"],
    ]) {
      const result = await anonymous.request(method, path);
      expect([method, path, result.status]).toEqual([method, path, 401]);
      if (method !== "HEAD") expect(result.json).toEqual({ status: "failed", message: "Not authenticated." });
      expect(result.headers.get("content-type")).toBe("application/json");
      expectSecurityHeaders(result.headers);
      expect(result.setCookies).toEqual([]);
    }
  });

  test("answers a signed-in caller 404 where no route matches the path and method", async () => {
    for (const [method, path] of [
      ["GET", "/nope"],
      ["POST", "/nope"],
      ["PUT", "/login"],
      ["PATCH", "/login"],
      ["OPTIONS", "/login"],
      ["POST", "/health"],
      ["GET", "/"],
      ["GET", "/login/"],
      ["GET", "//api//login"],
      ["GET", "/LOGIN"],
      ["POST", "/auth/login"],
      ["DELETE", "/auth/callback"],
      ["GET", "/auth/events"],
    ]) {
      const result = await admin.request(method, path);
      expect([method, path, result.status]).toEqual([method, path, 404]);
      expect(result.json).toEqual({ status: "error", message: "Not Found" });
      expectSecurityHeaders(result.headers);
      // Shed before any route ran: the session cookie is not refreshed.
      expect(result.setCookies).toEqual([]);
    }
  });

  test("answers the single sign-on routes like unknown ones while it is off, though a route did run", async () => {
    const sid = admin.cookies.get("session_id");
    for (const [method, path] of [
      ["GET", "/auth/login"],
      ["GET", "/auth/callback"],
      ["POST", "/auth/events"],
    ]) {
      const result = await admin.request(method, path);
      expect([method, path, result.status]).toEqual([method, path, 404]);
      expect(result.json).toEqual({ status: "error", message: "Not Found" });
      expect(result.setCookies).toEqual([`session_id=${sid}; Max-Age=604800; Path=/; HttpOnly; SameSite=Strict; Secure`]);
    }
  });

  test("lets anyone reach the public paths, by method", async () => {
    const anonymous = stack.anonymous();
    expect((await anonymous.get("/health")).status).toBe(200);
    expect((await anonymous.get("/login")).status).toBe(200);
    // /login is public for every method: an unknown one is 404, not 401.
    expect((await anonymous.request("PUT", "/login")).status).toBe(404);
    expect((await anonymous.request("PATCH", "/login")).status).toBe(404);
  });

  test("answers HEAD like the matching request would be routed, without a body", async () => {
    const head = await stack.anonymous().request("HEAD", "/login");
    expect(head.status).toBe(404);
    expect(head.text).toBe("");
    expect(head.headers.get("content-type")).toBe("application/json");
  });

  test("treats the path literally: no trailing slash, case folding or percent-decoding", async () => {
    const anonymous = stack.anonymous();
    expect((await anonymous.get("/login/")).status).toBe(401);
    expect((await anonymous.get("/LOGIN")).status).toBe(401);
    expect((await anonymous.get("/%6cogin")).status).toBe(401);
    expect((await anonymous.get("/login%2F")).status).toBe(401);
    // Dot segments are resolved before routing.
    expect((await anonymous.get("/x/../login")).status).toBe(200);
    expect((await anonymous.get("/./login")).status).toBe(200);
    expect((await anonymous.get("/x/%2e%2e/login")).status).toBe(200);
    // The query string is not part of the path.
    expect((await anonymous.get("/login?x=1&x=2&y=%20a+b&z")).status).toBe(200);
    expect((await anonymous.get("/login?")).status).toBe(200);
    expect((await anonymous.get("/login#fragment")).status).toBe(200);
  });

  test("serves /api itself as the route path /", async () => {
    expect((await stack.anonymous().get("//api")).status).toBe(401);
    expect((await admin.get("//api")).status).toBe(404);
    expect((await admin.get("//api/")).status).toBe(404);
  });
});

describe("the session cookie", () => {
  test("is refreshed on every routed response and slides the stored expiry", async () => {
    const client = await stack.login();
    const sid = client.cookies.get("session_id")!;
    await stack.db.query("UPDATE sessions SET cookie_expires = now() + interval '1 hour' WHERE session_id = $1", [sid]);
    const result = await client.get("/login");
    expect(result.setCookies).toEqual([`session_id=${sid}; Max-Age=604800; Path=/; HttpOnly; SameSite=Strict; Secure`]);
    const row = await stack.db.one<{ cookie_expires: Date }>("SELECT cookie_expires FROM sessions WHERE session_id = $1", [sid]);
    expect(Math.abs(row!.cookie_expires.getTime() - (Date.now() + 604_800_000))).toBeLessThan(60_000);
  });

  test("an unknown, empty or expired session id is anonymous, and an expired row is deleted on sight", async () => {
    const anonymous = stack.anonymous();
    for (const cookie of ["session_id=unknown", "session_id=", "session_id", "other=1", "", ";;;", "session_id=a; session_id=b"]) {
      const result = await anonymous.get("/login", { headers: { Cookie: cookie } });
      expect(result.json.message).toBe("Not logged in.");
      expect(result.setCookies).toEqual([]);
    }
    const client = await stack.login();
    const sid = client.cookies.get("session_id")!;
    await stack.db.query("UPDATE sessions SET cookie_expires = now() - interval '1 second' WHERE session_id = $1", [sid]);
    expect((await client.get("/login")).json.message).toBe("Not logged in.");
    expect(await stack.db.rows("sessions", { session_id: sid })).toHaveLength(0);
  });

  test("a stored session with no recorded expiry still signs in", async () => {
    const client = await stack.login();
    const sid = client.cookies.get("session_id")!;
    await stack.db.query("UPDATE sessions SET cookie_expires = NULL WHERE session_id = $1", [sid]);
    const result = await client.get<{ user: { username: string } }>("/login");
    expect(result.body.user.username).toBe("admin");
  });

  test("reads the session id among other cookies, percent-decoded, last one winning", async () => {
    const client = await stack.login();
    const sid = client.cookies.get("session_id")!;
    const who = async (cookie: string) =>
      (await stack.anonymous().get<{ user?: { username: string } }>("/login", { headers: { Cookie: cookie } })).body.user?.username;
    expect(await who(`a=1; session_id=${sid}; b=2`)).toBe("admin");
    expect(await who(`  session_id = ${sid} `)).toBe("admin");
    expect(await who(`session_id=${encodeURIComponent(sid).replace(/-/g, "%2D")}`)).toBe("admin");
    expect(await who(`session_id=nope; session_id=${sid}`)).toBe("admin");
    expect(await who(`session_id=${sid}; session_id=nope`)).toBeUndefined();
    expect(await who(`SESSION_ID=${sid}`)).toBeUndefined();
  });

  const sessionFaultLogs = () => stack.entries.filter((entry) => entry.message === "Session store read fault");
  const sessionFaultAlarms = () =>
    stack.upstream.discord.alarms().filter((alarm) => alarm.title === "🚨 Budget Server Error: Session Store Read Fault");

  test("a NUL or non-UUID session cookie is treated as no session without logging or alarming", async () => {
    const logsBefore = sessionFaultLogs().length;
    const alarmsBefore = stack.upstream.discord.alarms().length;
    const anonymous = stack.anonymous();
    for (const cookie of [
      "session_id=%00",
      "session_id=a%00b",
      "session_id=not-a-uuid",
      "session_id=3f2b8c1e-9d4a-4e6f-8b2c-1a5d7e9f0b3%00",
    ]) {
      const result = await anonymous.get("/login", { headers: { Cookie: cookie } });
      expect(result.status).toBe(200);
      expect(result.json.message).toBe("Not logged in.");
      expect(result.setCookies).toEqual([]);
    }
    await anonymous.get("/login", { headers: { "X-Real-IP": "10.4.9.1" } });
    await stack.waitFor(() => stack.logs.some((line) => line.includes("10.4.9.1")), { what: "the sentinel access log line" });
    expect(sessionFaultLogs()).toHaveLength(logsBefore);
    expect(stack.upstream.discord.alarms()).toHaveLength(alarmsBefore);
  });

  test("a session row that fails the model's checks degrades to anonymous, logs every fault, alarms once per cooldown, and never leaks the sid", async () => {
    const client = await stack.login();
    const sid = client.cookies.get("session_id")!;
    await stack.db.query("UPDATE sessions SET cookie_same_site = 'sideways' WHERE session_id = $1", [sid]);

    const logsBefore = sessionFaultLogs().length;
    const alarmsBefore = sessionFaultAlarms().length;

    const first = await client.get("/login");
    expect(first.status).toBe(200);
    expect(first.json.message).toBe("Not logged in.");
    expect(first.setCookies).toEqual([]);

    await stack.waitFor(() => sessionFaultAlarms().length > alarmsBefore, { what: "the session-store read fault alarm" });

    const second = await client.get("/login");
    expect(second.status).toBe(200);
    expect(second.json.message).toBe("Not logged in.");
    expect(second.setCookies).toEqual([]);

    await stack.waitFor(() => sessionFaultLogs().length >= logsBefore + 2, { what: "both session-store read fault log lines" });
    // Flush one awaited alarm on another key so any second fault alarm spawned by the request above has already landed.
    const barrier = await admin.post("/client-error", { message: "session-fault-cooldown-barrier" }, { headers: { "X-Real-IP": "10.4.9.2" } });
    expect(barrier.status).toBe(200);

    const newLogs = sessionFaultLogs().slice(logsBefore);
    expect(newLogs).toHaveLength(2);
    for (const entry of newLogs) {
      expect(entry.level).toBe("error");
      expect(entry.context).toEqual({ component: "sessions" });
      expect(entry.error?.message).toContain("cookie_same_site");
      expect(entry.text).not.toContain(sid);
    }
    const rawFaultLines = stack.entries
      .flatMap((entry, index) => (entry.message === "Session store read fault" ? [stack.logs[index]] : []))
      .slice(logsBefore);
    expect(rawFaultLines).toHaveLength(2);
    for (const line of rawFaultLines) {
      expect(line).not.toContain(sid);
    }

    const newAlarms = sessionFaultAlarms().slice(alarmsBefore);
    expect(newAlarms).toHaveLength(1);
    expect(newAlarms[0].title).toBe("🚨 Budget Server Error: Session Store Read Fault");
    expect(newAlarms[0].description).toMatch(/^\*\*Error:\*\* /);
    expect(newAlarms[0].description).toContain("cookie_same_site");
    expect(newAlarms[0].description).not.toContain(sid);
  });

  test("a cookie value with a malformed percent-escape reads as absent, and the others still count", async () => {
    const client = await stack.login();
    const sid = client.cookies.get("session_id")!;
    const login = (cookie: string) => stack.anonymous().get<{ user?: { username: string } }>("/login", { headers: { Cookie: cookie } });
    const anonymous = await login("theme=%E0%A4%A");
    expect(anonymous.status).toBe(200);
    expect(anonymous.json.message).toBe("Not logged in.");
    expect((await login(`theme=%E0%A4%A; session_id=${sid}`)).body.user?.username).toBe("admin");
    expect((await login(`session_id=${sid}; session_id=%`)).body.user?.username).toBe("admin");
    expect((await login(`session_id=${sid}; session_id=%+1`)).body.user?.username).toBe("admin");
    expect((await login("session_id=%E0%A4%A")).body.user).toBeUndefined();
    const protectedRoute = await stack.anonymous().get("/accounts", { headers: { Cookie: "session_id=%E0%A4%A" } });
    expect(protectedRoute.status).toBe(401);
    expect(protectedRoute.json).toEqual({ status: "failed", message: "Not authenticated." });
  });

  test("the session still names its user after the user row changes", async () => {
    const client = await stack.login("demo");
    const userId = await stack.userId("demo");
    await stack.db.query("UPDATE users SET username = 'demo-renamed' WHERE user_id = $1", [userId]);
    const result = await client.get<{ user: { username: string; user_id: string } }>("/login");
    expect(result.body.user).toEqual({ user_id: userId, username: "demo" });
    await stack.db.query("UPDATE users SET username = 'demo' WHERE user_id = $1", [userId]);
  });
});

describe("request bodies", () => {
  const big = (bytes: number) => "a".repeat(bytes);

  test("accepts a body of exactly one megabyte and refuses one byte more with 413", async () => {
    const anonymous = stack.anonymous();
    const atLimit = await anonymous.request("POST", "/login", {
      rawBody: big(1024 * 1024),
      headers: { "Content-Type": "application/json", "X-Real-IP": "10.5.0.1" },
    });
    expect(atLimit.status).toBe(200);
    expect(atLimit.json).toEqual({ status: "failed", message: "Request body is required" });

    const response = await raw(
      `POST /api/login HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: ${1024 * 1024 + 1}\r\nConnection: close\r\n\r\n`,
    );
    expect(response.split("\r\n")[0]).toMatch(/^HTTP\/1\.1 413 /);
  });

  test("refuses an oversized body on a client path too, before reading it", async () => {
    const response = await raw(
      `POST /some/page HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: ${5 * 1024 * 1024}\r\nConnection: close\r\n\r\n`,
    );
    expect(response.split("\r\n")[0]).toMatch(/^HTTP\/1\.1 413 /);
  });

  test("refuses an oversized chunked body", async () => {
    const chunk = big(64 * 1024);
    const chunks = Array.from({ length: 17 }, () => `${chunk.length.toString(16)}\r\n${chunk}\r\n`).join("");
    const response = await raw(
      `POST /api/login HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n${chunks}0\r\n\r\n`,
    );
    expect(response).toMatch(/HTTP\/1\.1 413 /);
  });

  test("parses JSON only when the content type says JSON", async () => {
    const send = (contentType: string | undefined, rawBody: string) =>
      stack.anonymous().request("POST", "/login", {
        rawBody,
        headers: { ...(contentType ? { "Content-Type": contentType } : {}), "X-Real-IP": "10.5.0.2" },
      });
    const valid = JSON.stringify({ username: 1 });
    expect((await send("application/json", valid)).json.message).toBe("Field username must be a string");
    expect((await send("application/json;charset=UTF-8", valid)).json.message).toBe("Field username must be a string");
    expect((await send("text/plain; note=application/json", valid)).json.message).toBe("Field username must be a string");
    expect((await send("APPLICATION/JSON", valid)).json.message).toBe("Request body is required");
    expect((await send("application/x-www-form-urlencoded", "username=admin")).json.message).toBe("Request body is required");
    expect((await send("text/json", valid)).json.message).toBe("Request body is required");
    expect((await send(undefined, valid)).json.message).toBe("Request body is required");
    for (const invalid of ["", " ", "{", "{'username':1}", "{\"username\":1,}", "undefined", "NaN"]) {
      expect((await send("application/json", invalid)).json.message).toBe("Request body is required");
    }
    for (const [scalar, message] of [
      ["null", "Request body is required"],
      ["true", "Request body must be an object"],
      ["0", "Request body must be an object"],
      ['"text"', "Request body must be an object"],
      ["[1]", "Request body must be an object"],
      [" \n{ \"username\" : 1 }\t", "Field username must be a string"],
    ]) {
      expect((await send("application/json", scalar)).json.message).toBe(message);
    }
  });

  test("a repeated key keeps its last value, and unknown keys are ignored", async () => {
    const result = await stack.anonymous().request("POST", "/login", {
      rawBody: '{"username":"admin","username":7,"password":"x","extra":{"deep":[1,2,3]}}',
      headers: { "Content-Type": "application/json", "X-Real-IP": "10.5.0.3" },
    });
    expect(result.json.message).toBe("Field username must be a string");
  });
});

describe("the client files", () => {
  const index = fs.readFileSync(path.join(CLIENT_DIR, "index.html"), "utf8");
  const page = (pathname: string, options: Parameters<ApiClient["request"]>[2] = {}) =>
    stack.anonymous().request("GET", `/${pathname}`, options);

  test("serves the app shell at /, and at an app route, with the API's security headers", async () => {
    const api = (await stack.anonymous().get("/health")).headers;
    for (const pathname of ["/", "/accounts/some-account"]) {
      const result = await page(pathname);
      expect(result.status).toBe(200);
      expect(result.text).toBe(index);
      expect(result.headers.get("content-type")).toBe("text/html;charset=utf-8");
      expect(result.headers.get("content-length")).toBe(String(Buffer.byteLength(index)));
      for (const header of ["content-security-policy", "x-frame-options", "x-content-type-options", "x-xss-protection", "referrer-policy"]) {
        expect([pathname, header, result.headers.get(header)]).toEqual([pathname, header, api.get(header)]);
      }
      expect(result.headers.get("x-frame-options")).toBe("DENY");
      expect(result.setCookies).toEqual([]);
    }
  });

  test("serves a file that exists with a content type from its extension", async () => {
    for (const [file, type] of [
      ["index.html", "text/html;charset=utf-8"],
      ["public/manifest.json", "application/json;charset=utf-8"],
      ["public/robots.txt", "text/plain;charset=utf-8"],
      ["public/icons/favicon.ico", "image/x-icon"],
      ["public/icons/logo192.png", "image/png"],
      ["public/static-data/voo_price_history.csv", "text/csv"],
      ["start.tsx", "text/javascript;charset=utf-8"],
      ["sw.ts", "text/javascript;charset=utf-8"],
    ]) {
      const expected = fs.readFileSync(path.join(CLIENT_DIR, file));
      const url = `${stack.origin}/${file}`;
      const response = await fetch(url);
      assertFetchedHeaderPolicy(url, {}, response);
      const body = Buffer.from(await response.arrayBuffer());
      expect([file, response.status]).toEqual([file, 200]);
      expect([file, response.headers.get("content-type")]).toEqual([file, type]);
      expect(body.equals(expected)).toBe(true);
    }
  });

  test("falls back to the app shell for anything that is not a file", async () => {
    for (const pathname of [
      "/some/app/route",
      "/public",
      "/public/",
      "/public/icons",
      "/missing.js",
      "/missing.png",
      "/api-key-detail",
      "/apix",
      "/API/login",
      "/index.htm",
      "/public/robots.txt/",
      "/public/robots%2Etxt",
      "/public%2Frobots.txt",
      "/.env",
      "/..%2F..%2Fetc%2Fhostname",
    ]) {
      const result = await page(pathname);
      expect([pathname, result.status]).toEqual([pathname, 200]);
      expect(result.text).toBe(index);
      expect(result.headers.get("content-type")).toBe("text/html;charset=utf-8");
    }
  });

  test("never leaves the client directory", async () => {
    for (const target of ["/../../../../etc/hostname", "/%2e%2e/%2e%2e/%2e%2e/etc/hostname", "/public/../../../package.json", "/..\\..\\package.json"]) {
      const response = await raw(`GET ${target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n`);
      expect(response.split("\r\n")[0]).toBe("HTTP/1.1 200 OK");
      expect(response).toContain("<!DOCTYPE html>");
      expect(response).not.toContain('"name": "budget"');
    }
  });

  test("answers any method on a client path with the file", async () => {
    for (const method of ["POST", "PUT", "DELETE", "PATCH"]) {
      const result = await stack.anonymous().request(method, "//public/robots.txt");
      expect([method, result.status]).toEqual([method, 200]);
      expect(result.text).toContain("User-agent");
    }
    const head = await stack.anonymous().request("HEAD", "//public/robots.txt");
    expect(head.status).toBe(200);
    expect(head.text).toBe("");
    expect(head.headers.get("content-length")).toBe("67");
  });

  test("serves byte ranges", async () => {
    const robots = fs.readFileSync(path.join(CLIENT_DIR, "public/robots.txt"), "utf8");
    const range = (value: string) => page("/public/robots.txt", { headers: { Range: value } });

    const first = await range("bytes=0-9");
    expect(first.status).toBe(206);
    expect(first.text).toBe(robots.slice(0, 10));
    expect(first.headers.get("content-range")).toBe(`bytes 0-9/${robots.length}`);
    expect(first.headers.get("accept-ranges")).toBe("bytes");
    expect(first.headers.get("content-type")).toBe("text/plain;charset=utf-8");

    const suffix = await range("bytes=-5");
    expect(suffix.status).toBe(206);
    expect(suffix.text).toBe(robots.slice(-5));
    expect(suffix.headers.get("content-range")).toBe(`bytes ${robots.length - 5}-${robots.length - 1}/${robots.length}`);

    const open = await range("bytes=60-");
    expect(open.status).toBe(206);
    expect(open.text).toBe(robots.slice(60));

    const pastEnd = await range("bytes=10-9999");
    expect(pastEnd.status).toBe(206);
    expect(pastEnd.text).toBe(robots.slice(10));

    const unsatisfiable = await range("bytes=500-600");
    expect(unsatisfiable.status).toBe(416);
    expect(unsatisfiable.headers.get("content-range")).toBe(`bytes */${robots.length}`);
    expect(unsatisfiable.text).toBe("");

    for (const ignored of ["bytes=0-1,4-5", "lines=1-2", "bytes=abc", "bytes=5-2"]) {
      const whole = await range(ignored);
      expect([ignored, whole.status]).toEqual([ignored, 200]);
      expect(whole.text).toBe(robots);
    }
  });
});

describe("transport security", () => {
  test("marks the session cookie Secure and stores it as such", async () => {
    const client = stack.anonymous();
    const result = await client.post("/login", { username: "admin", password: ADMIN_PASSWORD });
    expect(result.setCookies).toHaveLength(1);
    expect(result.setCookies[0]).toMatch(/^session_id=[0-9a-f-]{36}; Max-Age=604800; Path=\/; HttpOnly; SameSite=Strict; Secure$/);
    const row = await stack.db.one("SELECT cookie_secure FROM sessions WHERE session_id = $1", [client.cookies.get("session_id")]);
    expect(row?.cookie_secure).toBe(true);
    const out = await client.delete("/login");
    expect(out.setCookies).toEqual(["session_id=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict; Secure"]);
  });

  test("adds HSTS to responses a route produced and to the client files, and not to API requests the server shed before routing", async () => {
    const client = await stack.login();
    expect((await client.get("/login")).headers.get("strict-transport-security")).toBe(HSTS);
    expect((await stack.anonymous().get("/health")).headers.get("strict-transport-security")).toBe(HSTS);
    expect((await stack.anonymous().get("/nope")).headers.get("strict-transport-security")).toBeNull();
    expect((await client.get("/nope")).headers.get("strict-transport-security")).toBeNull();
    expect((await stack.anonymous().get("//index.html")).headers.get("strict-transport-security")).toBe(HSTS);
  });
});

describe("the access log", () => {
  test("is one JSON line per API request, with field names but never values", async () => {
    const client = stack.anonymous();
    await client.post("/login", { username: "admin", password: "a-secret-value" }, { headers: { "X-Real-IP": "10.4.0.1" }, query: { probe: "1" } });
    const line = await stack.waitFor(() => stack.logs.find((l) => l.includes('"API request"') && l.includes("10.4.0.1")), {
      what: "the access log line",
    });
    const entry = JSON.parse(line ?? "") as { level: string; message: string; timestamp: string; context: Record<string, unknown> };
    expect(entry.level).toBe("info");
    expect(entry.message).toBe("API request");
    expect(Number.isNaN(Date.parse(entry.timestamp))).toBe(false);
    expect(entry.context).toMatchObject({
      method: "POST",
      path: "/api/login",
      ip: "10.4.0.1",
      bodyFields: ["username", "password"],
      query: { probe: "1" },
      user: "anonymous",
      status: 200,
    });
    expect(typeof entry.context.durationMs).toBe("number");
    expect(line).not.toContain("a-secret-value");
  });

  test("leaves /health out", async () => {
    await stack.anonymous().get("/health", { headers: { "X-Real-IP": "10.4.0.2" } });
    await stack.anonymous().get("/login", { headers: { "X-Real-IP": "10.4.0.3" } });
    await stack.waitFor(() => stack.logs.some((l) => l.includes("10.4.0.3")), { what: "the later access log line" });
    expect(stack.logs.some((l) => l.includes("10.4.0.2"))).toBe(false);
  });
});

describe("pre-dispatch errors", () => {
  test("an unparseable Host header answers with the JSON 500 error shape and baseline security headers", async () => {
    for (const target of ["/api/health", "/"]) {
      const response = await raw(`GET ${target} HTTP/1.1\r\nHost: bad:port\r\nConnection: close\r\n\r\n`);
      const [head, body] = response.split("\r\n\r\n");
      expect(head.split("\r\n")[0]).toMatch(/^HTTP\/1\.1 500 /);
      expect(JSON.parse(body)).toEqual({ status: "error", message: "Internal server error" });
    }
  });
});
