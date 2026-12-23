import { expect, it } from "vitest";

import { destructiveButtonClass } from "@/components/controls";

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
