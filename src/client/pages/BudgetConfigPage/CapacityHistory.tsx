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
/** How far, in pixels, a finger moves before it counts as dragging. */
const SCRUB_SLOP = 6;
/** Between the card's edge and the amounts, and between them and the chart. */
const LABEL_INSET = 8;
const LABEL_GAP = 4;
/** How far under its line an amount starts. */
const LABEL_DROP = 2;

/** About how wide `text` sets at the labels' 10px: narrow for "," and ".". */
const labelWidth = (text: string) => [...text].reduce((w, c) => w + (",.".includes(c) ? 3 : 6), 0);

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
 * The budget's capacity month by month: each category a stepped area in its
 * colour, stacked in the order the rows below list them. A section with no
 * categories is a layer of its own, and so is a budget with no sections.
 * With totals set by hand the stack is what the sections hold, and the
 * budget's own total, which may be more or less, is a grey line over it.
 *
 * A cursor marks the month the rows below show. Dragging across the chart,
 * the arrow keys on it, or the buttons under it move it one month at a time.
 * Months outside the cursor's period are dimmed, since an amount edited below
 * applies to that whole period.
 */
interface Layer {
  node: DraftNode;
  /** The part of a row's total its rows don't take. */
  isRest: boolean;
  valueAt: (period: string) => number;
}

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
  /** The press on the chart, while it lasts. */
  const gesture = useRef<{ x: number; y: number; isScrubbing: boolean } | null>(null);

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

  const periodOfMonth = months.map((m) => activePeriodAt(draft.periods, m));
  const values = periodOfMonth.map((p) => valueOf(draft, draft.budget, p));

  // One layer per category. A section whose own total is more than its
  // categories add up to (only while totals don't add up) adds a layer for
  // the rest, above them, lighter: a section budgeted as a whole. Top layer
  // first, as the rows list them. The room a budget's sections leave it is
  // no layer: its own total is a line, which shows that room and the
  // sections taking more than it has alike.
  const sumOf = (nodes: DraftNode[], p: string) =>
    nodes.reduce((sum, n) => sum + valueOf(draft, n, p), 0);
  const restOf = (node: DraftNode, children: DraftNode[]): Layer => ({
    node,
    isRest: children.length > 0,
    valueAt: (p) => Math.max(valueOf(draft, node, p) - sumOf(children, p), 0),
  });
  const layerSpecs: Layer[] = [
    ...(order.sections.length ? [] : [restOf(draft.budget, [])]),
    ...order.sections.flatMap((section) => {
      const categories = order.categoriesOf(section.id);
      return [
        restOf(section, categories),
        ...categories.map((node) => ({
          node,
          isRest: false,
          valueAt: (p: string) => valueOf(draft, node, p),
        })),
      ];
    }),
  ];
  // Stacked from the bottom: each layer's top edge per month, the sum of it
  // and everything under it. Each is drawn as an area down to zero and painted
  // top layer first, so the one under it covers its lower part: neighbouring
  // areas meet without a seam of background between them.
  const layers: { node: DraftNode; isRest: boolean; upper: number[] }[] = [];
  const stackTop = months.map(() => 0);
  [...layerSpecs].reverse().forEach(({ node, isRest, valueAt }) => {
    const lower = [...stackTop];
    periodOfMonth.forEach((p, i) => (stackTop[i] += valueAt(p)));
    if (stackTop.some((top, i) => top !== lower[i])) {
      layers.unshift({ node, isRest, upper: [...stackTop] });
    }
  });

  // The budget's own total, where it can differ from the stack: set by hand
  // over sections.
  const totalLine = !draft.isSynced && order.sections.length ? values : undefined;

  const yMax = niceMax(Math.max(...stackTop, ...(totalLine ?? []), 0));
  const symbol = currencyCodeToSymbol(iso_currency_code);
  const ticks = [0.5, 1].map((r) => ({
    value: yMax * r,
    text: symbol + numberToCommaString(yMax * r, 0),
  }));

  // The amounts take a column of their own on the left, so no layer runs
  // under them; the months share the rest. The lines run under both.
  const left = LABEL_INSET + Math.max(...ticks.map(({ text }) => labelWidth(text))) + LABEL_GAP;
  const columnWidth = months.length ? Math.max(width - left, 0) / months.length : 0;
  const xOf = (i: number) => left + i * columnWidth;
  const yOf = (v: number) => PAD_TOP + (1 - v / yMax) * (HEIGHT - PAD_TOP - PAD_BOTTOM);

  const cursorIndex = Math.max(months.indexOf(cursor), 0);
  const activePeriod = activePeriodAt(draft.periods, cursor);
  const nextPeriod = draft.periods[draft.periods.indexOf(activePeriod) + 1];
  const bandStart = columnOf(activePeriod);
  const bandEnd = nextPeriod ? columnOf(nextPeriod) : months.length;

  /** A stepped edge through `edge`, one flat run per month, left to right. */
  const stepsOf = (edge: number[]) =>
    edge.map((v, i) => `${i ? "L" : "M"}${xOf(i)},${yOf(v)} L${xOf(i + 1)},${yOf(v)}`).join(" ");
  const baseline = yOf(0);

  const monthAt = (clientX: number) => {
    const rect = divRef.current?.getBoundingClientRect();
    if (!rect || !columnWidth) return cursor;
    const i = Math.min(
      Math.max(Math.floor((clientX - rect.left - left) / columnWidth), 0),
      months.length - 1,
    );
    return months[i];
  };

  // A mouse moves the cursor as soon as it presses. A finger may be
  // starting to scroll the page instead, so it moves the cursor only once it
  // goes sideways, or when it lifts without having moved: a tap.
  const moveTo = (clientX: number) => {
    const month = monthAt(clientX);
    if (month === cursor) return;
    // A field below that still has focus would go on showing, and taking
    // keystrokes for, the period the cursor is leaving: let it go first. A
    // mouse moves focus only after the press, and a dragging finger never.
    const active = document.activeElement;
    if (active instanceof HTMLElement && !divRef.current?.contains(active)) active.blur();
    setCursor(month);
  };
  const scrub = (e: PointerEvent<HTMLDivElement>) => {
    if (gesture.current) gesture.current.isScrubbing = true;
    if (!e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.setPointerCapture(e.pointerId);
    }
    moveTo(e.clientX);
  };
  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    // One finger, or the mouse's main button: a right click opens the
    // context menu, which may swallow the button's release.
    if (!e.isPrimary || (e.pointerType === "mouse" && e.button !== 0)) return;
    gesture.current = { x: e.clientX, y: e.clientY, isScrubbing: false };
    if (e.pointerType === "mouse") scrub(e);
  };
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const press = gesture.current;
    if (!press) return;
    if (press.isScrubbing) return scrub(e);
    const dx = Math.abs(e.clientX - press.x);
    const dy = Math.abs(e.clientY - press.y);
    if (dx > SCRUB_SLOP && dx > dy) scrub(e);
    else if (dy > SCRUB_SLOP) gesture.current = null;
  };
  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    // A tap: the pointer is going away, so there is nothing to capture.
    if (gesture.current && !gesture.current.isScrubbing) moveTo(e.clientX);
    endPress(e);
  };
  const endPress = (e: PointerEvent<HTMLDivElement>) => {
    gesture.current = null;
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

  const cursorValue = values[cursorIndex] ?? 0;
  const cursorX = xOf(cursorIndex) + columnWidth / 2;
  const tickEvery = months.length > 24 ? 6 : 3;

  return (
    <div className="CapacityHistory">
      {totalLine && (
        <div className="legend smallText" aria-hidden="true">
          <span className="total">Budget total</span>
        </div>
      )}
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
        onPointerCancel={endPress}
        onKeyDown={onKeyDown}
        style={{ height: HEIGHT }}
      >
        {!!width && (
          <svg width={width} height={HEIGHT} aria-hidden="true">
            {ticks.map(({ value }) => (
              <line
                key={value}
                className="grid"
                x1={LABEL_INSET}
                x2={width}
                y1={yOf(value)}
                y2={yOf(value)}
              />
            ))}
            {layers.map(({ node, isRest, upper }) => {
              const d = `${stepsOf(upper)} L${xOf(months.length)},${baseline} L${left},${baseline} Z`;
              const fill = colors.get(node.id);
              // A rest is its row's colour, lighter: half of it over the
              // chart's own background, which hides the layers above it.
              return isRest ? (
                <g key={node.id}>
                  <path className="underlay" d={d} />
                  <path className="layer rest" d={d} style={{ fill }} />
                </g>
              ) : (
                <path key={node.id} className="layer" d={d} style={{ fill }} />
              );
            })}
            {totalLine && (
              <g className="total">
                <path className="halo" d={stepsOf(totalLine)} />
                <path className="line" d={stepsOf(totalLine)} />
              </g>
            )}
            <rect
              className="dim"
              x={left}
              y={0}
              width={xOf(bandStart) - left}
              height={HEIGHT - PAD_BOTTOM}
            />
            <rect
              className="dim"
              x={xOf(bandEnd)}
              y={0}
              width={Math.max(width - xOf(bandEnd), 0)}
              height={HEIGHT - PAD_BOTTOM}
            />
            <line className="axis" x1={LABEL_INSET} x2={width} y1={baseline} y2={baseline} />
            {ticks.map(({ value, text }) => (
              <text key={value} className="yLabel" x={LABEL_INSET} y={yOf(value) + LABEL_DROP}>
                {text}
              </text>
            ))}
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
