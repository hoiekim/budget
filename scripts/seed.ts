/**
 * Idempotent mock-data seeder for automated UI and API testing.
 *
 * Requires `DATABASE_URL` pointing at a migrated `hoie-database` instance
 * (`budget-server migrate` or a booted `budget-server`). Seeds realistic
 * accounts, budgets/sections/categories, transactions, a transfer pair, a
 * confirmed recurring, holdings, and 30 days of snapshots for the `demo` user.
 *
 * Usage:
 *   DATABASE_URL=database://budget:pass@localhost:5454 bun run seed
 */
import {
  CalendarDate,
  Client,
  Decimal,
  Insert,
  Query,
  Timestamp,
  Uuid,
  col,
  configFromUrl,
  json,
  now,
} from "@hoie/database-client";

const hashPassword = (password: string): Promise<string> =>
  Bun.password.hash(new TextEncoder().encode(password).subarray(0, 72), {
    algorithm: "bcrypt",
    cost: 4,
  });

const dateDaysAgo = (daysAgo: number): CalendarDate => {
  const d = new Date(Date.now() - daysAgo * 86_400_000);
  return CalendarDate.fromYmd(d.getUTCFullYear(), d.getUTCMonth() + 1, d.getUTCDate());
};

const monthKey = (monthsAgo = 0): string => {
  const d = new Date();
  d.setUTCDate(1);
  d.setUTCMonth(d.getUTCMonth() - monthsAgo);
  return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
};

const ensureUser = async (client: Client, username: string, password: string): Promise<Uuid> => {
  const existing = await client.queryOpt(
    Query.table("users").whole().filter(col("username").eq(username))
  );
  if (existing) return existing.get("user_id") as Uuid;

  const inserted = await client.insert(
    Insert.into("users")
      .columns(["username", "password", "updated"])
      .values([username, await hashPassword(password), now()])
      .returning(["user_id"])
  );
  return inserted.one().get("user_id") as Uuid;
};

const IDS = {
  institution: "seed-inst-demo-bank",
  item: "seed-item-demo-manual",
  checking: "seed-acc-checking",
  savings: "seed-acc-savings",
  card: "seed-acc-credit-card",
  brokerage: "seed-acc-brokerage",
  budgetExpenses: Uuid.parse("00000000-0000-4000-8000-000000000101"),
  budgetSavings: Uuid.parse("00000000-0000-4000-8000-000000000102"),
  secEssentials: Uuid.parse("00000000-0000-4000-8000-000000000201"),
  secLifestyle: Uuid.parse("00000000-0000-4000-8000-000000000202"),
  catGroceries: Uuid.parse("00000000-0000-4000-8000-000000000301"),
  catUtilities: Uuid.parse("00000000-0000-4000-8000-000000000302"),
  catDining: Uuid.parse("00000000-0000-4000-8000-000000000303"),
  catSubscriptions: Uuid.parse("00000000-0000-4000-8000-000000000304"),
  pairTransfer: Uuid.parse("00000000-0000-4000-8000-000000000401"),
  recurringStream: Uuid.parse("00000000-0000-4000-8000-000000000501"),
  chartNetWorth: Uuid.parse("00000000-0000-4000-8000-000000000601"),
  secVti: "seed-sec-vti",
  secVxus: "seed-sec-vxus",
};

export const seedBudget = async (databaseUrl: string): Promise<{ transactions: number; snapshots: number }> => {
  const client = await Client.connect(configFromUrl(databaseUrl));
  try {
    const demoPassword = process.env.DEMO_PASSWORD || "budget";
    const userId = await ensureUser(client, "demo", demoPassword);

    await client.insert(
      Insert.into("institutions")
        .columns(["institution_id", "name", "raw", "updated"])
        .values([IDS.institution, "Demo Bank", json({ institution_id: IDS.institution, name: "Demo Bank" }), now()])
        .onConflictDoNothing()
    );

    await client.insert(
      Insert.into("items")
        .columns(["item_id", "user_id", "institution_id", "available_products", "provider", "status", "updated"])
        .values([IDS.item, userId, IDS.institution, [], "manual", "ok", now()])
        .onConflictDoNothing()
    );

    const accounts = [
      {
        id: IDS.checking,
        name: "Everyday Checking",
        type: "depository",
        subtype: "checking",
        avail: "4250.00",
        curr: "4310.50",
        limit: null,
      },
      {
        id: IDS.savings,
        name: "High-Yield Savings",
        type: "depository",
        subtype: "savings",
        avail: "18500.00",
        curr: "18500.00",
        limit: null,
      },
      {
        id: IDS.card,
        name: "Rewards Credit Card",
        type: "credit",
        subtype: "credit card",
        avail: "9357.85",
        curr: "642.15",
        limit: "10000.00",
      },
      {
        id: IDS.brokerage,
        name: "Index Brokerage",
        type: "investment",
        subtype: "brokerage",
        avail: "1200.00",
        curr: "25400.00",
        limit: null,
      },
    ];

    for (const acc of accounts) {
      await client.insert(
        Insert.into("accounts")
          .columns([
            "account_id",
            "user_id",
            "item_id",
            "institution_id",
            "name",
            "type",
            "subtype",
            "balances_available",
            "balances_current",
            "balances_limit",
            "balances_iso_currency_code",
            "updated",
          ])
          .values([
            acc.id,
            userId,
            IDS.item,
            IDS.institution,
            acc.name,
            acc.type,
            acc.subtype,
            Decimal.parse(acc.avail),
            Decimal.parse(acc.curr),
            acc.limit ? Decimal.parse(acc.limit) : null,
            "USD",
            now(),
          ])
          .onConflictDoNothing()
      );
    }

    const cap = json([{ month: monthKey(0), amount: 3000 }]);
    await client.insert(
      Insert.into("budgets")
        .columns(["budget_id", "user_id", "name", "iso_currency_code", "capacities", "updated"])
        .values([IDS.budgetExpenses, userId, "Living Expenses", "USD", cap, now()])
        .onConflictDoNothing()
    );
    await client.insert(
      Insert.into("budgets")
        .columns(["budget_id", "user_id", "name", "iso_currency_code", "capacities", "updated"])
        .values([IDS.budgetSavings, userId, "Savings", "USD", json([]), now()])
        .onConflictDoNothing()
    );

    await client.insert(
      Insert.into("sections")
        .columns(["section_id", "user_id", "budget_id", "name", "capacities", "updated"])
        .values([IDS.secEssentials, userId, IDS.budgetExpenses, "Essentials", json([]), now()])
        .onConflictDoNothing()
    );
    await client.insert(
      Insert.into("sections")
        .columns(["section_id", "user_id", "budget_id", "name", "capacities", "updated"])
        .values([IDS.secLifestyle, userId, IDS.budgetExpenses, "Lifestyle", json([]), now()])
        .onConflictDoNothing()
    );

    const categories = [
      { id: IDS.catGroceries, section: IDS.secEssentials, name: "Groceries", amount: 650 },
      { id: IDS.catUtilities, section: IDS.secEssentials, name: "Utilities", amount: 250 },
      { id: IDS.catDining, section: IDS.secLifestyle, name: "Dining Out", amount: 350 },
      { id: IDS.catSubscriptions, section: IDS.secLifestyle, name: "Subscriptions", amount: 80 },
    ];
    for (const cat of categories) {
      await client.insert(
        Insert.into("categories")
          .columns(["category_id", "user_id", "section_id", "name", "capacities", "updated"])
          .values([
            cat.id,
            userId,
            cat.section,
            cat.name,
            json([{ month: monthKey(0), amount: cat.amount }]),
            now(),
          ])
          .onConflictDoNothing()
      );
    }

    const txns = [
      {
        id: "seed-tx-paycheck-1",
        account: IDS.checking,
        name: "Acme Payroll Direct Deposit",
        merchant: "Acme Payroll",
        amount: "-3200.00",
        daysAgo: 5,
        budget: null,
        cat: null,
      },
      {
        id: "seed-tx-groceries-1",
        account: IDS.card,
        name: "Trader Joe's #142",
        merchant: "Trader Joe's",
        amount: "94.25",
        daysAgo: 2,
        budget: IDS.budgetExpenses,
        cat: IDS.catGroceries,
      },
      {
        id: "seed-tx-groceries-2",
        account: IDS.card,
        name: "Whole Foods Market",
        merchant: "Whole Foods",
        amount: "128.40",
        daysAgo: 9,
        budget: IDS.budgetExpenses,
        cat: IDS.catGroceries,
      },
      {
        id: "seed-tx-utilities-1",
        account: IDS.checking,
        name: "City Electric & Gas",
        merchant: "City Electric",
        amount: "112.60",
        daysAgo: 6,
        budget: IDS.budgetExpenses,
        cat: IDS.catUtilities,
      },
      {
        id: "seed-tx-dining-1",
        account: IDS.card,
        name: "Corner Ramen Shop",
        merchant: "Corner Ramen",
        amount: "42.80",
        daysAgo: 1,
        budget: IDS.budgetExpenses,
        cat: IDS.catDining,
      },
      {
        id: "seed-tx-stream-1",
        account: IDS.card,
        name: "StreamFlix Monthly",
        merchant: "StreamFlix",
        amount: "15.99",
        daysAgo: 62,
        budget: IDS.budgetExpenses,
        cat: IDS.catSubscriptions,
      },
      {
        id: "seed-tx-stream-2",
        account: IDS.card,
        name: "StreamFlix Monthly",
        merchant: "StreamFlix",
        amount: "15.99",
        daysAgo: 32,
        budget: IDS.budgetExpenses,
        cat: IDS.catSubscriptions,
      },
      {
        id: "seed-tx-stream-3",
        account: IDS.card,
        name: "StreamFlix Monthly",
        merchant: "StreamFlix",
        amount: "15.99",
        daysAgo: 2,
        budget: IDS.budgetExpenses,
        cat: IDS.catSubscriptions,
      },
      {
        id: "seed-tx-xfer-out",
        account: IDS.checking,
        name: "Transfer to High-Yield Savings",
        merchant: null,
        amount: "500.00",
        daysAgo: 4,
        budget: null,
        cat: null,
      },
      {
        id: "seed-tx-xfer-in",
        account: IDS.savings,
        name: "Transfer from Everyday Checking",
        merchant: null,
        amount: "-500.00",
        daysAgo: 4,
        budget: null,
        cat: null,
      },
    ];

    for (const tx of txns) {
      await client.insert(
        Insert.into("transactions")
          .columns([
            "transaction_id",
            "user_id",
            "account_id",
            "name",
            "merchant_name",
            "amount",
            "iso_currency_code",
            "date",
            "pending",
            "label_budget_id",
            "label_category_id",
            "source",
            "updated",
          ])
          .values([
            tx.id,
            userId,
            tx.account,
            tx.name,
            tx.merchant,
            Decimal.parse(tx.amount),
            "USD",
            dateDaysAgo(tx.daysAgo),
            false,
            tx.budget,
            tx.cat,
            "manual",
            now(),
          ])
          .onConflictDoNothing()
      );
    }

    await client.insert(
      Insert.into("transaction_pairs")
        .columns(["pair_id", "user_id", "transaction_id_a", "transaction_id_b", "status", "created_at", "updated"])
        .values([IDS.pairTransfer, userId, "seed-tx-xfer-out", "seed-tx-xfer-in", "confirmed", now(), now()])
        .onConflictDoNothing()
    );

    await client.insert(
      Insert.into("recurrings")
        .columns([
          "recurring_id",
          "user_id",
          "merchant_key",
          "merchant_name",
          "cadence",
          "is_income",
          "status",
          "transaction_ids",
          "excluded_transaction_ids",
          "label_budget_id",
          "label_category_id",
          "splits",
          "created_at",
          "updated",
        ])
        .values([
          IDS.recurringStream,
          userId,
          "streamflix",
          "StreamFlix",
          "monthly",
          false,
          "confirmed",
          ["seed-tx-stream-1", "seed-tx-stream-2", "seed-tx-stream-3"],
          [],
          IDS.budgetExpenses,
          IDS.catSubscriptions,
          json([]),
          now(),
          now(),
        ])
        .onConflictDoNothing()
    );

    const securities = [
      { id: IDS.secVti, name: "Vanguard Total Stock Market ETF", ticker: "VTI", price: "280.00" },
      { id: IDS.secVxus, name: "Vanguard Total International Stock ETF", ticker: "VXUS", price: "65.00" },
    ];
    for (const sec of securities) {
      await client.insert(
        Insert.into("securities")
          .columns(["security_id", "name", "ticker_symbol", "type", "close_price", "close_price_as_of", "iso_currency_code", "updated"])
          .values([sec.id, sec.name, sec.ticker, "etf", Decimal.parse(sec.price), dateDaysAgo(1), "USD", now()])
          .onConflictDoNothing()
      );
    }

    await client.insert(
      Insert.into("holdings")
        .columns([
          "holding_id",
          "user_id",
          "account_id",
          "security_id",
          "institution_price",
          "institution_price_as_of",
          "institution_value",
          "cost_basis",
          "quantity",
          "iso_currency_code",
          "updated",
        ])
        .values([
          "seed-hold-vti",
          userId,
          IDS.brokerage,
          IDS.secVti,
          Decimal.parse("280.00"),
          dateDaysAgo(1),
          Decimal.parse("19600.00"),
          Decimal.parse("16500.00"),
          Decimal.parse("70.000000"),
          "USD",
          now(),
        ])
        .onConflictDoNothing()
    );
    await client.insert(
      Insert.into("holdings")
        .columns([
          "holding_id",
          "user_id",
          "account_id",
          "security_id",
          "institution_price",
          "institution_price_as_of",
          "institution_value",
          "cost_basis",
          "quantity",
          "iso_currency_code",
          "updated",
        ])
        .values([
          "seed-hold-vxus",
          userId,
          IDS.brokerage,
          IDS.secVxus,
          Decimal.parse("65.00"),
          dateDaysAgo(1),
          Decimal.parse("4600.00"),
          Decimal.parse("4100.00"),
          Decimal.parse("70.769231"),
          "USD",
          now(),
        ])
        .onConflictDoNothing()
    );

    await client.insert(
      Insert.into("investment_transactions")
        .columns([
          "investment_transaction_id",
          "user_id",
          "account_id",
          "security_id",
          "date",
          "name",
          "amount",
          "quantity",
          "price",
          "iso_currency_code",
          "type",
          "subtype",
          "source",
          "updated",
        ])
        .values([
          "seed-inv-buy-vti",
          userId,
          IDS.brokerage,
          IDS.secVti,
          dateDaysAgo(14),
          "BUY VTI",
          Decimal.parse("2800.00"),
          Decimal.parse("10.000000"),
          Decimal.parse("280.00"),
          "USD",
          "buy",
          "buy",
          "manual",
          now(),
        ])
        .onConflictDoNothing()
    );

    let snapshots = 0;
    for (let day = 29; day >= 0; day -= 1) {
      const snapTs = Timestamp.fromDate(new Date(Date.now() - day * 86_400_000));
      const balance = (24000 + (29 - day) * 45).toFixed(2);
      await client.insert(
        Insert.into("snapshots")
          .columns([
            "snapshot_id",
            "user_id",
            "snapshot_date",
            "snapshot_type",
            "account_id",
            "balances_current",
            "balances_iso_currency_code",
            "updated",
          ])
          .values([
            `seed-snap-brok-${day}`,
            userId,
            snapTs,
            "account",
            IDS.brokerage,
            Decimal.parse(balance),
            "USD",
            now(),
          ])
          .onConflictDoNothing()
      );
      snapshots += 1;
    }

    await client.insert(
      Insert.into("charts")
        .columns(["chart_id", "user_id", "name", "type", "configuration", "updated"])
        .values([
          IDS.chartNetWorth,
          userId,
          "Net Worth",
          "balance_chart",
          json({ accountIds: [IDS.checking, IDS.savings, IDS.brokerage, IDS.card] }),
          now(),
        ])
        .onConflictDoNothing()
    );

    return { transactions: txns.length, snapshots };
  } finally {
    await client.close();
  }
};

if (import.meta.main) {
  const databaseUrl = process.env.DATABASE_URL;
  if (!databaseUrl) {
    console.error("ERROR: DATABASE_URL is required (e.g. database://budget:pass@localhost:5454)");
    process.exit(2);
  }
  const { transactions, snapshots } = await seedBudget(databaseUrl);
  console.log(`Seeded budget mock data for demo (${transactions} transactions, ${snapshots} snapshots).`);
}
