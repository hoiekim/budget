import {
  Dispatch,
  KeyboardEvent,
  PointerEvent,
  SetStateAction,
  useEffect,
  useRef,
  useState,
} from "react";
import { LocalDate, currencyCodeToSymbol, numberToCommaString } from "client/common";
import { ChevronLeftIcon, ChevronRightIcon } from "client/components";
import {
  ALL_PAST,
  BudgetDraft,
  DraftNode,
  FamilyOrder,
  activePeriodAt,
  monthKeyOf,
  shiftMonth,
  valueOf,
} from "./lib";

interface Props {
  draft: BudgetDraft;
  /** How the rows are arranged: the layers stack in the same order, the first on top. */
  order: FamilyOrder;
  /** Each section's and category's colour. */
  colors: Map<string, string>;
  cursor: string;
  setCursor: Dispatch<SetStateAction<string>>;
  iso_currency_code: string;
}

const HEIGHT = 160;
const PAD_TOP = 18;
const PAD_BOTTOM = 18;
const MIN_MONTHS = 18;

const monthLabel = (key: string, withYear = true) =>
  new LocalDate(key).toLocaleString("en-US", withYear ? { month: "short", year: "numeric" } : { month: "short" });

/** A round number at or above `n`, for the top of the chart. */
const niceMax = (n: number) => {
  if (n <= 0) return 100;
  const magnitude = Math.pow(10, Math.floor(Math.log10(n)));
  const step = [1, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find((s) => s * magnitude >= n) ?? 10;
  return step * magnitude;
};

const latestOf = (keys: string[]) => [...keys].sort()[keys.length - 1];
const earliestOf = (keys: string[]) => [...keys].sort()[0];

/**
 * The budget's capacity month by month: each category a stepped layer in its
 * colour, stacked in the order the rows below list them, and the budget's
 * total as a line over them. A section with no categories is a layer of its
 * own. With totals set by hand the line can sit apart from the stack, which
 * shows how far the categories are from the total.
 *
 * A cursor marks the month the rows below show. Dragging across the chart,
 * the arrow keys on it, or the buttons under it move it one month at a time.
 * Months outside the cursor's period are dimmed, since an amount edited below
 * applies to that whole period.
 */
export const CapacityHistory = ({
  draft,
  order,
  colors,
  cursor,
  setCursor,
  iso_currency_code,
}: Props) => {
  const divRef = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const dragging = useRef(false);

  useEffect(() => {
    const div = divRef.current;
    if (!div) return;
    const observer = new ResizeObserver((entries) => setWidth(entries[0].contentRect.width));
    observer.observe(div);
    return () => observer.disconnect();
  }, []);

  const datedPeriods = draft.periods.filter((p) => p !== ALL_PAST);
  const toMonth = (period: string) => monthKeyOf(new LocalDate(period));
  const thisMonth = monthKeyOf(new Date());

  // The months on the chart: from a little before the first dated period to
  // a few months past whichever is latest of today, the last period and the
  // cursor; at least MIN_MONTHS wide, and always holding the cursor.
  const end = shiftMonth(latestOf([thisMonth, cursor, ...datedPeriods.map(toMonth)]), 3);
  const earliest = earliestOf([
    cursor,
    ...(datedPeriods.length ? [shiftMonth(toMonth(datedPeriods[0]), -2)] : []),
  ]);
  const start = earliestOf([shiftMonth(end, -(MIN_MONTHS - 1)), earliest]);
  const months: string[] = [];
  for (let m = start; m <= end; m = shiftMonth(m, 1)) months.push(m);

  /** The column of the month a period starts in; 0 or the end when off the chart. */
  const columnOf = (period: string) =>
    period === ALL_PAST ? 0 : months.filter((m) => m < toMonth(period)).length;
  const periodStartMonths = new Set(datedPeriods.map(toMonth));

  const periodOfMonth = months.map((m) => activePeriodAt(draft.periods, m));
  const values = periodOfMonth.map((p) => valueOf(draft, draft.budget, p));

  // Top layer first, as the rows list them.
  const layerNodes: DraftNode[] = order.sections.flatMap((section) => {
    const categories = order.categoriesOf(section.id);
    return categories.length ? categories : [section];
  });
  // Stacked from the bottom: each layer's lower and upper edge per month.
  const layers: { node: DraftNode; lower: number[]; upper: number[] }[] = [];
  const stackTop = months.map(() => 0);
  [...layerNodes].reverse().forEach((node) => {
    const lower = [...stackTop];
    periodOfMonth.forEach((p, i) => (stackTop[i] += valueOf(draft, node, p)));
    if (stackTop.some((top, i) => top !== lower[i])) layers.push({ node, lower, upper: [...stackTop] });
  });

  const yMax = niceMax(Math.max(...values, ...stackTop, 0));

  const columnWidth = months.length ? width / months.length : 0;
  const xOf = (i: number) => i * columnWidth;
  const yOf = (v: number) => PAD_TOP + (1 - v / yMax) * (HEIGHT - PAD_TOP - PAD_BOTTOM);

  const cursorIndex = Math.max(months.indexOf(cursor), 0);
  const activePeriod = activePeriodAt(draft.periods, cursor);
  const nextPeriod = draft.periods[draft.periods.indexOf(activePeriod) + 1];
  const bandStart = columnOf(activePeriod);
  const bandEnd = nextPeriod ? columnOf(nextPeriod) : months.length;

  /** A stepped edge through `edge`, one flat run per month, left to right. */
  const stepsOf = (edge: number[]) =>
    edge.map((v, i) => `${i ? "L" : "M"}${xOf(i)},${yOf(v)} L${xOf(i + 1)},${yOf(v)}`).join(" ");
  /** The same edge right to left, to close a layer's outline back along its bottom. */
  const stepsBackOf = (edge: number[]) =>
    edge
      .map((v, i) => `L${xOf(i + 1)},${yOf(v)} L${xOf(i)},${yOf(v)}`)
      .reverse()
      .join(" ");

  const line = stepsOf(values);
  const baseline = yOf(0);

  const monthAt = (clientX: number) => {
    const rect = divRef.current?.getBoundingClientRect();
    if (!rect || !columnWidth) return cursor;
    const i = Math.min(Math.max(Math.floor((clientX - rect.left) / columnWidth), 0), months.length - 1);
    return months[i];
  };

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    dragging.current = true;
    e.currentTarget.setPointerCapture(e.pointerId);
    setCursor(monthAt(e.clientX));
  };
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    if (!dragging.current) return;
    const month = monthAt(e.clientX);
    if (month !== cursor) setCursor(month);
  };
  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    dragging.current = false;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
  };
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "ArrowLeft") setCursor((c) => shiftMonth(c, -1));
    else if (e.key === "ArrowRight") setCursor((c) => shiftMonth(c, 1));
    else return;
    e.preventDefault();
  };

  const symbol = currencyCodeToSymbol(iso_currency_code);
  const cursorValue = values[cursorIndex] ?? 0;
  const cursorX = xOf(cursorIndex) + columnWidth / 2;
  const tickEvery = months.length > 24 ? 6 : 3;

  return (
    <div className="CapacityHistory">
      <div
        ref={divRef}
        className="chart"
        role="slider"
        tabIndex={0}
        aria-label="Month the amounts below are for"
        aria-valuemin={0}
        aria-valuemax={months.length - 1}
        aria-valuenow={cursorIndex}
        aria-valuetext={monthLabel(cursor)}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onKeyDown={onKeyDown}
        style={{ height: HEIGHT }}
      >
        {!!width && (
          <svg width={width} height={HEIGHT} aria-hidden="true">
            {[0.5, 1].map((r) => (
              <line
                key={r}
                className="grid"
                x1={0}
                x2={width}
                y1={yOf(yMax * r)}
                y2={yOf(yMax * r)}
              />
            ))}
            {layers.map(({ node, lower, upper }) => (
              <path
                key={node.id}
                className="layer"
                d={`${stepsOf(upper)} ${stepsBackOf(lower)} Z`}
                style={{ fill: colors.get(node.id) }}
              />
            ))}
            <rect
              className="dim"
              x={0}
              y={0}
              width={xOf(bandStart)}
              height={HEIGHT - PAD_BOTTOM}
            />
            <rect
              className="dim"
              x={xOf(bandEnd)}
              y={0}
              width={Math.max(width - xOf(bandEnd), 0)}
              height={HEIGHT - PAD_BOTTOM}
            />
            <line className="axis" x1={0} x2={width} y1={baseline} y2={baseline} />
            <path className="line" d={line} />
            {[0.5, 1].map((r) => (
              <text key={r} className="yLabel" x={2} y={yOf(yMax * r) - 3}>
                {symbol}
                {numberToCommaString(yMax * r, 0)}
              </text>
            ))}
            {months.map((m, i) =>
              periodStartMonths.has(m) ? (
                <circle key={m} className="periodStart" cx={xOf(i)} cy={yOf(values[i])} r={3} />
              ) : null,
            )}
            {months.map((m, i) =>
              new LocalDate(m).getMonth() % tickEvery === 0 ? (
                <text key={m} className="xLabel" x={xOf(i) + columnWidth / 2} y={HEIGHT - 4}>
                  {new LocalDate(m).getMonth() === 0
                    ? `${monthLabel(m, false)} ${String(new LocalDate(m).getFullYear()).slice(2)}`
                    : monthLabel(m, false)}
                </text>
              ) : null,
            )}
            <line className="cursor" x1={cursorX} x2={cursorX} y1={4} y2={HEIGHT - PAD_BOTTOM} />
            <circle className="cursorDot" cx={cursorX} cy={yOf(cursorValue)} r={4} />
          </svg>
        )}
      </div>
      <div className="cursorNav">
        <button
          className="prev"
          aria-label="Previous month"
          onClick={() => setCursor((c) => shiftMonth(c, -1))}
        >
          <ChevronLeftIcon size={12} />
        </button>
        <div className="cursorLabel">
          <span className="month">{monthLabel(cursor)}</span>
          <span className="smallText">
            {symbol}
            {numberToCommaString(cursorValue, 0)}&nbsp;/&nbsp;month
          </span>
        </div>
        <button
          className="next"
          aria-label="Next month"
          onClick={() => setCursor((c) => shiftMonth(c, 1))}
        >
          <ChevronRightIcon size={12} />
        </button>
      </div>
    </div>
  );
};
