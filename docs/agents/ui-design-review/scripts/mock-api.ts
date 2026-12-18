/**
 * A mock of the budget app's HTTP API, for looking at the client with
 * realistic, made-up data and no database. State is in memory and resets on
 * restart.
 *
 *   MOCK_API_PORT=3105 bun mock-api.ts
 *
 * The port defaults to 3005, the one vite.config.ts proxies /api to. Pair a
 * different port with vite.mock.config.ts, which reads the same variable.
 *
 * Data, all made up:
 * - six budgets: synced, roll-over, hand-set totals that differ from their
 *   sections, income, a single period, unlimited; one long category name;
 * - eleven accounts at three institutions plus manual ones: checking,
 *   savings, cash, brokerage, 401(k), a loan, credit cards, an archived card
 *   and a hidden duplicate;
 * - 15 months of transactions from a seeded RNG, so screenshots repeat, plus
 *   one transaction in each state: unsorted, suggested category, split, long
 *   names, income, manual, confirmed and suggested recurring, confirmed,
 *   suggested and unpaired transfer.
 * Charts, snapshots and holdings answer an empty list; add rows to a copy of
 * this file when a page needs them.
 */

type Json = Record<string, unknown>;

const ok = (body?: unknown) =>
  new Response(JSON.stringify({ status: "success", body }), {
    headers: { "Content-Type": "application/json" },
  });

const pad = (n: number) => String(n).padStart(2, "0");
const ymd = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
const monthStart = (y: number, m: number) => `${y}-${pad(m)}-01`;

let seq = 0;
const id = (p: string) => `${p}-${String(++seq).padStart(4, "0")}`;

// ---------- budgets ----------
const budgets: Json[] = [];
const sections: Json[] = [];
const categories: Json[] = [];

/** Periods every member of a family shares: [active_from | undefined, ...]. */
type Plan = {
  name: string;
  income?: boolean;
  infinite?: boolean;
  rollOver?: string;
  synced?: boolean;
  periods: (string | undefined)[];
  sections: {
    name: string;
    categories: { name: string; amounts: number[]; spend?: [number, number] }[];
    amounts?: number[];
  }[];
  amounts?: number[];
};

const cap = (month: number, active_from: string | undefined, is_synced = false) => ({
  capacity_id: crypto.randomUUID(),
  month,
  ...(active_from ? { active_from: `${active_from}T00:00:00.000Z` } : {}),
  is_synced,
});

const MAX_FLOAT = 3.402823567e38;

const plans: Plan[] = [
  {
    name: "Living Expenses",
    synced: true,
    periods: [undefined, "2026-03-01", "2026-09-01"],
    sections: [
      {
        name: "Housing",
        categories: [
          { name: "Rent", amounts: [1800, 1900, 1900], spend: [1900, 1900] },
          { name: "Utilities", amounts: [150, 160, 180], spend: [120, 210] },
          { name: "Internet & Phone", amounts: [110, 110, 120], spend: [110, 125] },
          { name: "Home Maintenance & Repairs", amounts: [80, 80, 100], spend: [0, 150] },
        ],
      },
      {
        name: "Food",
        categories: [
          { name: "Groceries", amounts: [550, 600, 650], spend: [380, 720] },
          { name: "Dining Out", amounts: [250, 250, 300], spend: [120, 420] },
          { name: "Coffee", amounts: [40, 40, 50], spend: [25, 65] },
        ],
      },
      {
        name: "Transportation",
        categories: [
          { name: "Gas", amounts: [180, 200, 200], spend: [110, 230] },
          { name: "Transit", amounts: [60, 60, 80], spend: [30, 90] },
          { name: "Parking", amounts: [40, 40, 40], spend: [0, 60] },
        ],
      },
    ],
  },
  {
    name: "Fun & Travel",
    rollOver: "2026-01-01",
    periods: [undefined, "2026-06-01"],
    amounts: [600, 650],
    sections: [
      {
        name: "Entertainment",
        amounts: [200, 250],
        categories: [
          { name: "Streaming", amounts: [45, 55], spend: [45, 55] },
          { name: "Concerts & Events", amounts: [155, 195], spend: [0, 260] },
        ],
      },
      {
        name: "Travel",
        amounts: [300, 400],
        categories: [
          { name: "Flights", amounts: [180, 250], spend: [0, 520] },
          { name: "Lodging", amounts: [120, 150], spend: [0, 300] },
        ],
      },
    ],
  },
  {
    name: "Income",
    income: true,
    synced: true,
    periods: [undefined, "2026-04-01"],
    sections: [
      {
        name: "Salary",
        categories: [{ name: "Paycheck", amounts: [6800, 7200], spend: [7200, 7200] }],
      },
      {
        name: "Other Income",
        categories: [
          { name: "Freelance", amounts: [400, 500], spend: [0, 900] },
          { name: "Interest", amounts: [30, 30], spend: [20, 40] },
        ],
      },
    ],
  },
  {
    name: "Baby Fund",
    periods: [undefined, "2026-02-01"],
    amounts: [2000, 4000],
    sections: [
      {
        name: "Childcare",
        categories: [
          { name: "Daycare", amounts: [1200, 1500], spend: [1500, 1500] },
          { name: "Babysitting", amounts: [500, 500], spend: [200, 600] },
        ],
      },
      {
        name: "Supplies",
        categories: [
          { name: "Diapers", amounts: [800, 800], spend: [600, 900] },
          { name: "Formula", amounts: [700, 700], spend: [650, 720] },
          { name: "Clothes", amounts: [500, 500], spend: [100, 400] },
        ],
      },
    ],
  },
  {
    name: "Health",
    periods: [undefined],
    amounts: [300],
    sections: [
      {
        name: "Medical",
        amounts: [300],
        categories: [
          { name: "Pharmacy", amounts: [60], spend: [0, 80] },
          { name: "Doctor Visits", amounts: [240], spend: [0, 250] },
        ],
      },
    ],
  },
  {
    name: "Shopping",
    infinite: true,
    periods: [undefined],
    sections: [
      {
        name: "Retail",
        categories: [
          { name: "Clothing", amounts: [0], spend: [0, 180] },
          { name: "Household", amounts: [0], spend: [20, 120] },
        ],
      },
    ],
  },
];

type CatRef = { category_id: string; budget_id: string; spend: [number, number]; income: boolean };
const catRefs: CatRef[] = [];

for (const plan of plans) {
  const sign = plan.income ? -1 : 1;
  const budget_id = id("budget");
  const amountFor = (amounts: number[] | undefined, i: number, fallback: number) =>
    plan.infinite ? sign * MAX_FLOAT : sign * (amounts?.[i] ?? fallback);

  const sectionTotals = plan.sections.map((s) =>
    plan.periods.map((_, i) => s.categories.reduce((sum, c) => sum + c.amounts[i], 0)),
  );
  const budgetTotals = plan.periods.map((_, i) => sectionTotals.reduce((sum, s) => sum + s[i], 0));

  budgets.push({
    budget_id,
    name: plan.name,
    iso_currency_code: "USD",
    roll_over: !!plan.rollOver,
    ...(plan.rollOver ? { roll_over_start_date: `${plan.rollOver}T00:00:00.000Z` } : {}),
    capacities: plan.periods.map((p, i) =>
      cap(amountFor(plan.amounts, i, budgetTotals[i]), p, !!plan.synced),
    ),
  });

  plan.sections.forEach((s, si) => {
    const section_id = id("section");
    sections.push({
      section_id,
      budget_id,
      name: s.name,
      roll_over: false,
      capacities: plan.periods.map((p, i) =>
        cap(amountFor(s.amounts, i, sectionTotals[si][i]), p, !!plan.synced),
      ),
    });
    s.categories.forEach((c) => {
      const category_id = id("category");
      categories.push({
        category_id,
        section_id,
        name: c.name,
        roll_over: false,
        capacities: plan.periods.map((p, i) => cap(amountFor(c.amounts, i, 0), p)),
      });
      catRefs.push({
        category_id,
        budget_id,
        spend: c.spend ?? [0, 100],
        income: !!plan.income,
      });
    });
  });
}

// ---------- accounts ----------
// Three institutions (Plaid, SimpleFIN, an investment broker) plus manual
// accounts; every account type the Accounts page treats differently; a long
// name, an archived card and a hidden duplicate.
const item_id = "item-1";
const item = (
  item_id: string,
  institution_id: string | null,
  provider: string,
  products: string[],
) => ({
  item_id,
  institution_id,
  available_products: products,
  provider,
  status: "ok",
});
const items = [
  item(item_id, "ins_1", "plaid", ["transactions"]),
  item("item-2", "ins_2", "simple_fin", ["transactions"]),
  item("item-3", "ins_3", "plaid", ["investments"]),
  item("item-manual", null, "manual", []),
];
const livingBudgetId = budgets[0].budget_id as string;
const acct = (
  account_id: string,
  mask: string | null,
  name: string,
  [type, subtype]: [string, string],
  [item, institution_id]: [string, string | null],
  [current, available, limit = null]: [number, number | null, (number | null)?],
  extra: Json = {},
) => ({
  account_id,
  balances: { available, current, limit, iso_currency_code: "USD", unofficial_currency_code: null },
  mask,
  name,
  official_name: name,
  type,
  subtype,
  institution_id,
  item_id: item,
  custom_name: "",
  hide: false,
  archived: false,
  label: { budget_id: livingBudgetId },
  graphOptions: { useSnapshots: true, useHoldingSnapshots: true, useTransactions: true },
  ...extra,
});
const bank: [string, string] = [item_id, "ins_1"];
const union: [string, string] = ["item-2", "ins_2"];
const manual: [string, null] = ["item-manual", null];
const accounts = [
  acct("acc-checking", "1234", "Everyday Checking", ["depository", "checking"], bank, [8200, 8200]),
  acct(
    "acc-savings",
    "5521",
    "High-Yield Savings",
    ["depository", "savings"],
    union,
    [24500, 24500],
  ),
  acct(
    "acc-joint",
    "7788",
    "Joint Household Bills Checking",
    ["depository", "checking"],
    bank,
    [3120, 3040],
  ),
  acct("acc-cash", null, "Cash Wallet", ["depository", "cash"], manual, [140, 140]),
  acct(
    "acc-brokerage",
    "3301",
    "Individual Brokerage",
    ["investment", "brokerage"],
    ["item-3", "ins_3"],
    [41380, 2150],
  ),
  acct("acc-401k", null, "401(k) Retirement Plan", ["investment", "401k"], manual, [68900, null]),
  acct("acc-carloan", "0042", "Auto Loan", ["loan", "auto"], union, [12400, null]),
  acct("acc-credit", "9876", "Rewards Card", ["credit", "credit card"], bank, [1900, 3100, 5000]),
  acct("acc-travel", "4410", "Travel Card", ["credit", "credit card"], union, [420, 9580, 10000]),
  acct(
    "acc-storecard",
    "2207",
    "Old Store Card",
    ["credit", "credit card"],
    bank,
    [0, 1500, 1500],
    {
      archived: true,
    },
  ),
  acct("acc-dup", "1234", "Everyday Checking", ["depository", "checking"], bank, [8200, 8200], {
    hide: true,
  }),
];

// ---------- transactions ----------
// Deterministic pseudo-random so screenshots are stable.
let rngState = 42;
const rand = () => {
  rngState = (rngState * 1103515245 + 12345) & 0x7fffffff;
  return rngState / 0x7fffffff;
};

const transactions: Json[] = [];
const today = new Date();
const makeTx = (
  date: Date,
  amount: number,
  name: string,
  label: Json,
  account_id = "acc-credit",
) => {
  const transaction_id = id("tx");
  transactions.push({
    transaction_id,
    account_id,
    name,
    merchant_name: name,
    amount: Math.round(amount * 100) / 100,
    iso_currency_code: "USD",
    unofficial_currency_code: null,
    date: ymd(date),
    authorized_date: ymd(date),
    authorized_datetime: null,
    datetime: null,
    pending: false,
    pending_transaction_id: null,
    category_id: null,
    category: null,
    location: {},
    payment_meta: {},
    account_owner: null,
    payment_channel: "in store",
    transaction_code: null,
    label,
    is_deleted: false,
    source: "plaid",
  });
};

const categoryName = new Map(categories.map((c) => [c.category_id as string, c.name as string]));

for (let back = 14; back >= 0; back--) {
  const y = today.getFullYear();
  const m = today.getMonth() - back;
  const first = new Date(y, m, 1);
  const lastDay = back === 0 ? today.getDate() : new Date(y, m + 1, 0).getDate();
  // Current month is partial: scale spend by how far into the month we are.
  const progress = back === 0 ? today.getDate() / new Date(y, m + 1, 0).getDate() : 1;
  for (const ref of catRefs) {
    const [lo, hi] = ref.spend;
    const total = (lo + (hi - lo) * rand()) * progress;
    if (total <= 0) continue;
    const pieces = total > 400 ? 1 : 1 + Math.floor(rand() * 3);
    for (let i = 0; i < pieces; i++) {
      const day = 1 + Math.floor(rand() * Math.max(lastDay - 1, 1));
      const date = new Date(first.getFullYear(), first.getMonth(), day);
      const amount = (total / pieces) * (ref.income ? -1 : 1);
      makeTx(
        date,
        amount,
        categoryName.get(ref.category_id) ?? "Purchase",
        {
          budget_id: ref.budget_id,
          category_id: ref.category_id,
          category_confidence: 1,
        },
        ref.income ? "acc-checking" : "acc-credit",
      );
    }
  }
}
// A few unsorted ones this month.
for (const [name, amount] of [
  ["Corner Market", 42.18],
  ["Hardware Store", 63.5],
  ["Online Order", 27.99],
] as const) {
  makeTx(
    new Date(today.getFullYear(), today.getMonth(), Math.max(today.getDate() - 3, 1)),
    amount,
    name,
    {
      budget_id: livingBudgetId,
      category_id: null,
      category_confidence: null,
    },
  );
}

// ---------- balance history for the other accounts ----------
// Plaid signs money leaving an account as positive, so deposits are negative.
{
  const none = { budget_id: null, category_id: null, category_confidence: null };
  for (let back = 14; back >= 0; back--) {
    const d = new Date(today.getFullYear(), today.getMonth() - back, 15);
    if (d > today) continue;
    makeTx(d, -(600 + rand() * 500), "Transfer to Savings", none, "acc-savings");
    makeTx(d, 900 + rand() * 300 - (back % 3 === 0 ? 1600 : 0), "Shared Bills", none, "acc-joint");
    makeTx(
      d,
      -(800 + rand() * 2400) + (back % 4 === 1 ? 2600 : 0),
      "Market Change",
      none,
      "acc-brokerage",
    );
    makeTx(d, -(1100 + rand() * 900), "Payroll Contribution", none, "acc-401k");
    makeTx(d, 310, "Auto Loan Payment", none, "acc-carloan");
    if (back % 2 === 0) makeTx(d, 120 + rand() * 300, "Airline", none, "acc-travel");
    // Cards and bills are paid from checking, so its balance swings around a
    // level instead of climbing with every paycheck.
    const out = new Date(today.getFullYear(), today.getMonth() - back, 3);
    if (out <= today)
      makeTx(out, 7000 + rand() * 1400, "Card Payment & Bills", none, "acc-checking");
  }
  // The Rewards Card is paid in full at each month's end.
  const byMonth = new Map<string, number>();
  for (const t of transactions) {
    if (t.account_id !== "acc-credit") continue;
    const key = (t.date as string).slice(0, 7);
    byMonth.set(key, (byMonth.get(key) ?? 0) + (t.amount as number));
  }
  for (const [key, sum] of byMonth) {
    const [y, m] = key.split("-").map(Number);
    const end = new Date(y, m, 0);
    if (end < today) makeTx(end, -sum, "Payment, Thank You", none, "acc-credit");
  }
}

// ---------- crafted rows: one of each state a transaction can be in ----------
const catByName = (n: string) => categories.find((c) => c.name === n)!;
const labelFor = (n: string, confidence: number | null = 1) => {
  const c = catByName(n);
  const s = sections.find((x) => x.section_id === c.section_id)!;
  return { budget_id: s.budget_id, category_id: c.category_id, category_confidence: confidence };
};
const unlabeled = { budget_id: null, category_id: null, category_confidence: null };
const daysAgo = (n: number) => new Date(today.getFullYear(), today.getMonth(), today.getDate() - n);
const monthsAgo = (n: number, day: number) =>
  new Date(today.getFullYear(), today.getMonth() - n, day);
const byId = new Map<string, Json>();
const craft = (
  transaction_id: string,
  r: {
    date: Date;
    amount: number;
    merchant_name: string | null;
    name: string;
    account_id?: string;
    label: Json;
    location?: Json;
    source?: string;
  },
) => {
  const row: Json = {
    transaction_id,
    account_id: r.account_id ?? "acc-credit",
    name: r.name,
    merchant_name: r.merchant_name,
    amount: r.amount,
    iso_currency_code: "USD",
    unofficial_currency_code: null,
    date: ymd(r.date),
    authorized_date: ymd(r.date),
    authorized_datetime: null,
    datetime: null,
    pending: false,
    pending_transaction_id: null,
    category_id: null,
    category: null,
    location: r.location ?? {},
    payment_meta: {},
    account_owner: null,
    payment_channel: "in store",
    transaction_code: null,
    label: r.label,
    is_deleted: false,
    source: r.source ?? "plaid",
  };
  transactions.push(row);
  byId.set(transaction_id, row);
  return row;
};
const oakland = { city: "Oakland", region: "CA", country: "US" };

// Categorized, with a location.
craft("tx-tj", {
  date: daysAgo(2),
  amount: 86.42,
  merchant_name: "Trader Joe's",
  name: "TRADER JOE'S #138 OAKLAND CA",
  label: labelFor("Groceries"),
  location: oakland,
});
// A suggested category: the engine's guess, confidence below 1.
craft("tx-philz", {
  date: daysAgo(1),
  amount: 6.25,
  merchant_name: "Philz Coffee",
  name: "PHILZ COFFEE TEMESCAL OAKLAND CA",
  label: labelFor("Coffee", 0.72),
  location: oakland,
});
// The long category name.
craft("tx-ace", {
  date: daysAgo(1),
  amount: 142.6,
  merchant_name: "Ace Hardware",
  name: "ACE HARDWARE 4521 BERKELEY CA",
  label: labelFor("Home Maintenance & Repairs"),
  location: { city: "Berkeley", region: "CA", country: "US" },
});
// Split three ways: two splits plus what is left on the charge.
craft("tx-costco", {
  date: daysAgo(4),
  amount: 284.37,
  merchant_name: "Costco",
  name: "COSTCO WHSE #0482 RICHMOND CA",
  label: labelFor("Groceries"),
  location: { city: "Richmond", region: "CA", country: "US" },
});
const splitTransactions: Json[] = [
  ["split-1", 60, "Household"],
  ["split-2", 45, "Clothing"],
].map(([split_transaction_id, amount, category]) => ({
  split_transaction_id,
  transaction_id: "tx-costco",
  account_id: "acc-credit",
  amount,
  date: ymd(daysAgo(4)),
  custom_name: "",
  label: labelFor(category as string),
  is_deleted: false,
}));
// A long merchant and raw bank name.
craft("tx-long", {
  date: daysAgo(3),
  amount: 18.75,
  merchant_name: "Sweetgreen Union Square Seasonal Salad Kitchen",
  name: "SQ *SWEETGREEN UNION SQUARE SEASONAL SALAD KITCHEN SAN FRANCISCO CA",
  label: labelFor("Dining Out"),
  location: { city: "San Francisco", region: "CA", country: "US" },
});
// Income.
craft("tx-pay", {
  date: daysAgo(4),
  amount: -3600,
  merchant_name: "Acme Corp",
  name: "ACME CORP PAYROLL PPD ID: 9912",
  account_id: "acc-checking",
  label: labelFor("Paycheck"),
});
// Entered by hand, in cash.
craft("tx-manual", {
  date: daysAgo(2),
  amount: 24,
  merchant_name: null,
  name: "Farmers Market",
  account_id: "acc-cash",
  label: labelFor("Groceries"),
  source: "manual",
});

// Recurring: Netflix confirmed (six charges), Spotify suggested (four).
const series = (
  key: string,
  count: number,
  day: number,
  amount: number,
  merchant: string,
  raw: string,
) =>
  Array.from({ length: count }, (_, i) => {
    const back = count - 1 - i;
    const tid = back === 0 ? `tx-${key}` : `tx-${key}-${back}`;
    craft(tid, {
      date: monthsAgo(back, day),
      amount,
      merchant_name: merchant,
      name: raw,
      label: labelFor("Streaming"),
    });
    return byId.get(tid)!;
  });
const streaming = labelFor("Streaming");
const recurrings: Json[] = [
  {
    recurring_id: "rec-netflix",
    merchant_key: "netflix",
    merchant_name: "Netflix",
    cadence: "monthly",
    is_income: false,
    status: "confirmed",
    transactions: series("netflix", 6, 9, 15.49, "Netflix", "NETFLIX.COM 866-579-7172 CA"),
    label: { budget_id: streaming.budget_id, category_id: streaming.category_id },
    splits: [],
    updated: new Date().toISOString(),
  },
  {
    recurring_id: "rec-spotify",
    merchant_key: "spotify",
    merchant_name: "Spotify",
    cadence: "monthly",
    is_income: false,
    status: "suggested",
    transactions: series("spotify", 4, 14, 11.99, "Spotify", "SPOTIFY USA 877-778-1161 NY"),
    label: { budget_id: null, category_id: null },
    splits: [],
    updated: new Date().toISOString(),
  },
];

// Transfers: a suggested card payment, a confirmed move to savings, and an
// unpaired one the "Mark as Transfer" picker can find.
const leg = (id: string, back: number, amount: number, name: string, account_id: string) =>
  craft(id, {
    date: daysAgo(back),
    amount,
    merchant_name: null,
    name,
    account_id,
    label: unlabeled,
  });
const transfers: Json[] = [
  {
    pair_id: "pair-cardpay",
    status: "suggested",
    transactions: [
      leg("tx-cardpay-out", 3, 1250, "AUTOPAY RWDS CARD PMT XXXX9876", "acc-checking"),
      leg("tx-cardpay-in", 2, -1250, "PAYMENT - THANK YOU", "acc-credit"),
    ],
    updated: new Date().toISOString(),
  },
  {
    pair_id: "pair-savings",
    status: "confirmed",
    transactions: [
      leg("tx-conf-out", 9, 300, "ONLINE TRANSFER TO SAV XXXX5521", "acc-checking"),
      leg("tx-conf-in", 9, -300, "ONLINE TRANSFER FROM CHK XXXX1234", "acc-savings"),
    ],
    updated: new Date().toISOString(),
  },
];
leg("tx-sav-out", 5, 500, "ONLINE TRANSFER TO SAV XXXX5521", "acc-checking");
leg("tx-sav-in", 5, -500, "ONLINE TRANSFER FROM CHK XXXX1234", "acc-savings");

// ---------- server ----------
const user = { user_id: "user-1", username: "demo" };

const json = async (req: Request) => {
  try {
    return (await req.json()) as Json;
  } catch {
    return {};
  }
};

const upsert = (list: Json[], key: string, row: Json) => {
  const i = list.findIndex((r) => r[key] === row[key]);
  if (i >= 0) list[i] = { ...list[i], ...row };
  else list.push(row);
};

const port = Number(process.env.MOCK_API_PORT) || 3005;

Bun.serve({
  port,
  idleTimeout: 0,
  async fetch(req) {
    const url = new URL(req.url);
    const path = url.pathname;
    const method = req.method;

    if (path === "/api/events") {
      const stream = new ReadableStream({
        start(controller) {
          controller.enqueue(new TextEncoder().encode(": ok\n\n"));
        },
      });
      return new Response(stream, {
        headers: { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" },
      });
    }

    switch (`${method} ${path}`) {
      case "GET /api/login":
        return ok({ user, app: { version: "mock" }, sso: { enabled: false, localLogin: true } });
      case "POST /api/login":
        return ok(user);
      case "GET /api/accounts":
        return ok({ items, accounts, holdings: [] });
      case "GET /api/transactions":
        return ok({ transactions, investmentTransactions: [] });
      case "GET /api/split-transactions":
        return ok(splitTransactions);
      case "GET /api/budgets":
        return ok({ budgets, sections, categories });
      case "GET /api/transfers":
        return ok(transfers);
      case "GET /api/recurrings":
        return ok(recurrings);
      case "GET /api/snapshots":
      case "GET /api/charts":
      case "GET /api/securities":
        return ok([]);
      case "GET /api/institutions":
        return ok(
          [
            ["ins_1", "Demo Bank"],
            ["ins_2", "Harbor Credit Union"],
            ["ins_3", "Northwind Investments"],
          ].map(([institution_id, name]) => ({
            institution_id,
            name,
            products: [],
            country_codes: ["US"],
            routing_numbers: [],
            oauth: false,
          })),
        );
      case "GET /api/inflation":
        return ok(null);
      case "GET /api/sharing":
        return ok({ members: [], invitations: [] });
      case "GET /api/new-budget": {
        const budget = {
          budget_id: id("budget"),
          name: "",
          iso_currency_code: "USD",
          roll_over: false,
          capacities: [cap(0, undefined)],
        };
        budgets.push(budget);
        return ok({ budget });
      }
      case "GET /api/new-section": {
        const parent = url.searchParams.get("parent") ?? "";
        const b = budgets.find((x) => x.budget_id === parent);
        const periods = ((b?.capacities as Json[]) ?? [{}]).map(
          (c) => c.active_from as string | undefined,
        );
        const section = {
          section_id: id("section"),
          budget_id: parent,
          name: "",
          roll_over: false,
          capacities: periods.map((p) => ({
            ...cap(0, undefined),
            ...(p ? { active_from: p } : {}),
          })),
        };
        sections.push(section);
        return ok({ section });
      }
      case "GET /api/new-category": {
        const parent = url.searchParams.get("parent") ?? "";
        const s = sections.find((x) => x.section_id === parent);
        const b = budgets.find((x) => x.budget_id === s?.budget_id);
        const periods = ((b?.capacities as Json[]) ?? [{}]).map(
          (c) => c.active_from as string | undefined,
        );
        const category = {
          category_id: id("category"),
          section_id: parent,
          name: "",
          roll_over: false,
          capacities: periods.map((p) => ({
            ...cap(0, undefined),
            ...(p ? { active_from: p } : {}),
          })),
        };
        categories.push(category);
        return ok({ category });
      }
      case "POST /api/budget":
        upsert(budgets, "budget_id", await json(req));
        return ok();
      case "POST /api/section":
        upsert(sections, "section_id", await json(req));
        return ok();
      case "POST /api/category":
        upsert(categories, "category_id", await json(req));
        return ok();
      case "DELETE /api/budget":
      case "DELETE /api/section":
      case "DELETE /api/category": {
        const key = path.slice(5);
        const list = key === "budget" ? budgets : key === "section" ? sections : categories;
        const rid = url.searchParams.get("id");
        const i = list.findIndex((r) => r[`${key}_id`] === rid);
        if (i >= 0) list.splice(i, 1);
        return ok();
      }
      case "POST /api/client-error":
        return ok();
    }
    if (method === "POST" || method === "DELETE") return ok();
    return ok([]);
  },
});

console.log(
  `mock api on :${port} — ${budgets.length} budgets, ${sections.length} sections, ${categories.length} categories, ${transactions.length} transactions`,
);
