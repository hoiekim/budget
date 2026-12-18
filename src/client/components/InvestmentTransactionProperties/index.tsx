import { ChangeEventHandler, useEffect, useRef, useState } from "react";
import { InvestmentTransactionType, InvestmentTransactionSubtype } from "client/common/lib/plaid-enums";
import {
  currencyCodeToSymbol,
  LocalDate,
  movesShares,
  shapePatchFor,
  numberToCommaString,
  toTitleCase,
  type IntentField,
  type ShareMovement,
} from "client/common";
import {
  Data,
  InvestmentTransaction,
  InvestmentTransactionDictionary,
  Security,
  SecurityDictionary,
  TransactionLabel,
  useAppContext,
  useBudgetCategorySelect,
  useMutate,
  call,
  indexedDb,
} from "client";
import {
  DeleteButton,
  InstitutionSpan,
  KeyValue,
  Properties,
  Property,
  PropertyLabel,
  Row,
  ToggleInput,
} from "client/components";
import type { ValidateTickerResponse } from "client/common";

interface Props {
  investmentTransaction: InvestmentTransaction;
}

export const InvestmentTransactionProperties = ({ investmentTransaction }: Props) => {
  const { data, setData, router } = useAppContext();
  const investmentTransactionMutate = useMutate(InvestmentTransaction);
  const { accounts, sections, categories, securities } = data;

  const {
    investment_transaction_id,
    account_id,
    security_id,
    date,
    name,
    amount,
    quantity,
    price,
    iso_currency_code,
    type,
    subtype,
    label,
    source,
  } = investmentTransaction;
  const isManual = source === "manual";

  const account = accounts.get(account_id);
  const security = security_id ? securities.get(security_id) : null;
  const securityIsCrypto = security?.type === "cryptocurrency";

  const {
    selectedBudgetIdLabel,
    setSelectedBudgetIdLabel,
    selectedCategoryIdLabel,
    setSelectedCategoryIdLabel,
    budgetOptions,
    categoryOptions,
  } = useBudgetCategorySelect(label, account, `investment_transaction_${investment_transaction_id}`);

  const onChangeBudgetSelect: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    const { value } = e.target;
    if (value === selectedBudgetIdLabel) return;
    setSelectedBudgetIdLabel(value);
    setSelectedCategoryIdLabel("");

    const r = await call.post("/api/investment-transaction", {
      investment_transaction_id,
      label: { budget_id: value || null, category_id: null, category_confidence: 0 },
    });

    if (r.status === "success") {
      setData((oldData) => {
        const newData = new Data(oldData);
        const updated = new InvestmentTransaction(investmentTransaction);
        updated.label.budget_id = value || null;
        updated.label.category_id = null;
        updated.label.category_confidence = 0;
        indexedDb.save(updated).catch(console.error);
        const newDict = new InvestmentTransactionDictionary(newData.investmentTransactions);
        newDict.set(investment_transaction_id, updated);
        newData.investmentTransactions = newDict;
        return newData;
      });
    } else {
      setSelectedBudgetIdLabel(selectedBudgetIdLabel);
      setSelectedCategoryIdLabel(selectedCategoryIdLabel);
    }
  };

  const onChangeCategorySelect: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    const { value } = e.target;
    if (value === selectedCategoryIdLabel) return;
    setSelectedCategoryIdLabel(value);
    const nextConfidence = value ? 1 : 0;
    const labelQuery = new TransactionLabel({
      category_id: value || null,
      category_confidence: nextConfidence,
    });
    if (!label.budget_id) labelQuery.budget_id = account?.label.budget_id;

    const r = await call.post("/api/investment-transaction", {
      investment_transaction_id,
      label: labelQuery,
    });

    if (r.status === "success") {
      setData((oldData) => {
        const newData = new Data(oldData);
        const updated = new InvestmentTransaction(investmentTransaction);
        if (!updated.label.budget_id) updated.label.budget_id = account?.label.budget_id;
        updated.label.category_id = value || null;
        updated.label.category_confidence = nextConfidence;
        indexedDb.save(updated).catch(console.error);
        const newDict = new InvestmentTransactionDictionary(newData.investmentTransactions);
        newDict.set(investment_transaction_id, updated);
        newData.investmentTransactions = newDict;
        return newData;
      });
    } else {
      setSelectedCategoryIdLabel(selectedCategoryIdLabel);
    }
  };

  const [memoValue, setMemoValue] = useState(label.memo ?? "");
  useEffect(() => {
    setMemoValue(label.memo ?? "");
  }, [investment_transaction_id, label.memo]);

  // Manual-row inline editing. Plaid rows keep the read-only
  // `<span>` display below; only `source === 'manual'` unlocks these
  // inputs so we never overwrite a Plaid-synced field.
  const [nameValue, setNameValue] = useState(name ?? "");
  const [dateValue, setDateValue] = useState((date || "").slice(0, 10));
  const [quantityValue, setQuantityValue] = useState(String(quantity ?? 0));
  const [priceValue, setPriceValue] = useState(String(price ?? 0));
  const [tickerValue, setTickerValue] = useState(security?.ticker_symbol ?? "");
  const [isCrypto, setIsCrypto] = useState(securityIsCrypto);
  const [tickerMessage, setTickerMessage] = useState<string | null>(null);
  const prevTxIdRef = useRef(investment_transaction_id);
  const txEpochRef = useRef(0);
  const tickerRequestRef = useRef(0);
  const lastResolvedReqRef = useRef(0);
  const tickerInFlightRef = useRef(0);
  const tickerWrites = useRef<Promise<unknown>>(Promise.resolve());
  const tickerWritePendingRef = useRef(0);
  const committedSecurityRef = useRef({
    ticker: (security?.ticker_symbol ?? "").trim().toUpperCase(),
    isCrypto: securityIsCrypto,
  });
  useEffect(() => {
    setNameValue(name ?? "");
    setDateValue((date || "").slice(0, 10));
    setQuantityValue(String(quantity ?? 0));
    setPriceValue(String(price ?? 0));
  }, [investment_transaction_id, name, date, quantity, price]);
  useEffect(() => {
    const txChanged = prevTxIdRef.current !== investment_transaction_id;
    prevTxIdRef.current = investment_transaction_id;
    if (txChanged) {
      txEpochRef.current += 1;
      tickerRequestRef.current += 1;
      lastResolvedReqRef.current = tickerRequestRef.current;
      tickerInFlightRef.current = 0;
      tickerWritePendingRef.current = 0;
      tickerWrites.current = Promise.resolve();
    }
    if (txChanged || tickerInFlightRef.current === 0) {
      committedSecurityRef.current = {
        ticker: (security?.ticker_symbol ?? "").trim().toUpperCase(),
        isCrypto: securityIsCrypto,
      };
      if (txChanged || lastResolvedReqRef.current === tickerRequestRef.current) {
        setTickerValue(security?.ticker_symbol ?? "");
        setIsCrypto(securityIsCrypto);
        setTickerMessage(null);
      }
    }
  }, [investment_transaction_id, security_id, security?.ticker_symbol, securityIsCrypto]);

  // What the last write stored. Props cannot serve: their effect is flushed on
  // a macrotask while the queue below advances on a microtask, so a queued
  // write always reads values from before the edit ahead of it. Safe as a
  // second reference only because the queue allows one write at a time and
  // this is set from a patch the server accepted.
  const typeRef = useRef({
    type: type ?? InvestmentTransactionType.Buy,
    quantity: quantity ?? 0,
    price: price ?? 0,
    amount: amount ?? 0,
  });
  useEffect(() => {
    typeRef.current = {
      type: type ?? InvestmentTransactionType.Buy,
      quantity: quantity ?? 0,
      price: price ?? 0,
      amount: amount ?? 0,
    };
  }, [type, quantity, price, amount]);

  const persistInvTxField = async (
    patch: Partial<InvestmentTransaction>,
    resolvedSecurity?: Security,
  ) => {
    const r = await call.post("/api/investment-transaction", {
      investment_transaction_id,
      ...patch,
    });
    if (r.status !== "success") return false;
    setData((oldData) => {
      const newData = new Data(oldData);
      const dict = new InvestmentTransactionDictionary(oldData.investmentTransactions);
      const existing = dict.get(investment_transaction_id);
      if (existing) {
        const updated = new InvestmentTransaction(existing);
        Object.assign(updated, patch);
        indexedDb.save(updated).catch(console.error);
        dict.set(investment_transaction_id, updated);
      }
      newData.investmentTransactions = dict;
      if (resolvedSecurity) {
        const secDict = new SecurityDictionary(oldData.securities);
        indexedDb.save(resolvedSecurity).catch(console.error);
        secDict.set(resolvedSecurity.security_id, resolvedSecurity);
        newData.securities = secDict;
      }
      return newData;
    });
    return true;
  };

  const onBlurName = async () => {
    if (!isManual || nameValue === (name ?? "")) return;
    await persistInvTxField({ name: nameValue });
  };
  const onBlurDate = async () => {
    if (!isManual || !dateValue || dateValue === (date || "").slice(0, 10)) return;
    await persistInvTxField({ date: dateValue });
  };
  // `amount` is DERIVED from `price * quantity` on manual rows — the
  // MWR / benchmark calc reads `price * quantity` (not `amount`), so
  // an amount-only entry gets a $0 MWR contribution while the row
  // still shows a nonzero amount. Autoderive here + render `Amount`
  // as a read-only span so the two can't diverge.
  //
  // The four fields describe one movement and a reader cannot repair them once
  // they disagree, so they are reconciled on the way out. Direction comes from
  // whichever field was just edited — knowable here and nowhere downstream,
  // since the server receives only the changed columns.

  // One at a time: a second edit begun while the first is open would otherwise
  // reconcile against values it had already replaced, writing a row whose
  // fields disagree — or, where they agree, discarding the edit silently.
  const shapeWrites = useRef<Promise<unknown>>(Promise.resolve());

  const persistShapeChange = (intent: IntentField, edited: Partial<ShareMovement>) => {
    const queued = shapeWrites.current.then(async () => {
      const patch = shapePatchFor(
        source,
        {
          type: typeRef.current.type,
          quantity: typeRef.current.quantity,
          price: typeRef.current.price,
          amount: typeRef.current.amount,
        },
        intent,
        edited,
      );
      if (!Object.keys(patch).length) return true;

      const saved = await persistInvTxField(patch as Partial<InvestmentTransaction>);
      if (saved) {
        typeRef.current = { ...typeRef.current, ...patch };
        if (patch.quantity !== undefined) setQuantityValue(String(patch.quantity));
        if (patch.price !== undefined) setPriceValue(String(patch.price));
      }
      return saved;
    });
    shapeWrites.current = queued.catch(() => undefined);
    return queued;
  };

  const onBlurQuantity = async () => {
    if (!isManual) return;
    const parsed = parseFloat(quantityValue);
    if (!Number.isFinite(parsed) || parsed === quantity) {
      setQuantityValue(String(quantity ?? 0));
      return;
    }
    await persistShapeChange("quantity", { quantity: parsed });
  };
  const onBlurPrice = async () => {
    if (!isManual) return;
    const parsed = parseFloat(priceValue);
    if (!Number.isFinite(parsed) || parsed === price) {
      setPriceValue(String(price ?? 0));
      return;
    }
    await persistShapeChange("price", { price: parsed });
  };
  const onChangeType: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    if (!isManual) return;
    const value = e.target.value as InvestmentTransactionType;
    await persistShapeChange("type", { type: value });
  };
  const onChangeSubtype: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    if (!isManual) return;
    const value = e.target.value as InvestmentTransactionSubtype;
    await persistInvTxField({ subtype: value });
  };
  // Serialize security_id writes so an earlier POST cannot land after a newer
  // lookup, and skip queued writes once a newer request has superseded them.
  const persistTickerSecurity = (
    reqId: number,
    epoch: number,
    resolved: Security,
  ): Promise<boolean | null> => {
    tickerWritePendingRef.current += 1;
    const queued = tickerWrites.current.then(async () => {
      try {
        if (reqId !== tickerRequestRef.current || epoch !== txEpochRef.current) {
          return null;
        }
        const saved = await persistInvTxField({ security_id: resolved.security_id }, resolved);
        if (saved && epoch === txEpochRef.current) {
          committedSecurityRef.current = {
            ticker: (resolved.ticker_symbol ?? "").trim().toUpperCase(),
            isCrypto: resolved.type === "cryptocurrency",
          };
          if (reqId === tickerRequestRef.current) {
            lastResolvedReqRef.current = reqId;
          }
        }
        return saved;
      } finally {
        if (epoch === txEpochRef.current) {
          tickerWritePendingRef.current -= 1;
        }
      }
    });
    tickerWrites.current = queued.catch(() => undefined);
    return queued;
  };

  // Ticker → security_id resolution mirrors HoldingProperties'
  // `POST /api/validate-ticker` flow. Body carries `ticker_symbol` and, when
  // Cryptocurrency is toggled on, `security_type: "cryptocurrency"`; response
  // wraps the security under `body.security` when `body.valid === true`.
  const resolveTicker = async (rawTicker: string, crypto: boolean) => {
    if (!isManual) return;
    const ticker = rawTicker.trim().toUpperCase();
    const alreadyCommitted =
      tickerWritePendingRef.current === 0 &&
      ticker === committedSecurityRef.current.ticker &&
      crypto === committedSecurityRef.current.isCrypto;
    if (!ticker || alreadyCommitted) {
      tickerRequestRef.current += 1;
      lastResolvedReqRef.current = tickerRequestRef.current;
      setTickerMessage(null);
      return;
    }
    const reqId = ++tickerRequestRef.current;
    const epoch = txEpochRef.current;
    tickerInFlightRef.current += 1;
    try {
      const r = await call.post<ValidateTickerResponse>("/api/validate-ticker", {
        ticker_symbol: ticker,
        ...(crypto ? { security_type: "cryptocurrency" } : {}),
      });
      if (reqId !== tickerRequestRef.current || epoch !== txEpochRef.current) return;
      if (r.status === "success" && r.body?.valid && r.body.security) {
        // Success: the resolved security's name appears in the Security row
        // above; a "Valid ticker" / echoed-name message here duplicates that.
        // Clear any prior error text so a subsequent valid ticker doesn't
        // leave a stale "Invalid ticker" line behind.
        setTickerMessage(null);
        const resolved = new Security(r.body.security);
        const saved = await persistTickerSecurity(reqId, epoch, resolved);
        if (saved === false && reqId === tickerRequestRef.current && epoch === txEpochRef.current) {
          setTickerMessage("Failed to save security");
        }
      } else {
        setTickerMessage(r.body?.message ?? r.message ?? "Invalid ticker");
      }
    } finally {
      if (epoch === txEpochRef.current) {
        tickerInFlightRef.current -= 1;
      }
    }
  };

  const onBlurTicker = async () => {
    await resolveTicker(tickerValue, isCrypto);
  };

  const onChangeIsCrypto: ChangeEventHandler<HTMLInputElement> = async (e) => {
    if (!isManual) return;
    const nextIsCrypto = e.target.checked;
    setIsCrypto(nextIsCrypto);
    setTickerMessage(null);
    if (tickerValue.trim()) {
      await resolveTicker(tickerValue, nextIsCrypto);
    }
  };

  const onChangeMemo: ChangeEventHandler<HTMLInputElement> = (e) => {
    setMemoValue(e.target.value);
  };

  const onBlurMemo = async () => {
    const trimmed = memoValue.trim();
    const current = label.memo ?? "";
    if (trimmed === current) return;
    const newMemo = trimmed || null;
    const r = await call.post("/api/investment-transaction", {
      investment_transaction_id,
      label: { memo: newMemo },
    });
    if (r.status === "success") {
      setData((oldData) => {
        const newData = new Data(oldData);
        const newDict = new InvestmentTransactionDictionary(oldData.investmentTransactions);
        const existing = newDict.get(investment_transaction_id);
        if (existing) {
          const updated = new InvestmentTransaction(existing);
          updated.label.memo = newMemo;
          newDict.set(investment_transaction_id, updated);
        }
        newData.investmentTransactions = newDict;
        return newData;
      });
    }
  };

  const sectionName = (() => {
    const cat = selectedCategoryIdLabel ? categories.get(selectedCategoryIdLabel) : null;
    const sec = cat?.section_id ? sections.get(cat.section_id) : null;
    return sec?.name ?? "";
  })();

  const currencySymbol = currencyCodeToSymbol(iso_currency_code);

  return (
    <Properties className="InvestmentTransactionProperties">
      <PropertyLabel>Investment&nbsp;Transaction&nbsp;Details</PropertyLabel>
      <Property>
        <KeyValue name="Date">
          {isManual ? (
            <input
              type="date"
              value={dateValue}
              onChange={(e) => setDateValue(e.target.value)}
              onBlur={onBlurDate}
            />
          ) : (
            <span>
              {new LocalDate(date).toLocaleString("en-US", {
                month: "long",
                day: "numeric",
                year: "numeric",
              })}
            </span>
          )}
        </KeyValue>
        <KeyValue name="Name">
          {isManual ? (
            <input
              type="text"
              value={nameValue}
              placeholder="e.g. RSU grant"
              onChange={(e) => setNameValue(e.target.value)}
              onBlur={onBlurName}
            />
          ) : (
            <span>{name}</span>
          )}
        </KeyValue>
        <KeyValue name="Security">
          <span>{security?.name || "—"}</span>
        </KeyValue>
        {isManual && (
          <KeyValue name="Cryptocurrency">
            <ToggleInput checked={isCrypto} onChange={onChangeIsCrypto} />
          </KeyValue>
        )}
        <KeyValue name="Ticker">
          {isManual ? (
            <input
              type="text"
              value={tickerValue}
              placeholder={isCrypto ? "e.g. BTC" : "e.g. VOO"}
              onChange={(e) => setTickerValue(e.target.value.toUpperCase())}
              onBlur={onBlurTicker}
            />
          ) : (
            <span>{security?.ticker_symbol || "—"}</span>
          )}
        </KeyValue>
        {isManual && tickerMessage && (
          <KeyValue name="&nbsp;">
            <span>{tickerMessage}</span>
          </KeyValue>
        )}
        <KeyValue name="Type">
          {isManual ? (
            <select value={type} onChange={onChangeType}>
              {Object.values(InvestmentTransactionType).map((v) => (
                <option key={v} value={v}>
                  {toTitleCase(v)}
                </option>
              ))}
            </select>
          ) : (
            <span>{toTitleCase(type)}</span>
          )}
        </KeyValue>
        <KeyValue name="Subtype">
          {isManual ? (
            <select value={subtype} onChange={onChangeSubtype}>
              {Object.values(InvestmentTransactionSubtype).map((v) => (
                <option key={v} value={v}>
                  {toTitleCase(v)}
                </option>
              ))}
            </select>
          ) : (
            <span>{toTitleCase(subtype)}</span>
          )}
        </KeyValue>
        <KeyValue name="Quantity">
          {isManual ? (
            <input
              type="number"
              step="any"
              value={quantityValue}
              onChange={(e) => setQuantityValue(e.target.value)}
              onBlur={onBlurQuantity}
            />
          ) : (
            <span>{numberToCommaString(quantity)}</span>
          )}
        </KeyValue>
        <KeyValue name="Price">
          {isManual ? (
            <input
              type="number"
              step="any"
              value={priceValue}
              onChange={(e) => setPriceValue(e.target.value)}
              onBlur={onBlurPrice}
            />
          ) : (
            <span>
              {currencySymbol}&nbsp;{numberToCommaString(price)}
            </span>
          )}
        </KeyValue>
        <KeyValue name="Amount">
          {/* Derived from quantity * price on manual rows (both branches
              render as a span). Plaid rows show the synced amount as
              before. Display follows the list row: the absolute value,
              with a `+` when cash arrives and no sign on a trade — a
              trade swaps cash for shares inside the account, so it is
              neither money in nor money out. */}
          <span>
            {!movesShares(type) && amount < 0 && <>+&nbsp;</>}
            {currencySymbol}&nbsp;{numberToCommaString(Math.abs(amount))}
          </span>
        </KeyValue>
        <KeyValue name="Account">
          <span>{account?.custom_name || account?.name}</span>
        </KeyValue>
        <KeyValue name="Institution">
          {account && <InstitutionSpan institution_id={account?.institution_id} />}
        </KeyValue>
        <KeyValue name="Memo">
          <input
            type="text"
            value={memoValue}
            placeholder="Add a note…"
            onChange={onChangeMemo}
            onBlur={onBlurMemo}
          />
        </KeyValue>
      </Property>
      <PropertyLabel>Budgets</PropertyLabel>
      <Property>
        <KeyValue name="Budget">
          <div>
            <select value={selectedBudgetIdLabel} onChange={onChangeBudgetSelect}>
              <option value="">Select Budget</option>
              {budgetOptions}
            </select>
          </div>
        </KeyValue>
        <KeyValue name="Section">
          <span>{sectionName}</span>
        </KeyValue>
        <KeyValue name="Category">
          <div className={selectedCategoryIdLabel ? "" : "notification"}>
            <select value={selectedCategoryIdLabel} onChange={onChangeCategorySelect}>
              <option value="">Select Category</option>
              {categoryOptions}
            </select>
          </div>
        </KeyValue>
      </Property>
      {isManual && (
        <>
          <br />
          <Property>
            <Row className="button">
              <DeleteButton
                confirmMessage="Delete this investment transaction? This can't be undone."
                onClick={async () => {
                  await investmentTransactionMutate.delete(investment_transaction_id);
                  router.back();
                }}
              >
                Delete
              </DeleteButton>
            </Row>
          </Property>
        </>
      )}
    </Properties>
  );
};
