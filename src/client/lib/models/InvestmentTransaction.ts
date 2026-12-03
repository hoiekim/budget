import { InvestmentTransactionSubtype, InvestmentTransactionType } from "client/common/lib/plaid-enums";

import { getRandomId, getDateTimeString, assign, JSONInvestmentTransaction } from "client/common";
import { TransactionLabel } from "./Transaction";

export class InvestmentTransaction implements JSONInvestmentTransaction {
  static readonly apiPath = "/api/investment-transaction";

  get id() {
    return this.investment_transaction_id;
  }
  set id(_: string) {}

  investment_transaction_id: string = getRandomId();
  cancel_transaction_id?: string | null;
  account_id: string = "";
  security_id: string | null = null;
  date: string = getDateTimeString();
  name: string = "Unknown";
  quantity: number = 0;
  amount: number = 0;
  price: number = 0;
  fees: number | null = null;
  // Explicit annotations: without them the fields infer the literal types
  // of the defaults (`"buy"`), and every comparison against another member
  // reads as a no-overlap error.
  type: InvestmentTransactionType = InvestmentTransactionType.Buy;
  subtype: InvestmentTransactionSubtype = InvestmentTransactionSubtype.Buy;
  iso_currency_code: string | null = null;
  unofficial_currency_code: string | null = null;
  /**
   * Origin marker — same semantics as `Transaction.source`. FE enables
   * inline editing of security/quantity/price/type/subtype on the
   * detail page only when this is `"manual"`.
   */
  source: string = "plaid";
  /**
   * Represents relations by pair of budget_id and category_id
   */
  label: TransactionLabel;

  constructor(
    init: Partial<InvestmentTransaction | JSONInvestmentTransaction> & { account_id: string },
  ) {
    assign(this, init);
    if (init.label) this.label = new TransactionLabel(init.label);
    else this.label = new TransactionLabel();
  }
}

export interface RemovedInvestmentTransaction {
  investment_transaction_id: string;
}
