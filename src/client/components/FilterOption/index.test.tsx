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

// x and y differ, so a start point read with its axes swapped misses the slop.
const START = { x: 50, y: 80 };

const finger = (x: number, y: number, identifier = 0) => ({ identifier, clientX: x, clientY: y });
const changed = (...touches: ReturnType<typeof finger>[]) => ({ changedTouches: touches });

/**
 * A finger down at `START` and up `moved` from it on `target`. When the
 * page lets the `touchend` through, the browser follows it with a click —
 * sent to `clickLandsOn`, which is where iOS sends the click of the second
 * of two quick taps. Returns whether the page cancelled the `touchend`.
 */
const tap = (
  target: HTMLElement,
  {
    clickLandsOn = target,
    moved = { x: 0, y: 0 },
  }: { clickLandsOn?: HTMLElement; moved?: { x: number; y: number } } = {},
) => {
  fireEvent.touchStart(target, changed(finger(START.x, START.y)));
  const letThrough = fireEvent.touchEnd(
    target,
    changed(finger(START.x + moved.x, START.y + moved.y)),
  );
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
    ["down", 0, 35],
    ["up", 0, -35],
    ["right", 35, 0],
    ["left", -35, 0],
  ])(
    "treats a finger that moved %s past the slop as a scroll: no selection, click left to the browser",
    (_, x, y) => {
      const { selected, button } = renderOptions();
      fireEvent.touchStart(button("Deposits"), changed(finger(START.x, START.y)));
      const letThrough = fireEvent.touchEnd(
        button("Deposits"),
        changed(finger(START.x + x, START.y + y)),
      );
      expect(letThrough).toBe(true);
      expect(selected).toEqual([]);
    },
  );

  it("selects on a small wobble inside the slop", () => {
    const { selected, button } = renderOptions();
    expect(tap(button("Deposits"), { moved: { x: 7, y: -7 } })).toBe(true);
    expect(selected).toEqual(["Deposits"]);
  });

  it("toggles a row once when two fingers press it and lift one after the other", () => {
    const { selected, button } = renderOptions();
    const row = button("Deposits");
    fireEvent.touchStart(row, changed(finger(100, 100, 1)));
    fireEvent.touchStart(row, changed(finger(105, 100, 2)));
    fireEvent.touchEnd(row, changed(finger(100, 100, 1)));
    fireEvent.touchEnd(row, changed(finger(105, 100, 2)));
    expect(selected).toEqual(["Deposits"]);
  });

  it("toggles a row once when two fingers press it and lift together", () => {
    const { selected, button } = renderOptions();
    const row = button("Deposits");
    fireEvent.touchStart(row, changed(finger(100, 100, 1)));
    fireEvent.touchStart(row, changed(finger(105, 100, 2)));
    fireEvent.touchEnd(row, changed(finger(100, 100, 1), finger(105, 100, 2)));
    expect(selected).toEqual(["Deposits"]);
  });

  it("leaves a touchend the browser will not let it cancel to the browser's click", () => {
    const { selected, button } = renderOptions();
    fireEvent.touchStart(button("Deposits"), changed(finger(START.x, START.y)));
    fireEvent.touchEnd(button("Deposits"), {
      ...changed(finger(START.x, START.y)),
      cancelable: false,
    });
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
