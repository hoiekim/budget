import { useState } from "react";
import { afterEach, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { InvestmentTransactionType, InvestmentTransactionSubtype } from "client/common/lib/plaid-enums";
import { Account, Context, Data, InvestmentTransaction, PATH, Security } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom, stubFetch } from "test-render";
import { restoreFetch } from "test-helpers";
import { InvestmentTransactionProperties } from ".";

let stub: ReturnType<typeof stubFetch> | undefined;
let unwrapFetch: (() => void) | undefined;

afterEach(() => {
  // The body recorder wraps whatever the stub installed, so it comes off
  // first — otherwise the wrapper outlives the stub holding a dead inner
  // fetch, for every file that runs after this one.
  unwrapFetch?.();
  unwrapFetch = undefined;
  stub?.restore();
  stub = undefined;
  cleanup();
  resetDom();
});

const ACCOUNT_ID = "acc-1";
const TX_ID = "manual-1";

const buildData = () => {
  const data = new Data();
  data.accounts.set(
    ACCOUNT_ID,
    new Account({ account_id: ACCOUNT_ID, name: "Brokerage", type: "investment" } as never),
  );
  const tx = new InvestmentTransaction({
    investment_transaction_id: TX_ID,
    account_id: ACCOUNT_ID,
    security_id: null,
    date: "2026-01-15",
    name: "Manual",
    quantity: 5,
    price: 30,
    amount: 150,
    iso_currency_code: "USD",
    type: InvestmentTransactionType.Buy,
    subtype: InvestmentTransactionSubtype.Buy,
    source: "manual",
  } as never);
  data.investmentTransactions.set(TX_ID, tx);
  return { data, tx };
};

const numberInputs = (container: HTMLElement) =>
  [...container.querySelectorAll<HTMLInputElement>('input[type="number"]')];

/** The bodies of every investment-transaction POST, in call order. */
const postedBodies = (calls: { requests: { url: string; method: string }[] }) =>
  calls.requests.filter((r) => r.url.includes("investment-transaction") && r.method === "POST");

describe("InvestmentTransactionProperties — a second shape edit begun mid-save", () => {
  // The editor reconciles type/quantity/price/amount together, and it can only
  // do that against what the previous edit stored. Props cannot supply that
  // inside a burst: the effect that refreshes them is flushed on a macrotask
  // while the write queue advances on a microtask, so a queued write
  // deterministically sees values from before the edit ahead of it.
  it("reconciles the second edit against what the first one stored", async () => {
    const { data, tx } = buildData();

    let releaseFirst: (() => void) | undefined;
    const firstHeld = new Promise<void>((resolve) => {
      releaseFirst = resolve;
    });

    const sent: Record<string, unknown>[] = [];
    stub = stubFetch([
      {
        path: "investment-transaction",
        response: { status: "success", body: { investment_transaction_id: TX_ID } },
        hold: firstHeld,
      },
    ]);

    // `stub.calls` records url and method only, and the assertion below needs
    // the bodies.
    const stubbed = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (init?.body) sent.push(JSON.parse(String(init.body)));
      return stubbed(input, init);
    }) as typeof globalThis.fetch;
    unwrapFetch = () => {
      globalThis.fetch = stubbed;
    };

    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={tx} />,
      buildContext({ data, router }),
    );

    const [quantity, price] = numberInputs(container);

    // Edit one: price 30 -> 40, held open.
    await act(async () => {
      fireEvent.change(price, { target: { value: "40" } });
      fireEvent.blur(price);
    });

    // Edit two, begun before the first has returned.
    await act(async () => {
      fireEvent.change(quantity, { target: { value: "8" } });
      fireEvent.blur(quantity);
    });

    await act(async () => {
      releaseFirst?.();
      await firstHeld;
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    const posts = postedBodies(stub!.calls);
    expect(posts.length).toBeGreaterThanOrEqual(2);

    // The merged row every write has produced so far. Reconciling against a
    // stale row omits the field that would repair it, so the inconsistency is
    // visible only once the writes are replayed in order.
    const merged: Record<string, number> = { quantity: 5, price: 30, amount: 150 };
    for (const body of sent) {
      for (const field of ["quantity", "price", "amount"]) {
        if (typeof body[field] === "number") merged[field] = body[field] as number;
      }
    }

    expect(merged.amount).toBeCloseTo(merged.price * merged.quantity, 2);
  });

  // Where the stale row happens to agree with the new value, the patch comes
  // out empty and the edit is dropped with no request and no error.
  it("does not silently discard a second edit that reverses the first", async () => {
    const { data, tx } = buildData();

    let releaseFirst: (() => void) | undefined;
    const firstHeld = new Promise<void>((resolve) => {
      releaseFirst = resolve;
    });

    stub = stubFetch([
      {
        path: "investment-transaction",
        response: { status: "success", body: { investment_transaction_id: TX_ID } },
        hold: firstHeld,
      },
    ]);

    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={tx} />,
      buildContext({ data, router }),
    );

    const typeSelect = container.querySelector<HTMLSelectElement>("select");
    expect(typeSelect).toBeTruthy();

    await act(async () => {
      fireEvent.change(typeSelect!, { target: { value: InvestmentTransactionType.Sell } });
    });
    await act(async () => {
      fireEvent.change(typeSelect!, { target: { value: InvestmentTransactionType.Buy } });
    });

    await act(async () => {
      releaseFirst?.();
      await firstHeld;
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    // Two picks, two writes. Reconciling the second against the pre-first row
    // makes its patch empty, so nothing is sent and the row keeps the type the
    // user moved away from.
    expect(postedBodies(stub!.calls)).toHaveLength(2);
  });
});

describe("InvestmentTransactionProperties — Amount display", () => {
  // The Amount row follows the list row: the absolute value, with a `+`
  // when cash arrives and no sign on a trade.
  const amountRowText = (container: HTMLElement): string => {
    const label = [...container.querySelectorAll(".propertyName")].find(
      (el) => el.textContent === "Amount",
    );
    const row = label?.closest(".keyValue");
    return (row?.textContent ?? "").replace(/\s+/g, " ").trim();
  };

  const renderAmount = (overrides: {
    type?: InvestmentTransactionType;
    subtype?: InvestmentTransactionSubtype;
    quantity?: number;
    price?: number;
    amount?: number;
  }): string => {
    const { data } = buildData();
    const tx = new InvestmentTransaction({
      investment_transaction_id: TX_ID,
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2026-01-15",
      name: "Manual",
      quantity: 5,
      price: 30,
      amount: 150,
      iso_currency_code: "USD",
      type: InvestmentTransactionType.Buy,
      subtype: InvestmentTransactionSubtype.Buy,
      source: "manual",
      ...overrides,
    } as never);
    data.investmentTransactions.set(TX_ID, tx);
    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={tx} />,
      buildContext({ data, router }),
    );
    return amountRowText(container);
  };

  it("shows a sale as an unsigned absolute value", () => {
    expect(
      renderAmount({
        type: InvestmentTransactionType.Sell,
        subtype: InvestmentTransactionSubtype.Sell,
        quantity: -5,
        price: 2050,
        amount: -10250,
      }),
    ).toBe("Amount$ 10,250.00");
  });

  it("shows cash arriving with a + prefix", () => {
    expect(
      renderAmount({
        type: InvestmentTransactionType.Cash,
        subtype: InvestmentTransactionSubtype.Deposit,
        quantity: 0,
        price: 0,
        amount: -1000,
      }),
    ).toBe("Amount+ $ 1,000.00");
  });

  it("shows cash leaving with no sign", () => {
    expect(
      renderAmount({
        type: InvestmentTransactionType.Cash,
        subtype: InvestmentTransactionSubtype.Withdrawal,
        quantity: 0,
        price: 0,
        amount: 500,
      }),
    ).toBe("Amount$ 500.00");
  });

  it("shows a buy with no sign", () => {
    expect(renderAmount({})).toBe("Amount$ 150.00");
  });
});

describe("InvestmentTransactionProperties — Cryptocurrency toggle", () => {
  const cryptoCheckbox = (container: HTMLElement): HTMLInputElement | null => {
    const label = [...container.querySelectorAll(".propertyName")].find(
      (el) => el.textContent === "Cryptocurrency",
    );
    return label?.closest(".keyValue")?.querySelector<HTMLInputElement>('input[type="checkbox"]') ?? null;
  };

  const tickerInput = (container: HTMLElement): HTMLInputElement | null => {
    const label = [...container.querySelectorAll(".propertyName")].find(
      (el) => el.textContent === "Ticker",
    );
    return label?.closest(".keyValue")?.querySelector<HTMLInputElement>('input[type="text"]') ?? null;
  };

  const securityRowText = (container: HTMLElement): string => {
    const label = [...container.querySelectorAll(".propertyName")].find(
      (el) => el.textContent === "Security",
    );
    return (label?.closest(".keyValue")?.textContent ?? "").replace(/\s+/g, " ").trim();
  };

  const defer = () => {
    let resolve!: () => void;
    const promise = new Promise<void>((r) => {
      resolve = r;
    });
    return { promise, resolve };
  };

  const renderStateful = (initialData: Data) => {
    const { router } = buildRouter(PATH.TRANSACTIONS);
    let latestData = initialData;
    const StatefulHost = () => {
      const [currentData, setCurrentData] = useState(initialData);
      latestData = currentData;
      const currentTx = currentData.investmentTransactions.get(TX_ID)!;
      const ctx = buildContext({ data: currentData, setData: setCurrentData, router });
      return (
        <Context.Provider value={ctx}>
          <InvestmentTransactionProperties investmentTransaction={currentTx} />
        </Context.Provider>
      );
    };
    const result = render(<StatefulHost />);
    return { ...result, getData: () => latestData };
  };

  const flushMicrotasks = () => new Promise((resolve) => setTimeout(resolve, 0));

  const recordRequests = () => {
    const sent: { url: string; body: Record<string, unknown> }[] = [];
    const stubbed = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (init?.body) {
        sent.push({ url: String(input), body: JSON.parse(String(init.body)) });
      }
      return stubbed(input, init);
    }) as typeof globalThis.fetch;
    unwrapFetch = () => {
      globalThis.fetch = stubbed;
    };
    return sent;
  };

  it("sends security_type cryptocurrency when toggled on and persists the resolved coin", async () => {
    const { data, tx } = buildData();
    const coin = {
      security_id: "sec-btc-coin",
      ticker_symbol: "BTC",
      name: "Bitcoin - United States dollar",
      type: "cryptocurrency",
      iso_currency_code: "USD",
    };
    stub = stubFetch([
      { path: "validate-ticker", response: { status: "success", body: { valid: true, security: coin } } },
      { path: "investment-transaction", response: { status: "success", body: { investment_transaction_id: TX_ID } } },
    ]);
    const sent = recordRequests();

    let latestData = data;
    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={tx} />,
      buildContext({
        data,
        router,
        setData: (update) => {
          latestData = typeof update === "function" ? update(latestData) : update;
        },
      }),
    );

    const toggle = cryptoCheckbox(container)!;
    const input = tickerInput(container)!;
    expect(toggle.checked).toBe(false);
    expect(input.placeholder).toBe("e.g. VOO");

    await act(async () => {
      fireEvent.click(toggle);
    });
    expect(toggle.checked).toBe(true);
    expect(input.placeholder).toBe("e.g. BTC");
    expect(sent).toEqual([]);

    await act(async () => {
      fireEvent.change(input, { target: { value: "btc" } });
      fireEvent.blur(input);
    });

    const validateCall = sent.find((req) => req.url.includes("validate-ticker"));
    expect(validateCall?.body).toEqual({ ticker_symbol: "BTC", security_type: "cryptocurrency" });
    const txCall = sent.find((req) => req.url.includes("investment-transaction"));
    expect(txCall?.body).toEqual({ investment_transaction_id: TX_ID, security_id: "sec-btc-coin" });
    expect(latestData.securities.get("sec-btc-coin")?.type).toBe("cryptocurrency");
  });

  it("omits security_type when the toggle is left off", async () => {
    const { data, tx } = buildData();
    const etf = {
      security_id: "sec-btc-etf",
      ticker_symbol: "BTC",
      name: "Grayscale Bitcoin Mini Trust ETF",
      type: "etf",
      iso_currency_code: "USD",
    };
    stub = stubFetch([
      { path: "validate-ticker", response: { status: "success", body: { valid: true, security: etf } } },
      { path: "investment-transaction", response: { status: "success", body: { investment_transaction_id: TX_ID } } },
    ]);
    const sent = recordRequests();

    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={tx} />,
      buildContext({ data, router }),
    );

    const input = tickerInput(container)!;
    await act(async () => {
      fireEvent.change(input, { target: { value: "BTC" } });
      fireEvent.blur(input);
    });

    const validateCall = sent.find((req) => req.url.includes("validate-ticker"));
    expect(validateCall?.body).toEqual({ ticker_symbol: "BTC" });
  });

  it("defaults the toggle on from an existing cryptocurrency security so ticker edits stay crypto", async () => {
    const { data, tx } = buildData();
    data.securities.set(
      "sec-btc-coin",
      new Security({
        security_id: "sec-btc-coin",
        ticker_symbol: "BTC",
        name: "Bitcoin - United States dollar",
        type: "cryptocurrency",
      } as never),
    );
    tx.security_id = "sec-btc-coin";

    const eth = {
      security_id: "sec-eth-coin",
      ticker_symbol: "ETH",
      name: "Ethereum - United States dollar",
      type: "cryptocurrency",
      iso_currency_code: "USD",
    };
    stub = stubFetch([
      { path: "validate-ticker", response: { status: "success", body: { valid: true, security: eth } } },
      { path: "investment-transaction", response: { status: "success", body: { investment_transaction_id: TX_ID } } },
    ]);
    const sent = recordRequests();

    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={tx} />,
      buildContext({ data, router }),
    );

    const toggle = cryptoCheckbox(container)!;
    const input = tickerInput(container)!;
    expect(toggle.checked).toBe(true);

    await act(async () => {
      fireEvent.change(input, { target: { value: "ETH" } });
      fireEvent.blur(input);
    });

    const validateCall = sent.find((req) => req.url.includes("validate-ticker"));
    expect(validateCall?.body).toEqual({ ticker_symbol: "ETH", security_type: "cryptocurrency" });
  });

  it("re-resolves an existing equity ticker as crypto when the toggle is flipped on", async () => {
    const { data, tx } = buildData();
    data.securities.set(
      "sec-btc-etf",
      new Security({
        security_id: "sec-btc-etf",
        ticker_symbol: "BTC",
        name: "Grayscale Bitcoin Mini Trust ETF",
        type: "etf",
      } as never),
    );
    tx.security_id = "sec-btc-etf";

    const coin = {
      security_id: "sec-btc-coin",
      ticker_symbol: "BTC",
      name: "Bitcoin - United States dollar",
      type: "cryptocurrency",
      iso_currency_code: "USD",
    };
    stub = stubFetch([
      { path: "validate-ticker", response: { status: "success", body: { valid: true, security: coin } } },
      { path: "investment-transaction", response: { status: "success", body: { investment_transaction_id: TX_ID } } },
    ]);
    const sent = recordRequests();

    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={tx} />,
      buildContext({ data, router }),
    );

    const toggle = cryptoCheckbox(container)!;
    expect(toggle.checked).toBe(false);

    await act(async () => {
      fireEvent.click(toggle);
    });

    const validateCall = sent.find((req) => req.url.includes("validate-ticker"));
    expect(validateCall?.body).toEqual({ ticker_symbol: "BTC", security_type: "cryptocurrency" });
    const txCall = sent.find((req) => req.url.includes("investment-transaction"));
    expect(txCall?.body).toEqual({ investment_transaction_id: TX_ID, security_id: "sec-btc-coin" });
  });

  it("hides the toggle on synced non-manual transactions", () => {
    const { data } = buildData();
    const syncedTx = new InvestmentTransaction({
      investment_transaction_id: "plaid-1",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2026-01-15",
      name: "Synced Buy",
      quantity: 1,
      price: 100,
      amount: 100,
      iso_currency_code: "USD",
      type: InvestmentTransactionType.Buy,
      subtype: InvestmentTransactionSubtype.Buy,
      source: "plaid",
    } as never);
    const { router } = buildRouter(PATH.TRANSACTIONS);
    const { container } = renderWithContext(
      <InvestmentTransactionProperties investmentTransaction={syncedTx} />,
      buildContext({ data, router }),
    );
    expect(cryptoCheckbox(container)).toBeNull();
  });

  it("keeps the crypto toggle and saves the coin when an earlier equity save finishes mid-lookup", async () => {
    const { data } = buildData();
    const etf = {
      security_id: "sec-btc-etf",
      ticker_symbol: "BTC",
      name: "Grayscale Bitcoin Mini Trust ETF",
      type: "etf",
      iso_currency_code: "USD",
    };
    const coin = {
      security_id: "sec-btc-coin",
      ticker_symbol: "BTC",
      name: "Bitcoin - United States dollar",
      type: "cryptocurrency",
      iso_currency_code: "USD",
    };

    const firstSaveHold = defer();
    const cryptoLookupHold = defer();
    const txPosts: Record<string, unknown>[] = [];

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (url.includes("validate-ticker")) {
        if (body.security_type === "cryptocurrency") {
          await cryptoLookupHold.promise;
          return new Response(JSON.stringify({ status: "success", body: { valid: true, security: coin } }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        return new Response(JSON.stringify({ status: "success", body: { valid: true, security: etf } }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url.includes("investment-transaction")) {
        txPosts.push(body);
        if (txPosts.length === 1) await firstSaveHold.promise;
        return new Response(JSON.stringify({ status: "success", body: { investment_transaction_id: TX_ID } }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      throw new Error(`unexpected fetch: ${url}`);
    }) as typeof globalThis.fetch;
    unwrapFetch = restoreFetch;

    const { container, getData } = renderStateful(data);
    const input = tickerInput(container)!;
    const toggle = cryptoCheckbox(container)!;

    // Blur fires equity lookup -> resolves fast and starts the held equity POST.
    await act(async () => {
      fireEvent.change(input, { target: { value: "BTC" } });
      fireEvent.blur(input);
      await flushMicrotasks();
    });
    expect(txPosts).toEqual([{ investment_transaction_id: TX_ID, security_id: "sec-btc-etf" }]);

    // Toggle click starts the held crypto lookup while the equity POST is still open.
    await act(async () => {
      fireEvent.click(toggle);
      await flushMicrotasks();
    });
    expect(toggle.checked).toBe(true);

    // Releasing the stale equity POST must not flip the toggle back off or cancel the crypto lookup.
    await act(async () => {
      firstSaveHold.resolve();
      await firstSaveHold.promise;
      await flushMicrotasks();
    });
    expect(toggle.checked).toBe(true);

    // Releasing the crypto lookup persists the coin and updates the UI.
    await act(async () => {
      cryptoLookupHold.resolve();
      await cryptoLookupHold.promise;
      await flushMicrotasks();
    });

    expect(toggle.checked).toBe(true);
    expect(securityRowText(container)).toContain("Bitcoin - United States dollar");
    expect(getData().investmentTransactions.get(TX_ID)?.security_id).toBe("sec-btc-coin");
    expect(getData().securities.get("sec-btc-coin")?.type).toBe("cryptocurrency");
    expect(txPosts).toEqual([
      { investment_transaction_id: TX_ID, security_id: "sec-btc-etf" },
      { investment_transaction_id: TX_ID, security_id: "sec-btc-coin" },
    ]);
  });

  it("serializes security_id writes and reverts when toggled off while a crypto save is in flight", async () => {
    const { data, tx } = buildData();
    const etf = {
      security_id: "sec-btc-etf",
      ticker_symbol: "BTC",
      name: "Grayscale Bitcoin Mini Trust ETF",
      type: "etf",
      iso_currency_code: "USD",
    };
    const coin = {
      security_id: "sec-btc-coin",
      ticker_symbol: "BTC",
      name: "Bitcoin - United States dollar",
      type: "cryptocurrency",
      iso_currency_code: "USD",
    };
    data.securities.set("sec-btc-etf", new Security(etf as never));
    tx.security_id = "sec-btc-etf";

    const firstSaveHold = defer();
    const txPosts: Record<string, unknown>[] = [];
    const validateCalls: Record<string, unknown>[] = [];

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (url.includes("validate-ticker")) {
        validateCalls.push(body);
        const security = body.security_type === "cryptocurrency" ? coin : etf;
        return new Response(JSON.stringify({ status: "success", body: { valid: true, security } }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url.includes("investment-transaction")) {
        txPosts.push(body);
        if (txPosts.length === 1) await firstSaveHold.promise;
        return new Response(JSON.stringify({ status: "success", body: { investment_transaction_id: TX_ID } }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      throw new Error(`unexpected fetch: ${url}`);
    }) as typeof globalThis.fetch;
    unwrapFetch = restoreFetch;

    const { container, getData } = renderStateful(data);
    const toggle = cryptoCheckbox(container)!;
    expect(toggle.checked).toBe(false);

    // Toggle ON -> crypto lookup finishes and POST /api/investment-transaction is held open.
    await act(async () => {
      fireEvent.click(toggle);
      await flushMicrotasks();
    });
    expect(toggle.checked).toBe(true);
    expect(txPosts).toEqual([{ investment_transaction_id: TX_ID, security_id: "sec-btc-coin" }]);

    // Toggle OFF before the first POST completes -> must not short-circuit against pre-save props,
    // and must queue behind the in-flight POST instead of racing it.
    await act(async () => {
      fireEvent.click(toggle);
      await flushMicrotasks();
    });
    expect(toggle.checked).toBe(false);
    expect(validateCalls).toEqual([
      { ticker_symbol: "BTC", security_type: "cryptocurrency" },
      { ticker_symbol: "BTC" },
    ]);
    expect(txPosts).toEqual([{ investment_transaction_id: TX_ID, security_id: "sec-btc-coin" }]);

    // Releasing the first POST runs the queued revert write next and ends back on the equity row.
    await act(async () => {
      firstSaveHold.resolve();
      await firstSaveHold.promise;
      await flushMicrotasks();
    });

    expect(toggle.checked).toBe(false);
    expect(securityRowText(container)).toContain("Grayscale Bitcoin Mini Trust ETF");
    expect(getData().investmentTransactions.get(TX_ID)?.security_id).toBe("sec-btc-etf");
    expect(txPosts).toEqual([
      { investment_transaction_id: TX_ID, security_id: "sec-btc-coin" },
      { investment_transaction_id: TX_ID, security_id: "sec-btc-etf" },
    ]);
  });

  it("drops a late validate-ticker response that resolves after a newer request completes", async () => {
    const { data } = buildData();
    const coin = {
      security_id: "sec-btc-coin",
      ticker_symbol: "BTC",
      name: "Bitcoin - United States dollar",
      type: "cryptocurrency",
      iso_currency_code: "USD",
    };

    const equityLookupHold = defer();
    const txPosts: Record<string, unknown>[] = [];

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (url.includes("validate-ticker")) {
        if (body.security_type === "cryptocurrency") {
          return new Response(JSON.stringify({ status: "success", body: { valid: true, security: coin } }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        await equityLookupHold.promise;
        return new Response(JSON.stringify({ status: "success", body: { valid: false, message: "Stale equity error" } }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url.includes("investment-transaction")) {
        txPosts.push(body);
        return new Response(JSON.stringify({ status: "success", body: { investment_transaction_id: TX_ID } }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      throw new Error(`unexpected fetch: ${url}`);
    }) as typeof globalThis.fetch;
    unwrapFetch = restoreFetch;

    const { container, getData } = renderStateful(data);
    const input = tickerInput(container)!;
    const toggle = cryptoCheckbox(container)!;

    await act(async () => {
      fireEvent.change(input, { target: { value: "BTC" } });
      fireEvent.blur(input);
      await flushMicrotasks();
    });

    await act(async () => {
      fireEvent.click(toggle);
      await flushMicrotasks();
    });
    expect(toggle.checked).toBe(true);
    expect(getData().investmentTransactions.get(TX_ID)?.security_id).toBe("sec-btc-coin");

    // Releasing the earlier held validate-ticker must neither write nor show its stale message.
    await act(async () => {
      equityLookupHold.resolve();
      await equityLookupHold.promise;
      await flushMicrotasks();
    });

    expect(txPosts).toEqual([{ investment_transaction_id: TX_ID, security_id: "sec-btc-coin" }]);
    expect(container.textContent).not.toContain("Stale equity error");
    expect(toggle.checked).toBe(true);
    expect(getData().investmentTransactions.get(TX_ID)?.security_id).toBe("sec-btc-coin");
  });
});
