// Run with: bun test --preload ./scripts/test-preload.ts index.test.tsx
import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { FilterOption } from ".";

afterEach(cleanup);

const OPTIONS = ["Unsorted", "Suggested", "Deposits"];

const renderOptions = () => {
  const selected: string[] = [];
  render(
    <div>
      {OPTIONS.map((label) => (
        <FilterOption key={label} checked={false} onSelect={() => selected.push(label)}>
          {label}
        </FilterOption>
      ))}
    </div>,
  );
  const button = (label: string) => screen.getByText(label).closest("button") as HTMLElement;
  return { selected, button };
};

const touches = (x: number, y: number) => ({ changedTouches: [{ clientX: x, clientY: y }] });

/**
 * A finger down and up on `target`. When the page lets the `touchend`
 * through, the browser follows it with a click — sent to `clickLandsOn`,
 * which is where iOS sends the click of the second of two quick taps.
 * Returns whether the page cancelled the `touchend`.
 */
const tap = (
  target: HTMLElement,
  {
    clickLandsOn = target,
    endAt = { x: 5, y: 5 },
  }: { clickLandsOn?: HTMLElement; endAt?: { x: number; y: number } } = {},
) => {
  fireEvent.touchStart(target, touches(5, 5));
  const letThrough = fireEvent.touchEnd(target, touches(endAt.x, endAt.y));
  if (letThrough) fireEvent.click(clickLandsOn);
  return !letThrough;
};

describe("FilterOption", () => {
  it("selects each of two quick taps on different rows, wherever the browser would send the click", () => {
    const { selected, button } = renderOptions();
    tap(button("Unsorted"));
    tap(button("Suggested"), { clickLandsOn: button("Unsorted") });
    expect(selected).toEqual(["Unsorted", "Suggested"]);
  });

  it("selects once per tap and cancels the browser's click for it", () => {
    const { selected, button } = renderOptions();
    expect(tap(button("Deposits"))).toBe(true);
    expect(selected).toEqual(["Deposits"]);
  });

  it.each([
    ["vertically", 5, 40],
    ["horizontally", 40, 5],
  ])(
    "treats a finger that moved %s past the slop as a scroll: no selection, click left to the browser",
    (_, x, y) => {
      const { selected, button } = renderOptions();
      fireEvent.touchStart(button("Deposits"), touches(5, 5));
      const letThrough = fireEvent.touchEnd(button("Deposits"), touches(x, y));
      expect(letThrough).toBe(true);
      expect(selected).toEqual([]);
    },
  );

  it("selects on a small wobble inside the slop", () => {
    const { selected, button } = renderOptions();
    expect(tap(button("Deposits"), { endAt: { x: 12, y: 0 } })).toBe(true);
    expect(selected).toEqual(["Deposits"]);
  });

  it("leaves a touchend the browser will not let it cancel to the browser's click", () => {
    const { selected, button } = renderOptions();
    fireEvent.touchStart(button("Deposits"), touches(5, 5));
    fireEvent.touchEnd(button("Deposits"), { ...touches(5, 5), cancelable: false });
    expect(selected).toEqual([]);
    fireEvent.click(button("Deposits"));
    expect(selected).toEqual(["Deposits"]);
  });

  it("selects on a click, the path a mouse or a key on the focused button takes", () => {
    const { selected, button } = renderOptions();
    fireEvent.click(button("Unsorted"));
    expect(selected).toEqual(["Unsorted"]);
  });
});
