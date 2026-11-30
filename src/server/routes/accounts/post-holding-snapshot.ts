import { getRandomId, getSquashedDateString, JSONHolding, JSONSecurity } from "common";
import {
  Route,
  requireBodyObject,
  requireTickerSymbol,
  optionalDateField,
  validateFields,
  validationError,
  upsertHoldingSnapshots,
  upsertHoldings,
  searchSecurities,
  upsertSecurities,
  getSecurity,
  getLatestSecurityClosePrice,
  accountsTable,
  getRowOwner,
  getHoldingSnapshotById,
  sharedWith,
  polygon,
  marketData,
  polygonLookupRateLimiter,
  POLYGON_LOOKUP_SHED_MESSAGE,
  backfillMonthlySecuritySnapshotsForward,
  DECIMAL_15_2_MAX,
  DECIMAL_15_6_MAX,
} from "server";
import type { FieldSpec } from "server";
import { logger } from "server/lib/logger";
import { HoldingSnapshot, snapshotsTable } from "server/lib/postgres/repositories";

export interface HoldingSnapshotPostResponse {
  snapshot_id: string;
  security_id: string;
  /** The price and value the route stored, so the client's copy matches. */
  institution_price?: number | null;
  institution_value?: number | null;
}

/**
 * The numeric fields a holding-snapshot edit can set, mirroring their
 * DECIMAL columns in `models/snapshot.ts` (QUANTITY DECIMAL(15, 6),
 * COST_BASIS / INSTITUTION_VALUE DECIMAL(15, 2), INSTITUTION_PRICE
 * DECIMAL(15, 6)). All four columns are nullable, so an explicit null
 * clears the column rather than failing — the specs say so instead of
 * letting the write decide.
 *
 * Both specs run BEFORE the ownership lookup, matching #776: a client type
 * error is a `failed` answer with the field named, never a 22P02 at the
 * write that `Route.execute` turns into a 500 plus an alarm. The bounds
 * mirror the columns, so an overflowing value is refused here with the
 * limit named instead of raising 22003 at the write.
 */
const HOLDING_SNAPSHOT_PATCH_SPEC: FieldSpec[] = [
  { path: "quantity", type: "number", nullable: true, max: DECIMAL_15_6_MAX },
  { path: "cost_basis", type: "number", nullable: true, max: DECIMAL_15_2_MAX },
  { path: "institution_price", type: "number", nullable: true, max: DECIMAL_15_6_MAX },
  { path: "institution_value", type: "number", nullable: true, max: DECIMAL_15_2_MAX },
];

const HOLDING_SNAPSHOT_CREATE_SPEC: FieldSpec[] = [
  { path: "quantity", type: "number", required: true, max: DECIMAL_15_6_MAX },
  { path: "cost_basis", type: "number", nullable: true, max: DECIMAL_15_2_MAX },
  { path: "institution_price", type: "number", nullable: true, max: DECIMAL_15_6_MAX },
  { path: "institution_value", type: "number", nullable: true, max: DECIMAL_15_2_MAX },
];

/**
 * The holdings row derives `institution_value` from `quantity *
 * institution_price` when the caller leaves it unset — and the product of
 * two DECIMAL(15, 6) values is not bounded by either spec: quantity 1e8 and
 * institution_price 1e8 both pass, yet their product 1e16 overflows the
 * holdings DECIMAL(15, 2) column. `upsertHoldings` swallows the 22003 per
 * row, so without this guard the route would answer success with a missing
 * or stale holdings row — the same overflow class the specs exist to
 * remove, one layer down from them. Returns the refusal message (naming
 * the limit the way the spec refusal does) when the derived value would
 * overflow, or null when the combination is safe — including when the
 * caller sets `institution_value` explicitly, since then no derivation
 * happens. Magnitude, not value: the column overflows on either sign.
 */
const derivedInstitutionValueOverflow = (
  quantity: number | null | undefined,
  institution_price: number | null | undefined,
  institution_value: number | null | undefined,
): string | null => {
  if (institution_value !== undefined && institution_value !== null) return null;
  if (Math.abs((quantity ?? 0) * (institution_price ?? 0)) > DECIMAL_15_2_MAX) {
    return `Field institution_value must be at most ${DECIMAL_15_2_MAX}`;
  }
  return null;
};

/**
 * The price a manually entered holding is worth on `snapshot_date` when the
 * caller supplies none: the security's latest close on or before that date,
 * else the security's latest known close. Null when neither exists.
 */
const resolveInstitutionPrice = async (
  security_id: string,
  snapshot_date: string,
): Promise<number | null> => {
  const snapshotPrice = await getLatestSecurityClosePrice(security_id, snapshot_date);
  if (snapshotPrice !== null) return snapshotPrice;
  const security = await getSecurity(security_id);
  return security?.close_price ?? null;
};

/**
 * Resolve an already-validated ticker symbol to a security_id, creating the
 * security via Polygon's ticker-detail API if it does not yet exist locally.
 * Price is intentionally not required so future-dated snapshots do not
 * falsely reject valid tickers (matches the validate-ticker route's leniency).
 */
const resolveSecurityId = async (
  upperTicker: string,
  user_id: string,
): Promise<{ ok: true; security_id: string } | { ok: false; message: string }> => {
  const securities = await searchSecurities({ ticker_symbol: upperTicker });
  if (securities.length > 0) return { ok: true, security_id: securities[0].security_id };

  // Past the local short-circuit this reaches the same process-wide gate as
  // /validate-ticker, on the same per-user budget.
  if (polygonLookupRateLimiter.isLimited(user_id)) {
    return { ok: false, message: POLYGON_LOOKUP_SHED_MESSAGE };
  }
  polygonLookupRateLimiter.consume(user_id);

  // Resolve via Polygon, falling back to Yahoo for symbols Polygon does not
  // carry (e.g. mutual funds).
  const detailResult = await marketData.getTickerDetailWithFallback(upperTicker, {
    maxWaitMs: polygon.FOREGROUND_QUEUE_WAIT_MS,
  });
  if (!detailResult.success) {
    // Asking the caller to check the symbol is only the right answer when
    // Polygon actually came back empty on it. Every other failure is about
    // the lookup, not the ticker, and carries its own message.
    return {
      ok: false,
      message:
        detailResult.error === "no_api_key"
          ? "Market data API is not configured. Contact your administrator."
          : detailResult.error === "no_data"
            ? `Ticker symbol "${upperTicker}" could not be validated. Please check the symbol and try again.`
            : detailResult.message,
    };
  }
  const { name, currency_name } = detailResult.data;
  const newSecurity: JSONSecurity = {
    security_id: getRandomId(),
    ticker_symbol: upperTicker,
    name,
    iso_currency_code: currency_name.toUpperCase(),
    close_price: null,
    close_price_as_of: null,
    isin: null,
    cusip: null,
    sedol: null,
    institution_security_id: null,
    institution_id: null,
    proxy_security_id: null,
    is_cash_equivalent: null,
    type: null,
    update_datetime: null,
    unofficial_currency_code: null,
    market_identifier_code: null,
    sector: null,
    industry: null,
    option_contract: null,
    fixed_income: null,
  };
  await upsertSecurities([newSecurity]);
  return { ok: true, security_id: newSecurity.security_id };
};

export const postHoldingSnapshotRoute = new Route<HoldingSnapshotPostResponse>(
  "POST",
  "/snapshots/holding",
  async (req) => {
    const { user } = req.session;
    if (!user) {
      return { status: "failed", message: "Request user is not authenticated." };
    }

    const bodyResult = requireBodyObject(req);
    if (!bodyResult.success) return validationError(bodyResult.error!);

    const body = bodyResult.data as Record<string, unknown>;
    const provided_snapshot_id = body.snapshot_id as string | undefined;

    // ── Update mode ─────────────────────────────────────────────────────────
    // When snapshot_id is present, treat the request as a partial update —
    // only the fields included in the body are written. Powers the on-blur
    // edit flow on the Holding Detail page.
    if (provided_snapshot_id) {
      const patchFieldsResult = validateFields(body, HOLDING_SNAPSHOT_PATCH_SPEC);
      if (!patchFieldsResult.success) return validationError(patchFieldsResult.error!);

      const existing = await getHoldingSnapshotById(user, provided_snapshot_id);
      if (!existing) {
        return { status: "failed", message: "Snapshot not found or access denied." };
      }

      const patch: Record<string, unknown> = {};
      let new_security_id: string | undefined;

      if (typeof body.ticker_symbol === "string" && body.ticker_symbol.trim()) {
        const patchTicker = requireTickerSymbol(body, "ticker_symbol");
        if (!patchTicker.success) return validationError(patchTicker.error!);
        const resolved = await resolveSecurityId(patchTicker.data!, user.user_id);
        if (!resolved.ok) return { status: "failed", message: resolved.message };
        new_security_id = resolved.security_id;
        patch.holding_security_id = new_security_id;
      }
      const parsedPatchDate = optionalDateField(body, "snapshot_date");
      if (!parsedPatchDate.success) return validationError(parsedPatchDate.error!);
      if (parsedPatchDate.data) {
        patch.snapshot_date = parsedPatchDate.data.toISOString().split("T")[0];
      }
      if (body.quantity !== undefined) patch.quantity = body.quantity;
      if (body.cost_basis !== undefined) patch.cost_basis = body.cost_basis;
      if (body.institution_price !== undefined) patch.institution_price = body.institution_price;
      if (body.institution_value !== undefined) patch.institution_value = body.institution_value;

      if (Object.keys(patch).length === 0) {
        return validationError("no fields to update");
      }

      // A stored value is quantity * price on the snapshot's date, so an edit
      // to any of those inputs recomputes it — and a date or security edit, or
      // one to a snapshot with no price, resolves the price first — unless the
      // caller sets the value itself.
      const securityChanged = patch.holding_security_id !== undefined;
      const repriced = securityChanged || patch.snapshot_date !== undefined;
      const recompute =
        body.institution_value === undefined &&
        (repriced || body.quantity !== undefined || body.institution_price !== undefined);

      const effectiveQuantity =
        body.quantity !== undefined ? (body.quantity as number | null) : existing.quantity;
      let effectivePrice =
        body.institution_price !== undefined
          ? (body.institution_price as number | null)
          : existing.institution_price;
      if (recompute && body.institution_price === undefined && (repriced || effectivePrice == null)) {
        const resolvedPrice = await resolveInstitutionPrice(
          (patch.holding_security_id as string | undefined) ?? existing.holding_security_id,
          (patch.snapshot_date as string | undefined) ?? existing.snapshot_date,
        );
        effectivePrice = resolvedPrice ?? (securityChanged ? null : effectivePrice);
        patch.institution_price = effectivePrice;
      }
      // Nothing to derive from: the stored value stays, unless it belongs to
      // the security the edit moved away from.
      const rederive = recompute && (effectivePrice != null || securityChanged);
      const effectiveValue = rederive
        ? null
        : body.institution_value !== undefined
          ? (body.institution_value as number | null)
          : existing.institution_value;

      // Checked before the snapshot write, so a refused combination leaves no
      // written snapshot behind a stale holdings row.
      const patchDerivedOverflow = derivedInstitutionValueOverflow(
        effectiveQuantity,
        effectivePrice,
        effectiveValue,
      );
      if (patchDerivedOverflow) return validationError(patchDerivedOverflow);
      if (rederive) {
        patch.institution_value =
          effectivePrice != null ? (effectiveQuantity ?? 0) * effectivePrice : null;
      }

      try {
        await snapshotsTable.update(provided_snapshot_id, patch, undefined, sharedWith(user));

        // Re-sync the current-holdings row from the latest snapshot state so
        // portfolio value calculations stay consistent with the edit.
        const refreshed = await getHoldingSnapshotById(user, provided_snapshot_id);
        if (refreshed) {
          const security_id = refreshed.holding_security_id;
          const holding: JSONHolding = {
            holding_id: `${refreshed.holding_account_id}-${security_id}`,
            account_id: refreshed.holding_account_id,
            security_id,
            quantity: refreshed.quantity ?? 0,
            cost_basis: refreshed.cost_basis ?? null,
            institution_price: refreshed.institution_price ?? 0,
            institution_price_as_of: refreshed.snapshot_date,
            institution_value:
              refreshed.institution_value ??
              (refreshed.quantity ?? 0) * (refreshed.institution_price ?? 0),
            iso_currency_code: null,
            unofficial_currency_code: null,
          };
          const owner = await getRowOwner(user, accountsTable, refreshed.holding_account_id);
          if (owner) await upsertHoldings(owner, [holding]);
        }

        return {
          status: "success",
          body: {
            snapshot_id: provided_snapshot_id,
            security_id: new_security_id ?? existing.holding_security_id,
            ...(rederive && {
              institution_price: effectivePrice,
              institution_value: patch.institution_value as number | null,
            }),
          },
        };
      } catch (error: unknown) {
        logger.error(
          "Failed to update holding snapshot",
          { snapshot_id: provided_snapshot_id },
          error,
        );
        throw error instanceof Error ? error : new Error(String(error));
      }
    }

    // ── Create mode ─────────────────────────────────────────────────────────
    const account_id = body.account_id as string | undefined;

    if (!account_id) return validationError("account_id is required");
    if (typeof account_id !== "string") return validationError("account_id must be a string");
    // A known security can be named by id, so a ticker two security rows share
    // can't send the snapshot to the other one.
    const given_security_id = body.security_id;
    if (given_security_id !== undefined && typeof given_security_id !== "string") {
      return validationError("security_id must be a string");
    }
    const tickerResult = given_security_id ? null : requireTickerSymbol(body, "ticker_symbol");
    if (tickerResult && !tickerResult.success) return validationError(tickerResult.error!);
    // `quantity` is the only required number; the other three are optional
    // and nullable (see HOLDING_SNAPSHOT_CREATE_SPEC). Replaces the old
    // presence-only check, which let a string or boolean through to the
    // DECIMAL column. Runs before the ownership lookup, so the refusal
    // issues no SQL and no alarm.
    const createFieldsResult = validateFields(body, HOLDING_SNAPSHOT_CREATE_SPEC);
    if (!createFieldsResult.success) return validationError(createFieldsResult.error!);
    // The spec just proved `quantity` is a finite number — the cast below
    // is the same narrowing the old presence check used to give.
    const quantity = body.quantity as number;
    const cost_basis = body.cost_basis as number | null | undefined;
    const institution_price = body.institution_price as number | null | undefined;
    const institution_value = body.institution_value as number | null | undefined;

    // The holdings row derives institution_value from quantity *
    // institution_price when the caller leaves it unset. Refuse the
    // combination here — before the ownership lookup, so the refusal issues
    // no SQL and no alarm — when the derived value would overflow the
    // holdings DECIMAL(15, 2) column.
    const createDerivedOverflow = derivedInstitutionValueOverflow(
      quantity,
      institution_price,
      institution_value,
    );
    if (createDerivedOverflow) return validationError(createDerivedOverflow);

    const parsedDate = optionalDateField(body, "snapshot_date");
    if (!parsedDate.success) return validationError(parsedDate.error!);

    const owner = await getRowOwner(user, accountsTable, account_id);
    if (!owner) {
      return { status: "failed", message: "Account not found or access denied." };
    }

    const date: Date = parsedDate.data ?? new Date();
    const dateString = getSquashedDateString(date);

    let security_id: string;
    if (given_security_id) {
      if (!(await getSecurity(given_security_id))) return { status: "failed", message: "Security not found." };
      security_id = given_security_id;
    } else {
      const resolved = await resolveSecurityId(tickerResult!.data!, user.user_id);
      if (!resolved.ok) return { status: "failed", message: resolved.message };
      security_id = resolved.security_id;
    }

    // Deterministic snapshot ID so a duplicate (account, security, date) tuple
    // updates in place rather than producing duplicate rows.
    const snapshot_id = `holding-${account_id}-${security_id}-${dateString}`;

    const snapshot_date = date.toISOString().split("T")[0];
    const price =
      institution_price ??
      (institution_value == null ? await resolveInstitutionPrice(security_id, snapshot_date) : null);
    const resolvedOverflow = derivedInstitutionValueOverflow(quantity, price, institution_value);
    if (resolvedOverflow) return validationError(resolvedOverflow);
    // With no price to derive from, the value is written as the caller sent
    // it: absent leaves a re-posted snapshot's stored value alone.
    const value = institution_value ?? (price != null ? quantity * price : institution_value);

    const snapshot: HoldingSnapshot = {
      snapshot_id,
      snapshot_date,
      holding_account_id: account_id,
      holding_security_id: security_id,
      quantity,
      cost_basis,
      institution_price: price ?? institution_price,
      institution_value: value,
    };

    try {
      await upsertHoldingSnapshots(owner, [snapshot]);

      const holding: JSONHolding = {
        holding_id: `${account_id}-${security_id}`,
        account_id,
        security_id,
        quantity,
        cost_basis: cost_basis ?? null,
        institution_price: price ?? 0,
        institution_price_as_of: date.toISOString(),
        institution_value: value ?? 0,
        iso_currency_code: null,
        unofficial_currency_code: null,
      };
      await upsertHoldings(owner, [holding]);

      // Fire-and-forget monthly snapshot backfill from this snapshot's date
      // forward. Manual posts can backdate `snapshot_date`, in which case
      // this is the path that fills the months between then and now.
      backfillMonthlySecuritySnapshotsForward([
        { security_id, fromDate: date.toISOString() },
      ]).catch((error) =>
        logger.error(
          "backfillMonthlySecuritySnapshotsForward failed (post-holding)",
          { security_id, snapshot_id },
          error,
        ),
      );

      return {
        status: "success",
        body: { snapshot_id, security_id, institution_price: price, institution_value: value ?? null },
      };
    } catch (error: unknown) {
      logger.error("Failed to upsert holding snapshot", { snapshot_id }, error);
      throw error instanceof Error ? error : new Error(String(error));
    }
  },
);

