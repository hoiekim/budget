import { useEffect } from "react";
import { MAX_FLOAT } from "client/common";
import {
  useAppContext,
  PATH,
  compareByOrder,
  useLocalStorageState,
  DateLabel,
  MoneyLabel,
  TransactionsPageParams,
  Budget,
} from "client";
import { BudgetBar, ChevronRightIcon, Graph, SectionBar } from "client/components";
import "./index.css";
import { useBudgetGraph } from "./lib";

export type BudgetDetailPageParams = {
  budget_id?: string;
};

export const BudgetDetailPage = () => {
  const { data, calculations, router, viewDate } = useAppContext();
  const { budgets, sections } = data;
  const { budgetData } = calculations;

  const params = router.getActiveParams(PATH.BUDGET_DETAIL);
  const budget_id = params.get("budget_id") || "";
  const budget = budgets.get(budget_id);

  const [sectionsOrder, setSectionsOrder] = useLocalStorageState<string[]>(
    `sectionsOrder_${budget_id}`,
    [],
  );

  useEffect(() => {
    setSectionsOrder((oldOrder) => {
      const set = new Set(oldOrder);
      sections.forEach((section, key) => {
        if (section.budget_id === budget_id) set.add(key);
      });
      return Array.from(set.values());
    });
  }, [sections, budget_id, setSectionsOrder]);

  const sectionBars = Array.from(sections)
    .filter(([_section_id, section]) => section.budget_id === budget_id)
    .sort(([a], [b]) => compareByOrder(sectionsOrder, a, b))
    .map(([section_id, section]) => <SectionBar key={section_id} section={section} />);

  const onClickUnsorted = () => {
    const paramObj: TransactionsPageParams = { transactions_type: "unsorted", budget_id };
    const params = new URLSearchParams(paramObj);
    router.go(PATH.TRANSACTIONS, { params });
  };

  const { graphData, graphViewDate } = useBudgetGraph(budget || new Budget());

  const date = viewDate.getEndDate();
  // Read through the year-aware summary the bar uses (getSummary), not the
  // raw single-month accessor. For a year view getEndDate() is Dec 31, so
  // budgetData.get(budget_id, date) would only see December's bucket and
  // report 0 unsorted items for the whole year.
  const { number_of_unsorted_items } = budgetData.getSummary(budget || new Budget(), viewDate);

  // Don't read `capacity.isInfinite` directly — that checks the stored
  // `month` cache which is stale for synced budgets. Check the derived
  // amount instead so a synced budget whose children are all infinite
  // correctly reports as infinite.
  const derivedAmount = budget?.getActiveAmount(date, "month") ?? 0;
  const isInfinite = Math.abs(derivedAmount) === MAX_FLOAT;

  return (
    <div className="BudgetDetailPage">
      {budget ? (
        <div className="BudgetDetail">
          <div className="summary">
            <BudgetBar budget={budget} className="hero" />
            <button
              className="unsortedRow"
              onClick={onClickUnsorted}
              disabled={!number_of_unsorted_items}
            >
              {number_of_unsorted_items ? (
                <>
                  <span>
                    <span className="unsortedDot" aria-hidden="true" />
                    {number_of_unsorted_items} unsorted transaction
                    {number_of_unsorted_items === 1 ? "" : "s"}
                  </span>
                  <ChevronRightIcon size={12} />
                </>
              ) : (
                <span>All transactions are sorted</span>
              )}
            </button>
          </div>

          {!!(graphData.lines || graphData.areas) && !isInfinite && (
            <div className="history">
              <div className="legend smallText" aria-hidden="true">
                <span className="spent">Spent</span>
                <span className="capacity">Capacity</span>
                {graphData.areas && <span className="rolled">Rolled over</span>}
              </div>
              <Graph
                input={graphData}
                labelX={new DateLabel(graphViewDate)}
                labelY={new MoneyLabel(budget.iso_currency_code)}
                memoryKey={budget_id}
              />
            </div>
          )}
          <div className="sections">
            <div className="sectionsLabel">Sections</div>
            {sectionBars.length ? (
              sectionBars
            ) : (
              <div className="noSections smallText">
                This budget has no sections yet. Edit the budget to add sections and categories.
              </div>
            )}
          </div>
        </div>
      ) : (
        // A deleted budget's detail route, a stale link, or a sync that
        // removes the budget in another tab must not render an empty
        // wrapper (#834) — name the missing budget and offer a way back.
        <div className="BudgetDetailNotFound">
          <p>This budget no longer exists.</p>
          <button onClick={() => router.go(PATH.BUDGETS)}>Back to Budgets</button>
        </div>
      )}
    </div>
  );
};
