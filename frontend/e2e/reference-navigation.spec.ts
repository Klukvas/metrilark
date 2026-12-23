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
    await expect(page.getByText(`Часовой пояс: ${item.timezone}`, { exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: /^Проект:/ })).toContainText(item.name);
    if (item.scenario === "zero" && item.id.endsWith("56")) {
      // No events: one empty state for the default period (today's week, not the fixture week). It names the very period
      // the picker shows, and the zone stays on the screen once, in the context bar asserted above.
      const periodLine = (await page.getByText(/^Период: /).first().innerText()).replace(/^Период:\s*/, "");
      expect(periodLine).toMatch(/\d{4}$/);
      await expect(page.getByText(/события не приходили/).first()).toContainText(periodLine);
    } else await expect(page.getByText(new RegExp(`1–7\\sнояб\\.\\s2026 · ${item.timezone}`)).first()).toBeVisible();
    await expect(page.getByRole("alert").filter({ hasText: "Проект не найден" })).toHaveCount(0);
  });
}
