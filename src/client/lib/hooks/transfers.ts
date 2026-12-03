import { useCallback } from "react";
import type { TransferPair } from "client/common";
import { currencyCodeToSymbol, numberToCommaString } from "client/common";
import {
  call,
  Data,
  TransactionDictionary,
  TransactionFamilies,
  TransferDictionary,
  indexedDb,
  StoreName,
  useAppContext,
} from "client";

/**
 * Every action answers whether the server write landed. `call` turns an
 * offline tap or a parse failure into an `ApiResponse` rather than a
 * rejection, so an `await` that returns is not on its own evidence of
 * success — a caller that dismisses UI on completion needs this answer to
 * tell the two apart.
 */
export interface TransferActions {
  /** Confirm a suggested pair: status flips to "confirmed". */
  confirm: (pair_id: string) => Promise<boolean>;
  /** Reject a suggested pair: server flips it to `status='rejected'`
   *  (the row persists as the engine's per-pair denylist signal so the
   *  same pair isn't re-suggested on future runs). FE removes it from
   *  the local transfers dictionary. */
  reject: (pair_id: string) => Promise<boolean>;
  /** Unpair a confirmed pair (same route as reject — flips the row to
   *  status='rejected', not soft-delete — semantically named for the
   *  "mark as non-transfer" affordance). */
  unpair: (pair_id: string) => Promise<boolean>;
  /** Manually pair two transactions as a confirmed transfer. Used by
   *  the "Mark as Transfer" affordance for cases where (a) the user
   *  accidentally unpaired and wants to undo later, or (b) the
   *  detect-transfers heuristic missed the pair. Lands directly as
   *  `status="confirmed"` — manual pairing is user intent, not a
   *  suggestion. */
  pair: (transaction_id_a: string, transaction_id_b: string) => Promise<boolean>;
}

/**
 * What confirming a transfer pair removes from the budget rollups, besides
 * the two legs themselves: confirming a leg also drops every live split
 * child of that leg (`getBudgetData` skips splits whose parent is a
 * confirmed transfer). Both legs count — a split on either half leaves
 * the rollups when the pair is confirmed.
 */
export interface PairSplitImpact {
  /** Live split children across both legs. */
  count: number;
  /** Sum of those splits' amounts (signed, same convention as the legs). */
  total: number;
}

export const getPairSplitImpact = (
  pair: TransferPair,
  transactions: TransactionDictionary,
  transactionFamilies: TransactionFamilies,
): PairSplitImpact | undefined => {
  const legs = transactions.resolveTransferSides(pair);
  let count = 0;
  let total = 0;
  for (const leg of legs) {
    transactionFamilies.get(leg.transaction_id)?.forEach((split) => {
      count += 1;
      total += split.amount;
    });
  }
  return count > 0 ? { count, total } : undefined;
};

/** One-line warning for a confirm surface, naming what is at stake. */
export const formatSplitImpact = (impact: PairSplitImpact, isoCurrency: string): string => {
  const noun = impact.count === 1 ? "split transaction" : "split transactions";
  return (
    `Confirming also removes ${impact.count} ${noun} ` +
    `(${currencyCodeToSymbol(isoCurrency)} ${numberToCommaString(Math.abs(impact.total))} total) ` +
    `from your budget totals.`
  );
};

/**
 * Transfer-pair actions hook (Phase 3a). Stateless: the pair
 * dictionary itself lives on `data.transfers`, fetched once by
 * `useSync` alongside transactions / budgets / etc. Mutation methods
 * POST to the server then update `data.transfers` in-place via
 * `setData` — no re-fetch, matching the rest of the app's mutation
 * pattern.
 *
 * The in-flight set is module-level on purpose: the hook is called once
 * per component, so a per-instance ref cannot see the other leg's write —
 * both legs of a pair render their own `TransferControls`, and two
 * per-row guards let a confirm on one leg race a reject on the other.
 * The set is keyed by `pair_id`, the thing the write is addressed to.
 * The per-row guard in `TransferControls` stays: it drives that
 * dialog's inert buttons. `pair` takes transaction ids, not a `pair_id`,
 * so it cannot key on one — it needs no entry here either, because the
 * Mark as Transfer picker only offers transactions in no pair at all.
 */
const inFlightPairs = new Set<string>();

export const useTransfers = (): TransferActions => {
  const { setData } = useAppContext();

  const confirm = useCallback(
    async (pair_id: string) => {
      if (inFlightPairs.has(pair_id)) return false;
      inFlightPairs.add(pair_id);
      try {
        const response = await call.post("/api/transfers/pair", { pair_id });
        if (response.status !== "success") {
          // Server refuses the confirm — most common case is the collision
          // guard catching a stale-suggestion confirm against a txn that
          // already has another active confirmed pair. Surface the message
          // so the user knows the click didn't silently succeed.
          if (response.message) window.alert(response.message);
          return false;
        }
        setData((oldData) => {
          const prev = oldData.transfers.get(pair_id);
          if (!prev) return oldData;
          const updatedPair: TransferPair = { ...prev, status: "confirmed" };
          // IDB mirror: keep the cached pair in sync with React state so
          // the next warm boot paints with status="confirmed" instead of
          // the stale "suggested" from the prior cold sync. Fire-and-forget
          // — never await an IDB write on the latency path.
          indexedDb.saveTransfer(updatedPair).catch(console.error);
          const newData = new Data(oldData);
          newData.transfers = new TransferDictionary(oldData.transfers);
          newData.transfers.set(pair_id, updatedPair);
          return newData;
        });
        return true;
      } finally {
        inFlightPairs.delete(pair_id);
      }
    },
    [setData],
  );

  const reject = useCallback(
    async (pair_id: string) => {
      if (inFlightPairs.has(pair_id)) return false;
      inFlightPairs.add(pair_id);
      try {
        const response = await call.delete(`/api/transfers?id=${encodeURIComponent(pair_id)}`);
        if (response.status !== "success") {
          // Reject is the destructive half, so a refusal has to be visible:
          // an expired session answers `status:"failed"` here, and the
          // caller's dismissal is the only other feedback this path gives.
          if (response.message) window.alert(response.message);
          return false;
        }
        setData((oldData) => {
          if (!oldData.transfers.has(pair_id)) return oldData;
          const newData = new Data(oldData);
          newData.transfers = new TransferDictionary(oldData.transfers);
          newData.transfers.delete(pair_id);
          indexedDb.remove(StoreName.transfers, pair_id).catch(console.error);
          return newData;
        });
        return true;
      } finally {
        inFlightPairs.delete(pair_id);
      }
    },
    [setData],
  );

  const pair = useCallback(
    async (transaction_id_a: string, transaction_id_b: string) => {
      const response = await call.post<{ pair_id: string }>("/api/transfers/pair", {
        transaction_id_a,
        transaction_id_b,
        status: "confirmed",
      });
      if (response.status !== "success" || !response.body) {
        if (response.message) window.alert(response.message);
        return false;
      }
      const { pair_id } = response.body;
      setData((oldData) => {
        const a = oldData.transactions.get(transaction_id_a);
        const b = oldData.transactions.get(transaction_id_b);
        if (!a || !b) return oldData;
        const newPair: TransferPair = {
          pair_id,
          status: "confirmed",
          transactions: [a, b],
        };
        indexedDb.saveTransfer(newPair).catch(console.error);
        const newData = new Data(oldData);
        newData.transfers = new TransferDictionary(oldData.transfers);
        newData.transfers.set(pair_id, newPair);
        return newData;
      });
      return true;
    },
    [setData],
  );

  return { confirm, reject, unpair: reject, pair };
};
