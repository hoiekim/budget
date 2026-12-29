import { describe, test, expect } from "bun:test";
import {
  AccountType,
  AccountSubtype,
  InvestmentTransactionType,
  InvestmentTransactionSubtype,
} from "client/common/lib/plaid-enums";
import { getYearMonthString } from "client/common";
import {
  getAccountBalance,
  getBalanceData,
  getDisplayBalance,
  isLiabilityAccount,
} from "./accounts";
import {
  Account,
  AccountDictionary,
  AccountSnapshot,
  AccountSnapshotDictionary,
  BalanceData,
  HoldingSnapshot,
  HoldingSnapshotDictionary,
  InvestmentTransaction,
  InvestmentTransactionDictionary,
  Transaction,
  TransactionDictionary,
} from "client";

describe("getAccountBalance", () => {
  test("should return current balance for depository accounts", () => {
    const account = new Account({
      account_id: "acc1",
      type: AccountType.Depository,
      balances: { current: 1000, available: 500, limit: null, iso_currency_code: "USD", unofficial_currency_code: null },
    });
    expect(getAccountBalance(account)).toBe(1000);
  });

  test("should return current balance for credit accounts", () => {
    const account = new Account({
      account_id: "acc1",
      type: AccountType.Credit,
      balances: { current: 500, available: 1500, limit: 2000, iso_currency_code: "USD", unofficial_currency_code: null },
    });
    expect(getAccountBalance(account)).toBe(500);
  });

  test("should return only current for investment accounts (available is already included in current)", () => {
    const account = new Account({
      account_id: "acc1",
      type: AccountType.Investment,
      balances: { current: 1000, available: 500, limit: null, iso_currency_code: "USD", unofficial_currency_code: null },
    });
    // Plaid's `available` for investment accounts represents the cash component
    // which is already included in `current`. Adding both would double-count cash.
    expect(getAccountBalance(account)).toBe(1000);
  });

  test("should return only current for crypto exchange accounts", () => {
    const account = new Account({
      account_id: "acc1",
      type: AccountType.Investment,
      subtype: AccountSubtype.CryptoExchange,
      balances: { current: 1000, available: 500, limit: null, iso_currency_code: "USD", unofficial_currency_code: null },
    });
    expect(getAccountBalance(account)).toBe(1000);
  });

  test("should handle zero balances", () => {
    const account = new Account({
      account_id: "acc1",
      type: AccountType.Depository,
      balances: { current: 0, available: 0, limit: null, iso_currency_code: "USD", unofficial_currency_code: null },
    });
    expect(getAccountBalance(account)).toBe(0);
  });

  test("should handle null/undefined balance values", () => {
    const account = new Account({
      account_id: "acc1",
      type: AccountType.Investment,
      balances: { current: null as unknown as number, available: null as unknown as number, limit: null, iso_currency_code: "USD", unofficial_currency_code: null },
    });
    // When values are null/undefined, they become 0
    expect(getAccountBalance(account)).toBe(0);
  });
});

// On a cold load, `getDisplayBalance` must distinguish "history still loading"
// (fall back to the live balance, like future dates) from "load complete,
// genuinely no record" (fall back to 0). Without the distinction a not-yet-
// streamed past month renders every account as $0 and feeds a bogus
// net-worth collapse into the Accounts table and balance charts.
describe("getDisplayBalance cold-load past-balance flash", () => {
  const LIVE = 1000;
  const RECORDED = 250;
  const makeAccount = () =>
    new Account({
      account_id: "acc1",
      type: AccountType.Investment,
      balances: {
        current: LIVE,
        available: 0,
        limit: null,
        iso_currency_code: "USD",
        unofficial_currency_code: null,
      },
    });

  const today = new Date("2026-06-15");
  const pastDate = new Date("2026-03-15");
  const futureDate = new Date("2026-12-15");

  test("returns the recorded balance when one exists, regardless of load state", () => {
    const account = makeAccount();
    const balanceData = new BalanceData();
    balanceData.set(account.id, pastDate, RECORDED);
    expect(getDisplayBalance(balanceData, account, pastDate, today, true)).toBe(RECORDED);
    expect(getDisplayBalance(balanceData, account, pastDate, today, false)).toBe(RECORDED);
  });

  test("a recorded zero is honored (not treated as missing) once loaded", () => {
    const account = makeAccount();
    const balanceData = new BalanceData();
    balanceData.set(account.id, pastDate, 0);
    expect(getDisplayBalance(balanceData, account, pastDate, today, false)).toBe(0);
  });

  test("missing past balance falls back to the LIVE balance while history is loading", () => {
    const account = makeAccount();
    const balanceData = new BalanceData();
    expect(getDisplayBalance(balanceData, account, pastDate, today, true)).toBe(LIVE);
  });

  test("missing past balance falls back to 0 once the load is complete", () => {
    const account = makeAccount();
    const balanceData = new BalanceData();
    expect(getDisplayBalance(balanceData, account, pastDate, today, false)).toBe(0);
  });

  test("missing future balance falls back to the LIVE balance even when not loading", () => {
    const account = makeAccount();
    const balanceData = new BalanceData();
    expect(getDisplayBalance(balanceData, account, futureDate, today, false)).toBe(LIVE);
  });
});

// BalanceHistory is keyed by year-month. The live balance is the latest
// balance of the current month and wins it; a current-month snapshot fills
// the month only when the account has no live balance.
describe("account snapshots in the current month", () => {
  const ACCOUNT_ID = "man1";
  const thisMonth = getYearMonthString(new Date());
  const now = new Date();
  const priorMonth = getYearMonthString(new Date(now.getFullYear(), now.getMonth() - 1, 15));
  const nextMonth = getYearMonthString(new Date(now.getFullYear(), now.getMonth() + 1, 15));
  const lastDay = new Date(now.getFullYear(), now.getMonth() + 1, 0);
  const lastDayStr = `${lastDay.getFullYear()}-${String(lastDay.getMonth() + 1).padStart(2, "0")}-${String(
    lastDay.getDate(),
  ).padStart(2, "0")}`;

  const balances = (current: number | null) => ({
    current: current as number,
    available: 0,
    limit: null,
    iso_currency_code: "USD",
    unofficial_currency_code: null,
  });

  // The live account in the dictionary; `current` is the live balance
  // (null for a manual account that never had one written).
  const makeAccount = (live: number | null) =>
    new Account({
      account_id: ACCOUNT_ID,
      type: AccountType.Depository,
      balances: balances(live),
    });

  // A snapshot entry as the API delivers it: the snapshot's account
  // carries the recorded balance, not the live one.
  const snapshot = (date: string, recorded: number) =>
    new AccountSnapshot({
      snapshot: { snapshot_id: `s-${date}`, date },
      account: { account_id: ACCOUNT_ID, type: AccountType.Depository, balances: balances(recorded) },
    });

  const balancesFor = (live: number | null, snapshots: AccountSnapshot[]) =>
    getBalanceData(
      new AccountDictionary([[ACCOUNT_ID, makeAccount(live)]]),
      new AccountSnapshotDictionary(snapshots.map((s) => [s.id, s])),
      new HoldingSnapshotDictionary(),
      new TransactionDictionary(),
      new InvestmentTransactionDictionary(),
    );

  const at = (balanceData: BalanceData, yearMonth: string) =>
    balanceData.get(ACCOUNT_ID, new Date(`${yearMonth}-15`));

  test("a current-month snapshot reads on the Accounts row instead of $0.00", () => {
    const balanceData = balancesFor(null, [snapshot(`${thisMonth}-05`, 1000)]);
    expect(at(balanceData, thisMonth)).toBe(1000);
  });

  test("a snapshot dated the last day of the month — the form's untouched default — counts", () => {
    const balanceData = balancesFor(null, [snapshot(lastDayStr, 1000)]);
    expect(at(balanceData, thisMonth)).toBe(1000);
  });

  test("the live balance wins the current month over a recorded snapshot", () => {
    const balanceData = balancesFor(500, [snapshot(`${thisMonth}-05`, 1000)]);
    expect(at(balanceData, thisMonth)).toBe(500);
  });

  test("a live balance of zero still wins the current month", () => {
    const balanceData = balancesFor(0, [snapshot(`${thisMonth}-05`, 1000)]);
    expect(at(balanceData, thisMonth)).toBe(0);
  });

  test("a snapshot in a future month still claims no month", () => {
    const balanceData = balancesFor(500, [snapshot(`${nextMonth}-15`, 1000)]);
    expect(at(balanceData, nextMonth)).toBeUndefined();
    expect(at(balanceData, thisMonth)).toBe(500);
  });

  test("a prior-month snapshot keeps rendering as it does today", () => {
    const balanceData = balancesFor(null, [
      snapshot(`${priorMonth}-15`, 800),
      snapshot(`${thisMonth}-05`, 1000),
    ]);
    expect(at(balanceData, priorMonth)).toBe(800);
    expect(at(balanceData, thisMonth)).toBe(1000);
  });

  test("with no snapshot and no live balance, the current month still reads 0", () => {
    const balanceData = balancesFor(null, []);
    expect(at(balanceData, thisMonth)).toBe(0);
  });
});

// An investment balance is quantity times today's price; a transaction only
// carries the price of its own day. Neither stands in for the other.
describe("investment balance history from transactions", () => {
  const ACCOUNT_ID = "inv1";
  const SHARES = 10;

  const makeAccount = (current: number) =>
    new Account({
      account_id: ACCOUNT_ID,
      type: AccountType.Investment,
      balances: {
        current,
        available: 0,
        limit: null,
        iso_currency_code: "USD",
        unofficial_currency_code: null,
      },
    });

  const contribution = (date: string, price: number, quantity = SHARES) =>
    new InvestmentTransaction({
      investment_transaction_id: `t-${date}`,
      account_id: ACCOUNT_ID,
      security_id: "sec1",
      date,
      name: "Contributions",
      quantity,
      amount: price * quantity,
      price,
      type: quantity >= 0 ? InvestmentTransactionType.Buy : InvestmentTransactionType.Sell,
      subtype:
        quantity >= 0
          ? InvestmentTransactionSubtype.Contribution
          : InvestmentTransactionSubtype.Withdrawal,
    });

  const balancesFor = (current: number, txns: InvestmentTransaction[]) =>
    getBalanceData(
      new AccountDictionary([[ACCOUNT_ID, makeAccount(current)]]),
      new AccountSnapshotDictionary(),
      new HoldingSnapshotDictionary(),
      new TransactionDictionary(),
      new InvestmentTransactionDictionary(txns.map((t) => [t.id, t])),
    );

  const at = (balanceData: BalanceData, yearMonth: string) =>
    balanceData.get(ACCOUNT_ID, new Date(`${yearMonth}-15`));

  // 20 shares now worth $300, but only $200 ever went in to buy them.
  test("a month's value is what went in by then, not today's balance minus flows", () => {
    const balanceData = balancesFor(300, [
      contribution("2022-01-15", 10),
      contribution("2022-02-15", 20, 5),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(100, 2);
    expect(at(balanceData, "2022-02")).toBeCloseTo(200, 2);
  });

  test("no month is invented before the first transaction", () => {
    const balanceData = balancesFor(300, [
      contribution("2022-04-15", 10),
      contribution("2022-05-15", 10),
    ]);
    expect(at(balanceData, "2022-03")).toBeUndefined();
    expect(at(balanceData, "2022-04")).toBeCloseTo(100, 2);
  });

  // Shares bought before the fetched window are sold inside it, so the sale
  // takes out more basis than the window ever recorded. The basis bottoms out
  // at nothing rather than going negative, and the proceeds are still real
  // money the account now holds.
  test("a sale larger than the window's purchases keeps its proceeds and no negative basis", () => {
    const balanceData = balancesFor(500, [
      contribution("2022-01-15", 10),
      contribution("2022-02-15", 10, -50),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(100, 2);
    expect(at(balanceData, "2022-02")).toBeCloseTo(500, 2);
  });

  // Half the shares go, so half the basis goes — $50 of the $100, not the
  // $150 of proceeds, which would wipe out a position still half held. The
  // proceeds land as cash, so the account reads $50 of shares plus $150.
  test("a partial sale removes basis in proportion to shares, not proceeds", () => {
    const balanceData = balancesFor(300, [
      contribution("2022-01-15", 10),
      contribution("2022-03-15", 30, -5),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(100, 2);
    expect(at(balanceData, "2022-03")).toBeCloseTo(200, 2);
  });

  // Cash carries its value in `amount`, not in shares, so a share-count
  // reading drops it entirely and an account holding only cash reads zero.
  test("a cash transaction counts by its amount, which no share count carries", () => {
    const deposit = new InvestmentTransaction({
      investment_transaction_id: "cash-in",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2022-01-15",
      name: "Deposit",
      quantity: 0,
      // Plaid signs `amount` positive when cash LEAVES, so an arrival is negative.
      amount: -1000,
      price: 0,
      type: InvestmentTransactionType.Cash,
      subtype: InvestmentTransactionSubtype.Deposit,
    });
    expect(at(balancesFor(1000, [deposit]), "2022-01")).toBeCloseTo(1000, 2);
  });

  // A broker's sweep is the same money the cash row already reports, so
  // counting its `price: 1` buy as a position doubles the account.
  test("a cash sweep is not a second position on top of the cash it holds", () => {
    const deposit = new InvestmentTransaction({
      investment_transaction_id: "cash-in",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2022-01-10",
      name: "Deposit",
      quantity: 0,
      amount: -1000,
      price: 0,
      type: InvestmentTransactionType.Cash,
      subtype: InvestmentTransactionSubtype.Deposit,
    });
    const sweep = contribution("2022-01-11", 1, 1000);
    expect(at(balancesFor(1000, [deposit, sweep]), "2022-01")).toBeCloseTo(1000, 2);
  });

  // Each security carries its own average cost. Pooling them lets one
  // security's sale draw down basis built by shares it never touched — the
  // prices here differ precisely so the pooled average would not match.
  test("two securities keep separate average costs", () => {
    const balanceData = balancesFor(600, [
      // sec1: 10 shares at $10 = $100.
      contribution("2022-01-15", 10, 10),
      // sec2: 10 shares at $50 = $500. Pooled, the average would be $30.
      new InvestmentTransaction({
        investment_transaction_id: "other-buy",
        account_id: ACCOUNT_ID,
        security_id: "sec2",
        date: "2022-01-16",
        name: "Contributions",
        quantity: 10,
        amount: 500,
        price: 50,
        type: InvestmentTransactionType.Buy,
        subtype: InvestmentTransactionSubtype.Contribution,
      }),
      // Half of sec1 goes: $50 of basis at sec1's own average, not $150 at
      // the pooled one. $200 of proceeds land as cash either way.
      contribution("2022-02-15", 40, -5),
    ]);
    expect(at(balanceData, "2022-02")).toBeCloseTo(750, 2);
  });

  // Cash can run past every purchase on its own, with no position to clamp.
  test("a withdrawal exceeding every deposit floors the account at zero", () => {
    const out = new InvestmentTransaction({
      investment_transaction_id: "cash-out",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2022-02-10",
      name: "Withdrawal",
      quantity: 0,
      amount: 1000,
      price: 0,
      type: InvestmentTransactionType.Cash,
      subtype: InvestmentTransactionSubtype.Withdrawal,
    });
    expect(at(balancesFor(0, [out]), "2022-02")).toBe(0);
  });

  // A dictionary yields insertion order, which is whatever the API returned.
  // Average cost is path-dependent, so the replay has to be chronological.
  test("transactions replay in date order whatever order they arrive in", () => {
    const buy = contribution("2022-01-15", 10, 10);
    const sell = contribution("2022-03-15", 30, -5);
    const inOrder = at(balancesFor(300, [buy, sell]), "2022-03");
    const reversed = at(balancesFor(300, [sell, buy]), "2022-03");
    expect(inOrder).toBeCloseTo(200, 2);
    expect(reversed).toBeCloseTo(200, 2);
  });

  test("a transaction dated in the future claims no month", () => {
    const balanceData = balancesFor(100, [
      contribution("2022-01-15", 10),
      contribution("2099-01-15", 10),
    ]);
    expect(at(balanceData, "2099-01")).toBeUndefined();
    expect(at(balanceData, "2022-01")).toBeCloseTo(100, 2);
  });

  // A fee is money leaving the account, not a position being opened. Folding
  // it as a buy leaves the account reporting what it held before paying.
  test("a fee leaves the account rather than opening a position", () => {
    const deposit = new InvestmentTransaction({
      investment_transaction_id: "cash-in",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2022-01-10",
      name: "Deposit",
      quantity: 0,
      amount: -1000,
      price: 0,
      type: InvestmentTransactionType.Cash,
      subtype: InvestmentTransactionSubtype.Deposit,
    });
    const fee = new InvestmentTransaction({
      investment_transaction_id: "fee",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2022-01-20",
      name: "Account fee",
      quantity: 0,
      amount: 100,
      price: 0,
      type: InvestmentTransactionType.Fee,
      subtype: InvestmentTransactionSubtype.AccountFee,
    });
    expect(at(balancesFor(900, [deposit, fee]), "2022-01")).toBeCloseTo(900, 2);
  });

  // Not every provider carries the two legs of a trade in two rows, and not
  // every provider signs them the way Plaid does: one mints a single row per
  // movement, as a buy of one unit priced at the whole amount, signed
  // positive when the money arrives. Reading the cash leg's direction off
  // that sign hands such an account a credit for every withdrawal, which
  // flatlines the balance at gross all-time inflow.
  const singleRowMovement = (date: string, amount: number) =>
    new InvestmentTransaction({
      investment_transaction_id: `single-${date}`,
      account_id: ACCOUNT_ID,
      security_id: null,
      date,
      name: "Movement",
      quantity: 1,
      amount,
      price: amount,
      type: InvestmentTransactionType.Buy,
      subtype: InvestmentTransactionSubtype.Buy,
    });

  test("a provider that carries both legs in one row is not charged twice", () => {
    const balanceData = balancesFor(700, [
      singleRowMovement("2022-01-10", 1000),
      singleRowMovement("2022-02-10", -500),
      singleRowMovement("2022-03-10", 200),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(1000, 2);
    expect(at(balanceData, "2022-02")).toBeCloseTo(500, 2);
    expect(at(balanceData, "2022-03")).toBeCloseTo(700, 2);
  });

  test("a withdrawal of money this never saw does not bury the deposits after it", () => {
    const withdrawal = new InvestmentTransaction({
      investment_transaction_id: "cash-out",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2022-01-05",
      name: "Withdrawal",
      quantity: 0,
      amount: 1000,
      price: 0,
      type: InvestmentTransactionType.Cash,
      subtype: InvestmentTransactionSubtype.Withdrawal,
    });
    const deposit = new InvestmentTransaction({
      investment_transaction_id: "cash-in",
      account_id: ACCOUNT_ID,
      security_id: null,
      date: "2022-02-10",
      name: "Deposit",
      quantity: 0,
      amount: -600,
      price: 0,
      type: InvestmentTransactionType.Cash,
      subtype: InvestmentTransactionSubtype.Deposit,
    });
    const balanceData = balancesFor(600, [withdrawal, deposit]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(0, 2);
    expect(at(balanceData, "2022-02")).toBeCloseTo(600, 2);
  });

  // A hand-entered row stores `quantity * price` with both entered positive,
  // so its sale is indistinguishable from its purchase by the sign of
  // `amount` alone. Reading proceeds off that sign credits a sale nothing,
  // which reads the account empty from the month it liquidates onward.
  const manual = (id: string, date: string, price: number, quantity: number, sell = false) =>
    new InvestmentTransaction({
      investment_transaction_id: id,
      account_id: ACCOUNT_ID,
      security_id: "sec1",
      date,
      name: "Manual",
      quantity,
      amount: price * quantity,
      price,
      type: sell ? InvestmentTransactionType.Sell : InvestmentTransactionType.Buy,
      subtype: sell ? InvestmentTransactionSubtype.Sell : InvestmentTransactionSubtype.Buy,
    });

  test("a sale returns its proceeds even when its amount is stored unsigned", () => {
    const balanceData = balancesFor(200, [
      manual("m-buy", "2022-01-10", 10, 10),
      manual("m-sell", "2022-02-10", 30, 5, true),
    ]);
    // $100 of basis, then half the shares leave at triple: $50 of basis left
    // holding $150 of proceeds.
    expect(at(balanceData, "2022-01")).toBeCloseTo(100, 2);
    expect(at(balanceData, "2022-02")).toBeCloseTo(200, 2);
  });

  test("liquidating the whole position does not read the account empty", () => {
    const balanceData = balancesFor(300, [
      manual("m-buy2", "2022-01-10", 10, 10),
      manual("m-all", "2022-02-10", 30, 10, true),
    ]);
    expect(at(balanceData, "2022-02")).toBeCloseTo(300, 2);
  });

  // A hand-entered cash row stores its amount as an unsigned magnitude —
  // the detail page lets the user set type/subtype freely, and the amount
  // is typed positive either way — so only the subtype carries the
  // direction. A provider-signed row keeps its sign, which agrees with its
  // subtype.
  const cashRow = (
    id: string,
    date: string,
    amount: number,
    subtype: InvestmentTransactionSubtype,
    type: InvestmentTransactionType = InvestmentTransactionType.Cash,
  ) =>
    new InvestmentTransaction({
      investment_transaction_id: id,
      account_id: ACCOUNT_ID,
      security_id: null,
      date,
      name: "Manual",
      quantity: 0,
      amount,
      price: 0,
      type,
      subtype,
    });

  test("a manually entered deposit reads as money arriving, not as nothing", () => {
    const balanceData = balancesFor(500, [
      cashRow("m-dep", "2022-01-15", 500, InvestmentTransactionSubtype.Deposit),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(500, 2);
  });

  // The magnitude comes from the size of `amount`, not its sign: a
  // withdrawal signed the opposite way — negative, the way a provider that
  // signs arrivals positive would emit it — still leaves the account.
  test("a withdrawal signed the opposite way still leaves the account", () => {
    const balanceData = balancesFor(500, [
      cashRow("dep", "2022-01-10", -1000, InvestmentTransactionSubtype.Deposit),
      cashRow("out", "2022-01-20", -500, InvestmentTransactionSubtype.Withdrawal),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(500, 2);
  });

  test("a manually entered fee leaves the account", () => {
    const balanceData = balancesFor(900, [
      cashRow("dep", "2022-01-10", -1000, InvestmentTransactionSubtype.Deposit),
      cashRow(
        "m-fee",
        "2022-01-20",
        100,
        InvestmentTransactionSubtype.AccountFee,
        InvestmentTransactionType.Fee,
      ),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(900, 2);
  });

  test("a manually entered dividend arrives", () => {
    const balanceData = balancesFor(200, [
      cashRow("m-div", "2022-01-15", 200, InvestmentTransactionSubtype.Dividend),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(200, 2);
  });

  test("a manual deposit followed by a manual withdrawal nets out", () => {
    const balanceData = balancesFor(300, [
      cashRow("m-dep", "2022-01-10", 500, InvestmentTransactionSubtype.Deposit),
      cashRow("m-out", "2022-01-20", 200, InvestmentTransactionSubtype.Withdrawal),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(300, 2);
  });

  // Transfer, distribution, and the corporate-action subtypes move either
  // way, so they are not in the direction map: they keep reading the sign.
  test("an unmapped subtype still reads its sign", () => {
    const arriving = balancesFor(300, [
      cashRow("t-in", "2022-01-15", -300, InvestmentTransactionSubtype.Transfer),
    ]);
    expect(at(arriving, "2022-01")).toBeCloseTo(300, 2);
    const leaving = balancesFor(0, [
      cashRow("t-out", "2022-01-15", 300, InvestmentTransactionSubtype.Transfer),
    ]);
    expect(at(leaving, "2022-01")).toBe(0);
  });

  // A cancel reverses the row it cancels, so its subtype points the wrong
  // way: a cancelled deposit signed positive is money leaving, not arriving.
  test("a cancel row still reads its sign, not its subtype", () => {
    const balanceData = balancesFor(600, [
      cashRow("dep", "2022-01-10", -1000, InvestmentTransactionSubtype.Deposit),
      cashRow(
        "cancel",
        "2022-01-20",
        400,
        InvestmentTransactionSubtype.Deposit,
        InvestmentTransactionType.Cancel,
      ),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(600, 2);
  });

  // Rows written before the canonical form can record a sale as a buy with
  // a negative quantity.
  test("a buy with a negative quantity is a sale, not neither", () => {
    const balanceData = balancesFor(300, [
      contribution("2022-01-10", 10),
      contribution("2022-02-10", 30, -5),
      new InvestmentTransaction({
        investment_transaction_id: "recon",
        account_id: ACCOUNT_ID,
        security_id: "sec1",
        date: "2022-03-10",
        name: "Manual",
        quantity: -5,
        amount: -150,
        price: 30,
        type: InvestmentTransactionType.Buy,
        subtype: InvestmentTransactionSubtype.Buy,
      }),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(100, 2);
    expect(at(balanceData, "2022-02")).toBeCloseTo(200, 2);
    expect(at(balanceData, "2022-03")).toBeCloseTo(300, 2);
  });

  // A month takes the state after everything in it, so a later row in the
  // same month has to win over an earlier one.
  test("a month reads the state after its last transaction, not its first", () => {
    const balanceData = balancesFor(300, [
      contribution("2022-01-05", 10),
      contribution("2022-01-25", 20, 10),
    ]);
    expect(at(balanceData, "2022-01")).toBeCloseTo(300, 2);
  });

  // The snapshot tier normally writes the live balance over the current
  // month, so this guard only carries weight once a user turns that tier off
  // — and then it is the only thing between "right now" and a cost basis.
  test("the current month keeps the live balance even with the snapshot tier off", () => {
    const thisMonth = getYearMonthString(new Date());
    const account = makeAccount(5000);
    account.graphOptions = {
      useSnapshots: false,
      useHoldingSnapshots: false,
      useTransactions: true,
    };
    // The 1st, not the 15th: a date later in the current month is a future
    // transaction on most days of the month and gets filtered out before it
    // can reach the guard under test.
    const bought = contribution(`${thisMonth}-01`, 10);
    const balanceData = getBalanceData(
      new AccountDictionary([[ACCOUNT_ID, account]]),
      new AccountSnapshotDictionary(),
      new HoldingSnapshotDictionary(),
      new TransactionDictionary(),
      new InvestmentTransactionDictionary([[bought.id, bought]]),
    );
    // The position cost 100; the account is actually worth 5000 today.
    expect(balanceData.get(ACCOUNT_ID, new Date())).toBe(5000);
  });

  // Cash does not appreciate, so the walk back from the reported balance
  // reconstructs a depository account exactly. That path is untouched.
  describe("the depository path is unchanged", () => {
    const DEPOSITORY_ID = "dep1";

    const depositoryBalances = (txns: Transaction[]) =>
      getBalanceData(
        new AccountDictionary([
          [
            DEPOSITORY_ID,
            new Account({
              account_id: DEPOSITORY_ID,
              type: AccountType.Depository,
              balances: {
                current: 900,
                available: 900,
                limit: null,
                iso_currency_code: "USD",
                unofficial_currency_code: null,
              },
            }),
          ],
        ]),
        new AccountSnapshotDictionary(),
        new HoldingSnapshotDictionary(),
        new TransactionDictionary(txns.map((t) => [t.id, t])),
        new InvestmentTransactionDictionary(),
      );

    const spend = (date: string, amount: number, authorized_date: string | null = null) =>
      new Transaction({
        transaction_id: `s-${date}`,
        account_id: DEPOSITORY_ID,
        date,
        authorized_date,
        amount,
        name: "Purchase",
      });

    // $100 spent in March against a $900 balance today: February held $1000,
    // March holds what is left. The spend is keyed to the month BEFORE its
    // own, which is what makes the backward walk land on end-of-month values.
    test("a spend raises every month before it by what was spent", () => {
      const balanceData = depositoryBalances([spend("2022-03-10", 100)]);
      expect(balanceData.get(DEPOSITORY_ID, new Date("2022-02-15"))).toBeCloseTo(1000, 2);
      expect(balanceData.get(DEPOSITORY_ID, new Date("2022-03-15"))).toBeCloseTo(900, 2);
    });

    // `authorized_date` is when the money actually moved; `date` can post days
    // later and fall in the next month entirely.
    test("authorized_date wins over the posting date when both are present", () => {
      const balanceData = depositoryBalances([spend("2022-04-02", 100, "2022-03-28")]);
      expect(balanceData.get(DEPOSITORY_ID, new Date("2022-02-15"))).toBeCloseTo(1000, 2);
      expect(balanceData.get(DEPOSITORY_ID, new Date("2022-03-15"))).toBeCloseTo(900, 2);
    });
  });

  // For liabilities (Credit, Loan), Plaid reports positive amounts for
  // charges/increases in debt and negative amounts for payments. Stepping back
  // across a charge lowers the prior balance; stepping back across a payment
  // raises it.
  describe("the liability path subtracts transaction amounts", () => {
    const LIABILITY_ID = "liab1";

    const liabilityBalances = (type: AccountType.Credit | AccountType.Loan, current: number, txns: Transaction[]) =>
      getBalanceData(
        new AccountDictionary([
          [
            LIABILITY_ID,
            new Account({
              account_id: LIABILITY_ID,
              type,
              balances: {
                current,
                available: null,
                limit: null,
                iso_currency_code: "USD",
                unofficial_currency_code: null,
              },
            }),
          ],
        ]),
        new AccountSnapshotDictionary(),
        new HoldingSnapshotDictionary(),
        new TransactionDictionary(txns.map((t) => [t.id, t])),
        new InvestmentTransactionDictionary(),
      );

    const txn = (id: string, date: string, amount: number) =>
      new Transaction({
        transaction_id: id,
        account_id: LIABILITY_ID,
        date,
        amount,
        name: "Entry",
      });

    test("a credit card charge lowers every month before it", () => {
      const balanceData = liabilityBalances(AccountType.Credit, 1000, [
        txn("c1", "2022-03-10", 300),
      ]);
      expect(balanceData.get(LIABILITY_ID, new Date("2022-02-15"))).toBeCloseTo(700, 2);
      expect(balanceData.get(LIABILITY_ID, new Date("2022-03-15"))).toBeCloseTo(1000, 2);
    });

    test("a credit card payment raises every month before it", () => {
      const balanceData = liabilityBalances(AccountType.Credit, 1000, [
        txn("c1", "2022-03-10", -400),
      ]);
      expect(balanceData.get(LIABILITY_ID, new Date("2022-02-15"))).toBeCloseTo(1400, 2);
      expect(balanceData.get(LIABILITY_ID, new Date("2022-03-15"))).toBeCloseTo(1000, 2);
    });

    test("a loan account inverts charges and payments across multiple months", () => {
      const balanceData = liabilityBalances(AccountType.Loan, 10000, [
        txn("l1", "2022-03-15", -500),
        txn("l2", "2022-02-15", 200),
      ]);
      expect(balanceData.get(LIABILITY_ID, new Date("2022-01-15"))).toBeCloseTo(10300, 2);
      expect(balanceData.get(LIABILITY_ID, new Date("2022-02-15"))).toBeCloseTo(10500, 2);
      expect(balanceData.get(LIABILITY_ID, new Date("2022-03-15"))).toBeCloseTo(10000, 2);
    });
  });
});
describe("isLiabilityAccount", () => {
  test("credit and loan are liabilities", () => {
    expect(isLiabilityAccount(AccountType.Credit)).toBe(true);
    expect(isLiabilityAccount(AccountType.Loan)).toBe(true);
  });

  test("depository, investment, brokerage and other are not", () => {
    const nonLiabilities = [
      AccountType.Depository,
      AccountType.Investment,
      AccountType.Brokerage,
      AccountType.Other,
    ].map(isLiabilityAccount);
    expect(nonLiabilities).toEqual([false, false, false, false]);
  });
});

describe("holding snapshot balance carry-forward", () => {
  const ACCOUNT_ID = "inv1";
  const OTHER_ACCOUNT_ID = "inv2";

  const makeAccount = (accountId = ACCOUNT_ID, current: number | null = null) =>
    new Account({
      account_id: accountId,
      type: AccountType.Investment,
      balances: {
        current: current as number,
        available: 0,
        limit: null,
        iso_currency_code: "USD",
        unofficial_currency_code: null,
      },
    });

  const holdingSnap = (
    id: string,
    date: string,
    securityId: string,
    institutionValue: number | null | undefined,
    accountId = ACCOUNT_ID,
  ) =>
    new HoldingSnapshot({
      snapshot: { snapshot_id: id, date },
      holding: {
        account_id: accountId,
        security_id: securityId,
        holding_id: `${accountId}_${securityId}`,
        quantity: institutionValue === 0 ? 0 : 1,
        institution_price: 0,
        institution_price_as_of: null,
        institution_value: institutionValue as number,
        cost_basis: null,
        iso_currency_code: "USD",
        unofficial_currency_code: null,
      },
    });

  const accountSnap = (id: string, date: string, current: number, accountId = ACCOUNT_ID) =>
    new AccountSnapshot({
      snapshot: { snapshot_id: id, date },
      account: {
        account_id: accountId,
        type: AccountType.Investment,
        balances: {
          current,
          available: 0,
          limit: null,
          iso_currency_code: "USD",
          unofficial_currency_code: null,
        },
      },
    });

  const buyTxn = (id: string, date: string, securityId: string, quantity: number, price: number) =>
    new InvestmentTransaction({
      investment_transaction_id: id,
      account_id: ACCOUNT_ID,
      security_id: securityId,
      date,
      name: "Buy",
      quantity,
      amount: quantity * price,
      price,
      type: InvestmentTransactionType.Buy,
      subtype: InvestmentTransactionSubtype.Buy,
    });

  const balancesFor = ({
    accounts = [makeAccount()],
    accountSnapshots = [] as AccountSnapshot[],
    holdingSnapshots = [] as HoldingSnapshot[],
    investmentTransactions = [] as InvestmentTransaction[],
  }) =>
    getBalanceData(
      new AccountDictionary(accounts.map((a) => [a.id, a])),
      new AccountSnapshotDictionary(accountSnapshots.map((s) => [s.id, s])),
      new HoldingSnapshotDictionary(holdingSnapshots.map((s) => [s.id, s])),
      new TransactionDictionary(),
      new InvestmentTransactionDictionary(investmentTransactions.map((t) => [t.id, t])),
    );

  const at = (balanceData: BalanceData, yearMonth: string, accountId = ACCOUNT_ID) =>
    balanceData.get(accountId, new Date(`${yearMonth}-15`));

  test("single holding update carries unsnapshotted holdings forward across months regardless of input order", () => {
    const balanceData = balancesFor({
      holdingSnapshots: [
        // Deliberately inserted in reverse chronological order.
        holdingSnap("h-jun-2", "2025-06-15", "sec2", 450),
        holdingSnap("h-feb-1", "2025-02-15", "sec1", 650),
        holdingSnap("h-jan-1", "2025-01-15", "sec1", 600),
        holdingSnap("h-jan-2", "2025-01-15", "sec2", 400),
      ],
    });

    expect(at(balanceData, "2025-01")).toBe(1000);
    expect(at(balanceData, "2025-02")).toBe(1050);
    expect(at(balanceData, "2025-03")).toBe(1050);
    expect(at(balanceData, "2025-04")).toBe(1050);
    expect(at(balanceData, "2025-05")).toBe(1050);
    expect(at(balanceData, "2025-06")).toBe(1100);
  });

  test("adding a new holding adds to prior holdings without dropping earlier months", () => {
    const balanceData = balancesFor({
      holdingSnapshots: [
        holdingSnap("h-jan-1", "2025-01-15", "sec1", 600),
        holdingSnap("h-jan-2", "2025-01-15", "sec2", 400),
        holdingSnap("h-feb-3", "2025-02-15", "sec3", 250),
      ],
    });

    expect(at(balanceData, "2025-01")).toBe(1000);
    expect(at(balanceData, "2025-02")).toBe(1250);
  });

  test("null institution_value with no prior snapshot defers the month while retaining valid siblings for later months", () => {
    const balanceData = balancesFor({
      accountSnapshots: [accountSnap("a-jan", "2025-01-15", 1000)],
      holdingSnapshots: [
        holdingSnap("h-feb-1", "2025-02-15", "sec1", 300),
        holdingSnap("h-feb-2", "2025-02-15", "sec2", null),
        holdingSnap("h-mar-2", "2025-03-15", "sec2", 750),
      ],
    });

    expect(at(balanceData, "2025-01")).toBe(1000);
    expect(at(balanceData, "2025-02")).toBe(1000);
    expect(at(balanceData, "2025-03")).toBe(1050);
  });

  test("undefined and NaN institution_value with no prior snapshot fall back to the transaction tier", () => {
    const withUndefined = balancesFor({
      investmentTransactions: [
        buyTxn("t1", "2025-01-10", "sec1", 10, 50),
        buyTxn("t2", "2025-02-10", "sec2", 10, 50),
      ],
      holdingSnapshots: [
        holdingSnap("h-feb-1", "2025-02-15", "sec1", 400),
        holdingSnap("h-feb-2", "2025-02-15", "sec2", undefined),
      ],
    });
    expect(at(withUndefined, "2025-02")).toBe(1000);

    const withNaN = balancesFor({
      investmentTransactions: [
        buyTxn("t1", "2025-01-10", "sec1", 10, 50),
        buyTxn("t2", "2025-02-10", "sec2", 10, 50),
      ],
      holdingSnapshots: [
        holdingSnap("h-feb-1", "2025-02-15", "sec1", 400),
        holdingSnap("h-feb-2", "2025-02-15", "sec2", Number.NaN),
      ],
    });
    expect(at(withNaN, "2025-02")).toBe(1000);
  });

  test("null, undefined, and NaN values do not overwrite a prior valid snapshot or a same-month earlier valid snapshot", () => {
    const balanceData = balancesFor({
      holdingSnapshots: [
        holdingSnap("h-jan-1", "2025-01-15", "sec1", 600),
        holdingSnap("h-jan-2", "2025-01-15", "sec2", 400),
        holdingSnap("h-feb-1", "2025-02-15", "sec1", null),
        holdingSnap("h-feb-2", "2025-02-15", "sec2", 450),
        holdingSnap("h-mar-1-ok", "2025-03-05", "sec1", 700),
        holdingSnap("h-mar-1-null", "2025-03-20", "sec1", null),
        holdingSnap("h-apr-1-undef", "2025-04-15", "sec1", undefined),
        holdingSnap("h-may-1-nan", "2025-05-15", "sec1", Number.NaN),
      ],
    });

    expect(at(balanceData, "2025-01")).toBe(1000);
    expect(at(balanceData, "2025-02")).toBe(1050);
    expect(at(balanceData, "2025-03")).toBe(1150);
    expect(at(balanceData, "2025-04")).toBe(1150);
    expect(at(balanceData, "2025-05")).toBe(1150);
  });

  test("explicit zero institution_value updates sold holdings instead of carrying forward stale value", () => {
    const partialExit = balancesFor({
      holdingSnapshots: [
        holdingSnap("h-jan-1", "2025-01-15", "sec1", 600),
        holdingSnap("h-jan-2", "2025-01-15", "sec2", 400),
        holdingSnap("h-feb-1", "2025-02-15", "sec1", 0),
        holdingSnap("h-mar-2", "2025-03-15", "sec2", 450),
      ],
    });
    expect(at(partialExit, "2025-01")).toBe(1000);
    expect(at(partialExit, "2025-02")).toBe(400);
    expect(at(partialExit, "2025-03")).toBe(450);

    const fullExit = balancesFor({
      holdingSnapshots: [
        holdingSnap("h-jan-1", "2025-01-15", "sec1", 600),
        holdingSnap("h-feb-1", "2025-02-15", "sec1", 0),
      ],
    });
    expect(at(fullExit, "2025-01")).toBe(600);
    expect(at(fullExit, "2025-02")).toBe(0);
  });

  test("full holding snapshot coverage replaces transactions while account snapshots still take precedence", () => {
    const balanceData = balancesFor({
      investmentTransactions: [
        buyTxn("t1", "2025-01-10", "sec1", 10, 50),
        buyTxn("t2", "2025-01-15", "sec2", 10, 50),
      ],
      accountSnapshots: [accountSnap("a-feb", "2025-02-20", 1300)],
      holdingSnapshots: [
        holdingSnap("h-jan-1", "2025-01-15", "sec1", 600),
        holdingSnap("h-jan-2", "2025-01-15", "sec2", 550),
        holdingSnap("h-feb-1", "2025-02-15", "sec1", 650),
        holdingSnap("h-mar-2", "2025-03-15", "sec2", 600),
      ],
    });

    expect(at(balanceData, "2025-01")).toBe(1150);
    expect(at(balanceData, "2025-02")).toBe(1300);
    expect(at(balanceData, "2025-03")).toBe(1250);
  });

  test("carry-forward and unvalued deferral are isolated per account", () => {
    const balanceData = balancesFor({
      accounts: [makeAccount(ACCOUNT_ID), makeAccount(OTHER_ACCOUNT_ID)],
      holdingSnapshots: [
        holdingSnap("h-a-jan", "2025-01-15", "sec1", 600, ACCOUNT_ID),
        holdingSnap("h-a-feb", "2025-02-15", "sec2", null, ACCOUNT_ID),
        holdingSnap("h-b-jan", "2025-01-15", "sec1", 200, OTHER_ACCOUNT_ID),
        holdingSnap("h-b-feb", "2025-02-15", "sec1", 250, OTHER_ACCOUNT_ID),
      ],
    });

    expect(at(balanceData, "2025-01", ACCOUNT_ID)).toBe(600);
    expect(at(balanceData, "2025-02", ACCOUNT_ID)).toBe(600);
    expect(at(balanceData, "2025-01", OTHER_ACCOUNT_ID)).toBe(200);
    expect(at(balanceData, "2025-02", OTHER_ACCOUNT_ID)).toBe(250);
  });
});
