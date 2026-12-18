import { AccountType } from "client/common/lib/plaid-enums";
import { useCallback } from "react";
import { JSONInvestmentTransaction, JSONTransaction, Recurring, toTitleCase } from "client/common";
import {
  Account,
  Budget,
  Category,
  PATH,
  Section,
  ScreenType,
  Sorter,
  useAppContext,
  useMultiSelectQueryFilter,
} from "client";
import { FilterOption, PageFilterTitle } from "client/components";
import { TransactionsHead } from "./TransactionsHead";
import "./index.css";
import { SearchBar } from "./SearchBar";

export type TransactionsPageType =
  | "deposits"
  | "expenses"
  | "unsorted"
  | "suggested"
  | "transfers"
  | "recurring"
  | "manual";

interface TransactionsPageFilters {
  account?: Account;
  budget?: Budget;
  section?: Section;
  category?: Category;
  recurring?: Recurring;
}

interface TransactionsPageTitleProps {
  filters: TransactionsPageFilters;
  sorter: Sorter<TransactionHeaders & InvestmentTransactionHeaders>;
  sortKey: string;
  onChangeSearchValue: (v: string) => void;
}

const TYPE_LABELS: Record<TransactionsPageType, string> = {
  unsorted: "Unsorted",
  suggested: "Suggested",
  deposits: "Deposits",
  expenses: "Expenses",
  transfers: "Transfers",
  recurring: "Recurring",
  manual: "Manual",
};

export const VALID_TYPES = Object.keys(TYPE_LABELS) as TransactionsPageType[];

/** `recurring_id` narrows the `recurring` type to one recurring, so any
 *  other type selection leaves that recurring's view. */
const TYPE_DEPENDENT_PARAMS = ["recurring_id"];

/**
 * Parse the `transactions_type` URL param. Stored as a comma-separated
 * list so multiple filters compose in the same param slot. Returns the
 * validated, deduplicated subset in canonical (VALID_TYPES) order so a
 * reversed or duplicated URL yields the same sort-preference key as the
 * in-app toggle — `?transactions_type=expenses,deposits` and
 * `deposits,expenses` must not store divergent sort keys.
 */
export const parseTransactionsTypes = (raw: string | null): TransactionsPageType[] => {
  if (!raw) return [];
  const present = new Set(raw.split(",").map((p) => p.trim()));
  return VALID_TYPES.filter((v) => present.has(v));
};

const titleForSelection = (types: TransactionsPageType[]): string => {
  if (types.length === 0) return "All Transactions";
  if (types.length === 1) return TYPE_LABELS[types[0]];
  return types.map((t) => TYPE_LABELS[t]).join(", ");
};

export type TransactionHeaders = { [k in keyof JSONTransaction]?: boolean } & {
  account?: boolean;
  institution?: boolean;
  budget?: boolean;
};

export type InvestmentTransactionHeaders = { [k in keyof JSONInvestmentTransaction]?: boolean } & {
  account?: boolean;
  institution?: boolean;
};

export const TransactionsPageTitle = ({
  filters,
  sorter,
  sortKey,
  onChangeSearchValue,
}: TransactionsPageTitleProps) => {
  const { account, budget, section, category, recurring } = filters;
  const { screenType } = useAppContext();

  // URL is the source of truth for the type filter. The dropdown reads
  // and writes through the same hook, so `toggle` / `clearAll` mutate
  // the `transactions_type` URL param, and `selected` is derived from
  // that param on the next render — closing the loop within this
  // component. The `options` array is derived from the same `TYPE_LABELS`
  // record the hook takes, so values and labels can't drift out of sync.
  const {
    selected: selectedTypes,
    toggle,
    clearAll,
    options,
  } = useMultiSelectQueryFilter(
    "transactions_type",
    TYPE_LABELS,
    PATH.TRANSACTIONS,
    TYPE_DEPENDENT_PARAMS,
  );

  const accountName = account?.custom_name || account?.name;
  const budgetName = budget?.name;
  const sectionName = section?.name;
  const categoryName = category?.name;
  const recurringName = recurring?.merchant_name;
  const subtitle = [recurringName, accountName, categoryName, sectionName, budgetName].find(
    Boolean,
  );

  const getHeader = useCallback(
    (key: keyof TransactionHeaders | keyof InvestmentTransactionHeaders): string => {
      if (key === "date") {
        return "Date";
      } else if (key === "merchant_name") {
        return "Name";
      } else if (key === "amount") {
        return "Amount";
      } else if (key === "account") {
        return "Account";
      } else if (key === "institution") {
        return "Institution";
      } else if (key === "budget") {
        return "Budget";
      } else if (key === "category") {
        return "Category";
      } else if (key === "location") {
        return "Location";
      } else {
        return key;
      }
    },
    [],
  );

  const isInvestment = account?.type === AccountType.Investment;
  // No `account` header on the investment set: that view is only ever
  // reached with an `account_id` filter resolving to an investment
  // account, so every row shares one account and the column can never
  // re-order anything.
  const headerKeys = isInvestment
    ? ["date", "amount"]
    : ["date", "merchant_name", "amount", "account", "budget", "category"];

  let transactionsHeadTop = subtitle ? 137 : 104;
  if (screenType !== ScreenType.Narrow) transactionsHeadTop -= 50;

  return (
    <>
      <PageFilterTitle
        className="TransactionsFilterTitle"
        label={titleForSelection(selectedTypes)}
        dropdownLabel={<>Select&nbsp;transaction&nbsp;types</>}
        closeAriaLabel="Close transaction type selector"
      >
        <FilterOption checked={selectedTypes.length === 0} onSelect={clearAll}>
          All Transactions
        </FilterOption>
        {options.map(({ value, label }) => (
          <FilterOption
            key={value}
            checked={selectedTypes.includes(value)}
            onSelect={() => toggle(value)}
          >
            {label}
          </FilterOption>
        ))}
      </PageFilterTitle>
      {!!subtitle && (
        <h3 className="sticky">
          <span>{toTitleCase(subtitle)}</span>
        </h3>
      )}
      <SearchBar onChange={onChangeSearchValue} style={{ top: transactionsHeadTop }} />
      <TransactionsHead
        key={sortKey}
        sorter={sorter}
        getHeaderName={getHeader}
        headerKeys={headerKeys as (keyof TransactionHeaders | keyof InvestmentTransactionHeaders)[]}
        style={{ top: transactionsHeadTop }}
      />
    </>
  );
};
