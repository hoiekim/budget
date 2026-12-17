import { colors } from "client";
import { BudgetDraft } from "./draft";

/**
 * Colours for the capacity chart's layers and the swatches on the rows that
 * name them. Each section takes a colour from the app's chart colours, in
 * order, as the budget donut used to; its categories take that colour and
 * lighter shades of it, as the donut's categories did, so a section reads as
 * one block of colour and its categories as the parts of it.
 *
 * Shades are steps of perceived lightness, wider apart the more categories
 * share them, and dealt out alternately so neighbouring layers differ in
 * lightness. Sections past the last colour fall back to grey rather than
 * repeat one, which would read as the same section.
 */
const OVERFLOW = "#8a8a8a";

/** The lightest a shade goes, in OKLab lightness: lighter reads as white on the chart. */
const LIGHTEST = 0.9;
/** How much lighter than its section a category's darkest shade is, where there's room. */
const ABOVE_SECTION = 0.06;
/** Lightness between a section's darkest and lightest shade, per category, up to `MAX_SPAN`. */
const SPAN_PER_SHADE = 0.1;
const MAX_SPAN = 0.36;

const toLinear = (c: number) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
const fromLinear = (c: number) => (c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055);

type Lab = [number, number, number];

const hexToOklab = (hex: string): Lab => {
  const [r, g, b] = [1, 3, 5].map((i) => toLinear(parseInt(hex.slice(i, i + 2), 16) / 255));
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
};

const oklabToRgb = ([L, a, b]: Lab) => {
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
};

const toHex = (rgb: number[]) =>
  "#" +
  rgb
    .map((c) =>
      Math.round(Math.min(1, Math.max(0, fromLinear(c))) * 255)
        .toString(16)
        .padStart(2, "0"),
    )
    .join("");

/** The colour at lightness `L` with the hue of `hex`, its chroma eased down until it fits sRGB. */
const withLightness = (hex: string, L: number) => {
  const [, a, b] = hexToOklab(hex);
  const hue = Math.atan2(b, a);
  for (let chroma = Math.hypot(a, b); chroma > 0; chroma -= 0.002) {
    const rgb = oklabToRgb([L, chroma * Math.cos(hue), chroma * Math.sin(hue)]);
    if (rgb.every((c) => c >= -1e-4 && c <= 1 + 1e-4)) return toHex(rgb);
  }
  return toHex(oklabToRgb([L, 0, 0]));
};

/**
 * The order `n` evenly spaced shades are dealt out in: neighbours at least
 * two steps apart from four shades on (all even steps, then all odd); three
 * put the lightest next to the darkest.
 */
export const shadeOrder = (n: number): number[] => {
  if (n <= 2) return Array.from({ length: n }, (_, i) => i);
  if (n === 3) return [0, 2, 1];
  if (n === 4) return [1, 3, 0, 2];
  const steps = Array.from({ length: n }, (_, i) => i);
  return [...steps.filter((i) => i % 2 === 0), ...steps.filter((i) => i % 2 === 1)];
};

/** A section's own colour: the app's chart colour for its place, or grey past the last. */
export const hueOf = (slot: number) => (colors[slot] ?? OVERFLOW).toLowerCase();

/**
 * `n` shades of section slot `slot`'s colour, in the order they are dealt to
 * its categories (`shadeOrder`): steps from a little lighter than the section,
 * as the donut's categories were, or darker when there's no room above it. A
 * lone category takes the section's colour: there's nothing to tell apart.
 */
export const shadesOf = (slot: number, n: number): string[] => {
  const base = hueOf(slot);
  if (n <= 1) return n ? [base] : [];
  const span = Math.min(SPAN_PER_SHADE * n, MAX_SPAN);
  const darkest = Math.min(hexToOklab(base)[0] + ABOVE_SECTION, LIGHTEST - span);
  const lightnessAt = (step: number) => darkest + (step * span) / (n - 1);
  return shadeOrder(n).map((step) => withLightness(base, lightnessAt(step)));
};

/**
 * Every section's and category's colour in a draft, by row id. A section's hue
 * follows its place among the budget's sections as stored, not as arranged on
 * screen, so moving a section doesn't repaint the chart; categories take their
 * section's shades in stored order too.
 */
export const colorsOf = (draft: BudgetDraft): Map<string, string> => {
  // The budget is a layer of its own only while it has no sections.
  const colors = new Map<string, string>([[draft.budget.id, hueOf(0)]]);
  draft.sections.forEach((section, slot) => {
    colors.set(section.id, hueOf(slot));
    const categories = draft.categories.filter((c) => c.parentId === section.id);
    const shades = shadesOf(slot, categories.length);
    categories.forEach((category, i) => colors.set(category.id, shades[i]));
  });
  return colors;
};
