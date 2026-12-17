import { SetStateAction, useRef, useState } from "react";
import {
  BUDGET_NAME_REQUIRED_MESSAGE,
  CATEGORY_NAME_REQUIRED_MESSAGE,
  LocalDate,
  SECTION_NAME_REQUIRED_MESSAGE,
  currencyCodeToSymbol,
  numberToCommaString,
} from "client/common";
import { Data, PATH, useAppContext } from "client";
import {
  ActionButtons,
  BudgetOptions,
  BudgetProperties,
  CapacityNumberInput,
  Properties,
  Property,
  PropertyLabel,
  Row,
  ToggleInput,
} from "client/components";
import { CapacityHistory } from "./CapacityHistory";
import { FamilyEditor } from "./FamilyEditor";
import {
  ALL_PAST,
  BudgetDraft,
  activePeriodAt,
  addPeriod,
  colorsOf,
  draftOf,
  firstUnnamed,
  monthKeyOf,
  removePeriod,
  setAmount,
  setSynced,
  shiftMonth,
  useFamilyOrder,
  useRemoveBudget,
  useSaveDraft,
  valueOf,
} from "./lib";

import "./index.css";

/** Empty-name alert per row kind: the rejection names the thing to fix. */
const NAME_REQUIRED_MESSAGES = {
  budget: BUDGET_NAME_REQUIRED_MESSAGE,
  section: SECTION_NAME_REQUIRED_MESSAGE,
  category: CATEGORY_NAME_REQUIRED_MESSAGE,
};

const monthLabel = (key: string) =>
  new LocalDate(key).toLocaleString("en-US", { month: "short", year: "numeric" });

/**
 * The budget a settings link is for. A budget's settings cover its sections
 * and categories, so a link naming one of those (from before they had
 * settings of their own) opens its budget's.
 */
const budgetIdOf = (params: URLSearchParams, data: Data) => {
  const categoryId = params.get("category_id");
  const sectionId =
    params.get("section_id") || (categoryId && data.categories.get(categoryId)?.section_id);
  return params.get("budget_id") || (sectionId && data.sections.get(sectionId)?.budget_id) || "";
};

export const BudgetConfigPage = () => {
  const { data, router, viewDate } = useAppContext();
  const { budgets, sections, categories, transactions, splitTransactions } = data;

  const params = router.getActiveParams(PATH.BUDGET_CONFIG);
  const budgetId = budgetIdOf(params, data);
  const focusId = params.get("category_id") || params.get("section_id") || undefined;
  const budget = budgets.get(budgetId);

  const viewMonth = monthKeyOf(viewDate.getEndDate());

  const familyOf = () => {
    if (!budget) return undefined;
    const familySections = sections.filter((s) => s.budget_id === budgetId);
    const sectionIds = new Set(familySections.map((s) => s.id));
    const familyCategories = categories.filter((c) => sectionIds.has(c.section_id));
    return draftOf(budget, familySections, familyCategories, viewDate.getEndDate());
  };

  const [draft, setDraft] = useState<BudgetDraft | undefined>(familyOf);
  const [cursor, setCursor] = useState(viewMonth);

  // Draft from the store once per budget: later renders of the same budget
  // (a sync, a recalculation, the view month changing) must not throw away
  // what is being edited. Opening another budget's settings starts over,
  // reset during render so the previous budget's draft never paints.
  const [hydratedId, setHydratedId] = useState(budget ? budgetId : "");
  if (budget && hydratedId !== budgetId) {
    setHydratedId(budgetId);
    setDraft(familyOf());
    setCursor(viewMonth);
  }

  const order = useFamilyOrder(draft);
  const saveDraft = useSaveDraft();
  const removeBudget = useRemoveBudget();
  // Save makes the rows added here: a second tap while it runs would make
  // them twice.
  const isSaving = useRef(false);

  if (!budget || !draft) return <></>;

  // One colour per section and category, shared by the chart's layers and
  // the swatches on the rows that name them.
  const colors = colorsOf(draft);

  const { iso_currency_code } = budget;
  const symbol = currencyCodeToSymbol(iso_currency_code);
  const period = activePeriodAt(draft.periods, cursor);
  const nextPeriod = draft.periods[draft.periods.indexOf(period) + 1];
  const periodStartsHere = period !== ALL_PAST && monthKeyOf(new LocalDate(period)) === cursor;
  const canRemovePeriod = periodStartsHere && period !== draft.periods[0];

  const periodRange =
    period === ALL_PAST
      ? nextPeriod
        ? `Before ${monthLabel(nextPeriod)}`
        : "Every month"
      : nextPeriod
        ? `${monthLabel(period)} – ${monthLabel(shiftMonth(monthKeyOf(new LocalDate(nextPeriod)), -1))}`
        : `Since ${monthLabel(period)}`;

  const options: BudgetOptions = {
    isIncome: draft.isIncome,
    isInfinite: draft.isInfinite,
    rollOver: draft.rollOver,
    rollOverStartDate: draft.rollOverStartDate,
  };
  const setOptions = (action: SetStateAction<BudgetOptions>) =>
    setDraft((d) => {
      if (!d) return d;
      const current: BudgetOptions = {
        isIncome: d.isIncome,
        isInfinite: d.isInfinite,
        rollOver: d.rollOver,
        rollOverStartDate: d.rollOverStartDate,
      };
      const next = typeof action === "function" ? action(current) : action;
      return { ...d, ...next };
    });

  const budgetTotal = valueOf(draft, draft.budget, period);
  const isTotalDerived = draft.isSynced && draft.sections.length > 0;
  const sectionsTotal = draft.sections.reduce((sum, s) => sum + valueOf(draft, s, period), 0);

  const onComplete = async () => {
    if (isSaving.current) return;
    const unnamed = firstUnnamed(draft);
    if (unnamed) {
      window.alert(NAME_REQUIRED_MESSAGES[unnamed.kind]);
      return;
    }

    // Deleting is the one thing Save can't take back. Ask first when it
    // reaches further than the rows themselves, as deleting one row at a
    // time did: a category with transactions labeled with it, or a section
    // with categories in it.
    const goneSections = new Set(draft.removedSectionIds);
    const goneCategories = new Set(draft.removedCategoryIds);
    categories.forEach((c) => {
      if (goneSections.has(c.section_id)) goneCategories.add(c.id);
    });
    // A split carries a label of its own, so it counts as one transaction.
    let labeled = 0;
    const count = (t: { label: { category_id?: string | null } }) => {
      if (t.label.category_id && goneCategories.has(t.label.category_id)) labeled++;
    };
    transactions.forEach(count);
    splitTransactions.forEach(count);
    const takesCategories = goneCategories.size > draft.removedCategoryIds.length;
    if (labeled > 0 || takesCategories) {
      const names = [
        ...draft.removedSectionIds.map((id) => `section “${sections.get(id)?.name || "Unnamed"}”`),
        ...draft.removedCategoryIds.map((id) => `category “${categories.get(id)?.name || "Unnamed"}”`),
      ];
      let message = `Do you want to delete ${names.join(", ")}?`;
      if (takesCategories) message += " The categories in a deleted section are deleted too.";
      if (labeled > 0) {
        message += ` ${labeled} transaction${labeled === 1 ? " is" : "s are"} labeled with deleted categories.`;
      }
      if (!window.confirm(message)) return;
    }

    isSaving.current = true;
    try {
      await saveDraft(draft, (draftId, storedId) => {
        setDraft((d) => {
          if (!d) return d;
          const swap = (n: BudgetDraft["sections"][number]) =>
            n.id === draftId
              ? { ...n, id: storedId, isNew: false }
              : n.parentId === draftId
                ? { ...n, parentId: storedId }
                : n;
          return { ...d, sections: d.sections.map(swap), categories: d.categories.map(swap) };
        });
      });
    } catch (error: unknown) {
      console.error(error);
      window.alert(error instanceof Error ? error.message : "Failed to save budget.");
      return;
    } finally {
      isSaving.current = false;
    }

    router.back();
  };

  const onDelete = async () => {
    let removed = false;
    try {
      removed = await removeBudget(budget);
    } catch (error: unknown) {
      console.error(error);
      window.alert(error instanceof Error ? error.message : "Failed to delete budget.");
      return;
    }

    // Not router.back(): that lands on the deleted budget's detail page
    // (#834). Return to the Budgets list, which still exists, as the only
    // open page: on a wide screen the deleted budget's detail page may be
    // open beside this one.
    if (removed) router.go(PATH.BUDGETS, { reset: true });
  };

  return (
    <div className="BudgetConfigPage">
      <BudgetProperties
        name={draft.budget.name}
        setName={(name) => setDraft((d) => d && { ...d, budget: { ...d.budget, name } })}
        options={options}
        setOptions={setOptions}
      />
      {!draft.isInfinite && (
        <Properties className="CapacityProperties">
          <PropertyLabel>
            <span>Capacity</span>
            <span className="smallText">per month</span>
          </PropertyLabel>
          <Property>
            <Row className="chartRow">
              <CapacityHistory
                draft={draft}
                order={order}
                colors={colors}
                cursor={cursor}
                setCursor={setCursor}
                iso_currency_code={iso_currency_code}
              />
            </Row>
            <Row className="periodRow">
              <div className="periodInfo">
                <span>{periodRange}</span>
                <span className="smallText">
                  {period === ALL_PAST && !nextPeriod
                    ? "One amount for every month"
                    : "Amounts edited below apply to this whole period"}
                </span>
              </div>
              {canRemovePeriod ? (
                <button
                  className="periodAction"
                  onClick={() => setDraft((d) => d && removePeriod(d, period))}
                >
                  Remove period
                </button>
              ) : (
                !periodStartsHere && (
                  <button
                    className="periodAction"
                    onClick={() => setDraft((d) => d && addPeriod(d, cursor))}
                  >
                    New period from {monthLabel(cursor)}
                  </button>
                )
              )}
            </Row>
            <Row className="totalRow">
              <div className="totalInfo">
                <span>Budget total</span>
                {!isTotalDerived && draft.sections.length > 0 && sectionsTotal !== budgetTotal && (
                  <span className="smallText">
                    Sections add up to {symbol}
                    {numberToCommaString(sectionsTotal, 0)}
                  </span>
                )}
              </div>
              {isTotalDerived ? (
                <span className="amount derived" title="Sum of its sections">
                  <span className="smallText">sum&nbsp;</span>
                  {symbol}
                  {numberToCommaString(budgetTotal, 0)}
                </span>
              ) : (
                <span className="amount">
                  <span className="smallText">{symbol}</span>
                  <CapacityNumberInput
                    aria-label="Budget total per month"
                    value={budgetTotal}
                    setValue={(amount) =>
                      setDraft((d) => d && setAmount(d, d.budget.id, period, Math.abs(amount)))
                    }
                    normalize={(n) => Math.floor(Math.abs(n))}
                  />
                </span>
              )}
            </Row>
            <Row className="syncRow">
              <div className="syncInfo">
                <span>Add up totals from categories</span>
                <span className="smallText">Section and budget totals follow their categories</span>
              </div>
              <ToggleInput
                aria-label="Add up totals from categories"
                checked={draft.isSynced}
                onChange={(e) => {
                  const isSynced = e.target.checked;
                  setDraft((d) => d && setSynced(d, isSynced));
                }}
              />
            </Row>
          </Property>
        </Properties>
      )}
      <FamilyEditor
        draft={draft}
        setDraft={setDraft}
        order={order}
        colors={draft.isInfinite ? undefined : colors}
        period={period}
        monthLabel={monthLabel(cursor)}
        iso_currency_code={iso_currency_code}
        focusId={focusId}
      />
      <ActionButtons onComplete={onComplete} onCancel={() => router.back()} onDelete={onDelete} />
    </div>
  );
};
