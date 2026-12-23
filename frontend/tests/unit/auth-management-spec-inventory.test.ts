import { readFileSync } from "node:fs";
import path from "node:path";

import { expect, it } from "vitest";

const read = (name: string) => readFileSync(path.resolve(import.meta.dirname, "../../e2e", name), "utf8");

it("keeps the auth screenshots within seven references and chooses themes through the UI", () => {
  const source = read("auth-management-screens.spec.ts");
  expect(source).not.toContain("addCookies");
  expect(source).toContain('from "./helpers/theme"');
  expect(source).toContain('await selectTheme(page, theme)');
  expect(source.indexOf('page.locator("html")')).toBeLessThan(source.indexOf("toHaveScreenshot"));
  // Three desktop screens in two themes, plus the single light mobile team.
  expect(source.match(/name: "auth-/g)).toHaveLength(3);
  expect(source).toContain('["light", "dark"]');
  expect(source.match(/\btest\(/g)).toHaveLength(2);
  expect(source).toContain('test("auth-team: light mobile"');
  expect(source).toContain('{ width: 390, height: 844 }');
  expect(source).toContain('"auth-team-light-mobile.png"');
});

it("runs the full new-screen axe inventory in both explicit themes", () => {
  const source = read("csp-gate.spec.ts");
  const inventory = source.slice(source.lastIndexOf("for (const screen of SCREENS.filter"));
  expect(inventory).toContain('for (const theme of ["light", "dark"] as const)');
  expect(inventory).toContain("await selectTheme(page, theme)");
  expect(inventory.indexOf('page.locator("html")')).toBeGreaterThan(-1);
  expect(inventory.indexOf('page.locator("html")')).toBeLessThan(inventory.indexOf(".analyze()"));
  expect(inventory).toContain('item.impact === "serious" || item.impact === "critical"');
  expect(inventory).toContain('["wcag2a", "wcag2aa", "wcag21aa", "wcag22aa"]');
});
