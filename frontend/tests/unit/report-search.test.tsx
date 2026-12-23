// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ReportSearch, SEARCH_DELAY_MS } from "@/components/reports/report-search";

/**
 * The search box of a detailed report writes the URL (D16). One search is one
 * history entry (QA 4-01, minor 4): the first value sent while typing adds an
 * entry, the values that follow replace it, and a new entry starts only after
 * the box was left, Enter was pressed or the URL changed from outside.
 */

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { cleanup(); vi.useRealTimers(); });

const box = () => screen.getByRole("searchbox", { name: "Поиск по значениям" });
const typeAndWait = async (value: string) => {
  fireEvent.change(box(), { target: { value } });
  await act(async () => { await vi.advanceTimersByTimeAsync(SEARCH_DELAY_MS); });
};

describe("ReportSearch history", () => {
  it("adds one entry for one search and replaces it while typing goes on", async () => {
    const onSearch = vi.fn();
    render(<ReportSearch search="" onSearch={onSearch} />);
    await typeAndWait("c");
    await typeAndWait("ch");
    await typeAndWait("chrome");
    expect(onSearch.mock.calls).toEqual([["c", "push"], ["ch", "replace"], ["chrome", "replace"]]);
  });

  it("starts a new entry after the box was left", async () => {
    const onSearch = vi.fn();
    render(<ReportSearch search="" onSearch={onSearch} />);
    await typeAndWait("chrome");
    fireEvent.blur(box());
    await typeAndWait("firefox");
    expect(onSearch.mock.calls).toEqual([["chrome", "push"], ["firefox", "push"]]);
  });

  it("Enter sends at once into the entry of this search, and the next search gets its own", async () => {
    const onSearch = vi.fn();
    render(<ReportSearch search="" onSearch={onSearch} />);
    await typeAndWait("chr");
    fireEvent.change(box(), { target: { value: "chrome" } });
    fireEvent.submit(box());
    await typeAndWait("safari");
    expect(onSearch.mock.calls).toEqual([["chr", "push"], ["chrome", "replace"], ["safari", "push"]]);
  });

  it("a search brought by Back/Forward starts a new entry for the next typing", async () => {
    const onSearch = vi.fn();
    const view = render(<ReportSearch search="" onSearch={onSearch} />);
    await typeAndWait("chrome");
    view.rerender(<ReportSearch search="opera" onSearch={onSearch} />);
    await typeAndWait("opera mini");
    expect(onSearch.mock.calls).toEqual([["chrome", "push"], ["opera mini", "push"]]);
  });
});
