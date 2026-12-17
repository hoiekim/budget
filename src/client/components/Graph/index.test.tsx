import { afterEach, describe, expect, test } from "bun:test";
import { cleanup } from "@testing-library/react";
import { LocalDate, ViewDate } from "client/common";
import { buildContext, renderWithContext, resetDom } from "test-render";
import { DateLabel, Graph, GraphInput, MoneyLabel, NoLabel } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const input: GraphInput = {
  lines: [{ sequence: [400, 900, 300, 650, 500, 800], color: "#1abc9c" }],
  areas: [
    {
      upperBound: [500, 500, 600, 600, 600, 600],
      lowerBound: [0, 0, 0, 0, 0, 0],
      color: "#f1c40f",
    },
  ],
};
const viewDate = new ViewDate("month", new LocalDate("2026-12-15"));

const render = (ui: JSX.Element) => renderWithContext(ui, buildContext()).container;

describe("Graph", () => {
  test("sets the amounts beside the plot, with the lines running under both", () => {
    const container = render(
      <Graph input={input} labelX={new DateLabel(viewDate)} labelY={new MoneyLabel("USD")} />,
    );
    const graph = container.querySelector(".Graph")!;

    // The horizontal lines across the whole graph, then the amounts, top
    // first and nothing else, in a column of their own, then the plot.
    expect([...graph.children].map((e) => e.className)).toEqual(["horizontal", "labelsY", "plot"]);
    const rows = graph.querySelector(":scope > .horizontal")!;
    expect(rows.children).toHaveLength(4);
    expect(rows.textContent).toBe("");
    const amounts = [...graph.querySelectorAll(".labelsY > div")].map((e) => e.textContent);
    expect(amounts).toEqual(["$1,000", "$750", "$500", "$250"]);
    // On the left unless the dates' label says otherwise.
    expect(graph.classList.contains("left")).toBe(true);
    expect(graph.classList.contains("right")).toBe(false);

    // The plot holds the dates on their lines, and the data: none of it
    // reaches the amounts' column.
    const plot = graph.querySelector(".plot")!;
    expect([...plot.children].map((e) => e.className)).toEqual(["Grid", "Area", "Line"]);
    expect(plot.querySelector(".horizontal")).toBeNull();
    expect(plot.querySelector(".vertical")!.textContent).not.toBe("");
  });

  test("on the right when the dates' label says so", () => {
    const labelX = new DateLabel(viewDate);
    labelX.direction = "right";
    const container = render(
      <Graph input={input} labelX={labelX} labelY={new MoneyLabel("USD")} />,
    );
    expect(container.querySelector(".Graph")!.classList.contains("right")).toBe(true);
  });

  test("takes no room for amounts it doesn't show", () => {
    const noLabel = new NoLabel();
    const container = render(<Graph input={input} labelX={noLabel} labelY={noLabel} />);
    const graph = container.querySelector(".Graph")!;
    expect(graph.querySelector(".labelsY")).toBeNull();
    expect([...graph.children].map((e) => e.className)).toEqual(["horizontal", "plot"]);
  });
});
