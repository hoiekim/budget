import { describe, expect, it } from "bun:test";
import { LocalDate, ViewDate } from "client/common";
import { DateLabel } from "./label";

describe("DateLabel", () => {
  const getRenderedLabels = (
    label: DateLabel,
    division: number,
    sequenceLength: number
  ) => {
    const range: [number, number] = [0, sequenceLength - 1];
    const labels: (string | undefined)[] = [];
    // Mirrors Grid.tsx rendering loop: i = division - 1 down to 0, where division - 1 is blank
    for (let i = division - 2; 0 <= i; i--) {
      labels.push(label.get(i, division, range));
    }
    return labels;
  };

  it("anchors the leftmost visible tick and stamps years on transition rather than the run's end (sequenceLength = 28)", () => {
    const viewDate = new ViewDate("month", new LocalDate("2026-08-15"));
    const label = new DateLabel(viewDate);
    const rendered = getRenderedLabels(label, 6, 28);
    expect(rendered).toEqual(["Feb 25", "Jun", "Nov", "Mar 26", "Aug"]);
  });

  it("anchors the leftmost visible tick when multiple ticks share a year (sequenceLength = 16)", () => {
    const viewDate = new ViewDate("month", new LocalDate("2026-08-15"));
    const label = new DateLabel(viewDate);
    const rendered = getRenderedLabels(label, 6, 16);
    expect(rendered).toEqual(["Oct 25", "Dec", "Mar 26", "May", "Aug"]);
  });

  it("stamps the year each time the year changes across multi-year runs (sequenceLength = 55)", () => {
    const viewDate = new ViewDate("month", new LocalDate("2026-08-15"));
    const label = new DateLabel(viewDate);
    const rendered = getRenderedLabels(label, 6, 55);
    expect(rendered).toEqual(["Aug 23", "May 24", "Feb 25", "Nov", "Aug 26"]);
  });

  it("always stamps 4-digit year when interval is year", () => {
    const viewDate = new ViewDate("year", new LocalDate("2026-08-15"));
    const label = new DateLabel(viewDate);
    const rendered = getRenderedLabels(label, 6, 6);
    for (const text of rendered) {
      expect(text).toMatch(/^\d{4}$/);
    }
  });

  it("respects custom localeOptions overrides", () => {
    const viewDate = new ViewDate("month", new LocalDate("2026-08-15"));
    const label = new DateLabel(viewDate, { year: "numeric", month: undefined });
    const rendered = getRenderedLabels(label, 6, 16);
    for (const text of rendered) {
      expect(text).toMatch(/^\d{4}$/);
    }
  });
});
