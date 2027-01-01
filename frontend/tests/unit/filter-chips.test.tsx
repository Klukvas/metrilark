// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { FilterChips } from "@/components/reports/filter-chips";
import type { DimensionsQuery } from "@/components/reports/filter-editor";
import { filterChipId } from "@/components/reports/failure-view";
import { DEFAULT_REPORT_STATE, MAX_FILTERS, parseReportState, serializeReportState } from "@/lib/url/report-state";

import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { dimensionList } from "../../fixtures/dto/dimensions";
import { expectNoAxeViolations } from "./support/axe";

beforeAll(() => {
  // jsdom has no modal dialogs; the open attribute is what the tests look at.
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(cleanup);

const DIMENSIONS: DimensionsQuery = { data: dimensionList, isError: false, isFetching: false, refetch: () => Promise.resolve() };

/** The chips over a URL: what they apply goes through the URL parser, as `useReportState` would do it. */
function Harness({ query, refusedFilterIndex = null }: { readonly query: string; readonly refusedFilterIndex?: number | null }) {
  const [filters, setFilters] = useState(() => parseReportState(new URLSearchParams(query)).filters);
  const url = serializeReportState({ ...DEFAULT_REPORT_STATE, filters }).toString();
  return <>
    <FilterChips filters={filters} dimensions={DIMENSIONS} refusedFilterIndex={refusedFilterIndex}
      onChange={(next) => setFilters(parseReportState(serializeReportState({ ...DEFAULT_REPORT_STATE, filters: next })).filters)} />
    <output data-testid="url">{url}</output>
  </>;
}

const urlOf = () => decodeURIComponent((screen.getByTestId("url").textContent ?? "").replaceAll("+", " "));
const chips = () => within(screen.getByRole("list", { name: "Применённые фильтры" })).getAllByRole("listitem");
const queryOf = (...filters: readonly string[]) => filters.map((filter) => `filter=${encodeURIComponent(filter)}`).join("&");
/** A keyboard user activates a focused button; jsdom does not move focus on click. */
function press(button: HTMLElement) {
  act(() => button.focus());
  fireEvent.click(button);
}

describe("FilterChips", () => {
  it("shows one chip per dimension and operator, in the order of the canonical URL", () => {
    render(<Harness query={queryOf("utm_source:is:mail", "path:is:/pricing", "browser:is_not:Safari", "path:is:/about", "path:contains:blog")} />);
    expect(chips().map((chip) => chip.querySelector("span")?.textContent)).toEqual([
      "Браузер не равно Safari", "Страница содержит blog", "Страница равно /about, /pricing", "UTM-источник равно mail",
    ]);
    expect(urlOf()).toBe("filter=browser:is_not:Safari&filter=path:contains:blog&filter=path:is:/about&filter=path:is:/pricing&filter=utm_source:is:mail");
  });

  it("adds a filter in the dialog and returns focus to «Добавить фильтр»", () => {
    render(<Harness query="" />);
    expect(screen.queryByRole("list", { name: "Применённые фильтры" })).toBeNull();
    const add = screen.getByRole("button", { name: "Добавить фильтр" });
    press(add);
    const dialog = screen.getByRole("dialog", { name: "Добавить фильтр" });
    fireEvent.change(within(dialog).getByLabelText("Измерение"), { target: { value: "browser" } });
    fireEvent.change(within(dialog).getByLabelText("Значение 1"), { target: { value: "Firefox" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Применить" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(chips().map((chip) => chip.querySelector("span")?.textContent)).toEqual(["Браузер равно Firefox"]);
    expect(urlOf()).toBe("filter=browser:is:Firefox");
    expect(document.activeElement).toBe(add);
  });

  it("changes one chip and keeps focus on that chip", () => {
    render(<Harness query={queryOf("browser:is:Safari", "path:is:/pricing")} />);
    press(screen.getByRole("button", { name: "Изменить фильтр: Страница равно /pricing" }));
    const dialog = screen.getByRole("dialog", { name: "Изменить фильтр" });
    expect(within(dialog).getByLabelText<HTMLSelectElement>("Измерение").value).toBe("path");
    expect(within(dialog).getByLabelText<HTMLInputElement>("Значение 1").value).toBe("/pricing");
    fireEvent.change(within(dialog).getByLabelText("Условие"), { target: { value: "is_not" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Применить" }));
    expect(urlOf()).toBe("filter=browser:is:Safari&filter=path:is_not:/pricing");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Изменить фильтр: Страница не равно /pricing" }));
  });

  it("removes one chip and moves focus to its neighbour, then to «Добавить фильтр»", () => {
    render(<Harness query={queryOf("browser:is:Safari", "os:is:iOS", "path:is:/pricing")} />);
    press(screen.getByRole("button", { name: "Удалить фильтр: ОС равно iOS" }));
    expect(urlOf()).toBe("filter=browser:is:Safari&filter=path:is:/pricing");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Изменить фильтр: Страница равно /pricing" }));
    press(screen.getByRole("button", { name: "Удалить фильтр: Страница равно /pricing" }));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Изменить фильтр: Браузер равно Safari" }));
    press(screen.getByRole("button", { name: "Удалить фильтр: Браузер равно Safari" }));
    expect(urlOf()).toBe("");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Добавить фильтр" }));
  });

  it("«Сбросить все» removes every chip and focuses «Добавить фильтр»", () => {
    render(<Harness query={queryOf("browser:is:Safari", "path:is:/a", "path:is:/b")} />);
    press(screen.getByRole("button", { name: "Сбросить все" }));
    expect(urlOf()).toBe("");
    expect(screen.queryByRole("button", { name: "Сбросить все" })).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Добавить фильтр" }));
  });

  it("works from the keyboard: native buttons in order, Escape closes the dialog and focus returns", () => {
    render(<Harness query={queryOf("path:is:/pricing")} />);
    const buttons = screen.getAllByRole("button");
    expect(buttons.map((button) => button.textContent)).toEqual(["Изменить", "Удалить", "Добавить фильтр", "Сбросить все"]);
    for (const button of buttons) {
      expect(button.tagName).toBe("BUTTON");
      expect(button.getAttribute("tabindex")).toBeNull();
    }
    const edit = screen.getByRole("button", { name: "Изменить фильтр: Страница равно /pricing" });
    press(edit);
    // The browser turns Escape on a modal dialog into `cancel`.
    fireEvent(screen.getByRole("dialog"), new Event("cancel", { cancelable: true }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(edit);
    expect(urlOf()).toBe("filter=path:is:/pricing");
  });

  it("shows hostile values literally, with hidden characters made visible", () => {
    const values = HOSTILE_STRINGS.map((item) => item.value);
    const { container } = render(<Harness query={queryOf(...values.map((value) => `path:is:${value}`))} />);
    const chip = chips()[0];
    if (!chip) throw new Error("No chip");
    for (const item of HOSTILE_STRINGS) expect(chip.textContent).toContain(item.visible);
    expect(container.querySelector("img, svg, script, a")).toBeNull();
    for (const element of container.querySelectorAll("*")) expect(element.getAttributeNames().filter((name) => name.startsWith("on"))).toEqual([]);
    const remove = within(chip).getByRole("button", { name: /^Удалить фильтр/ });
    expect(remove.getAttribute("aria-label")).toContain("‹U+202E›");
  });

  it("marks the chip of a filter the server refused and gives each value the id FailureView links to", () => {
    render(<Harness query={queryOf("browser:is:Safari", "prop:session_hash:is:abc")} refusedFilterIndex={1} />);
    const [browser, property] = chips();
    expect(browser?.textContent).not.toContain("нельзя использовать");
    expect(property?.textContent).toContain("этот фильтр нельзя использовать");
    expect(document.getElementById(filterChipId(1))?.textContent).toBe("abc");
    expect(property?.contains(document.getElementById(filterChipId(1)))).toBe(true);
  });

  it("offers no 11th filter", () => {
    const filters = Array.from({ length: MAX_FILTERS }, (_, index) => `path:is:/page-${index}`);
    render(<Harness query={queryOf(...filters)} />);
    const add = screen.getByRole("button", { name: "Добавить фильтр" });
    expect(add).toHaveProperty("disabled", true);
    expect(add.getAttribute("aria-describedby")).not.toBeNull();
    expect(document.getElementById(add.getAttribute("aria-describedby") ?? "")?.textContent).toContain(`Добавлено ${MAX_FILTERS} условий`);
  });

  it("has no axe violations with chips and with the open editor", async () => {
    const { container } = render(<main><Harness query={queryOf("browser:is:Safari", "path:is:/a", "path:is:/b")} refusedFilterIndex={0} /></main>);
    await expectNoAxeViolations(container);
    press(screen.getByRole("button", { name: "Изменить фильтр: Страница равно /a, /b" }));
    await expectNoAxeViolations(container);
  });

  it("calls onChange once per action and never with a list it did not change", () => {
    const onChange = vi.fn();
    render(<FilterChips filters={["path:is:/a"]} dimensions={DIMENSIONS} onChange={onChange} />);
    press(screen.getByRole("button", { name: "Изменить фильтр: Страница равно /a" }));
    fireEvent.click(screen.getByRole("button", { name: "Отмена" }));
    expect(onChange).not.toHaveBeenCalled();
    press(screen.getByRole("button", { name: "Удалить фильтр: Страница равно /a" }));
    expect(onChange).toHaveBeenCalledExactlyOnceWith([]);
  });
});
