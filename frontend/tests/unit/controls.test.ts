import { expect, it } from "vitest";

import { destructiveButtonClass, primaryButtonClass, quietDestructiveButtonClass, rowActionButtonClass, secondaryButtonClass } from "@/components/controls";

const tokens = new Set(destructiveButtonClass.split(/\s+/));

it("the destructive button is red when enabled", () => {
  expect(tokens.has("text-danger")).toBe(true);
  expect(tokens.has("border-danger")).toBe(true);
});

it.each(["disabled", "aria-disabled"])("the destructive button turns neutral under %s, with no destructive hover tint", (state) => {
  expect(tokens.has(`${state}:text-text-secondary`)).toBe(true);
  expect(tokens.has(`${state}:border-control-border`)).toBe(true);
  expect(tokens.has(`${state}:opacity-60`)).toBe(true);
  expect(tokens.has(`${state}:hover:bg-surface`)).toBe(true);
});

it("the primary button has a violet border, not a grey one, and a lighter hover", () => {
  const primary = new Set(primaryButtonClass.split(/\s+/));
  expect(primary.has("border-primary")).toBe(true);
  expect(primary.has("border-control-border")).toBe(false);
  expect(primary.has("hover:bg-primary/90")).toBe(true);
});

it("the secondary button stays an outline on the surface", () => {
  const secondary = new Set(secondaryButtonClass.split(/\s+/));
  expect(secondary.has("border-control-border")).toBe(true);
  expect(secondary.has("bg-surface")).toBe(true);
});

it("the row actions are compact: a bordered small action and a quiet red link", () => {
  const row = new Set(rowActionButtonClass.split(/\s+/));
  expect(row.has("min-h-11")).toBe(true);
  expect(row.has("w-full")).toBe(false);
  // Small type and no wrap inside a button, so three actions share one line at 390.
  for (const cls of [rowActionButtonClass, quietDestructiveButtonClass]) {
    const set = new Set(cls.split(/\s+/));
    expect(set.has("text-xs")).toBe(true);
    expect(set.has("whitespace-nowrap")).toBe(true);
  }
  const quiet = new Set(quietDestructiveButtonClass.split(/\s+/));
  expect(quiet.has("text-danger")).toBe(true);
  expect(quiet.has("underline")).toBe(true);
  expect(quiet.has("min-h-11")).toBe(true);
});
