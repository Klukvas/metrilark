// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ScrollRegion } from "@/components/data/scroll-region";

/** The «scrolls sideways» hint exists only while the table is really wider than its region. */

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function widths(scrollWidth: number, clientWidth: number): void {
  vi.spyOn(HTMLElement.prototype, "scrollWidth", "get").mockReturnValue(scrollWidth);
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(clientWidth);
}

describe("ScrollRegion", () => {
  it("says the table scrolls when it is wider than the region", () => {
    widths(480, 350);
    render(<ScrollRegion label="шаги" hint><table><tbody><tr><td>1</td></tr></tbody></table></ScrollRegion>);
    expect(screen.getByText("Таблица шире экрана: прокрутите её вбок.")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Таблица: шаги" }).getAttribute("tabindex")).toBe("0");
  });

  it("says nothing when the table fits (a tablet below 768 px)", () => {
    widths(350, 350);
    render(<ScrollRegion label="шаги" hint><table><tbody><tr><td>1</td></tr></tbody></table></ScrollRegion>);
    expect(screen.queryByText(/прокрутите/)).toBeNull();
  });

  it("says nothing without `hint`, however wide the table", () => {
    widths(900, 350);
    render(<ScrollRegion label="шаги"><table><tbody><tr><td>1</td></tr></tbody></table></ScrollRegion>);
    expect(screen.queryByText(/прокрутите/)).toBeNull();
  });
});
