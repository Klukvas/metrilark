import { expect, test } from "@playwright/test";

import { expectDisabledLeaveIsNotDestructive } from "./helpers/disabled-destructive";
import { selectTheme } from "./helpers/theme";

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const screens = [
  { name: "auth-login", path: "/login", ready: "Войти" },
  { name: "auth-team", path: `/o/${ORG}/team`, ready: "Отправить приглашение" },
  { name: "auth-keys", path: `/o/${ORG}/p/${PROJECT}/settings`, ready: "Выпустить ключ" },
] as const;

// Seven new references only. Updating them is a separate explicit owner action.
for (const screen of screens) {
  for (const theme of ["light", "dark"] as const) {
    test(`${screen.name}: ${theme} desktop`, async ({ page }) => {
      await page.setViewportSize({ width: 1280, height: 900 });
      // Public auth pages have no switcher: choose in the cabinet first.
      await page.goto(`/o/${ORG}/team`);
      await selectTheme(page, theme);
      await page.goto(screen.path);
      await expect(page.getByRole("button", { name: screen.ready, exact: true })).toBeVisible();
      await page.waitForLoadState("networkidle");
      await expect(page.locator("html")).toHaveClass(new RegExp(`\\b${theme}\\b`));
      if (screen.name === "auth-team") await expectDisabledLeaveIsNotDestructive(page);
      await expect(page).toHaveScreenshot(`${screen.name}-${theme}-desktop.png`, { fullPage: true });
    });
  }
}

test("auth-team: light mobile", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`/o/${ORG}/team`);
  await selectTheme(page, "light");
  await expect(page.getByRole("button", { name: "Отправить приглашение", exact: true })).toBeVisible();
  await page.waitForLoadState("networkidle");
  await expect(page.locator("html")).toHaveClass(/\blight\b/);
  await expectDisabledLeaveIsNotDestructive(page);
  await expect(page).toHaveScreenshot("auth-team-light-mobile.png", { fullPage: true });
});
