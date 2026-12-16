import { Dispatch, SetStateAction } from "react";
import { MAX_FLOAT, currencyCodeToSymbol, numberToCommaString } from "client/common";
import { Budget, Category, Section, useReorder, useAppContext } from "client";
import { Bar } from "client/components";
import EditButton from "./EditButton";
import "./index.css";

export type BarData = Budget | Section | Category;

export type BudgetType = "income" | "expense";

interface Props {
  dataId: string;
  barData: BarData;
  iso_currency_code: string;
  onClickInfo: () => void;
  onClickEdit?: () => void;
  onSetOrder?: Dispatch<SetStateAction<string[]>>;
  /** Shows the reorder handle in place of the edit button. */
  hideEditButton?: boolean;
  /** Shows neither: a row that is neither edited nor reordered here. */
  hideActions?: boolean;
  /** Extra classes after `LabeledBar`, for a page's own variant of the row. */
  className?: string;
}

export const LabeledBar = ({
  dataId,
  barData,
  iso_currency_code,
  onClickInfo,
  onClickEdit,
  onSetOrder,
  hideEditButton,
  hideActions,
  className,
}: Props) => {
  const { calculations, viewDate } = useAppContext();
  const { budgetData } = calculations;
  const date = viewDate.getEndDate();
  const interval = viewDate.getInterval();

  const { name, roll_over, roll_over_start_date } = barData;
  // All three figures from one call — rollover no longer flows separately
  // from sorted/unsorted; getSummary projects the carry forward for future
  // views and reads January for a year view internally.
  const { sorted_amount, unsorted_amount, rolled_over_amount } =
    budgetData.getSummary(barData, viewDate);

  // For synced capacities the stored `capacity[interval]` is just the
  // advisory cache, not the live sum — go through getActiveAmount so the
  // bar reflects the children-derived value when this row is synced.
  const capacityValue = barData.getActiveAmount(date, interval);
  const isInfinite = capacityValue === MAX_FLOAT || capacityValue === -MAX_FLOAT;
  const isIncome = capacityValue < 0;

  const {
    onDragStart,
    onDragEnd,
    onDragEnter,
    onGotPointerCapture,
    onTouchHandleStart,
    onTouchHandleEnd,
    onPointerEnter,
    isDragging,
    isClickAllowed,
  } = useReorder(dataId, onSetOrder);

  const startEditing = () => {
    if (isDragging || !isClickAllowed) return;
    if (onClickEdit) onClickEdit();
  };

  const total = sorted_amount + unsorted_amount;
  const leftover = capacityValue - total;

  // Guard against `/0` only for synced rows: a synced row with zero/no
  // children derives capacityValue=0, and dividing would collapse the bar
  // geometry, so treat it like infinite (no fill ratio). A NON-synced row
  // with a literal $0 capacity keeps its pre-existing behavior — `sorted /
  // 0 → Infinity` renders a full "over" bar with the alert styling — so
  // this refactor stays exactly numerically neutral for existing rows.
  const isSyncedRow = barData.getActiveCapacity(date)?.is_synced === true;
  const hasFiniteCapacity = !isInfinite && !(isSyncedRow && capacityValue === 0);
  const labeledRatio = hasFiniteCapacity ? sorted_amount / capacityValue : undefined;
  const unlabledRatio = hasFiniteCapacity ? unsorted_amount / capacityValue : undefined;

  const classes = ["LabeledBar"];
  if (className) classes.push(className);
  if (isDragging) classes.push("dragging");

  const symbol = currencyCodeToSymbol(iso_currency_code);
  const formatMoney = (n: number) => `${symbol}${numberToCommaString(Math.abs(n), 0)}`;

  const shouldShowRolledAmount =
    roll_over &&
    rolled_over_amount !== undefined &&
    roll_over_start_date &&
    roll_over_start_date < viewDate.getEndDate();

  const isOver = (isIncome ? -leftover : leftover) < 0;

  return (
    <div
      className={classes.join(" ")}
      onClick={onClickInfo}
      draggable={!!onSetOrder}
      onDragStart={onDragStart}
      onDragEnter={onDragEnter}
      onPointerEnter={onPointerEnter}
      onDragEnd={onDragEnd}
    >
      <div className="title">
        <div className="name">
          <span className="label">{name}</span>
          {!isInfinite && (
            <span className="capacity smallText">of&nbsp;{formatMoney(capacityValue)}</span>
          )}
        </div>
        {!hideActions && (
          <EditButton
            isCompact={!!hideEditButton}
            onEdit={startEditing}
            onTouchStart={onTouchHandleStart}
            onTouchEnd={onTouchHandleEnd}
            onGotPointerCapture={onGotPointerCapture}
            style={{ touchAction: "none" }}
          />
        )}
      </div>
      <div className="statusBarWithText">
        <Bar
          memoryKey={dataId}
          ratio={labeledRatio}
          unlabeledRatio={unlabledRatio}
          noAlert={isIncome}
        />
        <div className="infoText">
          <div>
            <span className="currentTotal">{formatMoney(total)}</span>
            <span className="smallText">&nbsp;{total >= 0 ? "spent" : "gained"}</span>
          </div>
          {!isInfinite && (
            <div className={isOver ? "over" : undefined}>
              <span className="currentTotal">{formatMoney(leftover)}</span>
              <span className="smallText">&nbsp;{isOver ? "over" : "left"}</span>
            </div>
          )}
        </div>
        {!isInfinite && shouldShowRolledAmount && (
          <div className="rolled smallText">
            {rolled_over_amount <= 0 ? "+" : "-"}
            {formatMoney(rolled_over_amount)}&nbsp;rolled over
          </div>
        )}
      </div>
    </div>
  );
};
