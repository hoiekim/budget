import { afterEach, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import { LocalDate } from "client/common";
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
  Transaction,
  globalData,
} from "client";
import { buildContext, buildRouter, renderWithContext, resetDom, stubFetch } from "test-render";
import { BudgetConfigPage } from ".";

let fetchStub: ReturnType<typeof stubFetch> | undefined;
const originalConfirm = window.confirm;
const originalAlert = window.alert;
const originalResizeObserver = globalThis.ResizeObserver;

afterEach(() => {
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

  it("opens a budget's settings from an old link to one of its categories", () => {
    const data = buildFamily();
    const { context } = buildStoreContext(data, { category_id: "U" } as never);
    renderWithContext(<BudgetConfigPage />, context);

    expect(nameField().value).toBe("Home");
    expect((document.activeElement as HTMLInputElement | null)?.value).toBe("Utilities");
  });

  it("keeps a pending edit when a recalculation re-renders the same budget", () => {
    const data = buildFamily();
    const { context } = buildStoreContext(data);
    const { rerenderWithContext } = renderWithContext(<BudgetConfigPage />, context);

    act(() => {
      fireEvent.change(nameField(), { target: { value: "House" } });
      fireEvent.click(rollOverToggle());
    });

    act(() => {
      rerenderWithContext({ ...context, calculations: new Calculations() });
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
    expect(screen.getByRole("button", { name: "Start new period in Feb 2026" })).toBeTruthy();
  });

  it("moves the month with the arrow keys on the chart", () => {
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    const chart = screen.getByRole("slider", { name: "Month the amounts below are for" });

    act(() => {
      fireEvent.keyDown(chart, { key: "ArrowLeft" });
    });
    expect(cursorMonth()).toBe("Dec 2025");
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
    // Painted from the bottom: the first row's layer goes on top, last.
    expect(layerFills()).toEqual([utilities, rent]);

    // Arranged the other way round on this device: the layers swap, the colours don't.
    cleanup();
    window.localStorage.setItem("categoriesOrder_S", JSON.stringify(["U", "R"]));
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);
    expect(swatchOf("Rent")).toBe(rent);
    expect(layerFills()).toEqual([rent, utilities]);
  });

  it("draws the plan as areas only, with the cursor as the one line over them", () => {
    measureChart();
    renderWithContext(<BudgetConfigPage />, buildStoreContext(buildFamily()).context);

    const svg = document.querySelector(".CapacityHistory svg")!;
    expect(svg.querySelectorAll("path.layer").length).toBe(2);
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
  });

  it("saves every row of the family, keeping each period's capacity id", async () => {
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

    expect(requests()).toEqual([
      "POST /api/budget",
      "POST /api/section",
      "POST /api/category",
      "POST /api/category",
    ]);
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
      "POST /api/section",
      "POST /api/category",
      "POST /api/category",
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

    expect(requests()).toEqual(["POST /api/budget", "DELETE /api/section?id=S"]);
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
