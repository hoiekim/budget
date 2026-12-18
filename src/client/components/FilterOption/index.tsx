import { ReactNode, TouchEvent, useRef } from "react";
import "./index.css";

interface Props {
  /** Reflects the option's current selected state via the checkbox tick. */
  checked: boolean;
  /** Called once per tap or click. Consumers typically wire to a `toggle(value)`
   * or `clearAll()` from `useMultiSelectQueryFilter`. */
  onSelect: () => void;
  children: ReactNode;
}

/** A touch that travels farther than this (px, either axis) is a scroll, not a tap. */
const TAP_SLOP = 10;

/**
 * A single row inside a `<PageFilterTitle>` dropdown. Renders a checkbox
 * ✓ mark + label wrapped in a full-width button. Layout / hover
 * chrome comes from the `h2.PageFilterTitle > div.select > div.options
 * > button` rules on the parent shell — this component just supplies
 * the checkbox + label content.
 *
 * A touch tap selects on `touchend` and cancels the browser's own click.
 * iOS Safari reads two quick taps as a double tap wherever a `dblclick`
 * listener is in the path — React puts one on its root, so that is
 * everywhere — and sends the second tap's click to the point of the
 * first. Left to `click`, tapping two rows quickly toggles the first row
 * twice and the second not at all.
 */
export const FilterOption = ({ checked, onSelect, children }: Props) => {
  // Keyed by finger, so a second finger on the row can't complete the first one's tap.
  const tapStart = useRef<{ id: number; x: number; y: number }>();

  const onTouchStart = (e: TouchEvent<HTMLButtonElement>) => {
    const { identifier, clientX, clientY } = e.changedTouches[0];
    tapStart.current = { id: identifier, x: clientX, y: clientY };
  };

  const onTouchEnd = (e: TouchEvent<HTMLButtonElement>) => {
    const start = tapStart.current;
    const end = start && Array.from(e.changedTouches).find((t) => t.identifier === start.id);
    if (!start || !end || !e.cancelable) return;
    if (Math.abs(end.clientX - start.x) > TAP_SLOP || Math.abs(end.clientY - start.y) > TAP_SLOP) {
      return;
    }
    e.preventDefault();
    onSelect();
  };

  return (
    <button onClick={onSelect} onTouchStart={onTouchStart} onTouchEnd={onTouchEnd}>
      <span className={"checkbox" + (checked ? " checked" : "")} aria-hidden="true" />
      <span>{children}</span>
    </button>
  );
};
