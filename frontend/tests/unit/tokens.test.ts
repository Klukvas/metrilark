import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

/**
 * WCAG 2.2 AA contrast of the semantic tokens, read straight from
 * globals.css so a changed value is re-checked without a copy here.
 * Text pairs need 4.5:1; borders of controls, focus rings, selection
 * indicators and chart series need 3:1 (SC 1.4.3, 1.4.11).
 */

const css = readFileSync(
  path.resolve(import.meta.dirname, "../../src/styles/globals.css"),
  "utf8",
);

type Palette = Readonly<Record<string, string>>;

function blockAfter(marker: string): string {
  const start = css.indexOf(marker);
  if (start < 0) {
    throw new Error(`No block ${marker} in globals.css`);
  }
  const open = css.indexOf("{", start + marker.length - 1);
  let depth = 0;
  for (let index = open; index < css.length; index += 1) {
    if (css[index] === "{") depth += 1;
    if (css[index] === "}") depth -= 1;
    if (depth === 0) return css.slice(open + 1, index);
  }
  throw new Error(`Unclosed block ${marker}`);
}

function paletteOf(block: string): Palette {
  const entries = [
    ...block.matchAll(/--([a-z0-9-]+):\s*(#[0-9a-f]{6});/gi),
  ].map((match) => [match[1] ?? "", (match[2] ?? "").toLowerCase()] as const);
  return Object.fromEntries(entries);
}

const light = paletteOf(blockAfter(":root {"));
const dark = paletteOf(blockAfter(".dark {"));
const systemDark = paletteOf(blockAfter(":root:not(.light) {"));
/** The signed-out pages: what they do not override keeps the shared value. */
const publicLightOverrides = paletteOf(blockAfter(":root:has(.public-surface) {"));
const publicDarkOverrides = paletteOf(blockAfter(".dark:has(.public-surface) {"));
const publicSystemDarkOverrides = paletteOf(blockAfter(":root:not(.light):has(.public-surface) {"));
const publicLight: Palette = { ...light, ...publicLightOverrides };
const publicDark: Palette = { ...dark, ...publicDarkOverrides };

function channel(value: number): number {
  const srgb = value / 255;
  return srgb <= 0.04045 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
}

function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map((offset) =>
    channel(Number.parseInt(hex.slice(offset, offset + 2), 16)),
  );
  return 0.2126 * (r ?? 0) + 0.7152 * (g ?? 0) + 0.0722 * (b ?? 0);
}

export function contrast(foreground: string, background: string): number {
  const [lighter, darker] = [luminance(foreground), luminance(background)].sort(
    (a, b) => b - a,
  );
  return ((lighter ?? 0) + 0.05) / ((darker ?? 0) + 0.05);
}

/** More red than blue: cream, beige, brown, peach. */
function isWarm(hex: string): boolean {
  return Number.parseInt(hex.slice(1, 3), 16) > Number.parseInt(hex.slice(5, 7), 16);
}

const BACKGROUNDS = ["canvas", "surface", "surface-raised"] as const;
const TEXT = 4.5;
const NON_TEXT = 3;

interface Pair {
  readonly foreground: string;
  readonly background: string;
  readonly minimum: number;
}

const onEachBackground = (foreground: string, minimum: number): Pair[] =>
  BACKGROUNDS.map((background) => ({ foreground, background, minimum }));

const PAIRS: readonly Pair[] = [
  ...onEachBackground("text-primary", TEXT),
  ...onEachBackground("text-secondary", TEXT),
  ...onEachBackground("positive", TEXT),
  ...onEachBackground("warning", TEXT),
  ...onEachBackground("danger", TEXT),
  ...onEachBackground("control-border", NON_TEXT),
  ...onEachBackground("focus", NON_TEXT),
  ...["chart-1", "chart-2", "chart-3", "chart-4", "chart-5", "chart-6"].flatMap(
    (series) => onEachBackground(series, NON_TEXT),
  ),
  { foreground: "on-primary", background: "primary", minimum: TEXT },
  { foreground: "on-selected", background: "selected", minimum: TEXT },
  {
    foreground: "selected-indicator",
    background: "surface",
    minimum: NON_TEXT,
  },
  { foreground: "on-danger", background: "danger", minimum: TEXT },
  { foreground: "positive", background: "positive-subtle", minimum: TEXT },
  { foreground: "warning", background: "warning-subtle", minimum: TEXT },
  { foreground: "danger", background: "danger-subtle", minimum: TEXT },
  { foreground: "text-primary", background: "positive-subtle", minimum: TEXT },
  { foreground: "text-primary", background: "warning-subtle", minimum: TEXT },
  { foreground: "text-primary", background: "danger-subtle", minimum: TEXT },
];

describe.each([
  ["light", light],
  ["dark", dark],
  ["public light", publicLight],
  ["public dark", publicDark],
])("%s theme", (_name, palette) => {
  it.each(
    PAIRS.map(
      (pair) => [`${pair.foreground} on ${pair.background}`, pair] as const,
    ),
  )("%s meets its contrast minimum", (_label, pair) => {
    const foreground = palette[pair.foreground];
    const background = palette[pair.background];
    expect(foreground, `token --${pair.foreground}`).toBeDefined();
    expect(background, `token --${pair.background}`).toBeDefined();
    expect(contrast(foreground ?? "", background ?? "")).toBeGreaterThanOrEqual(
      pair.minimum,
    );
  });
});

describe("public token sets", () => {
  it.each([["light", publicLight], ["dark", publicDark]])("%s: links in the primary colour are readable", (_name, palette) => {
    for (const background of BACKGROUNDS) {
      expect(contrast(palette.primary ?? "", palette[background] ?? ""), background).toBeGreaterThanOrEqual(TEXT);
    }
  });

  it("override the same known tokens in every theme", () => {
    expect(Object.keys(publicDarkOverrides).sort()).toEqual(Object.keys(publicLightOverrides).sort());
    expect(Object.keys(light)).toEqual(expect.arrayContaining(Object.keys(publicLightOverrides)));
    expect(publicSystemDarkOverrides).toEqual(publicDarkOverrides);
  });

  it.each([["light", publicLight], ["dark", publicDark]])("%s: every colour but the states and the other series is white, grey or blue", (_name, palette) => {
    const shared = /^(positive|warning|danger|on-danger|chart-[2-6])/u;
    const tokens = Object.keys(palette).filter((token) => !shared.test(token));
    expect(tokens).toEqual(expect.arrayContaining(["canvas", "border", "text-secondary", "primary", "focus", "chart-1"]));
    for (const token of tokens) expect(isWarm(palette[token] ?? ""), `--${token}: ${palette[token] ?? ""}`).toBe(false);
  });

  it("keeps the cabinet on neutral greys and violet primary, not the public blue", () => {
    for (const token of ["canvas", "surface-raised", "text-secondary", "border", "control-border"]) {
      expect(isWarm(light[token] ?? ""), token).toBe(false);
      expect(isWarm(dark[token] ?? ""), token).toBe(false);
    }
    expect(light.primary).toBe("#5b3fa6");
    expect(dark.primary).toBe("#6d5ce6");
    expect(publicLight.primary).toBe("#1f5fd6");
  });

  it("the warm check still recognises a cream colour", () => {
    expect(isWarm("#faf8f5")).toBe(true);
  });

  it("keeps raised blocks visible on the page background", () => {
    expect(light["surface-raised"]).not.toBe(light.canvas);
    expect(dark["surface-raised"]).not.toBe(dark.canvas);
  });
});

describe("contrast formula", () => {
  it("gives 21:1 for black on white and 1:1 for equal colours", () => {
    expect(contrast("#000000", "#ffffff")).toBeCloseTo(21, 5);
    expect(contrast("#7055b5", "#7055b5")).toBeCloseTo(1, 5);
  });

  it("rejects the plan's starting pair the council found failing", () => {
    // text-secondary on selected in light: 3.88:1 (1-07 council, UI/UX).
    expect(contrast("#666560", "#d8cdf4")).toBeCloseTo(3.88, 2);
    expect(contrast("#666560", "#d8cdf4")).toBeLessThan(TEXT);
  });
});

describe("token sets", () => {
  it("define the same tokens in light and dark", () => {
    expect(Object.keys(dark).sort()).toEqual(Object.keys(light).sort());
  });

  it("use identical values for the system dark theme and .dark", () => {
    expect(systemDark).toEqual(dark);
  });

  it("include every token the plan and the council require", () => {
    const required = [
      "focus",
      "control-border",
      "positive",
      "warning",
      "danger",
      "chart-1",
      "chart-6",
    ];
    for (const token of required) {
      expect(light[token], token).toBeDefined();
    }
  });
});

describe("native form controls", () => {
  it("take the selected colour, so no radio or checkbox is the browser's blue", () => {
    expect(css).toMatch(/input\[type="radio"\],\s*input\[type="checkbox"\]\s*\{\s*accent-color:\s*var\(--selected-indicator\);/u);
  });
});
