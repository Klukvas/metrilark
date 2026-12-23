import axe from "axe-core";
import { expect } from "vitest";

/**
 * axe on a rendered component in jsdom. jsdom has no layout, so colour contrast
 * stays with the Playwright axe pass on the mock build; `region` is about whole
 * pages, not about a block rendered alone.
 */
export async function expectNoAxeViolations(container: Element): Promise<void> {
  const result = await axe.run(container, { rules: { "color-contrast": { enabled: false }, region: { enabled: false } } });
  expect(result.violations.map((violation) => `${violation.id}: ${violation.nodes.map((node) => node.html).join(", ")}`)).toEqual([]);
}
