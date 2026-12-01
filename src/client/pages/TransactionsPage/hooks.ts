import { useMemo } from "react";
import { useAppContext } from "client";
import { OrderingContext } from "./sort";

/**
 * Lookup tables the transactions list searches and orders rows against.
 * Memoized so the list built on top only recomputes when the underlying
 * data changes.
 */
export const useOrderingContext = (): OrderingContext => {
  const { data, calculations } = useAppContext();
  const { budgets, sections, categories, accounts, institutions, securities, transactions } = data;
  const { transactionFamilies } = calculations;
  return useMemo(
    () => ({
      accounts,
      institutions,
      budgets,
      sections,
      categories,
      securities,
      transactions,
      transactionFamilies,
    }),
    [accounts, institutions, budgets, sections, categories, securities, transactions, transactionFamilies],
  );
};
