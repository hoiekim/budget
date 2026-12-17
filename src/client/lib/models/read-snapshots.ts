import { JSONSnapshotData } from "client/common";
import { AccountDictionary, AccountSnapshotDictionary, HoldingSnapshotDictionary, SecuritySnapshotDictionary } from "./Data";
import { AccountSnapshot, HoldingSnapshot, SecuritySnapshot } from "./Snapshot";

export interface ReadSnapshotsResult {
  accountSnapshots: AccountSnapshotDictionary;
  holdingSnapshots: HoldingSnapshotDictionary;
  securitySnapshots: SecuritySnapshotDictionary;
  tombstoneAccountSnapshotIds: Set<string>;
  tombstoneHoldingSnapshotIds: Set<string>;
  tombstoneSecuritySnapshotIds: Set<string>;
}

/**
 * Sorts the mixed rows `/api/snapshots` answers with into account, holding
 * and security snapshots. A deleted row only adds its id to its kind's
 * tombstones. An account snapshot is laid over the account it belongs to,
 * so the fields it leaves out are the account's own. The server's Rust copy
 * (src/server/src/calculation/portfolio.rs, `PortfolioInputs::from_rows`)
 * reads them the same way.
 */
export const readSnapshots = (rows: JSONSnapshotData[], accounts: AccountDictionary): ReadSnapshotsResult => {
  const result: ReadSnapshotsResult = {
    accountSnapshots: new AccountSnapshotDictionary(),
    holdingSnapshots: new HoldingSnapshotDictionary(),
    securitySnapshots: new SecuritySnapshotDictionary(),
    tombstoneAccountSnapshotIds: new Set(),
    tombstoneHoldingSnapshotIds: new Set(),
    tombstoneSecuritySnapshotIds: new Set(),
  };
  rows.forEach((snapshot) => {
    if (snapshot.snapshot.is_deleted) {
      const id = snapshot.snapshot.snapshot_id;
      if ("account" in snapshot) result.tombstoneAccountSnapshotIds.add(id);
      else if ("holding" in snapshot) result.tombstoneHoldingSnapshotIds.add(id);
      else if ("security" in snapshot) result.tombstoneSecuritySnapshotIds.add(id);
      return;
    }
    if ("account" in snapshot) {
      const account = accounts.get(snapshot.account.account_id) || {};
      snapshot.account = { ...account, ...snapshot.account };
      const newSnapshot = new AccountSnapshot(snapshot);
      result.accountSnapshots.set(newSnapshot.snapshot.id, newSnapshot);
    } else if ("holding" in snapshot) {
      const newSnapshot = new HoldingSnapshot(snapshot);
      result.holdingSnapshots.set(newSnapshot.snapshot.id, newSnapshot);
    } else if ("security" in snapshot) {
      const newSnapshot = new SecuritySnapshot(snapshot);
      result.securitySnapshots.set(newSnapshot.snapshot.id, newSnapshot);
    }
  });
  return result;
};
