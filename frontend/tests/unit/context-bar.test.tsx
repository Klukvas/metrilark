// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ContextBar } from "@/components/shell/context-bar";
import { DEFAULT_REPORT_STATE } from "@/lib/url/report-state";

import { ORG, PROJECT, ok, recordingServices, shellAnswer } from "./support/goals-harness";

/**
 * The context bar of a report screen (4-02 S10): a funnel report has no
 * comparison, so the bar does not offer one; the connection screen has
 * neither a period nor a comparison (QA 4-03); the overview puts its goal in
 * the bar after the period.
 */

vi.mock("next/navigation", () => ({ useRouter: () => ({ push: vi.fn() }) }));
afterEach(cleanup);

function renderBar(props: { readonly hasCompare?: boolean; readonly hasPeriod?: boolean; readonly goalControl?: React.ReactNode; readonly onChange?: () => void } = {}) {
  const { wrapper } = recordingServices((request) => shellAnswer(request) ?? ok({}));
  return render(<ContextBar organizationId={ORG} projectId={PROJECT} timezone="Europe/Moscow" state={DEFAULT_REPORT_STATE} onChange={vi.fn()} {...props} />, { wrapper });
}

const compare = () => screen.queryByRole("checkbox", { name: "Сравнить с прошлым периодом" });

describe("ContextBar", () => {
  it("offers the comparison by default", () => {
    renderBar();
    expect(compare()).not.toBeNull();
  });

  it("offers no comparison on a report without one", () => {
    renderBar({ hasCompare: false });
    expect(compare()).toBeNull();
  });

  it("names the time zone only on a screen without a period: with one, the report's meta line carries it", () => {
    renderBar();
    expect(screen.queryByText(/Часовой пояс/)).toBeNull();
    cleanup();
    renderBar({ hasPeriod: false, hasCompare: false });
    expect(screen.getByText("Часовой пояс: Europe/Moscow")).toBeTruthy();
  });

  it("offers no period on a screen without one", () => {
    renderBar({ hasPeriod: false, hasCompare: false });
    expect(screen.queryByLabelText("Период")).toBeNull();
    expect(compare()).toBeNull();
  });

  it("offers the period as the same preset buttons on every screen, before the comparison and the goal", () => {
    renderBar({ goalControl: <label>Цель<select><option>Без цели</option></select></label> });
    const period = screen.getByRole("group", { name: "Период отчёта" });
    const comparison = compare();
    const goal = screen.getByRole("combobox", { name: "Цель" });
    expect(within(period).getByRole("button", { name: "7 дней" })).toBeTruthy();
    expect(screen.queryByRole("combobox", { name: "Период" })).toBeNull();
    expect(period.compareDocumentPosition(comparison as Node) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect((comparison as Node).compareDocumentPosition(goal) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("is one row with short visible labels and unchanged accessible names, and no folded summary button", () => {
    renderBar();
    expect(screen.queryByRole("button", { name: /Параметры отчёта/ })).toBeNull();
    const checkbox = compare();
    expect(checkbox?.closest("label")?.textContent).toBe("Сравнить с прошлым периодом");
    expect(checkbox?.closest("label")?.querySelector(".sr-only")?.textContent).toBe("с прошлым периодом");
    expect(screen.getByRole("group", { name: "Среда" }).querySelector("legend")?.className).toContain("sr-only");
    const project = screen.getByRole("button", { name: /^Проект:/ });
    expect(project.className).toContain("w-full");
    expect(screen.queryByText("Проект", { selector: "span:not(.sr-only)" })).toBeNull();
  });

  it("shows the chosen period on a phone under the row, unless the screen puts it next to its title", () => {
    const { wrapper } = recordingServices((request) => shellAnswer(request) ?? ok({}));
    const state = { ...DEFAULT_REPORT_STATE, period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" } } as const;
    const { container, rerender } = render(<ContextBar organizationId={ORG} projectId={PROJECT} timezone="Europe/Moscow" state={state} onChange={vi.fn()} />, { wrapper });
    const caption = container.querySelector("[data-period-caption]");
    expect(caption?.textContent).toBe("Период: 1–7\u00A0нояб.");
    expect(caption?.className).toContain("md:hidden");
    rerender(<ContextBar organizationId={ORG} projectId={PROJECT} timezone="Europe/Moscow" state={state} onChange={vi.fn()} hasPeriodCaption={false} />);
    expect(container.querySelector("[data-period-caption]")).toBeNull();
  });

  it("opens the own dates form below the whole row", () => {
    renderBar({ goalControl: <label>Цель<select><option>Без цели</option></select></label> });
    fireEvent.click(screen.getByRole("button", { name: /^Свои даты: / }));
    const from = screen.getByLabelText("С");
    expect(screen.getByRole("combobox", { name: "Цель" }).compareDocumentPosition(from) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(document.activeElement).toBe(from);
  });

  it("does not fold a screen without a report period", () => {
    renderBar({ hasPeriod: false, hasCompare: false });
    expect(screen.queryByRole("button", { name: /Параметры отчёта/ })).toBeNull();
  });

  it("shows the screen's goal control", () => {
    renderBar({ goalControl: <label>Цель<select><option>Без цели</option></select></label> });
    expect(screen.getByRole("combobox", { name: "Цель" })).toBeTruthy();
  });

  it("a tap beside the small Staging radio selects it, and the radio itself stays on top for a pointer at its centre", () => {
    const onChange = vi.fn();
    const { wrapper } = recordingServices((request) => shellAnswer(request) ?? ok({}));
    render(<ContextBar organizationId={ORG} projectId={PROJECT} timezone="Europe/Moscow" state={DEFAULT_REPORT_STATE} onChange={onChange} />, { wrapper });
    const staging = screen.getByRole("radio", { name: "Staging" });
    const area = staging.parentElement?.querySelector("[aria-hidden=\"true\"]");
    if (!area) throw new Error("The hit area is missing");
    expect(staging.className).toContain("z-10");
    fireEvent.click(area);
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith(expect.objectContaining({ environment: "staging" }));
  });
});
