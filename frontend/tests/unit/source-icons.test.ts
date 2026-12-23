import { readFileSync } from "node:fs";
import path from "node:path";

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { z } from "zod";

import { SourceIcon } from "@/components/reports/source-icon";
import { DIRECT_SOURCE_LABEL, KNOWN_SOURCE_NAMES, MONOGRAM_TONES, REFERRER_SOURCES_VERSION, UNKNOWN_SOURCE_LABEL, sourceIcon } from "@/lib/reports/source-icons";
import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";

// Pinned: a new table version must come with a review of the icon set (ADR-0010 п. 5).
const PINNED_TABLE_VERSION = 1;
const table = z.object({ version: z.number(), sources: z.array(z.object({ name: z.string() })) }).parse(
  JSON.parse(readFileSync(path.resolve(import.meta.dirname, "../../../docs/contracts/referrer-sources.json"), "utf8")),
);
const markup = (source: string | null): string => renderToStaticMarkup(createElement(SourceIcon, { source }));

describe("source icons", () => {
  it("follow the pinned version of referrer-sources.json", () => {
    expect(table.version).toBe(PINNED_TABLE_VERSION);
    expect(REFERRER_SOURCES_VERSION).toBe(table.version);
    expect([...KNOWN_SOURCE_NAMES].sort()).toEqual(table.sources.map(({ name }) => name).sort());
  });

  it.each(table.sources.map(({ name }) => [name]))("draw a monogram for %s", (name) => {
    const icon = sourceIcon(name);
    expect(icon).toMatchObject({ kind: "monogram", letter: name.charAt(0).toUpperCase(), label: name });
    const svg = markup(name);
    expect(svg).toContain(`aria-label="${name}"`);
    expect(svg).toContain('role="img"');
  });

  it("use only the theme chart tones", () => {
    for (const name of KNOWN_SOURCE_NAMES) {
      const icon = sourceIcon(name);
      expect(icon.kind === "monogram" && MONOGRAM_TONES.includes(icon.tone)).toBe(true);
    }
  });

  it.each([["example.com"], ["google"], ["sub.google.com"], ["xn--e1afmkfd.xn--p1ai"], ...HOSTILE_STRINGS.map(({ value }) => [value])])(
    "fall back to the neutral icon for the unknown source %j",
    (source) => {
      expect(sourceIcon(source)).toEqual({ kind: "neutral", label: UNKNOWN_SOURCE_LABEL });
      const svg = markup(source);
      expect(svg).not.toContain(source);
      expect(svg).toContain(`aria-label="${UNKNOWN_SOURCE_LABEL}"`);
    },
  );

  it("show the neutral icon for direct visits", () => {
    expect(sourceIcon(null)).toEqual({ kind: "neutral", label: DIRECT_SOURCE_LABEL });
    expect(markup(null)).toContain(`aria-label="${DIRECT_SOURCE_LABEL}"`);
  });

  it("never load an image or reference an external resource", () => {
    for (const source of [...KNOWN_SOURCE_NAMES, "example.com", null]) {
      const svg = markup(source);
      expect(svg).not.toMatch(/<img|<image|<use|href=|src=|url\(/i);
      expect(svg).not.toMatch(/#[0-9a-f]{3,8}\b/i);
    }
  });

  it("hide a decorative icon from assistive technology", () => {
    const svg = renderToStaticMarkup(createElement(SourceIcon, { source: "Google", decorative: true }));
    expect(svg).toContain('aria-hidden="true"');
    expect(svg).not.toContain("aria-label");
  });
});
