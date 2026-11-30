import { randomUUID } from "crypto";
import {
  plaid,
  simpleFin,
  Route,
  upsertItems,
  MaskedUser,
  syncSimpleFinData,
  syncPlaidAccounts,
  syncPlaidTransactions,
  searchItems,
  requireQueryString,
  toClientItem,
  validationError,
} from "server";
import { logger } from "server/lib/logger";
import {
  QueueWaitTimeoutError,
  getDateString,
  JSONItem,
  JSONClientItem,
  ItemProvider,
  ItemStatus,
  getRandomId,
} from "common";

export interface PublicTokenPostResponse {
  item: JSONClientItem;
}

export const postPublicTokenRoute = new Route<PublicTokenPostResponse>(
  "POST",
  "/public-token",
  async (req, res) => {
    const { user } = req.session;
    if (!user) {
      return {
        status: "failed",
        message: "Request user is not authenticated.",
      };
    }

    const providerResult = requireQueryString(req, "provider");
    if (!providerResult.success) return validationError(providerResult.error!);

    const provider = providerResult.data;

    if (provider === ItemProvider.SIMPLE_FIN) {
      // req.body is absent when the request has no JSON content-type, the
      // JSON is unparseable, or the payload is a literal null (start.ts) —
      // default to {} so the typeof guard below fails closed instead of
      // the destructure throwing a 500.
      const { public_token } = req.body ?? {};
      if (typeof public_token !== "string") {
        return {
          status: "failed",
          message: "Request body has wrong type of public_token",
        };
      }

      const item = await exchangeSimpleFinToken(public_token);
      if (item.access_token === "Forbidden") {
        return { status: "failed", message: "Invalid token" };
      }

      await upsertItems(user, [item]);
      await syncSimpleFinData(item.item_id);

      return { status: "success", body: { item: toClientItem(item) } };
    } else if (provider === ItemProvider.PLAID) {
      // Same absent-body guard as the simple_fin branch above.
      const { public_token, institution_id } = req.body ?? {};
      if (typeof public_token !== "string" || typeof institution_id !== "string") {
        return {
          status: "failed",
          message: "Request body has wrong type of public_token",
        };
      }

      if (!plaid.isPlaidConfigured) {
        return { status: "failed", message: "Plaid integration is not configured" };
      }

      let item: JSONItem;
      try {
        item = await exchangePlaidToken(user, public_token, institution_id);
      } catch (error) {
        if (!(error instanceof QueueWaitTimeoutError)) throw error;
        logger.warn("Plaid public token exchange shed by the shared gate", {
          userId: user.user_id,
        });
        res.status(503);
        return { status: "failed", message: plaid.PLAID_BUSY_MESSAGE };
      }
      await upsertItems(user, [item]);
      plaid.forgetUnresolvableInstitution(institution_id);

      await Promise.all([syncPlaidAccounts(item.item_id), syncPlaidTransactions(item.item_id)]);

      return { status: "success", body: { item: toClientItem(item) } };
    } else if (provider === ItemProvider.MANUAL) {
      const items = await searchItems(user, { provider: ItemProvider.MANUAL });
      if (items.find((e) => e.user_id === user.user_id)) {
        return {
          status: "failed",
          message: "Manual item already exists for the user",
        };
      } else {
        const item: JSONItem = {
          item_id: getRandomId(),
          access_token: "no_access_token",
          provider,
          updated: getDateString(new Date()),
          status: ItemStatus.OK,
          institution_id: null,
          available_products: [],
          user_id: user.user_id,
        };
        await upsertItems(user, [item]);
        return { status: "success", body: { item: toClientItem(item) } };
      }
    } else {
      return {
        status: "failed",
        message: "Request has wrong type of provider",
      };
    }
  },
);

const exchangePlaidToken = async (
  user: MaskedUser,
  public_token: string,
  institution_id: string,
): Promise<JSONItem> => {
  const { access_token, item_id } = await plaid.exchangePublicToken(user, public_token, {
    maxWaitMs: plaid.PLAID_FOREGROUND_WAIT_MS,
  });
  // Unbounded: the item now exists at Plaid, and shedding here would lose its
  // single-use access token.
  const { consented_products = [], products = [] } = await plaid.getItem(access_token);
  return {
    item_id,
    access_token,
    institution_id,
    available_products: [...consented_products, ...products],
    status: ItemStatus.OK,
    provider: ItemProvider.PLAID,
  };
};

const exchangeSimpleFinToken = async (setupToken: string): Promise<JSONItem> => {
  const accessUrl = await simpleFin.exchangeSetupToken(setupToken);
  return {
    item_id: randomUUID(),
    access_token: accessUrl,
    status: ItemStatus.OK,
    provider: ItemProvider.SIMPLE_FIN,
    institution_id: null,
    available_products: [],
  };
};
