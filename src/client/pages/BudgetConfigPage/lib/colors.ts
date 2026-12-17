import { BudgetDraft } from "./draft";

/**
 * Colours for the capacity chart's layers and the swatches on the rows that
 * name them. Each section takes a hue, in a fixed order; its categories take
 * lighter and darker shades of that hue, so a section reads as one block of
 * colour and its categories as the parts of it.
 *
 * The hues are a categorical palette stepped for a dark surface, in an order
 * whose neighbours stay apart under colour-vision deficiency. Shades of one
 * hue are spread over a wide lightness range and dealt out alternately
 * (lightest, middle, darkest, …) so no two neighbouring layers are close in
 * lightness. A ninth section and later fall back to greys rather than a made-up
 * hue that would look like one of the eight.
 */
const HUES = [
  "#338ced", // blue
  "#e76624", // orange
  "#00a888", // aqua
  "#d28e05", // yellow
  "#e24d8b", // magenta
  "#0aac23", // green
  "#9887ef", // violet
  "#eb6263", // red
];
const OVERFLOW = "#8a8a8a";

/** OKLCH lightness range the shades of one hue spread over. */
const LIGHTEST = 0.86;
const DARKEST = 0.5;
/** Shades keep at least this much chroma where sRGB allows, so they don't read as grey. */
const MIN_CHROMA = 0.12;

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
  for (let chroma = Math.max(Math.hypot(a, b), MIN_CHROMA); chroma > 0; chroma -= 0.002) {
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

/** `n` shades of hue slot `slot`, in the order they are dealt to a section's categories. */
export const shadesOf = (slot: number, n: number): string[] => {
  const base = HUES[slot] ?? OVERFLOW;
  if (n <= 1) return n ? [base] : [];
  const lightnessAt = (step: number) => LIGHTEST - (step * (LIGHTEST - DARKEST)) / (n - 1);
  return shadeOrder(n).map((step) => withLightness(base, lightnessAt(step)));
};

/** A section's own colour: its hue at full strength. */
export const hueOf = (slot: number) => HUES[slot] ?? OVERFLOW;

/**
 * Every section's and category's colour in a draft, by row id. A section's hue
 * follows its place among the budget's sections as stored, not as arranged on
 * screen, so moving a section doesn't repaint the chart; categories take their
 * section's shades in stored order too.
 */
export const colorsOf = (draft: BudgetDraft): Map<string, string> => {
  const colors = new Map<string, string>();
  draft.sections.forEach((section, slot) => {
    colors.set(section.id, hueOf(slot));
    const categories = draft.categories.filter((c) => c.parentId === section.id);
    const shades = shadesOf(slot, categories.length);
    categories.forEach((category, i) => colors.set(category.id, shades[i]));
  });
  return colors;
};
