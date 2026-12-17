import { afterEach, describe, expect, it, jest } from "bun:test";
import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import { Budget, ContextType, Data, LONG_PRESS_MS, PATH } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom, stubFetch } from "test-render";
import { BudgetsPage } from ".";

let fetchStub: ReturnType<typeof stubFetch> | undefined;

afterEach(() => {
  // `cleanup()` first: unmount effects run inside it, and a request one of them
  // fires has to land on the stub rather than escape to a real one.
  cleanup();
  fetchStub?.restore();
  fetchStub = undefined;
  resetDom();
});

/**
 * `setData` in the running app is a `useState` setter. Pages call it with an
 * updater, so a test needs to apply that updater and keep the result to see
 * what the page actually stored.
 */
const buildStore = () => {
  const store = { data: new Data() };
  const setData: ContextType["setData"] = (action) => {
    store.data = typeof action === "function" ? action(store.data) : action;
  };
  return { store, setData };
};

const clickAddBudget = async () => {
  const button = screen.getByRole("button", { name: /^Add.Budget$/ });
  await act(async () => {
    fireEvent.click(button);
  });
};

describe("BudgetsPage — Add Budget", () => {
  it("stores the budget under the id the server assigned and opens its config page", async () => {
    const { store, setData } = buildStore();
    const { router, calls } = buildRouter(PATH.BUDGETS);
    fetchStub = stubFetch([
      {
        path: "/api/new-budget",
        response: {
          status: "success",
          body: {
            budget: {
              budget_id: "server-side-id",
              name: "New Budget",
              capacities: [],
              roll_over: false,
              iso_currency_code: "USD",
            },
          },
        },
      },
    ]);

    renderWithContext(<BudgetsPage />, buildContext({ data: store.data, setData, router }));
    await clickAddBudget();

    expect(fetchStub.calls.requests.map((r) => r.url)).toEqual(["/api/new-budget"]);

    const stored = store.data.budgets.get("server-side-id");
    expect(stored).toBeInstanceOf(Budget);
    expect(stored?.budget_id).toBe("server-side-id");
    expect(Array.from(store.data.budgets.keys())).toEqual(["server-side-id"]);

    expect(calls.go).toHaveLength(1);
    expect(calls.go[0].path).toBe(PATH.BUDGET_CONFIG);
    expect(calls.go[0].params?.get("budget_id")).toBe("server-side-id");
  });

  it("neither stores a budget nor navigates when the server returns no budget", async () => {
    const { store, setData } = buildStore();
    const { router, calls } = buildRouter(PATH.BUDGETS);
    fetchStub = stubFetch([
      { path: "/api/new-budget", response: { status: "error", message: "no user" } },
    ]);

    renderWithContext(<BudgetsPage />, buildContext({ data: store.data, setData, router }));
    await clickAddBudget();

    expect(fetchStub.calls.requests).toHaveLength(1);
    expect(store.data.budgets.size).toBe(0);
    expect(calls.go).toHaveLength(0);
  });
});

describe("BudgetsPage — reordering", () => {
  const ROW_HEIGHT = 100;
  const elementFromPoint = document.elementFromPoint;

  afterEach(() => {
    jest.useRealTimers();
    document.elementFromPoint = elementFromPoint;
  });

  /** Three budgets, laid out as rows ROW_HEIGHT tall: the test DOM lays out nothing. */
  const renderList = () => {
    jest.useFakeTimers();
    const data = new Data();
    ["Rent", "Food", "Fun"].forEach((name) => {
      data.budgets.set(name, new Budget({ budget_id: name, name }));
    });
    const { router, calls } = buildRouter(PATH.BUDGETS);
    const { container } = renderWithContext(<BudgetsPage />, buildContext({ data, router }));
    const rows = () => [...container.querySelectorAll<HTMLElement>(".budgetsTable > .LabeledBar")];
    document.elementFromPoint = (_x: number, y: number) => rows()[Math.floor(y / ROW_HEIGHT)] ?? null;
    const names = () => rows().map((row) => row.querySelector(".label")?.textContent);
    const at = (index: number) => ({ clientX: 10, clientY: index * ROW_HEIGHT + 50 });
    const press = (index: number) =>
      fireEvent.pointerDown(rows()[index], { pointerId: 1, isPrimary: true, button: 0, ...at(index) });
    const hold = () => act(() => void jest.advanceTimersByTime(LONG_PRESS_MS));
    const moveTo = (index: number) => fireEvent.pointerMove(document, { pointerId: 1, ...at(index) });
    const release = (index: number) => fireEvent.pointerUp(document, { pointerId: 1, ...at(index) });
    return { rows, names, press, hold, moveTo, release, calls };
  };

  it("shows no handles or edit buttons on the rows", () => {
    const { rows } = renderList();
    expect(rows()).toHaveLength(3);
    expect(rows().some((row) => row.querySelector("button"))).toBe(false);
    expect(rows().every((row) => row.classList.contains("clickable"))).toBe(true);
  });

  it("lifts a held row and moves it among the rest, keeping the order", () => {
    const { rows, names, press, hold, moveTo, release } = renderList();
    press(0);
    hold();
    expect(rows()[0].classList.contains("lifted")).toBe(true);

    moveTo(1);
    expect(names()).toEqual(["Food", "Rent", "Fun"]);
    moveTo(2);
    expect(names()).toEqual(["Food", "Fun", "Rent"]);
    release(2);

    expect(document.querySelector(".lifted")).toBeNull();
    expect(JSON.parse(localStorage.getItem("budgetsOrder") ?? "[]")).toEqual([
      "Food",
      "Fun",
      "Rent",
    ]);
  });

  it("does not open the row it puts down", () => {
    const { rows, press, hold, release, calls } = renderList();
    press(1);
    hold();
    release(1);
    fireEvent.click(rows()[1]);
    expect(calls.go).toEqual([]);

    // The next tap opens it as usual.
    press(1);
    release(1);
    fireEvent.click(rows()[1]);
    expect(calls.go.map((call) => call.params?.get("budget_id"))).toEqual(["Food"]);
  });

  it("takes a press that moves before it lifts for a scroll, and reorders nothing", () => {
    const { names, press, hold, moveTo } = renderList();
    press(0);
    moveTo(1);
    hold();
    expect(document.querySelector(".lifted")).toBeNull();
    moveTo(2);
    expect(names()).toEqual(["Rent", "Food", "Fun"]);
  });
});
