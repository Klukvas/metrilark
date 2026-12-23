import { expect, type Page } from "@playwright/test";

// Under amd64 emulation the SSR select can be actionable before hydration.
// Repeat the user action until its handler has actually applied the theme.
export async function selectTheme(page: Page, theme: "light" | "dark"): Promise<void> {
  const switcher = page.getByLabel("Тема");
  await switcher.waitFor({ state: "attached" });
  const needsDrawer = !(await switcher.isVisible());
  if (needsDrawer) {
    await expect(async () => {
      if (!(await switcher.isVisible())) await page.getByRole("button", { name: "Меню", exact: true }).click();
      await expect(switcher).toBeVisible({ timeout: 500 });
    }).toPass({ timeout: 5_000, intervals: [100, 250, 500] });
  }
  await expect(async () => {
    await switcher.selectOption(theme);
    expect(await page.locator("html").getAttribute("class")).toMatch(new RegExp(`\\b${theme}\\b`));
  }).toPass({ timeout: 5_000, intervals: [100, 250, 500] });
  if (needsDrawer) {
    await page.keyboard.press("Escape");
    await expect(page.getByRole("button", { name: "Меню", exact: true })).toHaveAttribute("aria-expanded", "false");
  }
}
