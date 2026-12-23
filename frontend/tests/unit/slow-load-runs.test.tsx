// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { QueryState } from "@/components/management/ui";
import { ReportSkeleton, SLOW_LOAD_TEXT } from "@/components/reports/loading";
import { LoadingBlock } from "@/components/states";
import { SLOW_LOAD_AFTER_MS } from "@/lib/time/use-slow-load";

/** QA D-15, round 2: restart on a new load, one sentence per screen, and the other loading states. */

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { cleanup(); vi.useRealTimers(); });

const passSlowDelay = (): void => { act(() => { vi.advanceTimersByTime(SLOW_LOAD_AFTER_MS); }); };
const sentences = (container: HTMLElement): number => container.textContent.split(SLOW_LOAD_TEXT).length - 1;

describe("a new load behind the same skeleton", () => {
  it("restarts the delay: the old hint goes and the new one waits its own 5 s", () => {
    const { container, rerender } = render(<ReportSkeleton kind="chart" label="Загрузка" runKey="prj_1/production" />);
    passSlowDelay();
    expect(sentences(container)).toBe(1);
    rerender(<ReportSkeleton kind="chart" label="Загрузка" runKey="prj_1/staging" />);
    expect(sentences(container)).toBe(0);
    act(() => { vi.advanceTimersByTime(SLOW_LOAD_AFTER_MS - 1); });
    expect(sentences(container)).toBe(0);
    act(() => { vi.advanceTimersByTime(1); });
    expect(sentences(container)).toBe(1);
  });
});

describe("several loading blocks on one screen", () => {
  it("say it once, and the others keep an empty row", () => {
    const { container } = render(<div>
      <ReportSkeleton kind="metrics" label="Первый" />
      <ReportSkeleton kind="chart" label="Второй" />
      <LoadingBlock label="Третий" />
    </div>);
    passSlowDelay();
    expect(sentences(container)).toBe(1);
    expect(container.querySelectorAll("[aria-live=polite]")).toHaveLength(3);
  });

  it("when the first block is done, the next one carries the sentence", () => {
    const blocks = (isFirstShown: boolean) => <div>
      {isFirstShown ? <ReportSkeleton kind="metrics" label="Первый" /> : null}
      <ReportSkeleton kind="chart" label="Второй" />
    </div>;
    const { container, rerender } = render(blocks(true));
    passSlowDelay();
    rerender(blocks(false));
    expect(sentences(container)).toBe(1);
  });
});

describe("the other bare loading states of the QA screens", () => {
  it("LoadingBlock gets the hint", () => {
    const { container } = render(<LoadingBlock label="Загрузка проекта" />);
    expect(screen.getByRole("status", { name: "Загрузка проекта" })).toBeTruthy();
    expect(sentences(container)).toBe(0);
    passSlowDelay();
    expect(sentences(container)).toBe(1);
  });

  it("the list skeleton of QueryState gets the hint, and a new run restarts it", () => {
    const query = { isPending: true, isError: false, error: null, refetch: () => undefined };
    const { container, rerender } = render(<QueryState query={query} runKey="prj_1/production">{null}</QueryState>);
    passSlowDelay();
    expect(sentences(container)).toBe(1);
    rerender(<QueryState query={query} runKey="prj_1/staging">{null}</QueryState>);
    expect(sentences(container)).toBe(0);
  });
});
