import { useState, useMemo, ReactNode } from "react";
import {
  ContextType,
  Context,
  useRouter,
  reduceStatuses,
  useViewDate,
  getEarliestTransactionDate,
} from "client";
import { MaskedUser } from "client/common";
import { useData, useScreenType } from "./lib";

interface Props {
  initialUser: ContextType["user"];
  sso: ContextType["sso"];
  children?: ReactNode;
}

const AppContext = ({ initialUser, sso, children }: Props) => {
  const screenType = useScreenType();
  const [data, setData, calculations, calculate] = useData();
  const [user, setUser] = useState<MaskedUser | undefined>(initialUser);

  const router = useRouter(screenType);
  const { accounts, transactions, investmentTransactions } = data;
  const allTimeStart = useMemo(
    () => getEarliestTransactionDate(accounts, transactions, investmentTransactions),
    [accounts, transactions, investmentTransactions],
  );
  const [viewDate, setViewDate, resetViewDate] = useViewDate(router, allTimeStart);

  const status = reduceStatuses(data?.status, calculations?.status);

  const contextValue: ContextType = useMemo(
    () => ({
      data,
      setData,
      calculations,
      calculate,
      status,
      user,
      setUser,
      sso,
      router,
      viewDate,
      setViewDate,
      resetViewDate,
      screenType,
    }),
    [
      data,
      setData,
      calculations,
      calculate,
      status,
      user,
      sso,
      router,
      viewDate,
      resetViewDate,
      screenType,
    ],
  );

  return <Context.Provider value={contextValue}>{children}</Context.Provider>;
};

export default AppContext;
