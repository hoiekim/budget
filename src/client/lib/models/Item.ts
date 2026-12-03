import { getRandomId, assign, JSONClientItem, ItemStatus, ItemProvider, SyncStatus } from "client/common";
import { PlaidError, Products } from "client/common/lib/plaid-enums";

export class Item implements JSONClientItem {
  get id() {
    return this.item_id;
  }
  set id(_: string) {}

  item_id: string = getRandomId();
  user_id?: string;
  institution_id: string | null = null;
  available_products: Products[] = [];
  cursor?: string;
  status?: ItemStatus;
  status_reason?: string | undefined;
  plaidError?: PlaidError;
  provider = ItemProvider.PLAID;
  /**
   * Timestamp in YYYY-MM-DD format.
   */
  updated?: string;
  /**
   * Status of the last sync attempt.
   */
  last_sync_status?: SyncStatus;
  /**
   * ISO timestamp of the last sync attempt.
   */
  last_sync_at?: string;

  constructor(init: Partial<Item>) {
    assign(this, init);
    // The server never sends item credentials to the browser, but rows
    // persisted by older clients may still carry one in IndexedDB — scrub it
    // on load so it can never be written back.
    delete (this as unknown as Record<string, unknown>).access_token;
  }
}
