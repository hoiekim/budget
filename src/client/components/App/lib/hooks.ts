import {
  getBalanceData,
  getHoldingsValueData,
  withDerivedHoldingSnapshots,
  ScreenType,
  useMemoryState,
  Calculations,
  Data,
  globalData,
  getBudgetData,
} from "client";
import { Dispatch, SetStateAction, useCallback, useEffect, useState } from "react";

export const useData = () => {
  const [data, _setData] = useMemoryState<Data>("data", globalData);
  const setData: Dispatch<SetStateAction<Data>> = useCallback(
    (nextData) => {
      _setData((oldData) => {
        const newData = nextData instanceof Function ? nextData(oldData) : nextData;
        globalData.update(newData);
        return newData;
      });
    },
    [_setData],
  );

  const [calculations, setCalculations] = useState(new Calculations());

  const calculate = useCallback(
    (data: Data) => {
      const {
        accounts,
        accountSnapshots,
        holdingSnapshots,
        securitySnapshots,
        securities,
        transactions,
        splitTransactions,
        investmentTransactions,
        budgets,
        sections,
        categories,
        transfers,
      } = data;

      setCalculations((oldCalculations) => {
        const newCalculations = new Calculations(oldCalculations);
        // The walk needs a holding's whole history; while a cold sync is still
        // streaming it in, a partial walk would understate the position.
        const allHoldingSnapshots = data.status.isColdSync
          ? holdingSnapshots
          : withDerivedHoldingSnapshots(holdingSnapshots, investmentTransactions);

        // Balance data intentionally does NOT receive `transfers`:
        // per-account historical balance must reflect the actual
        // value held in each account at each point in time. A
        // transfer moves real dollars between accounts, so dropping
        // its halves would de-sync the chart from the snapshot
        // baseline.
        const balanceData = getBalanceData(
          accounts,
          accountSnapshots,
          allHoldingSnapshots,
          transactions,
          investmentTransactions,
        );

        const { transactionFamilies, budgetData } = getBudgetData(
          transactions,
          splitTransactions,
          accounts,
          budgets,
          sections,
          categories,
          transfers,
          data.status.isColdSync,
        );

        const holdingsValueData = getHoldingsValueData({
          holdingSnapshots: allHoldingSnapshots,
          securitySnapshots,
          securities,
          investmentTransactions,
        });

        newCalculations.update({
          balanceData,
          transactionFamilies,
          budgetData,
          holdingsValueData,
          holdingSnapshots: allHoldingSnapshots,
        });

        newCalculations.status.isInit = true;
        newCalculations.status.isLoading = false;

        return newCalculations;
      });
    },
    [setCalculations],
  );

  return [data, setData, calculations, calculate] as const;
};

export const useScreenType = () => {
  const [screenWidth, setScreenWidth] = useState(() => window.innerWidth);

  useEffect(() => {
    const handleResize = () => setScreenWidth(window.innerWidth);
    window.addEventListener("resize", handleResize);
    return () => window.removeEventListener("resize", handleResize);
  }, []);

  const screenType =
    screenWidth < 768
      ? ScreenType.Narrow
      : screenWidth >= 950
        ? ScreenType.Wide
        : ScreenType.Medium;

  return screenType;
};
