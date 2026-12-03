import {
  getRandomId,
  assign,
  getDateTimeString,
  JSONSplitTransaction,
  excludeEnumeration,
} from "client/common";
import { Transaction, TransactionLabel } from "./Transaction";
import { globalData } from "./Data";

export class SplitTransaction implements JSONSplitTransaction {
  get id() {
    return this.split_transaction_id;
  }
  set id(_: string) {}

  split_transaction_id: string = getRandomId();
  transaction_id: string = "";
  account_id: string = "";
  amount: number = 0;
  date: string = getDateTimeString();
  custom_name: string = "Unknown";
  /**
   * Represents relations by pair of budget_id and category_id
   */
  label: TransactionLabel;

  constructor(
    init: Partial<SplitTransaction | JSONSplitTransaction> & {
      split_transaction_id: string;
      transaction_id: string;
      account_id: string;
    },
  ) {
    assign(this, init);
    if (init.label) this.label = new TransactionLabel(init.label);
    else this.label = new TransactionLabel();
    excludeEnumeration(this, ["toTransaction"]);
  }

  toTransaction = () => {
    const { id, transaction_id, amount, label } = this;
    const { transactions } = globalData;
    const parentTransaction = transactions.get(transaction_id);
    return new Transaction({ ...parentTransaction!, transaction_id: id, amount, label });
  };
}
