import { expect, test } from "@playwright/test";
const ORG = "org_01j3tw4000e00800000000005h";
for (const item of [
  { scenario: "standard", id: "prj_01j3tw4000e008000000000052", name: "Интернет-магазин «Северный ветер»", timezone: "America/Los_Angeles" },
  { scenario: "zero", id: "prj_01j3tw4000e008000000000055", name: "Портфолио дизайнера", timezone: "Europe/Warsaw" },
  { scenario: "zero", id: "prj_01j3tw4000e008000000000056", name: "Новый проект", timezone: "America/Los_Angeles" },
]) {
  test(`${item.scenario}: portfolio ${item.id} navigates to the same known project and timezone`, async ({ page, context }) => {
    await context.addCookies([{ name: "mlk_reference", value: item.scenario, url: "http://localhost:3107" }]);
    await page.goto(`/o/${ORG}/projects`);
    const link = page.getByRole("link", { name: new RegExp(item.name) });
    await expect(link).toBeVisible();
    await expect(page.getByRole("row").filter({ has: link })).toContainText(item.timezone);
    await link.click();
    await expect(page).toHaveURL(new RegExp(`/p/${item.id}/overview`));
    await expect(page.getByRole("heading", { name: "Обзор проекта", exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: /^Проект:/ })).toContainText(item.name);
    if (item.scenario === "zero" && item.id.endsWith("56")) {
      // No events: one empty state for the default period (today's week, not the fixture week). It names the very period
      // the dates button shows, and in the zone the message names, since no report meta line is rendered.
      const periodLine = ((await page.getByRole("button", { name: /^Свои даты: / }).textContent()) ?? "").replace(/^Свои даты:\s*/, "").replace(/\s*▾$/, "");
      expect(periodLine).toMatch(/\d{4}$/);
      await expect(page.getByText(/события не приходили/).first()).toContainText(periodLine);
      await expect(page.getByText(`Часовой пояс: ${item.timezone}`, { exact: true })).toBeVisible();
    } else {
      // The opened period (today's week by default) sits on the dates button; the zone leads the one meta line of the
      // report, which carries the fixture's watermark (November 2026) instead of the fixture's range.
      await expect(page.getByRole("button", { name: /^Свои даты: .+\d{4}$/ })).toBeVisible();
      await expect(page.getByText(new RegExp(`^${item.timezone} · Период .+ · данные до .*нояб\\.\\s2026`)).first()).toBeVisible();
    }
    await expect(page.getByRole("alert").filter({ hasText: "Проект не найден" })).toHaveCount(0);
  });
}
