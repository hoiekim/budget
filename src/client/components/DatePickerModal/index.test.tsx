import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, fireEvent, screen } from "@testing-library/react";
import { SetStateAction } from "react";
import { ViewDate } from "client/common";
import { buildContext, renderWithContext, resetDom } from "test-render";
import { DatePickerModal } from ".";

afterEach(() => {
  cleanup();
  resetDom();
});

const START = new Date(2022, 2, 1);

/** Renders the modal on `viewDate`; `written` collects what it sets. */
const renderModal = (viewDate: ViewDate) => {
  const written: ViewDate[] = [];
  const setViewDate = (value: SetStateAction<ViewDate>) => {
    written.push(typeof value === "function" ? value(viewDate) : value);
  };
  renderWithContext(
    <DatePickerModal onClose={() => {}} />,
    buildContext({ viewDate, setViewDate }),
  );
  const intervalSelect = screen.getByLabelText("Interval") as HTMLSelectElement;
  return { written, intervalSelect };
};

describe("DatePickerModal", () => {
  test("offers Month, Year and All time", () => {
    const { intervalSelect } = renderModal(new ViewDate("month", new Date(2026, 0, 15)));
    expect([...intervalSelect.options].map((o) => o.textContent)).toEqual([
      "Month",
      "Year",
      "All time",
    ]);
  });

  test("a month has a month to pick and periods to step to", () => {
    renderModal(new ViewDate("month", new Date(2026, 0, 15)));
    expect(screen.queryByLabelText("Month")).not.toBeNull();
    expect(screen.queryByRole("button", { name: "Previous period" })).not.toBeNull();
    expect(screen.queryByRole("button", { name: "Next period" })).not.toBeNull();
  });

  test("all time has neither, but still goes back to Current", () => {
    const { intervalSelect } = renderModal(new ViewDate("all", undefined, START));
    expect(intervalSelect.value).toBe("all");
    expect(screen.queryByLabelText("Month")).toBeNull();
    expect(screen.queryByRole("button", { name: "Previous period" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Next period" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Current" })).not.toBeNull();
  });

  test("picking All time sets all time; picking Month from it lands on this month", () => {
    const fromMonth = renderModal(new ViewDate("month", new Date(2024, 5, 15)));
    fireEvent.change(fromMonth.intervalSelect, { target: { value: "all" } });
    expect(fromMonth.written.map((v) => v.isAllTime())).toEqual([true]);
    cleanup();

    const fromAllTime = renderModal(new ViewDate("all", undefined, START));
    fireEvent.change(fromAllTime.intervalSelect, { target: { value: "month" } });
    expect(fromAllTime.written[0].getInterval()).toBe("month");
    expect(fromAllTime.written[0].getEndDate()).toEqual(new ViewDate("month").getEndDate());
  });
});
