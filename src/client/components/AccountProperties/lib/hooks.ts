import {
  Account,
  AccountDictionary,
  AccountSnapshot,
  AccountSnapshotDictionary,
  Data,
  Snapshot,
  TransactionDictionary,
  call,
  useAppContext,
  useDebounce,
  indexedDb,
  StoreName,
} from "client";
import { AccountGraphOptions, currencyCodeToSymbol, ItemProvider, numberToCommaString, ViewDate } from "client/common";
import { BENCHMARK_TICKER, BenchmarkTicker } from "client/common/constants";
import { AccountType } from "client/common/lib/plaid-enums";
import { ChangeEventHandler, MouseEventHandler, useEffect, useState } from "react";
import { AccountPostResponse, SnapshotPostResponse } from "client/common";

export const useAccountEventHandlers = (account: Account, cursorAmount?: number) => {
  const { account_id, custom_name, type, label, hide, archived, graphOptions, balances } = account;

  const { data, setData, viewDate, router } = useAppContext();

  const { items } = data;
  const item = items.get(account.item_id);
  const isManualAccount = item?.provider === ItemProvider.MANUAL;

  const [nameInput, setNameInput] = useState(custom_name || "");

  const [typeInput, setTypeInput] = useState(type);

  const [balanceSnapshotInput, setBalanceSnapshotInput] = useState("");

  useEffect(() => {
    // Derived from the same symbol the input's `prefix` uses — never a hardcoded
    // "$ ": on a non-USD (or null-code) account the value and the prefix
    // otherwise disagree about the currency.
    const newDefaultBalanceSnapshotAmount =
      currencyCodeToSymbol(balances.iso_currency_code) +
      " " +
      numberToCommaString(cursorAmount ?? (balances.current || 0), 2);
    setBalanceSnapshotInput((old) => {
      if (old !== newDefaultBalanceSnapshotAmount) {
        return newDefaultBalanceSnapshotAmount;
      }
      return old;
    });
  }, [cursorAmount, balances]);

  const [selectedBudgetIdLabel, setSelectedBudgetIdLabel] = useState(label.budget_id || "");

  const [isHidden, setIsHidden] = useState(hide);
  const [isArchived, setIsArchived] = useState(archived ?? false);
  const [useTransactionsForGraph, setUseTransactionsForGraph] = useState(
    graphOptions?.useTransactions,
  );
  const [useSnapshotsForGraph, setUseSnapshotsForGraph] = useState(graphOptions?.useSnapshots);
  const [benchmark, setBenchmark] = useState<BenchmarkTicker>(account.benchmark ?? BENCHMARK_TICKER);

  const debouncer = useDebounce();

  const onChangeNameInput: ChangeEventHandler<HTMLInputElement> = async (e) => {
    const { value } = e.target;
    if (value === nameInput) return;
    setNameInput(value);

    debouncer(async () => {
      const r = await call.post("/api/account", {
        account_id,
        custom_name: value,
      });

      if (r.status === "success") {
        setData((oldData) => {
          const newData = new Data(oldData);
          const existingAccount = newData.accounts.get(account_id);
          if (!existingAccount) return oldData;
          const newAccount = new Account({ ...existingAccount, custom_name: value });
          indexedDb.save(newAccount).catch(console.error);
          const newAccounts = new AccountDictionary(newData.accounts);
          newAccounts.set(account_id, newAccount);
          newData.accounts = newAccounts;
          return newData;
        });
      } else {
        setNameInput(nameInput);
      }
    }, 300);
  };

  const onChangeBudgetSelect: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    const { value } = e.target;
    if (value === selectedBudgetIdLabel) return;

    setSelectedBudgetIdLabel(value || "");

    const r = await call.post("/api/account", {
      account_id,
      label: { budget_id: value || null },
    });

    if (r.status === "success") {
      setData((oldData) => {
        const newData = new Data(oldData);
        const existingAccount = newData.accounts.get(account_id);
        if (!existingAccount) return oldData;
        const newAccount = new Account({ ...existingAccount, label: { budget_id: value || null } });
        indexedDb.save(newAccount).catch(console.error);
        const newAccounts = new AccountDictionary(newData.accounts);
        newAccounts.set(account_id, newAccount);
        newData.accounts = newAccounts;
        return newData;
      });
    } else {
      setSelectedBudgetIdLabel(selectedBudgetIdLabel);
    }
  };

  const onClickHide: ChangeEventHandler<HTMLInputElement> = (e) => {
    e.stopPropagation();
    const { checked } = e.target;
    const previousValue = isHidden;
    setIsHidden(checked);
    if (!account_id) return;
    call
      .post("/api/account", { account_id, hide: checked })
      .then((r) => {
        if (r.status === "success") {
          setData((oldData) => {
            const newData = new Data(oldData);
            const existingAccount = newData.accounts.get(account_id);
            if (!existingAccount) return oldData;
            const newAccount = new Account({ ...existingAccount, hide: checked });
            indexedDb.save(newAccount).catch(console.error);
            const newAccounts = new AccountDictionary(newData.accounts);
            newAccounts.set(account_id, newAccount);
            newData.accounts = newAccounts;
            return newData;
          });
        } else {
          setIsHidden(previousValue);
        }
      })
      .catch((error) => {
        console.error("Failed to update account visibility:", error);
        setIsHidden(previousValue);
      });
  };

  const onChangeBenchmark = (value: BenchmarkTicker) => {
    if (value === benchmark || !account_id) return;
    const previousValue = benchmark;
    setBenchmark(value);
    call
      .post("/api/account", { account_id, benchmark: value })
      .then((r) => {
        if (r.status === "success") {
          setData((oldData) => {
            const newData = new Data(oldData);
            const existingAccount = newData.accounts.get(account_id);
            if (!existingAccount) return oldData;
            const newAccount = new Account({ ...existingAccount, benchmark: value });
            indexedDb.save(newAccount).catch(console.error);
            const newAccounts = new AccountDictionary(newData.accounts);
            newAccounts.set(account_id, newAccount);
            newData.accounts = newAccounts;
            return newData;
          });
        } else {
          setBenchmark(previousValue);
        }
      })
      .catch((error) => {
        console.error("Failed to update account benchmark:", error);
        setBenchmark(previousValue);
      });
  };

  const onClickArchive: ChangeEventHandler<HTMLInputElement> = (e) => {
    e.stopPropagation();
    const { checked } = e.target;
    const previousValue = isArchived;
    setIsArchived(checked);
    if (!account_id) return;
    call
      .post("/api/account", { account_id, archived: checked })
      .then((r) => {
        if (r.status === "success") {
          setData((oldData) => {
            const newData = new Data(oldData);
            const existingAccount = newData.accounts.get(account_id);
            if (!existingAccount) return oldData;
            const newAccount = new Account({ ...existingAccount, archived: checked });
            indexedDb.save(newAccount).catch(console.error);
            const newAccounts = new AccountDictionary(newData.accounts);
            newAccounts.set(account_id, newAccount);
            newData.accounts = newAccounts;
            return newData;
          });
        } else {
          setIsArchived(previousValue);
        }
      })
      .catch((error) => {
        console.error("Failed to update account archived state:", error);
        setIsArchived(previousValue);
      });
  };

  const onClickUseTransactionsForGraph: ChangeEventHandler<HTMLInputElement> = (e) => {
    e.stopPropagation();
    const { checked } = e.target;
    const previousValue = useTransactionsForGraph;
    setUseTransactionsForGraph(checked);
    if (!account_id) return;
    call
      .post("/api/account", {
        account_id,
        graphOptions: { useTransactions: checked },
      })
      .then((r) => {
        if (r.status === "success") {
          setData((oldData) => {
            const newData = new Data(oldData);
            const existingAccount = newData.accounts.get(account_id);
            if (!existingAccount) return oldData;
            const newGraphOptions: AccountGraphOptions = { ...existingAccount.graphOptions };
            newGraphOptions.useTransactions = checked;
            const newAccount = new Account({
              ...existingAccount,
              graphOptions: newGraphOptions,
            });
            indexedDb.save(newAccount).catch(console.error);
            const newAccounts = new AccountDictionary(newData.accounts);
            newAccounts.set(account_id, newAccount);
            newData.accounts = newAccounts;
            return newData;
          });
        } else {
          setUseTransactionsForGraph(previousValue);
        }
      })
      .catch((error) => {
        console.error("Failed to update graph options:", error);
        setUseTransactionsForGraph(previousValue);
      });
  };

  const onClickUseSnapshotsForGraph: ChangeEventHandler<HTMLInputElement> = (e) => {
    e.stopPropagation();
    const { checked } = e.target;
    const previousValue = useSnapshotsForGraph;
    setUseSnapshotsForGraph(checked);
    if (!account_id) return;
    call
      .post("/api/account", {
        account_id,
        graphOptions: { useSnapshots: checked },
      })
      .then((r) => {
        if (r.status === "success") {
          setData((oldData) => {
            const newData = new Data(oldData);
            const existingAccount = newData.accounts.get(account_id);
            if (!existingAccount) return oldData;
            const newGraphOptions: AccountGraphOptions = { ...existingAccount.graphOptions };
            newGraphOptions.useSnapshots = checked;
            const newAccount = new Account({
              ...existingAccount,
              graphOptions: newGraphOptions,
            });
            indexedDb.save(newAccount).catch(console.error);
            const newAccounts = new AccountDictionary(newData.accounts);
            newAccounts.set(account_id, newAccount);
            newData.accounts = newAccounts;
            return newData;
          });
        } else {
          setUseSnapshotsForGraph(previousValue);
        }
      })
      .catch((error) => {
        console.error("Failed to update graph options:", error);
        setUseSnapshotsForGraph(previousValue);
      });
  };

  const onChangeBalanceSnapshotInput: ChangeEventHandler<HTMLInputElement> = (e) => {
    const todayViewDate = new ViewDate(viewDate.getInterval());
    const isTargetingCurrent = viewDate.getEndDate() >= todayViewDate.getEndDate();
    if (!isManualAccount && isTargetingCurrent) return;

    debouncer(async () => {
      const { value } = e.target;
      const numericValue = parseFloat(value.replace(/$,/g, ""));
      if (isNaN(numericValue)) return;
      const newAccount = new Account({
        ...account,
        balances: { ...account.balances, current: numericValue },
      });
      const date = viewDate.getEndDate().toISOString();
      if (isTargetingCurrent) {
        const response = await call.post<AccountPostResponse>("/api/account", {
          account_id,
          balances: { current: numericValue },
        });
        if (response.status === "success") {
          setData((oldData) => {
            const newData = new Data(oldData);
            indexedDb.save(newAccount).catch(console.error);
            const newAccounts = new AccountDictionary(newData.accounts);
            newAccounts.set(account_id, newAccount);
            newData.accounts = newAccounts;
            return newData;
          });
        }
      } else {
        const response = await call.post<SnapshotPostResponse>("/api/snapshot", {
          account: newAccount,
          snapshot: { date },
        });
        const snapshot_id = response.body?.snapshot_id;
        if (response.status === "success" && snapshot_id) {
          setData((oldData) => {
            const newData = new Data(oldData);
            const newAccountSnapshot = new AccountSnapshot({
              snapshot: new Snapshot({ snapshot_id, date }),
              account: newAccount,
            });
            indexedDb.save(newAccountSnapshot).catch(console.error);
            const newAccountSnapshots = new AccountSnapshotDictionary(newData.accountSnapshots);
            newAccountSnapshots.set(snapshot_id, newAccountSnapshot);
            newData.accountSnapshots = newAccountSnapshots;
            return newData;
          });
        }
      }
    }, 300);
  };

  const onClickRemove: MouseEventHandler<HTMLButtonElement> = (e) => {
    e.stopPropagation();
    call
      .delete(`/api/account?id=${account_id}`)
      .then((r) => {
        if (r.status === "success") {
          setData((oldData) => {
            const newData = new Data(oldData);
            const newAccounts = new AccountDictionary(newData.accounts);
            indexedDb.remove(StoreName.accounts, account_id).catch(console.error);
            newAccounts.delete(account_id);
            newData.accounts = newAccounts;

            const newTransactions = new TransactionDictionary(newData.transactions);
            newTransactions.forEach((e) => {
              if (e.account_id === account_id) {
                indexedDb.remove(StoreName.transactions, e.transaction_id).catch(console.error);
                newTransactions.delete(e.transaction_id);
              }
            });
            newData.transactions = newTransactions;

            const newAccountSnapshots = new AccountSnapshotDictionary(newData.accountSnapshots);
            newAccountSnapshots.forEach((e) => {
              if (e.account.account_id === account_id) {
                indexedDb
                  .remove(StoreName.accountSnapshots, e.snapshot.snapshot_id)
                  .catch(console.error);
                newAccountSnapshots.delete(e.snapshot.snapshot_id);
              }
            });
            newData.accountSnapshots = newAccountSnapshots;

            return newData;
          });

          router.back();
        } else {
          console.error("Failed to delete account:", r.message);
        }
      })
      .catch((error) => {
        console.error("Failed to delete account:", error);
      });
  };

  const onChangeTypeInput: ChangeEventHandler<HTMLSelectElement> = async (e) => {
    const { value } = e.target;
    if (!isAccountType(value)) return;

    setTypeInput(value);

    const r = await call.post("/api/account", { account_id, type: value });

    if (r.status === "success") {
      setData((oldData) => {
        const newData = new Data(oldData);
        const existingAccount = newData.accounts.get(account_id);
        if (!existingAccount) return oldData;
        const newAccount = new Account({ ...existingAccount, type: value });
        indexedDb.save(newAccount).catch(console.error);
        const newAccounts = new AccountDictionary(newData.accounts);
        newAccounts.set(account_id, newAccount);
        newData.accounts = newAccounts;
        return newData;
      });
    } else {
      setTypeInput(typeInput);
    }
  };

  return {
    nameInput,
    onChangeNameInput,
    typeInput,
    onChangeTypeInput,
    selectedBudgetIdLabel,
    onChangeBudgetSelect,
    isHidden,
    onClickHide,
    isArchived,
    onClickArchive,
    benchmark,
    onChangeBenchmark,
    useTransactionsForGraph,
    onClickUseTransactionsForGraph,
    useSnapshotsForGraph,
    onClickUseSnapshotsForGraph,
    balanceSnapshotInput,
    setBalanceSnapshotInput,
    onChangeBalanceSnapshotInput,
    onClickRemove,
  };
};

const isAccountType = (value: unknown): value is AccountType => {
  return Object.values(AccountType).includes(value as AccountType);
};
