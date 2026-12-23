// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { SLOW_LOAD_TEXT } from "@/components/reports/loading";
import { LoadingBlock } from "@/components/states";
import { SLOW_LOAD_AFTER_MS } from "@/lib/time/use-slow-load";

/**
 * Н-9: the hint's row is one line high and the sentence fits one line, so the
 * row never grows when the text appears. jsdom has no layout; the widths are
 * checked on the stand (see the report).
 */

/** About 7 px per character at `text-sm`; the narrowest container with a loading block is ~320 px. */
const MAX_CHARACTERS_FOR_ONE_LINE = 40;

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("the slow-load hint row", () => {
  it("the sentence is short enough for one line, and says it in full", () => {
    expect(SLOW_LOAD_TEXT.length).toBeLessThanOrEqual(
      MAX_CHARACTERS_FOR_ONE_LINE,
    );
    expect(SLOW_LOAD_TEXT.endsWith(".")).toBe(true);
  });

  it("the row has the height of exactly one line before and after the text, and no ellipsis or clipping", () => {
    const { container } = render(<LoadingBlock label="Загрузка условий" />);
    const hint = container.querySelector("[aria-live=polite]");
    const before = hint?.className;
    expect(before).toContain("min-h-5");
    expect(before).toContain("leading-5");
    expect(before).not.toMatch(
      /truncate|overflow-hidden|text-ellipsis|line-clamp|(^|\s)h-5(\s|$)/u,
    );
    act(() => {
      vi.advanceTimersByTime(SLOW_LOAD_AFTER_MS);
    });
    expect(hint?.textContent).toBe(SLOW_LOAD_TEXT);
    expect(hint?.className).toBe(before);
  });
});
