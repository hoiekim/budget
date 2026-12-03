/**
 * The shared Plaid concurrency budget: every Plaid call but webhook
 * verification holds one of eight process-wide slots while it runs. The calls
 * a person waits on (`GET /link-token`, the token exchange of
 * `POST /public-token`, `DELETE /item`) wait at most 5 s for a slot and then
 * answer 503 with a busy message; `GET /institutions` gives its whole batch
 * one 5 s deadline and leaves out the ids that miss it.
 *
 * The fake Plaid holds calls to fill the budget. The 30 s request timeout is
 * not tested here: a call held that long outlasts the idle timeout of the
 * request waiting on it.
 */
import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test";
import { PLAID_PRODUCTION_HOST, createUserClient, startStack, type ApiClient, type ApiResult, type Stack } from "../harness";
import { rowOf, seedItem } from "../harness/seed/accounts";

// The shed cases wait out the 5 s foreground bound.
setDefaultTimeout(30_000);

let stack: Stack;
let admin: ApiClient;
let adminId: string;
beforeAll(async () => {
  stack = await startStack();
  admin = await stack.login();
  adminId = await stack.userId("admin");
});
afterAll(() => stack.stop());

const SLOTS = 8;
const BUSY = { status: "failed", message: "The bank connection service is busy. Please try again shortly." };

const linkCalls = () => stack.upstream.plaid.calls("/link/token/create");

/** Holds every `/link/token/create` call at the fake until `release`; counts those held. */
const holdLinkTokens = () => {
  let held = 0;
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  const remove = stack.upstream.hub.on(PLAID_PRODUCTION_HOST, async (request) => {
    if (request.path !== "/link/token/create") return undefined;
    held += 1;
    await released;
    return undefined;
  });
  return {
    held: () => held,
    /** Lets the held calls go on to the fake, then removes the hold once they have. */
    release: async <T>(holders: Promise<ApiResult<T>>[]) => {
      release();
      try {
        return await Promise.all(holders);
      } finally {
        remove();
      }
    },
  };
};

describe("the shared budget", () => {
  test("lets at most eight Plaid calls run at once, and runs the rest as slots free", async () => {
    let running = 0;
    let peak = 0;
    const remove = stack.upstream.hub.on(PLAID_PRODUCTION_HOST, async (request) => {
      if (request.path !== "/link/token/create") return undefined;
      running += 1;
      peak = Math.max(peak, running);
      await new Promise((resolve) => setTimeout(resolve, 400));
      running -= 1;
      return undefined;
    });
    try {
      const before = linkCalls().length;
      const results = await Promise.all(Array.from({ length: 20 }, () => admin.get<string>("/link-token")));
      for (const result of results) {
        expect(result.status).toBe(200);
        expect(result.json.status).toBe("success");
      }
      expect(linkCalls()).toHaveLength(before + 20);
      expect(peak).toBe(SLOTS);
    } finally {
      remove();
    }
  });
});

describe("with every slot taken", () => {
  test("the routes a person waits on answer 503 after 5 s, asking Plaid nothing; institutions leave the shed id out", async () => {
    const { client: owner, user: { user_id: ownerId } } = await createUserClient(stack, "gate-owner");
    const item_id = await seedItem(stack, ownerId, "plaid", { item_id: "gate-item" });
    const { public_token, item: plaidItem } = stack.upstream.plaid.createPublicToken({ products: [] });
    stack.upstream.plaid.addInstitution("ins_gate_shed");
    const before = stack.upstream.plaid.seen().length;

    const hold = holdLinkTokens();
    const holders = Array.from({ length: SLOTS }, () => admin.get<string>("/link-token"));
    try {
      await stack.waitFor(() => hold.held() === SLOTS, { what: "eight link token calls held at Plaid" });

      const started = Date.now();
      const [link, exchange, removal, institutions] = await Promise.all([
        owner.get("/link-token"),
        owner.post("/public-token?provider=plaid", { public_token, institution_id: "ins_gate" }),
        owner.delete(`/item?id=${item_id}`),
        owner.get("/institutions", { query: { ids: "ins_gate_shed" } }),
      ]);
      const waited = Date.now() - started;

      expect([link.status, link.json]).toEqual([503, BUSY]);
      expect([exchange.status, exchange.json]).toEqual([503, BUSY]);
      expect([removal.status, removal.json]).toEqual([503, BUSY]);
      expect([institutions.status, institutions.json]).toEqual([200, { status: "success", body: [] }]);
      expect(waited).toBeGreaterThanOrEqual(4_900);

      // Only the eight held calls reached Plaid: no exchange, removal or lookup.
      expect(stack.upstream.plaid.seen().slice(before).map((call) => call.path)).toEqual(Array(SLOTS).fill("/link/token/create"));
      // The item was not removed here either, so a retry can still remove it at Plaid.
      expect(await rowOf(stack, "items", item_id)).toMatchObject({ item_id, provider: "plaid" });
      expect(await rowOf(stack, "items", plaidItem.item_id)).toBeUndefined();

      // Each shed is a warning, not a route error.
      await stack.waitForLog(`Plaid link token request shed by the shared gate {"userId":"${ownerId}"}`);
      await stack.waitForLog(`Plaid public token exchange shed by the shared gate {"userId":"${ownerId}"}`);
      await stack.waitForLog(`Plaid item removal shed by the shared gate {"userId":"${ownerId}","itemId":"${item_id}"}`);
      await stack.waitForLog(`Institution lookup shed by the Plaid concurrency gate {"institutionId":"ins_gate_shed"}`);
      expect(stack.entries.filter(({ text }) => text.includes("Failed to get institution data") || text.includes("Route Error"))).toEqual([]);
    } finally {
      // The held calls finish once Plaid answers.
      for (const result of await hold.release(holders)) expect([result.status, result.json.status]).toEqual([200, "success"]);
    }
    expect(await rowOf(stack, "institutions", "ins_gate_shed")).toBeUndefined();
  });

  test("webhook verification still fetches its key", async () => {
    const { kid } = stack.upstream.plaid.addWebhookKey("gate-webhook-key");
    const hold = holdLinkTokens();
    const holders = Array.from({ length: SLOTS }, () => admin.get<string>("/link-token"));
    try {
      await stack.waitFor(() => hold.held() === SLOTS, { what: "eight link token calls held at Plaid" });
      const text = JSON.stringify({ webhook_type: "ITEM", webhook_code: "WEBHOOK_UPDATE_ACKNOWLEDGED", item_id: "gate-hook" });
      const result = await stack.anonymous().request("POST", "/plaid-hook", {
        rawBody: text,
        headers: { "Content-Type": "application/json", "Plaid-Verification": stack.upstream.plaid.signWebhook(text, { kid }) },
      });
      expect([result.status, result.json]).toEqual([200, { status: "success" }]);
      expect(stack.upstream.plaid.calls("/webhook_verification_key/get").map((call) => call.body)).toEqual([{ key_id: kid }]);
    } finally {
      for (const result of await hold.release(holders)) expect(result.json.status).toBe("success");
    }
  });
});

test("a link token is asked for again once the budget frees", async () => {
  const before = linkCalls().length;
  const result = await admin.get<string>("/link-token");
  expect(result.json.status).toBe("success");
  expect(linkCalls().slice(before).map((call) => call.body.user)).toEqual([{ client_user_id: adminId }]);
});
