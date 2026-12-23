import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { selectTheme } from "./helpers/theme";

/**
 * The service screens of the 5-04 UI audit (findings 11–28) on the mock
 * build: access lost, a project that is not found, project management, the
 * organization deletion dialog, exports, settings buttons, plain wording.
 * Axe in both themes on every changed screen.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const BASE_URL = "http://localhost:3107";
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

async function setCookies(page: Page, cookies: Readonly<Record<string, string>>): Promise<void> {
  await page.context().addCookies(Object.entries(cookies).map(([name, value]) => ({ name, value, url: BASE_URL })));
}

async function expectNoAxeViolationsInBothThemes(page: Page): Promise<void> {
  for (const theme of ["light", "dark"] as const) {
    // Pages outside the shell have no theme switcher: the class is what the cookie would set.
    if (await page.getByLabel("Тема").count() > 0) await selectTheme(page, theme);
    else await page.evaluate((value) => { document.documentElement.classList.remove("light", "dark"); document.documentElement.classList.add(value); }, theme);
    const violations = (await new AxeBuilder({ page }).withTags(WCAG_AA).analyze()).violations
      .map((violation) => `${theme}: ${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`);
    expect(violations).toEqual([]);
  }
}

test("16: a 403 not_member ends on «Нет доступа к организации», not on a blank portfolio or a redirect loop", async ({ page }) => {
  await setCookies(page, { mlk_report_error: "err-not-member" });
  await page.goto(`/o/${ORG}/p/${PROJECT}/overview?from=2026-11-01&to=2026-11-07`);
  await expect(page).toHaveURL(/\/no-access$/u);
  await expect(page.getByRole("heading", { level: 1, name: "Нет доступа к организации" })).toBeVisible();
  // The lost organization is not named anywhere, and nothing of it is kept in the tab.
  await expect(page.getByText("У вас больше нет доступа к этой организации")).toBeVisible();
  // (the mock still lists this organization among «other» ones; the real server does not once the cache is dropped)
  await expect(page.getByRole("region", { name: "Нет доступа к организации" }).locator("p").first()).not.toContainText("Metrilark Demo");
  // (the mock build keeps its own demo state in storage; none of it may mention the lost organization)
  const stored = await page.evaluate(() => JSON.stringify([{ ...sessionStorage }, { ...localStorage }]));
  expect(stored).not.toContain("lost-organization");
  expect(stored).not.toContain("Metrilark Demo");
  await expect(page.getByRole("link", { name: "Создать организацию" })).toBeVisible();
  await expectNoAxeViolationsInBothThemes(page);
});

test("14: a project that does not exist settles on «Проект не найден» with no loading placeholders and a way back", async ({ page }) => {
  await page.goto(`/o/${ORG}/p/prj_01j3tw4000e0080000000000zz/overview`);
  await expect(page.getByRole("heading", { level: 1, name: "Проект не найден" })).toBeVisible();
  for (const stuck of ["Загрузка…", "Период загружается", "Не удалось загрузить цели", "Часовой пояс"]) {
    await expect(page.getByText(stuck)).toHaveCount(0);
  }
  await expect(page.getByRole("status", { name: "Загрузка отчёта" })).toHaveCount(0);
  // The sidebar has no «Текущий проект» section to highlight «Обзор» in.
  await expect(page.getByText("Текущий проект", { exact: true })).toHaveCount(0);
  await expect(page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Обзор" })).toHaveCount(0);
  await expectNoAxeViolationsInBothThemes(page);
  await page.getByRole("link", { name: "К списку проектов" }).click();
  await expect(page).toHaveURL(new RegExp(`/o/${ORG}/projects$`));
});

test("12: projects are compact rows; rename is a dialog, delete asks for its confirmation", async ({ page }) => {
  await page.goto(`/o/${ORG}/manage-projects`);
  const rows = page.getByRole("listitem").filter({ has: page.getByRole("heading", { level: 2 }) });
  await expect(rows.first()).toBeVisible();
  expect(await rows.count()).toBeGreaterThan(3);
  // No form per project: only the creation form has a name field.
  await expect(page.getByRole("textbox", { name: /^Название проекта .+/ })).toHaveCount(0);
  await expectNoAxeViolationsInBothThemes(page);

  await page.getByRole("button", { name: "Переименовать проект «Лендинг»" }).click();
  const dialog = page.getByRole("dialog", { name: "Переименовать проект «Лендинг»" });
  await expect(dialog.getByRole("textbox", { name: "Название проекта Лендинг" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Переименовать проект «Лендинг»" })).toBeFocused();

  await page.getByRole("button", { name: "Удалить проект «Лендинг»" }).click();
  await expect(page.getByRole("dialog", { name: "Удалить проект «Лендинг»?" }).getByRole("button", { name: "Подтвердить удаление проекта" })).toBeVisible();
});

test("17: the organization's deletion dialog is short, asks for the name and focuses «Отмена»", async ({ page }) => {
  await page.goto(`/o/${ORG}/settings`);
  await page.getByRole("button", { name: "Удалить организацию", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Удалить организацию?" });
  await expect(dialog.getByRole("button", { name: "Отмена", exact: true })).toBeFocused();
  await expect(dialog.getByText("Организация и все её проекты станут недоступны сразу.")).toBeVisible();
  await expect(dialog.getByText("Ранее скачанные экспорты отозвать нельзя.").first()).toBeVisible();
  await expect(dialog.getByText(/когда пройдут 7 дней, она будет отменена сразу/u)).toBeVisible();
  // The long timetable is behind the disclosure.
  await expect(dialog.getByText(/Копии используются только для восстановления/u)).toBeHidden();
  const confirm = dialog.getByRole("button", { name: "Подтвердить удаление организации", exact: true });
  await expect(confirm).toBeDisabled();
  await dialog.getByRole("textbox", { name: /введите название организации/u }).fill("Metrilark Demo");
  await expect(confirm).toBeEnabled();
  await expectNoAxeViolationsInBothThemes(page);
  await dialog.getByRole("button", { name: "Отмена", exact: true }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Удалить организацию", exact: true })).toBeFocused();
});

test("28: a failed or expired export is repeated into the form with its own parameters", async ({ page }) => {
  await page.goto(`/o/${ORG}/p/${PROJECT}/settings/exports`);
  const repeat = page.getByRole("button", { name: /^(?:Повторить с теми же параметрами|Изменить параметры и запустить): экспорт от /u }).first();
  await expect(repeat).toBeVisible();
  await expectNoAxeViolationsInBothThemes(page);
  await repeat.click();
  await expect(page.getByLabel("Начало периода")).toBeFocused();
  await expect(page.getByText(/Параметры взяты из/u)).toBeVisible();
  await expect(page.getByRole("button", { name: "Запустить экспорт", exact: true })).toBeVisible();
});

test("24: save buttons keep their own width, «Выйти везде» is secondary", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(`/o/${ORG}/settings`);
  const save = page.getByRole("button", { name: "Сохранить название", exact: true });
  await expect(save).toBeVisible();
  expect((await save.boundingBox())?.width ?? 9999).toBeLessThan(400);
  await page.goto("/account");
  for (const name of ["Сохранить имя", "Выйти везде"]) {
    const button = page.getByRole("button", { name, exact: true });
    await expect(button).toBeVisible();
    expect((await button.boundingBox())?.width ?? 9999).toBeLessThan(400);
  }
  await expectNoAxeViolationsInBothThemes(page);
});
