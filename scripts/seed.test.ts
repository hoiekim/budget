import crypto from "crypto";
import { describe, expect, test } from "bun:test";
import { getDateString } from "../src/client/common/utils/date";
import { Capacity } from "../src/client/lib/models/Capacity";
import { Chart } from "../src/client/lib/models/Chart";
import {
  hashPassword,
  makeCapacity,
  SEED_IDS,
  SEED_SNAPSHOT_TYPE,
  seedChartConfig,
  seedTransferPairIds,
  snapshotIdForSeed,
} from "./seed";

describe("budget seed helpers", () => {
  test("makeCapacity produces valid JSONCapacity parsed by Capacity", () => {
    const raw = makeCapacity("00000000-0000-4000-8000-000000000701", 650, "2026-12-01");
    const cap = new Capacity(raw);
    expect(cap.month).toBe(650);
    expect(getDateString(cap.active_from)).toBe("2026-12-01");
    expect(Number.isNaN(cap.year)).toBe(false);
  });

  test("seedChartConfig is parsed by Chart with non-empty account_ids", () => {
    const config = seedChartConfig();
    const chart = new Chart({
      chart_id: "00000000-0000-4000-8000-000000000601",
      name: "Net Worth",
      type: "balance_chart",
      configuration: config,
    });
    expect(chart.configuration).toEqual(config);
    expect((chart.configuration as { account_ids: string[] }).account_ids.length).toBe(4);
  });

  test("snapshot and transfer-pair identifiers match server invariants", () => {
    expect(SEED_SNAPSHOT_TYPE).toBe("account_balance");
    expect(snapshotIdForSeed(SEED_IDS.brokerage, 0)).toMatch(/^seed-acc-brokerage-\d{8}$/);
    const [a, b] = seedTransferPairIds();
    expect(a < b).toBe(true);
  });

  test("hashPassword pre-hashes passwords longer than 72 bytes with SHA-512", async () => {
    const longPassword = "a".repeat(80);
    const hash = await hashPassword(longPassword);
    const sha = new Uint8Array(crypto.createHash("sha512").update(longPassword).digest());
    expect(await Bun.password.verify(sha, hash)).toBe(true);
  });
});
