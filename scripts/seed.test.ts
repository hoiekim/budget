import crypto from "crypto";
import { describe, expect, test } from "bun:test";
import { Capacity } from "../src/client/lib/models/Capacity";
import { Chart } from "../src/client/lib/models/Chart";
import { hashPassword, makeCapacity } from "./seed";

describe("budget seed helpers", () => {
  test("makeCapacity produces valid JSONCapacity parsed by Capacity", () => {
    const raw = makeCapacity("00000000-0000-4000-8000-000000000701", 650, "2026-12-01");
    const cap = new Capacity(raw);
    expect(cap.month).toBe(650);
    expect(cap.active_from?.toISOString().slice(0, 10)).toBe("2026-12-01");
    expect(Number.isNaN(cap.year)).toBe(false);
  });

  test("Chart parses snake_case account_ids configuration", () => {
    const chart = new Chart({
      chart_id: "00000000-0000-4000-8000-000000000601",
      name: "Net Worth",
      type: "balance_chart",
      configuration: { account_ids: ["seed-acc-checking"], budget_ids: [] },
    });
    expect(chart.configuration).toEqual({ account_ids: ["seed-acc-checking"], budget_ids: [] });
  });

  test("hashPassword pre-hashes passwords longer than 72 bytes with SHA-512", async () => {
    const longPassword = "a".repeat(80);
    const hash = await hashPassword(longPassword);
    const sha = new Uint8Array(crypto.createHash("sha512").update(longPassword).digest());
    expect(await Bun.password.verify(sha, hash)).toBe(true);
  });
});
