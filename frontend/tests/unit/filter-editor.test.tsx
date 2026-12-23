// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { FilterEditor, type DimensionsQuery, type FilterEditorProps } from "@/components/reports/filter-editor";
import { groupFilters } from "@/lib/reports/filter-groups";
import { MAX_FILTERS } from "@/lib/url/report-state";

import { dimensionList, excludedPropertyDimension } from "../../fixtures/dto/dimensions";
import { expectNoAxeViolations } from "./support/axe";

beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(cleanup);

const LOADED: DimensionsQuery = { data: dimensionList, isError: false, isFetching: false, refetch: () => Promise.resolve() };
/** 256 two-byte letters: exactly the 512-byte limit of a filter value. */
const AT_LIMIT = "я".repeat(256);
const TEN_FILTERS = Array.from({ length: MAX_FILTERS }, (_, index) => `path:is:/page-${index}`).sort();

function renderEditor(props: Partial<FilterEditorProps> = {}) {
  const onApply = vi.fn();
  const onClose = vi.fn();
  const view = render(<main><FilterEditor dimensions={LOADED} editing={null} filters={[]} onApply={onApply} onClose={onClose} {...props} /></main>);
  return { ...view, onApply, onClose, dialog: screen.getByRole("dialog") };
}

const submit = (dialog: HTMLElement) => fireEvent.click(within(dialog).getByRole("button", { name: "Применить" }));
const setValue = (dialog: HTMLElement, label: string, value: string) => fireEvent.change(within(dialog).getByLabelText(label), { target: { value } });

describe("FilterEditor", () => {
  it("offers only filterable dimensions and explains the unavailable one", () => {
    const { dialog } = renderEditor();
    const select = within(dialog).getByLabelText<HTMLSelectElement>("Измерение");
    const excluded = [...select.options].find((option) => option.value === excludedPropertyDimension.dimension);
    expect(excluded?.disabled).toBe(true);
    expect(excluded?.textContent).toBe("Свойство session_hash — нельзя: слишком много разных значений");
    expect([...select.options].filter((option) => !option.disabled)).toHaveLength(dimensionList.items.length - 1);
    const hint = document.getElementById(select.getAttribute("aria-describedby") ?? "");
    expect(hint?.textContent).toContain("Свойство session_hash — слишком много разных значений");
    expect(select.value).toBe("path");
  });

  it("refuses a dimension the project no longer lets filter by, with the reason", () => {
    const [group] = groupFilters(["prop:old_key:is:x"]);
    const { dialog, onApply } = renderEditor({ editing: group ?? null, filters: ["prop:old_key:is:x"] });
    const select = within(dialog).getByLabelText<HTMLSelectElement>("Измерение");
    expect(select.selectedOptions[0]?.textContent).toBe("Свойство old_key — нельзя: нет в списке измерений проекта");
    submit(dialog);
    expect(onApply).not.toHaveBeenCalled();
    expect(select.getAttribute("aria-invalid")).toBe("true");
    expect(document.activeElement).toBe(select);
    setValue(dialog, "Измерение", "path");
    submit(dialog);
    expect(onApply).toHaveBeenCalledWith(["path:is:x"], { dimension: "path", op: "is", values: ["x"] });
  });

  it("accepts a value of exactly 512 bytes of UTF-8 and refuses 513, keeping what was typed", () => {
    const { dialog, onApply } = renderEditor();
    setValue(dialog, "Значение 1", `${AT_LIMIT}a`);
    submit(dialog);
    const input = within(dialog).getByLabelText<HTMLInputElement>("Значение 1");
    expect(onApply).not.toHaveBeenCalled();
    expect(input.value).toBe(`${AT_LIMIT}a`);
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(document.getElementById(input.getAttribute("aria-describedby") ?? "")?.textContent).toBe("Значение длиннее 512 байт: сейчас 513.");
    expect(document.activeElement).toBe(input);
    setValue(dialog, "Значение 1", AT_LIMIT);
    expect(input.getAttribute("aria-invalid")).toBeNull();
    submit(dialog);
    expect(onApply).toHaveBeenCalledWith([`path:is:${AT_LIMIT}`], { dimension: "path", op: "is", values: [AT_LIMIT] });
  });

  it("refuses an empty value", () => {
    const { dialog, onApply } = renderEditor();
    submit(dialog);
    expect(onApply).not.toHaveBeenCalled();
    expect(within(dialog).getByText("Введите значение.")).toBeTruthy();
  });

  it("refuses an 11th filter expression", () => {
    const { dialog, onApply } = renderEditor({ filters: TEN_FILTERS });
    setValue(dialog, "Значение 1", "/page-new");
    submit(dialog);
    expect(onApply).not.toHaveBeenCalled();
    expect(within(dialog).getByRole("alert").textContent).toBe(`Во всех фильтрах может быть не больше ${MAX_FILTERS} условий, а получилось бы ${MAX_FILTERS + 1}.`);
  });

  it("lets a chip at the limit change its values but not grow", () => {
    const [group] = groupFilters(TEN_FILTERS);
    const { dialog, onApply } = renderEditor({ editing: group ?? null, filters: TEN_FILTERS });
    expect(within(dialog).getByRole("button", { name: "Ещё значение" })).toHaveProperty("disabled", true);
    fireEvent.click(within(dialog).getByRole("button", { name: "Убрать значение 1" }));
    expect(within(dialog).getByRole("button", { name: "Ещё значение" })).toHaveProperty("disabled", false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Ещё значение" }));
    setValue(dialog, `Значение ${MAX_FILTERS}`, "/new");
    submit(dialog);
    expect(onApply.mock.calls[0]?.[0]).toHaveLength(MAX_FILTERS);
    expect(onApply.mock.calls[0]?.[0]).toContain("path:is:/new");
    expect(onApply.mock.calls[0]?.[0]).not.toContain("path:is:/page-0");
  });

  it("joins a new filter with the chip of the same dimension and operator", () => {
    const { dialog, onApply } = renderEditor({ filters: ["browser:is:Safari", "path:is:/b"] });
    setValue(dialog, "Значение 1", "/a");
    submit(dialog);
    expect(onApply.mock.calls[0]?.[0]).toEqual(["browser:is:Safari", "path:is:/a", "path:is:/b"]);
  });

  it("waits for the dimension list and offers a repeat when it fails", () => {
    const refetch = vi.fn(() => Promise.resolve());
    const pending = renderEditor({ dimensions: { data: undefined, isError: false, isFetching: true, refetch } });
    expect(within(pending.dialog).getByRole("status").textContent).toBe("Загружаем измерения…");
    expect(within(pending.dialog).queryByRole("button", { name: "Применить" })).toBeNull();
    cleanup();
    const failed = renderEditor({ dimensions: { data: undefined, isError: true, isFetching: false, refetch } });
    expect(within(failed.dialog).getByRole("alert").textContent).toBe("Не удалось загрузить список измерений.");
    fireEvent.click(within(failed.dialog).getByRole("button", { name: "Повторить" }));
    expect(refetch).toHaveBeenCalledOnce();
  });

  it("closes with «Отмена», «Закрыть» and Escape without applying", () => {
    const { dialog, onApply, onClose } = renderEditor();
    fireEvent.click(within(dialog).getByRole("button", { name: "Отмена" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Закрыть диалог" }));
    fireEvent(dialog, new Event("cancel", { cancelable: true }));
    expect(onClose).toHaveBeenCalledTimes(3);
    expect(onApply).not.toHaveBeenCalled();
  });

  it("has no axe violations, with and without errors", async () => {
    const { container, dialog } = renderEditor({ filters: TEN_FILTERS });
    await expectNoAxeViolations(container);
    submit(dialog);
    await expectNoAxeViolations(container);
  });
});
