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
  render(<ContextBar organizationId={ORG} projectId={PROJECT} timezone="Europe/Moscow" state={DEFAULT_REPORT_STATE} onChange={vi.fn()} {...props} />, { wrapper });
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

  it("keeps the folded line short for own dates, with the full dates in the accessible name", () => {
    const { wrapper } = recordingServices((request) => shellAnswer(request) ?? ok({}));
    render(<ContextBar organizationId={ORG} projectId={PROJECT} timezone="Europe/Moscow" state={{ ...DEFAULT_REPORT_STATE, period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" }, compare: "previous_period" }} onChange={vi.fn()} />, { wrapper });
    const toggle = screen.getByRole("button", { name: /Параметры отчёта: 1–7\u00A0нояб.\u00A02026 · Production · сравнение/ });
    expect(toggle.textContent).toContain("1–7\u00A0нояб. · Production · сравнение");
    expect(toggle.querySelector(".truncate")).not.toBeNull();
  });

  it("folds into one summary button on a phone, which opens the controls", () => {
    renderBar();
    const toggle = screen.getByRole("button", { name: /Параметры отчёта: 7 дней · Production/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    const panel = document.getElementById(toggle.getAttribute("aria-controls") ?? "");
    expect(panel?.className).toContain("hidden md:flex");
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(panel?.className).not.toContain("hidden");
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
