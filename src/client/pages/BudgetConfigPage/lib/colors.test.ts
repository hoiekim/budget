import { describe, expect, it } from "bun:test";
import { colors as chartColors } from "client";
import { BudgetDraft, DraftNode } from "./draft";
import { colorsOf, hueOf, shadeOrder, shadesOf } from "./colors";

const HEX = /^#[0-9a-f]{6}$/;

/** Perceived lightness of a hex colour, enough to compare two shades of one hue. */
const lightness = (hex: string) => {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};

const row = (id: string, kind: DraftNode["kind"], parentId: string): DraftNode => ({
  id,
  kind,
  parentId,
  name: id,
  isNew: false,
  amounts: {},
});

/** A draft with the given sections, each with the given number of categories. */
const draftWith = (categoryCounts: number[]): BudgetDraft => {
  const sections = categoryCounts.map((_, s) => row(`S${s}`, "section", "B"));
  const categories = categoryCounts.flatMap((n, s) =>
    Array.from({ length: n }, (_, c) => row(`S${s}C${c}`, "category", `S${s}`)),
  );
  return {
    periods: [""],
    isIncome: false,
    isInfinite: false,
    isSynced: true,
    rollOver: false,
    rollOverStartDate: new Date(2026, 0, 1),
    budget: row("B", "budget", ""),
    sections,
    categories,
    removedSectionIds: [],
    removedCategoryIds: [],
    initial: {
      periods: [""],
      isIncome: false,
      isInfinite: false,
      isSynced: true,
      rollOver: false,
      rollOverStartDate: new Date(2026, 0, 1),
    },
  };
};

describe("shadeOrder", () => {
  it("deals every shade once", () => {
    for (let n = 0; n <= 10; n++) {
      expect([...shadeOrder(n)].sort((a, b) => a - b)).toEqual(
        Array.from({ length: n }, (_, i) => i),
      );
    }
  });

  it("keeps neighbouring categories at least two shades apart from four shades on", () => {
    // Three can't be: the middle shade neighbours one of the others.
    expect(shadeOrder(3)).toEqual([0, 2, 1]);
    for (let n = 4; n <= 10; n++) {
      const order = shadeOrder(n);
      order.slice(1).forEach((step, i) => expect(Math.abs(step - order[i])).toBeGreaterThan(1));
    }
  });
});

describe("shadesOf", () => {
  it("gives one category the section's own hue, and none to none", () => {
    expect(shadesOf(0, 1)).toEqual([hueOf(0)]);
    expect(shadesOf(0, 0)).toEqual([]);
  });

  it("spreads several categories from dark to light, all different", () => {
    const shades = shadesOf(1, 5);
    expect(shades.every((c) => HEX.test(c))).toBe(true);
    expect(new Set(shades).size).toBe(5);
    // Undo the dealing order: by step, each shade is lighter than the last.
    const byStep = shadeOrder(5).map((step, i) => [step, shades[i]] as const);
    const ordered = byStep.sort(([a], [b]) => a - b).map(([, c]) => lightness(c));
    ordered.slice(1).forEach((l, i) => expect(l).toBeGreaterThan(ordered[i]));
  });

  it("gives every category of a section its own colour, apart from the section's", () => {
    chartColors.forEach((_, slot) => {
      for (let n = 2; n <= 6; n++) {
        const shades = shadesOf(slot, n);
        expect(new Set(shades).size).toBe(n);
        expect(shades).not.toContain(hueOf(slot));
      }
    });
  });
});

describe("hueOf", () => {
  it("takes the app's chart colours in order, as the budget donut did", () => {
    chartColors.forEach((color, slot) => expect(hueOf(slot)).toBe(color.toLowerCase()));
  });
});

describe("colorsOf", () => {
  it("gives each section a hue and its categories shades of it, in stored order", () => {
    const colors = colorsOf(draftWith([2, 3]));
    expect(colors.get("S0")).toBe(hueOf(0));
    expect(colors.get("S1")).toBe(hueOf(1));
    expect(["S0C0", "S0C1"].map((id) => colors.get(id))).toEqual(shadesOf(0, 2));
    expect(["S1C0", "S1C1", "S1C2"].map((id) => colors.get(id))).toEqual(shadesOf(1, 3));
    expect(hueOf(0)).not.toBe(hueOf(1));
  });

  it("falls back to grey past the last chart colour instead of repeating one", () => {
    const n = chartColors.length;
    const colors = colorsOf(draftWith([...chartColors.map(() => 0), 1, 0]));
    const hues = chartColors.map((_, s) => colors.get(`S${s}`));
    expect(new Set(hues).size).toBe(n);
    expect(colors.get(`S${n}`)).toBe(colors.get(`S${n + 1}`));
    expect(hues).not.toContain(colors.get(`S${n}`));
    expect(colors.get(`S${n}C0`)).toBe(colors.get(`S${n}`));
  });
});
