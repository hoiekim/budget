import { afterEach, beforeEach, describe, expect, it, setSystemTime } from "bun:test";
import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import { LocalDate, MAX_FLOAT } from "client/common";
import {
  Budget,
  BudgetDictionary,
  Calculations,
  Capacity,
  Category,
  CategoryDictionary,
  ContextType,
  Data,
  PATH,
  Section,
  SectionDictionary,
  SplitTransaction,
  Transaction,
  globalData,
} from "client";
import { buildContext, buildRouter, renderWithContext, resetDom, stubFetch } from "test-render";
import { BudgetConfigPage } from ".";

let fetchStub: ReturnType<typeof stubFetch> | undefined;
const originalConfirm = window.confirm;
const originalAlert = window.alert;
const originalResizeObserver = globalThis.ResizeObserver;

// The chart ends a few months from today, so by the real date the periods of 2026 leave it.
beforeEach(() => {
  setSystemTime(new Date(2026, 5, 15));
});

afterEach(() => {
  setSystemTime();
  cleanup();
  fetchStub?.restore();
  fetchStub = undefined;
  window.confirm = originalConfirm;
  window.alert = originalAlert;
  globalThis.ResizeObserver = originalResizeObserver;
  globalData.budgets = new BudgetDictionary();
  globalData.sections = new SectionDictionary();
  globalData.categories = new CategoryDictionary();
  resetDom();
});

const BUDGET_ID = "budget-under-edit";
const MAR_2026 = new LocalDate("2026-03-01");

/**
 * Budget "Home" ($2,000, $2,200 from March 2026) with section "Housing" and
 * its categories "Rent" and "Utilities", totals synced. `getActiveAmount`
 * of a synced row reads its children through `globalData`, so the family
 * lives there too.
 */
const buildFamily = () => {
  const data = new Data();
  const budget = new Budget({
    budget_id: BUDGET_ID,
    name: "Home",
    capacities: [
      new Capacity({ capacity_id: "cap-b", month: 2000, is_synced: true }),
      new Capacity({ capacity_id: "cap-b-mar", month: 2200, active_from: MAR_2026, is_synced: true }),
    ],
  });
  const housing = new Section({
    section_id: "S",
    budget_id: BUDGET_ID,
    name: "Housing",
    capacities: [new Capacity({ capacity_id: "cap-s", month: 1500, is_synced: true })],
  });
  const rent = new Category({
    category_id: "R",
    section_id: "S",
    name: "Rent",
    capacities: [new Capacity({ capacity_id: "cap-r", month: 1300 })],
  });
  const utilities = new Category({
    category_id: "U",
    section_id: "S",
    name: "Utilities",
    capacities: [new Capacity({ capacity_id: "cap-u", month: 200 })],
  });
  data.budgets.set(BUDGET_ID, budget);
  data.sections.set("S", housing);
  data.categories.set("R", rent);
  data.categories.set("U", utilities);
  globalData.budgets.set(BUDGET_ID, budget);
  globalData.sections.set("S", housing);
  globalData.categories.set("R", rent);
  globalData.categories.set("U", utilities);
  return data;
};

/**
 * Budget "Home" with the given capacities, and sections "Food" and "Fun"
 * with theirs, each with one category per amount given. Nothing adds up.
 */
const buildRows = (
  budgetCapacities: Capacity[],
  sectionRows: { id: string; name: string; month: number; categories: number[] }[] = [],
) => {
  const data = new Data();
  const budget = new Budget({ budget_id: BUDGET_ID, name: "Home", capacities: budgetCapacities });
  data.budgets.set(BUDGET_ID, budget);
  globalData.budgets.set(BUDGET_ID, budget);
  for (const row of sectionRows) {
    const section = new Section({
      section_id: row.id,
      budget_id: BUDGET_ID,
      name: row.name,
      capacities: [new Capacity({ month: row.month })],
    });
    data.sections.set(row.id, section);
    globalData.sections.set(row.id, section);
    row.categories.forEach((month, i) => {
      const category = new Category({
        category_id: `${row.id}${i}`,
        section_id: row.id,
        name: `${row.name} ${i}`,
        capacities: [new Capacity({ month })],
      });
      data.categories.set(category.id, category);
      globalData.categories.set(category.id, category);
    });
  }
  return data;
};

const newSectionRoute = {
  path: "/api/new-section",
  response: {
    status: "success",
    body: { section: { section_id: "S2", budget_id: BUDGET_ID, name: "New Section" } },
  },
};

/** A drag reorders at most once per 100ms, across the app: let an earlier test's lapse. */
const afterLastDrag = () => new Promise((resolve) => setTimeout(resolve, 110));

/** Adds a section named "Pets" on the page. */
const addPets = () => {
  act(() => {
    fireEvent.click(screen.getByText(/Add\s+section/));
  });
  act(() => {
    fireEvent.change(document.activeElement as HTMLInputElement, { target: { value: "Pets" } });
  });
};

/** A context whose `setData` writes to `store`, so a test can read what a save stored. */
const buildStoreContext = (data: Data, params = { budget_id: BUDGET_ID }) => {
  const store = { data };
  const setData: ContextType["setData"] = (action) => {
    store.data = typeof action === "function" ? action(store.data) : action;
  };
  const { router, calls } = buildRouter(PATH.BUDGET_CONFIG, new URLSearchParams(params));
  return { store, calls, context: buildContext({ data, setData, router }) };
};

const nameField = () => screen.getByLabelText("Budget name") as HTMLInputElement;
const cursorMonth = () => document.querySelector(".CapacityHistory .cursorLabel .month")?.textContent;
const requests = () => fetchStub?.calls.requests.map((r) => `${r.method} ${r.url}`) ?? [];

/** The chart draws once it knows its width, which the test DOM never lays out. */
const measureChart = () => {
  globalThis.ResizeObserver = class {
    constructor(private callback: ResizeObserverCallback) {}
    observe() {
      const entry = { contentRect: { width: 360 } } as ResizeObserverEntry;
      this.callback([entry], this as unknown as ResizeObserver);
    }
    unobserve() {}
    disconnect() {}
  };
};

/** Where the months start: the amounts take a column left of them. */
const plotLeft = () =>
  Number(document.querySelector(".CapacityHistory rect.dim")!.getAttribute("x"));

const layerFills = () =>
  [...document.querySelectorAll<SVGPathElement>(".CapacityHistory path.layer")].map(
    (e) => e.style.fill,
  );

const rollOverToggle = () => screen.getByLabelText("Rolls over to the next month") as HTMLInputElement;

const save = async () => {
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: /Save/ }));
  });
};

describe("BudgetConfigPage", () => {
  it("shows the budget with its sections and categories on one page", () => {
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);

    expect(nameField().value).toBe("Home");
    const sectionNames = screen.getAllByLabelText("Section name") as HTMLInputElement[];
    expect(sectionNames.map((e) => e.value)).toEqual(["Housing"]);
    const categoryNames = screen.getAllByLabelText("Category name") as HTMLInputElement[];
    expect(categoryNames.map((e) => e.value)).toEqual(["Rent", "Utilities"]);
    // Synced: the totals add up and aren't fields.
    expect(screen.queryByLabelText("Budget total per month")).toBeNull();
    expect(document.querySelector(".totalRow .amount.derived")?.textContent).toBe("sum\u00a0$1,500");
  });

  it("labels every section of the page, the name in a row of its own as other settings pages do", () => {
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);

    const boxes = [...document.querySelectorAll(".Properties > .property")];
    expect(boxes.length).toBeGreaterThan(0);
    const labels = boxes.map((box) => box.previousElementSibling);
    expect(labels.every((label) => label?.classList.contains("propertyLabel"))).toBe(true);
    expect(labels.map((label) => label?.firstChild?.textContent)).toEqual([
      "Budget\u00a0Details",
      "Budget type",
      "Limit",
      "Capacity",
    ]);
    const nameRow = nameField().closest(".row.keyValue");
    expect(nameRow?.querySelector(".propertyName")?.textContent).toBe("Name");
    expect(document.querySelector(".FamilyEditor > .label")?.textContent).toContain(
      "Sections & categories",
    );
  });

  it("opens a budget's settings from an old link to one of its categories", () => {
    const data = buildFamily();
    const { context } = buildStoreContext(data, { category_id: "U" } as never);
    renderWithContext(<BudgetConfigPage />, context);

    expect(nameField().value).toBe("Home");
    expect((document.activeElement as HTMLInputElement | null)?.value).toBe("Utilities");
  });

  it("keeps a pending edit when a sync or recalculation re-renders the same budget", () => {
    const data = buildFamily();
    const { context } = buildStoreContext(data);
    const { rerenderWithContext } = renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.change(nameField(), { target: { value: "House" } });
      fireEvent.click(rollOverToggle());
    });

    // A sync stores new instances of the same rows; a recalculation follows.
    act(() => {
      rerenderWithContext({ ...context, data: buildFamily(), calculations: new Calculations() });
    });

    expect(nameField().value).toBe("House");
    expect(rollOverToggle().checked).toBe(true);
  });

  it("starts over when the user opens a different budget", () => {
    const data = buildFamily();
    const other = new Budget({
      budget_id: "other-budget",
      name: "Utilities",
      capacities: [new Capacity({ month: 120 })],
    });
    data.budgets.set("other-budget", other);
    const { context } = buildStoreContext(data);
    const { rerenderWithContext } = renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.click(rollOverToggle());
    });

    const { router } = buildRouter(
      PATH.BUDGET_CONFIG,
      new URLSearchParams({ budget_id: "other-budget" }),
    );
    act(() => {
      rerenderWithContext({ ...context, router });
    });

    expect(nameField().value).toBe("Utilities");
    expect(rollOverToggle().checked).toBe(false);
    expect(screen.queryAllByLabelText("Section name")).toHaveLength(0);
  });

  it("moves the month the amounts are for with the previous and next buttons", () => {
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);

    // The test context's view month.
    expect(cursorMonth()).toBe("Jan 2026");
    expect(document.querySelector(".periodRow .periodInfo")?.textContent).toContain(
      "Before Mar 2026",
    );

    act(() => {
      fireEvent.click(screen.getByLabelText("Next month"));
      fireEvent.click(screen.getByLabelText("Next month"));
    });
    expect(cursorMonth()).toBe("Mar 2026");
    expect(document.querySelector(".periodRow .periodInfo")?.textContent).toContain(
      "Since Mar 2026",
    );
    // A period starting here can be removed; the first one can't.
    expect(screen.getByRole("button", { name: "Remove period" })).toBeTruthy();

    act(() => {
      fireEvent.click(screen.getByLabelText("Previous month"));
    });
    expect(cursorMonth()).toBe("Feb 2026");
    expect(screen.getByRole("button", { name: "New period from Feb 2026" })).toBeTruthy();
  });

  it("moves the month with the arrow keys on the chart", () => {
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });

    act(() => {
      fireEvent.keyDown(chart, { key: "ArrowLeft" });
    });
    expect(cursorMonth()).toBe("Dec 2025");
  });

  it("keeps its own focus when pressed, so the arrow keys go on moving the month", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });
    chart.getBoundingClientRect = () => ({ left: 0, top: 0, width: 360 }) as DOMRect;
    const mouse = { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientY: 50 };
    act(() => {
      chart.focus();
    });
    const before = cursorMonth();

    act(() => {
      fireEvent.pointerDown(chart, { ...mouse, clientX: plotLeft() + 1 });
    });
    act(() => {
      fireEvent.pointerUp(chart, { ...mouse, clientX: plotLeft() + 1 });
    });
    expect(cursorMonth()).not.toBe(before);
    expect(document.activeElement).toBe(chart);
  });

  it("moves the month on a tap or a sideways drag, but not when a finger scrolls the page", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });
    chart.getBoundingClientRect = () => ({ left: 0, top: 0, width: 360 }) as DOMRect;
    const months = Number(chart.getAttribute("aria-valuemax")) + 1;
    const xOf = (month: number) => plotLeft() + (month + 0.5) * ((360 - plotLeft()) / months);
    const touch = { pointerId: 1, pointerType: "touch", isPrimary: true };
    const before = cursorMonth();

    // A vertical swipe that starts on the chart: the page scrolls, so the
    // browser cancels the press.
    act(() => {
      fireEvent.pointerDown(chart, { ...touch, clientX: xOf(0), clientY: 50 });
      fireEvent.pointerMove(chart, { ...touch, clientX: xOf(0), clientY: 20 });
      fireEvent.pointerCancel(chart, { ...touch, clientX: xOf(0), clientY: 20 });
    });
    expect(cursorMonth()).toBe(before);

    // A tap.
    act(() => {
      fireEvent.pointerDown(chart, { ...touch, clientX: xOf(1), clientY: 50 });
      fireEvent.pointerUp(chart, { ...touch, clientX: xOf(1), clientY: 50 });
    });
    const tapped = cursorMonth();
    expect(tapped).not.toBe(before);

    // A sideways drag.
    act(() => {
      fireEvent.pointerDown(chart, { ...touch, clientX: xOf(1), clientY: 50 });
      fireEvent.pointerMove(chart, { ...touch, clientX: xOf(3), clientY: 52 });
    });
    expect(cursorMonth()).not.toBe(tapped);
  });

  it("stacks each category as a layer in its swatch's colour, in the order the rows are arranged", () => {
    // The swatch beside a row's name field.
    const swatchOf = (name: string) =>
      screen.getByDisplayValue(name).parentElement!.querySelector<HTMLElement>(".swatch")!.style
        .backgroundColor;
    measureChart();

    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const rent = swatchOf("Rent");
    const utilities = swatchOf("Utilities");
    expect(rent).not.toBe(utilities);
    expect(swatchOf("Housing")).not.toBe(rent);
    // The first row's layer is the top one, painted first so the rest
    // overlap its lower part.
    expect(layerFills()).toEqual([rent, utilities]);

    // Arranged the other way round on this device: the layers swap, the colours don't.
    cleanup();
    window.localStorage.setItem("categoriesOrder_S", JSON.stringify(["U", "R"]));
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    expect(swatchOf("Rent")).toBe(rent);
    expect(layerFills()).toEqual([utilities, rent]);
  });

  describe("pressed while an amount has focus", () => {
    // $2,000, $4,000 from March 2026, with a $300 category; the cursor
    // starts in January.
    const render = () => {
      const data = buildRows(
        [new Capacity({ month: 2000 }), new Capacity({ month: 4000, active_from: MAR_2026 })],
        [{ id: "F", name: "Food", month: 300, categories: [300] }],
      );
      measureChart();
      renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);
      const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });
      chart.getBoundingClientRect = () => ({ left: 0, top: 0, width: 360 }) as DOMRect;
      const months = Number(chart.getAttribute("aria-valuemax")) + 1;
      const march = Number(chart.getAttribute("aria-valuenow")) + 2;
      const marchX = plotLeft() + (march + 0.5) * ((360 - plotLeft()) / months);
      return { chart, marchX };
    };
    const total = () => screen.getByLabelText("Budget total per month") as HTMLInputElement;
    const category = () =>
      screen.getByLabelText("Category Food 0 amount per month") as HTMLInputElement;
    const type = (input: HTMLInputElement, value: string) => {
      act(() => {
        input.focus();
      });
      act(() => {
        fireEvent.change(input, { target: { value } });
      });
    };
    const backToJanuary = () => {
      act(() => {
        fireEvent.click(screen.getByLabelText("Previous month"));
        fireEvent.click(screen.getByLabelText("Previous month"));
      });
      expect(cursorMonth()).toBe("Jan 2026");
    };

    it("keeps each month's amounts, and shows the month the mouse picked", () => {
      const { chart, marchX } = render();
      const mouse = { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientY: 50 };
      for (const [input, typed, march] of [
        [total, "2500", "4,000"],
        [category, "350", "300"],
      ] as const) {
        type(input(), typed);
        // Each its own event, as in a browser: the page shows the month the
        // press picked before the button, going down, moves focus.
        act(() => {
          fireEvent.pointerDown(chart, { ...mouse, clientX: marchX });
        });
        act(() => {
          chart.focus();
        });
        act(() => {
          fireEvent.pointerUp(chart, { ...mouse, clientX: marchX });
        });
        expect(cursorMonth()).toBe("Mar 2026");
        expect(input().value).toBe(march);
        backToJanuary();
        expect(input().value).toBe(Number(typed).toLocaleString("en-US"));
      }
    });

    it("lets go of the amount as a finger drags the month away from it", () => {
      const { chart, marchX } = render();
      const touch = { pointerId: 1, pointerType: "touch", isPrimary: true, clientY: 50 };
      type(category(), "350");
      // A dragging finger moves no focus of its own.
      act(() => {
        fireEvent.pointerDown(chart, { ...touch, clientX: marchX - 40 });
      });
      act(() => {
        fireEvent.pointerMove(chart, { ...touch, clientX: marchX });
      });
      expect(cursorMonth()).toBe("Mar 2026");
      expect(document.activeElement).not.toBe(category());
      expect(category().value).toBe("300");
      backToJanuary();
      expect(category().value).toBe("350");
    });
  });

  it("draws a plan that adds up as areas only, with the cursor as the one line over them", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);

    const svg = document.querySelector(".CapacityHistory svg")!;
    const areas = [...svg.querySelectorAll("path.layer")].map((e) => e.getAttribute("d")!);
    expect(areas.length).toBe(2);
    // Each area reaches down to the axis, so the one painted over it leaves
    // no gap of background between them.
    const baseline = svg.querySelector("line.axis")!.getAttribute("y1");
    areas.forEach((d) => expect(d).toMatch(new RegExp(`L${plotLeft()},${baseline} Z$`)));
    // No total line, and no dots on it or on the cursor.
    expect(svg.querySelectorAll("path:not(.layer), circle").length).toBe(0);
    expect(svg.querySelectorAll("line.cursor").length).toBe(1);
  });

  it("fills the chart with the budget itself while it has no sections", () => {
    const data = new Data();
    const budget = new Budget({
      budget_id: BUDGET_ID,
      name: "Home",
      capacities: [new Capacity({ capacity_id: "cap-b", month: 900 })],
    });
    data.budgets.set(BUDGET_ID, budget);
    globalData.budgets.set(BUDGET_ID, budget);
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);

    expect(layerFills().length).toBe(1);
    // Its own total is the layer's top: no line traces it, and no key.
    expect(document.querySelector(".CapacityHistory .total")).toBeNull();
    expect(document.querySelector(".CapacityHistory .legend")).toBeNull();
  });

  it("draws a section budgeted as a whole, with its categories left at zero", () => {
    const data = new Data();
    const budget = new Budget({
      budget_id: BUDGET_ID,
      name: "Home",
      capacities: [new Capacity({ month: 600 })],
    });
    const food = new Section({
      section_id: "F",
      budget_id: BUDGET_ID,
      name: "Food",
      capacities: [new Capacity({ month: 600 })],
    });
    const groceries = new Category({ category_id: "G", section_id: "F", name: "Groceries" });
    data.budgets.set(BUDGET_ID, budget);
    data.sections.set("F", food);
    data.categories.set("G", groceries);
    globalData.budgets.set(BUDGET_ID, budget);
    globalData.sections.set("F", food);
    globalData.categories.set("G", groceries);
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);

    // The section's $600 its categories don't take: one lighter layer.
    const rest = document.querySelectorAll<SVGPathElement>(".CapacityHistory path.layer.rest");
    expect(rest).toHaveLength(1);
    expect(layerFills()).toEqual([rest[0].style.fill]);
    // The axis reaches the budget's total.
    const top = [...document.querySelectorAll(".CapacityHistory .yLabel")].map((e) => e.textContent);
    expect(top).toContain("$600");
  });

  describe("with totals set by hand", () => {
    /** The heights the line runs at, left to right, one per flat run. */
    const totalLineHeights = () => {
      const d = document.querySelector(".CapacityHistory .total > .line")!.getAttribute("d")!;
      const ys = [...d.matchAll(/[ML][\d.]+,([\d.]+)/g)].map((m) => Number(m[1]));
      return ys.filter((y, i) => y !== ys[i - 1]);
    };
    const gridHeights = () =>
      [...document.querySelectorAll(".CapacityHistory line.grid")].map((e) =>
        Number(e.getAttribute("y1")),
      );
    const legend = () => document.querySelector(".CapacityHistory .legend")?.textContent;

    it("draws the budget's own total as a line, and the room its sections leave as none", () => {
      // $1,000 budget, a $600 section whose categories take $800.
      const data = buildRows(
        [new Capacity({ month: 1000 })],
        [{ id: "F", name: "Food", month: 600, categories: [400, 400] }],
      );
      measureChart();
      renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);

      // The categories alone: $200 of room, but no layer for it, and none
      // for a section whose categories take more than it has.
      expect(layerFills()).toHaveLength(2);
      expect(document.querySelectorAll(".CapacityHistory path.layer.rest")).toHaveLength(0);
      const labels = [...document.querySelectorAll(".CapacityHistory .yLabel")].map(
        (e) => e.textContent,
      );
      expect(labels).toEqual(["$500", "$1,000"]);
      expect(totalLineHeights()).toEqual([gridHeights()[1]]);
      expect(legend()).toBe("Budget total");
    });

    it("steps the line from period to period, under the sections or over them", () => {
      // $500, then $1,000 from March 2026, over sections that take $800.
      const data = buildRows(
        [new Capacity({ month: 500 }), new Capacity({ month: 1000, active_from: MAR_2026 })],
        [{ id: "F", name: "Food", month: 800, categories: [400, 400] }],
      );
      measureChart();
      renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);

      // The axis reaches the higher of the two: the line, from March.
      const [half, top] = gridHeights();
      expect(totalLineHeights()).toEqual([half, top]);
    });

    it("drops the line and its key once totals add up from categories", () => {
      const data = buildRows(
        [new Capacity({ month: 1000 })],
        [{ id: "F", name: "Food", month: 600, categories: [400, 400] }],
      );
      measureChart();
      renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);
      expect(document.querySelector(".CapacityHistory .total")).not.toBeNull();

      act(() => {
        fireEvent.click(screen.getByLabelText("Add up totals from categories"));
      });
      expect(document.querySelector(".CapacityHistory .total")).toBeNull();
      expect(legend()).toBeUndefined();
    });
  });

  it("sets the amounts left of the layers, under their lines, which run under both", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const left = plotLeft();
    expect(left).toBeGreaterThan(0);

    // Every layer starts where the months do, right of the amounts.
    const layers = [...document.querySelectorAll<SVGPathElement>(".CapacityHistory path.layer")];
    expect(layers.length).toBeGreaterThan(0);
    for (const layer of layers) {
      expect(Number(layer.getAttribute("d")!.match(/^M([\d.]+),/)![1])).toBe(left);
    }
    // The lines and the axis start at the amounts, not at the months.
    const lines = [...document.querySelectorAll(".CapacityHistory line.grid")];
    const axis = document.querySelector(".CapacityHistory line.axis")!;
    const lineStart = Number(axis.getAttribute("x1"));
    expect(lineStart).toBeGreaterThan(0);
    expect(lineStart).toBeLessThan(left);
    expect(lines.map((line) => Number(line.getAttribute("x1")))).toEqual(
      lines.map(() => lineStart),
    );

    // Each amount starts with its line, just under it, short of the months.
    const labels = [...document.querySelectorAll(".CapacityHistory .yLabel")];
    expect(labels).toHaveLength(2);
    labels.forEach((label, i) => {
      expect(Number(label.getAttribute("x"))).toBe(lineStart);
      const drop = Number(label.getAttribute("y")) - Number(lines[i].getAttribute("y1"));
      expect(drop).toBeGreaterThan(0);
      expect(drop).toBeLessThan(5);
    });
  });

  it("fits the months between the amounts and the chart's right edge, dimming none of them", () => {
    // One period, from before the chart starts and with no end: every
    // month is in the cursor's period.
    const data = new Data();
    const budget = new Budget({
      budget_id: BUDGET_ID,
      name: "Home",
      capacities: [new Capacity({ capacity_id: "cap-b", month: 900 })],
    });
    data.budgets.set(BUDGET_ID, budget);
    globalData.budgets.set(BUDGET_ID, budget);
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);

    const svg = document.querySelector(".CapacityHistory svg")!;
    const left = plotLeft();
    expect(left).toBeGreaterThan(0);
    const baseline = svg.querySelector("line.axis")!.getAttribute("y1");

    // The layer runs from the amounts to the chart's right edge, no further.
    const layers = [...svg.querySelectorAll("path.layer")].map((e) => e.getAttribute("d")!);
    expect(layers).toHaveLength(1);
    expect(layers[0]).toMatch(new RegExp(`L360,${baseline} L${left},${baseline} Z$`));

    // Neither dimmed stretch takes any of the months.
    const dims = [...svg.querySelectorAll("rect.dim")];
    expect(dims.map((rect) => Number(rect.getAttribute("x")))).toEqual([left, 360]);
    expect(dims.map((rect) => Number(rect.getAttribute("width")))).toEqual([0, 0]);
  });

  it("picks the month under the pointer, and the first one from beside the amounts", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });
    chart.getBoundingClientRect = () => ({ left: 0, top: 0, width: 360 }) as DOMRect;
    const months = Number(chart.getAttribute("aria-valuemax")) + 1;
    const xOf = (month: number) => plotLeft() + (month + 0.5) * ((360 - plotLeft()) / months);
    const mouse = { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientY: 50 };
    const click = (clientX: number) => {
      act(() => {
        fireEvent.pointerDown(chart, { ...mouse, clientX });
        fireEvent.pointerUp(chart, { ...mouse, clientX });
      });
      return Number(chart.getAttribute("aria-valuenow"));
    };

    // Up to the month it starts on: later ones widen the chart.
    const start = Number(chart.getAttribute("aria-valuenow"));
    expect(start).toBeGreaterThan(2);
    expect(click(xOf(1))).toBe(1);
    expect(click(xOf(start))).toBe(start);
    expect(click(xOf(start - 1))).toBe(start - 1);
    expect(click(1)).toBe(0);
  });

  it("moves the month with the mouse's main button only", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });
    chart.getBoundingClientRect = () => ({ left: 0, top: 0, width: 360 }) as DOMRect;
    const mouse = { pointerId: 1, pointerType: "mouse", isPrimary: true, clientY: 50 };
    const before = cursorMonth();

    act(() => {
      fireEvent.pointerDown(chart, { ...mouse, button: 2, clientX: 5 });
    });
    expect(cursorMonth()).toBe(before);

    act(() => {
      fireEvent.pointerDown(chart, { ...mouse, button: 0, clientX: 5 });
      fireEvent.pointerUp(chart, { ...mouse, button: 0, clientX: 5 });
    });
    expect(cursorMonth()).not.toBe(before);
  });

  it("lets a tapping finger go without capturing it", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });
    chart.getBoundingClientRect = () => ({ left: 0, top: 0, width: 360 }) as DOMRect;
    const captured: number[] = [];
    chart.setPointerCapture = (pointerId: number) => {
      captured.push(pointerId);
    };
    chart.hasPointerCapture = () => false;
    const touch = { pointerId: 1, pointerType: "touch", isPrimary: true, clientY: 50 };
    const before = cursorMonth();

    act(() => {
      fireEvent.pointerDown(chart, { ...touch, clientX: 5 });
      fireEvent.pointerUp(chart, { ...touch, clientX: 5 });
    });

    expect(cursorMonth()).not.toBe(before);
    expect(captured).toEqual([]);
  });

  it("saves the rows an edit changes, keeping each period's capacity id", async () => {
    const data = buildFamily();
    const { store, context, calls } = buildStoreContext(data);
    fetchStub = stubFetch([
      { path: "/api/budget", response: { status: "success" } },
      { path: "/api/section", response: { status: "success" } },
      { path: "/api/category", response: { status: "success" } },
    ]);
    renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.change(screen.getByLabelText("Category Rent amount per month"), {
        target: { value: "1350" },
      });
    });
    await save();

    // Rent and the totals it adds to; Utilities reads the same as before.
    expect(requests()).toEqual(["POST /api/budget", "POST /api/section", "POST /api/category"]);
    expect(store.data.categories.get("U")).toBe(data.categories.get("U"));
    expect(calls.back).toBe(1);

    // The edit lands in the period on screen, before March.
    const rent = store.data.categories.get("R")!;
    expect(rent.getActiveCapacity(new Date(2026, 0, 31)).month).toBe(1350);
    // Every row has the family's two periods; stored ones keep their ids.
    const budget = store.data.budgets.get(BUDGET_ID)!;
    expect(budget.sortCapacities().map((c) => c.capacity_id)).toEqual(["cap-b", "cap-b-mar"]);
    const housing = store.data.sections.get("S")!;
    expect(housing.capacities).toHaveLength(2);
    expect(housing.sortCapacities()[0].capacity_id).toBe("cap-s");
    expect(housing.capacities.every((c) => c.is_synced)).toBe(true);
    expect(rent.capacities.every((c) => !c.is_synced)).toBe(true);
  });

  it("makes the sections and categories added on the page only when saved", async () => {
    const data = buildFamily();
    const { store, context } = buildStoreContext(data);
    fetchStub = stubFetch([
      {
        path: "/api/new-section",
        response: {
          status: "success",
          body: { section: { section_id: "S2", budget_id: BUDGET_ID, name: "New Section" } },
        },
      },
      {
        path: "/api/new-category",
        response: {
          status: "success",
          body: { category: { category_id: "C2", section_id: "S2", name: "New Category" } },
        },
      },
      { path: "/api/budget", response: { status: "success" } },
      { path: "/api/section", response: { status: "success" } },
      { path: "/api/category", response: { status: "success" } },
    ]);
    renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.click(screen.getByText(/Add\s+section/));
    });
    // The new row's name field takes the cursor.
    const sectionName = document.activeElement as HTMLInputElement;
    expect(sectionName.getAttribute("aria-label")).toBe("Section name");
    act(() => {
      fireEvent.change(sectionName, { target: { value: "Pets" } });
    });
    const addCategoryButtons = screen.getAllByText(/Add category/);
    act(() => {
      fireEvent.click(addCategoryButtons[addCategoryButtons.length - 1]);
    });
    act(() => {
      fireEvent.change(document.activeElement as HTMLInputElement, { target: { value: "Vet" } });
    });
    act(() => {
      fireEvent.change(screen.getByLabelText("Category Vet amount per month"), {
        target: { value: "40" },
      });
    });
    expect(requests()).toEqual([]);

    await save();

    expect(requests()).toEqual([
      `GET /api/new-section?parent=${BUDGET_ID}`,
      "GET /api/new-category?parent=S2",
      "POST /api/budget",
      "POST /api/section",
      "POST /api/category",
    ]);
    const pets = store.data.sections.get("S2")!;
    expect(pets.name).toBe("Pets");
    expect(pets.capacities).toHaveLength(2);
    const vet = store.data.categories.get("C2")!;
    expect(vet.name).toBe("Vet");
    expect(vet.section_id).toBe("S2");
    expect(vet.getActiveCapacity(new Date(2026, 0, 31)).month).toBe(40);
    // No temporary id reaches the store.
    expect(Array.from(store.data.sections.keys()).some((id) => id.startsWith("new-"))).toBe(false);
  });

  it("saves only the budget when only its name changed", async () => {
    const { context } = buildStoreContext(buildFamily());
    fetchStub = stubFetch([{ path: "/api/budget", response: { status: "success" } }]);
    renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.change(nameField(), { target: { value: "Household" } });
    });
    await save();

    expect(requests()).toEqual(["POST /api/budget"]);
  });

  it("makes an added section once, however often Save is tapped while it runs", async () => {
    const { store, context } = buildStoreContext(buildFamily());
    fetchStub = stubFetch([
      {
        path: "/api/new-section",
        response: {
          status: "success",
          body: { section: { section_id: "S2", budget_id: BUDGET_ID, name: "New Section" } },
        },
      },
      { path: "/api/budget", response: { status: "success" } },
      { path: "/api/section", response: { status: "success" } },
    ]);
    renderWithContext(<BudgetConfigPage />, context);
    act(() => {
      fireEvent.click(screen.getByText(/Add\s+section/));
    });
    act(() => {
      fireEvent.change(document.activeElement as HTMLInputElement, { target: { value: "Pets" } });
    });

    await act(async () => {
      const button = screen.getByRole("button", { name: /Save/ });
      fireEvent.click(button);
      fireEvent.click(button);
    });

    expect(requests().filter((r) => r.startsWith("GET"))).toEqual([
      `GET /api/new-section?parent=${BUDGET_ID}`,
    ]);
    expect([...store.data.sections.values()].filter((s) => s.name === "Pets")).toHaveLength(1);
  });

  it("saves the rows a failed Save made, rather than making them again", async () => {
    const alerts: string[] = [];
    window.alert = (message?: string) => {
      alerts.push(String(message));
    };
    const { store, context } = buildStoreContext(buildFamily());
    const budgetRoute = { path: "/api/budget", response: { status: "error", message: "Offline" } };
    fetchStub = stubFetch([
      {
        path: "/api/new-section",
        response: {
          status: "success",
          body: { section: { section_id: "S2", budget_id: BUDGET_ID, name: "New Section" } },
        },
      },
      budgetRoute,
      { path: "/api/section", response: { status: "success" } },
    ]);
    const { rerenderWithContext } = renderWithContext(<BudgetConfigPage />, context);
    act(() => {
      fireEvent.click(screen.getByText(/Add\s+section/));
    });
    act(() => {
      fireEvent.change(document.activeElement as HTMLInputElement, { target: { value: "Pets" } });
    });

    await save();
    expect(alerts).toEqual(["Offline"]);
    // The section made before the failure is in the store, as the app re-renders with it.
    expect(store.data.sections.get("S2")?.name).toBe("New Section");
    act(() => {
      rerenderWithContext({ ...context, data: store.data });
    });

    budgetRoute.response = { status: "success", message: "" };
    await save();

    expect(requests().filter((r) => r.includes("new-section"))).toHaveLength(1);
    expect(requests().at(-1)).toBe("POST /api/section");
    expect(store.data.sections.get("S2")?.name).toBe("Pets");
  });

  it("gives a row a failed Save made the budget's options on retry, not the defaults it was made with", async () => {
    window.alert = () => {};
    // An unlimited budget that rolls over.
    const data = buildRows([new Capacity({ capacity_id: "cap-b", month: MAX_FLOAT })]);
    const budget = data.budgets.get(BUDGET_ID)!;
    budget.roll_over = true;
    budget.roll_over_start_date = new LocalDate("2025-06-01");
    const { store, context } = buildStoreContext(data);
    const sectionRoute = {
      path: "/api/section",
      response: { status: "error", message: "Offline" },
    };
    fetchStub = stubFetch([newSectionRoute, sectionRoute]);
    const { rerenderWithContext } = renderWithContext(<BudgetConfigPage />, context);
    addPets();

    await save();
    // Made, with the server's defaults, but not saved.
    const made = store.data.sections.get("S2")!;
    expect(made.capacities[0].month).toBe(0);
    expect(made.roll_over).toBe(false);
    act(() => {
      rerenderWithContext({ ...context, data: store.data });
    });

    sectionRoute.response = { status: "success", message: "" };
    await save();

    const pets = store.data.sections.get("S2")!;
    expect(pets.name).toBe("Pets");
    expect(pets.capacities.map((c) => c.month)).toEqual([MAX_FLOAT]);
    expect(pets.roll_over).toBe(true);
    expect(pets.roll_over_start_date?.getTime()).toBe(new LocalDate("2025-06-01").getTime());
  });

  it("gives a category a failed Save made the budget's options on retry too", async () => {
    window.alert = () => {};
    const data = buildRows(
      [new Capacity({ capacity_id: "cap-b", month: MAX_FLOAT })],
      [{ id: "F", name: "Food", month: MAX_FLOAT, categories: [] }],
    );
    const budget = data.budgets.get(BUDGET_ID)!;
    budget.roll_over = true;
    budget.roll_over_start_date = new LocalDate("2025-06-01");
    const { store, context } = buildStoreContext(data);
    const categoryRoute = {
      path: "/api/category",
      response: { status: "error", message: "Offline" },
    };
    fetchStub = stubFetch([
      {
        path: "/api/new-category",
        response: {
          status: "success",
          body: { category: { category_id: "C2", section_id: "F", name: "New Category" } },
        },
      },
      categoryRoute,
    ]);
    const { rerenderWithContext } = renderWithContext(<BudgetConfigPage />, context);
    act(() => {
      fireEvent.click(screen.getByText(/Add category/));
    });
    act(() => {
      fireEvent.change(document.activeElement as HTMLInputElement, { target: { value: "Vet" } });
    });

    await save();
    expect(store.data.categories.get("C2")!.capacities[0].month).toBe(0);
    act(() => {
      rerenderWithContext({ ...context, data: store.data });
    });

    categoryRoute.response = { status: "success", message: "" };
    await save();

    const vet = store.data.categories.get("C2")!;
    expect(vet.name).toBe("Vet");
    expect(vet.capacities.map((c) => c.month)).toEqual([MAX_FLOAT]);
    expect(vet.roll_over).toBe(true);
  });

  it("saves a period removed on the page, even where the amount carries on across it", async () => {
    const data = buildRows([
      new Capacity({ capacity_id: "cap-b", month: 1000 }),
      new Capacity({ capacity_id: "cap-b-mar", month: 1000, active_from: MAR_2026 }),
    ]);
    const { store, context } = buildStoreContext(data);
    fetchStub = stubFetch([{ path: "/api/budget", response: { status: "success" } }]);
    renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.click(screen.getByLabelText("Next month"));
      fireEvent.click(screen.getByLabelText("Next month"));
    });
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Remove period" }));
    });
    await save();

    expect(requests()).toEqual(["POST /api/budget"]);
    expect(store.data.budgets.get(BUDGET_ID)!.capacities.map((c) => c.capacity_id)).toEqual([
      "cap-b",
    ]);
  });

  it("saves a period added on the page before any amount in it changes", async () => {
    const data = buildRows([new Capacity({ capacity_id: "cap-b", month: 1000 })]);
    const { store, context } = buildStoreContext(data);
    fetchStub = stubFetch([{ path: "/api/budget", response: { status: "success" } }]);
    renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "New period from Jan 2026" }));
    });
    await save();

    expect(requests()).toEqual(["POST /api/budget"]);
    expect(store.data.budgets.get(BUDGET_ID)!.capacities).toHaveLength(2);
  });

  it("won't save a row without a name", async () => {
    const alerts: string[] = [];
    window.alert = (message?: string) => {
      alerts.push(String(message));
    };
    fetchStub = stubFetch([]);
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);

    act(() => {
      fireEvent.click(screen.getByText(/Add\s+section/));
    });
    await save();

    expect(alerts).toHaveLength(1);
    expect(requests()).toEqual([]);
  });

  it("asks before deleting a category with labeled transactions, and sends nothing if declined", async () => {
    const data = buildFamily();
    const transaction = new Transaction({ transaction_id: "T", name: "Landlord" } as never);
    transaction.label.category_id = "R";
    data.transactions.set("T", transaction);
    const messages: string[] = [];
    window.confirm = (message?: string) => {
      messages.push(String(message));
      return false;
    };
    fetchStub = stubFetch([]);
    const { context, calls } = buildStoreContext(data);
    renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.click(screen.getByLabelText("Remove category Rent"));
    });
    expect(screen.queryByLabelText("Category Rent amount per month")).toBeNull();
    await save();

    expect(messages).toEqual([
      "Do you want to delete category “Rent”? 1 transaction is labeled with deleted categories.",
    ]);
    expect(requests()).toEqual([]);
    expect(calls.back).toBe(0);
  });

  it("counts a split labeled with a deleted category as a labeled transaction", async () => {
    const data = buildFamily();
    const split = new SplitTransaction({
      split_transaction_id: "P",
      transaction_id: "T",
      account_id: "A",
    });
    split.label.category_id = "U";
    data.splitTransactions.set("P", split);
    const messages: string[] = [];
    window.confirm = (message?: string) => {
      messages.push(String(message));
      return false;
    };
    fetchStub = stubFetch([]);
    renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);

    act(() => {
      fireEvent.click(screen.getByLabelText("Remove category Utilities"));
    });
    await save();

    expect(messages).toEqual([
      "Do you want to delete category “Utilities”? 1 transaction is labeled with deleted categories.",
    ]);
    expect(requests()).toEqual([]);
  });

  it("moves a section dragged onto another section's category among the sections", async () => {
    await afterLastDrag();
    const data = buildRows(
      [new Capacity({ month: 1000 })],
      [
        { id: "F", name: "Food", month: 600, categories: [300, 300] },
        { id: "N", name: "Fun", month: 400, categories: [400] },
      ],
    );
    renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);
    const sectionNames = () =>
      screen.getAllByLabelText("Section name").map((e) => (e as HTMLInputElement).value);
    expect(sectionNames()).toEqual(["Food", "Fun"]);
    const dataTransfer = { effectAllowed: "", dropEffect: "" };

    // Fun, dragged up: the first row it enters is one of Food's categories.
    const foodCategory = screen.getByDisplayValue("Food 1").closest(".CategoryEditor")!;
    act(() => {
      fireEvent.dragStart(screen.getByLabelText("Move section Fun"), { dataTransfer });
      fireEvent.dragEnter(foodCategory, { dataTransfer });
      fireEvent.dragEnd(screen.getByLabelText("Move section Fun"), { dataTransfer });
    });

    expect(sectionNames()).toEqual(["Fun", "Food"]);
    // Food's categories stay as they were, and so does their stored order.
    expect(window.localStorage.getItem("categoriesOrder_F")).toBeNull();
  });

  it("keeps the ids of rows added on the page out of the stored order", async () => {
    await afterLastDrag();
    const data = buildRows(
      [new Capacity({ month: 1000 })],
      [
        { id: "F", name: "Food", month: 600, categories: [] },
        { id: "N", name: "Fun", month: 400, categories: [] },
      ],
    );
    renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);
    addPets();
    const dataTransfer = { effectAllowed: "", dropEffect: "" };

    act(() => {
      fireEvent.dragStart(screen.getByLabelText("Move section Fun"), { dataTransfer });
      fireEvent.dragEnter(screen.getByDisplayValue("Food").closest(".SectionCard")!, {
        dataTransfer,
      });
      fireEvent.dragEnd(screen.getByLabelText("Move section Fun"), { dataTransfer });
    });

    expect(JSON.parse(window.localStorage.getItem(`sectionsOrder_${BUDGET_ID}`)!)).toEqual([
      "N",
      "F",
    ]);
  });

  it("keeps the ids of categories added on the page out of the stored order", async () => {
    await afterLastDrag();
    const data = buildRows(
      [new Capacity({ month: 1000 })],
      [{ id: "F", name: "Food", month: 600, categories: [300, 300] }],
    );
    renderWithContext(<BudgetConfigPage />, buildStoreContext(data).context);
    act(() => {
      fireEvent.click(screen.getByText(/Add category/));
    });
    const dataTransfer = { effectAllowed: "", dropEffect: "" };

    act(() => {
      fireEvent.dragStart(screen.getByLabelText("Move category Food 1"), { dataTransfer });
      fireEvent.dragEnter(screen.getByDisplayValue("Food 0").closest(".CategoryEditor")!, {
        dataTransfer,
      });
      fireEvent.dragEnd(screen.getByLabelText("Move category Food 1"), { dataTransfer });
    });

    expect(JSON.parse(window.localStorage.getItem("categoriesOrder_F")!)).toEqual(["F1", "F0"]);
  });

  it("deletes a removed section once, which takes its categories with it", async () => {
    const data = buildFamily();
    window.confirm = () => true;
    fetchStub = stubFetch([
      { path: "/api/budget", response: { status: "success" } },
      { path: "/api/section", response: { status: "success" } },
    ]);
    const { store, context } = buildStoreContext(data);
    renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.click(screen.getByLabelText("Remove section Housing"));
    });
    await save();

    // The budget's total is its own once it has no sections: it reads as before.
    expect(requests()).toEqual(["DELETE /api/section?id=S"]);
    expect(store.data.sections.has("S")).toBe(false);
    expect(store.data.categories.has("R")).toBe(false);
    expect(store.data.categories.has("U")).toBe(false);
  });

  it("writes out the totals as fields when they stop adding up from categories", () => {
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);

    act(() => {
      fireEvent.click(screen.getByLabelText("Add up totals from categories"));
    });

    const total = screen.getByLabelText("Budget total per month") as HTMLInputElement;
    expect(total.value).toBe("1,500");
    const housing = screen.getByLabelText("Section Housing amount per month") as HTMLInputElement;
    expect(housing.value).toBe("1,500");
  });

  it("returns to the Budgets list after deleting a budget, not to its detail page", async () => {
    const data = buildFamily();
    window.confirm = () => true;
    fetchStub = stubFetch([{ path: "/api/budget", response: { status: "success" } }]);
    const { store, context, calls } = buildStoreContext(data);
    renderWithContext(<BudgetConfigPage />, context);

    // The delete button arms on the first click and deletes on the second.
    const deleteButton = screen.getByText("⌫").closest("button") as HTMLButtonElement;
    await act(async () => {
      fireEvent.click(deleteButton);
    });
    await act(async () => {
      fireEvent.click(deleteButton);
    });

    expect(requests()).toEqual([`DELETE /api/budget?id=${BUDGET_ID}`]);
    expect(store.data.budgets.has(BUDGET_ID)).toBe(false);
    // The deleted budget's detail page no longer exists — going back would
    // strand the user on its empty body (#834). The list still exists.
    expect(calls.back).toBe(0);
    expect(calls.go.map((c) => c.path)).toEqual([PATH.BUDGETS]);
  });
});
