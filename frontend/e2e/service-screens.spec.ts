import { readFile } from "node:fs/promises";

import { expect, test, type Locator, type Page } from "@playwright/test";

import { BASE, expectNoAxeViolations, holdEntity, ORG, PROJECT, PROJECT_NAME, reportRequests } from "./helpers/report-mock";
import { STEP_UP_ACCEPTED_STATUS } from "../e2e-shared/step-up-text";
import { selectTheme } from "./helpers/theme";

/**
 * The 4-13 service screens on the mock build (S7): export, the key registry,
 * the owner's audit journal and «Недавняя активность», their registry hold
 * and axe AA in both themes. The export's file is answered here
 * (`page.route`): the link is a navigation the mock transport never sees (R4).
 */

const PASSWORD = "Velvet islands carry amber 42";
const START = new Date("2026-12-15T10:00:00Z");
const POLL_MS = 10_000;
const EXPIRED_TEXT = "Файл больше недоступен: его срок истёк или данные удалены. Запустите экспорт снова.";
const SCREENS = [
  { name: "realtime", path: `${BASE}/realtime`, ready: "просмотров" },
  { name: "property-keys", path: `${BASE}/settings/properties`, ready: "referral_code" },
  { name: "exports", path: `${BASE}/settings/exports`, ready: "Ваши экспорты" },
  { name: "audit", path: `/o/${ORG}/settings/audit`, ready: "Анна Коваль" },
] as const;

async function setCookie(page: Page, name: string, value: string): Promise<void> {
  await page.context().addCookies([{ name, value, url: "http://localhost:3107" }]);
}

/** Answers the step-up dialog and repeats the same action. */
async function confirmPassword(page: Page): Promise<void> {
  const stepUp = page.getByRole("dialog", { name: "Подтвердите действие" });
  await expect(stepUp).toBeVisible();
  await stepUp.getByLabel("Пароль", { exact: true }).fill(PASSWORD);
  await stepUp.getByRole("button", { name: "Подтвердить", exact: true }).click();
  await expect(stepUp.getByRole("status")).toContainText(STEP_UP_ACCEPTED_STATUS);
  await stepUp.getByRole("button", { name: "Повторить", exact: true }).click();
  await expect(stepUp).toHaveCount(0);
}

const exportList = (page: Page): Locator => page.getByRole("region", { name: "Ваши экспорты" });
const exportRows = (page: Page): Locator => exportList(page).getByRole("listitem");
const launch = (page: Page): Locator => page.getByRole("button", { name: "Запустить экспорт", exact: true });

test.describe("export", () => {
  test.beforeEach(async ({ page }) => {
    await page.clock.install({ time: START });
  });

  test("create → queued → running → ready → the file downloads", async ({ page }) => {
    const file = Buffer.concat([Buffer.from("PK\u0003\u0004"), Buffer.alloc(2_044, 1)]);
    await page.route(`**/api/v1/orgs/${ORG}/exports/*/file`, (route) => route.fulfill({
      status: 200, body: file, headers: { "Content-Type": "application/zip", "Content-Disposition": "attachment; filename=\"export.zip\"" },
    }));
    await page.goto(`${BASE}/settings/exports`);
    await expect(exportRows(page).first()).toBeVisible();
    const before = await exportRows(page).count();
    await launch(page).click();
    await expect(exportRows(page)).toHaveCount(before + 1);
    const row = exportRows(page).first();
    await expect(row).toContainText("В очереди");
    await page.clock.runFor(POLL_MS);
    await expect(row).toContainText("Собирается");
    await page.clock.runFor(POLL_MS);
    await expect(row).toContainText("Готов");
    await row.getByRole("button", { name: "Скачать", exact: true }).click();
    const link = row.getByRole("link", { name: /^Скачать файл/u });
    await expect(link).toBeFocused();
    await expect(link).toHaveAttribute("download", "");
    const href = await link.getAttribute("href") ?? "";
    expect(href).toMatch(new RegExp(`^/api/v1/orgs/${ORG}/exports/exp_[0-9a-z]{26}/file$`, "u"));
    const clicked = page.waitForEvent("download");
    await link.click();
    expect(new URL((await clicked).url()).pathname).toBe(href);
    // Chromium hands an <a download> to its download manager past `page.route`, and the
    // mock build has no API to answer it; the same address as a navigation is routed.
    const served = page.waitForEvent("download");
    await page.goto(href).catch(() => undefined);
    const download = await served;
    expect(download.suggestedFilename()).toBe("export.zip");
    expect((await readFile(await download.path())).length).toBe(file.length);
  });

  test("a third running export: 429 with Retry-After, the button waits it out", async ({ page }) => {
    await page.goto(`${BASE}/settings/exports`);
    for (const dataset of [null, "Цели", "Разбивки"]) {
      if (dataset !== null) await page.getByRole("checkbox", { name: dataset, exact: true }).uncheck();
      await launch(page).click();
      if (dataset !== "Разбивки") await expect(exportRows(page).first()).toContainText("В очереди");
    }
    await expect(page.getByText(/^Осталось \d+ с\.$/u)).toBeVisible();
    await expect(launch(page)).toBeDisabled();
    await page.clock.runFor(61_000);
    await expect(launch(page)).toBeEnabled();
  });

  test("a file past its 7 days: «Скачать» reads the job again and says the file is gone", async ({ page }) => {
    await page.goto(`${BASE}/settings/exports`);
    const expired = exportList(page).getByText(EXPIRED_TEXT);
    const ready = exportRows(page).filter({ has: page.getByRole("button", { name: "Скачать", exact: true }) });
    await expect(ready).toHaveCount(1);
    const shown = await expired.count();
    await page.clock.setSystemTime(new Date("2026-12-23T10:00:00Z"));
    await ready.getByRole("button", { name: "Скачать", exact: true }).click();
    await expect(expired).toHaveCount(shown + 1);
    await expect(exportList(page).getByRole("link", { name: /^Скачать файл/u })).toHaveCount(0);
  });

  test("«Показать ещё» follows the cursor past the first 20 jobs", async ({ page }) => {
    await page.goto(`${BASE}/settings/exports`);
    await launch(page).click();
    await expect(exportRows(page).first()).toContainText("В очереди");
    await page.evaluate((org) => {
      const state = JSON.parse(sessionStorage.getItem("mlk_mock_state") ?? "{}") as { exports: Record<string, { id: string }[]> };
      const jobs = state.exports[org] ?? [];
      const padded = Array.from({ length: 25 }, (_, index) => ({ ...jobs[index % jobs.length], id: `exp_${String(index).padStart(26, "0")}` }));
      sessionStorage.setItem("mlk_mock_state", JSON.stringify({ ...state, exports: { ...state.exports, [org]: padded } }));
    }, ORG);
    await page.reload();
    await expect(exportRows(page)).toHaveCount(20);
    await page.getByRole("button", { name: "Показать ещё", exact: true }).click();
    await expect(exportRows(page)).toHaveCount(25);
    await expect(page.getByRole("button", { name: "Показать ещё", exact: true })).toHaveCount(0);
  });
});

test.describe("key registry", () => {
  test("deny and allow again without a password; delete with the password → hidden → completed", async ({ page }) => {
    await page.clock.install({ time: START });
    await page.goto(`${BASE}/settings/properties`);
    await page.getByRole("button", { name: "Запретить: plan", exact: true }).click();
    await page.getByRole("button", { name: "Снять запрет: plan", exact: true }).click();
    await expect(page.getByRole("button", { name: "Запретить: plan", exact: true })).toBeVisible();
    await expect(page.getByRole("dialog", { name: "Подтвердите действие" })).toHaveCount(0);

    await page.getByRole("checkbox", { name: "Выбрать для удаления: session_hash", exact: true }).check();
    await page.getByRole("button", { name: "Удалить данные ключей (1)…", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Удалить данные ключей?" });
    await expect(dialog).toContainText("Ключ скрыт из отчётов сразу и будет удалён из аналитического хранилища в течение 48 часов");
    await dialog.getByRole("button", { name: "Удалить данные навсегда", exact: true }).click();
    await confirmPassword(page);
    const status = page.getByRole("region", { name: "Удаление данных ключей" });
    await expect(status.locator("[aria-current=step]")).toHaveText(/^Ключи скрыты из отчётов/u);
    await expect(page).toHaveURL(/[?&]deletion=pdl_/u);
    for (let poll = 0; poll < 3; poll += 1) await page.clock.runFor(POLL_MS);
    await expect(status.locator("[aria-current=step]")).toHaveText(/Удалено из рабочих хранилищ$/u);
  });

  test("a viewer reads the registry without any action", async ({ page }) => {
    await setCookie(page, "mlk_role", "viewer");
    await page.goto(`${BASE}/settings/properties`);
    await expect(page.getByRole("rowheader", { name: "plan", exact: true })).toBeVisible();
    await expect(page.getByRole("region", { name: "Ключи свойств" }).getByRole("button")).toHaveCount(0);
    await expect(page.getByRole("checkbox")).toHaveCount(0);
  });
});

test.describe("audit journal", () => {
  test("the owner comes from the organization's settings, reads the journal and the next page", async ({ page }) => {
    await page.goto(`/o/${ORG}/settings`);
    await page.getByRole("link", { name: "Открыть журнал аудита", exact: true }).click();
    await expect(page.getByRole("heading", { level: 1, name: "Журнал аудита" })).toBeVisible();
    await expect(page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Настройки организации", exact: true })).toHaveAttribute("aria-current", "true");
    await expect(page.getByText("Анна Коваль").first()).toBeVisible();
    await page.getByRole("button", { name: "Показать ещё", exact: true }).click();
    await expect(page.getByText("Удалённый пользователь")).toBeVisible();
    await expect(page.getByRole("button", { name: "Показать ещё", exact: true })).toHaveCount(0);
  });

  test("an admin: «Недостаточно прав», no link and no journal", async ({ page }) => {
    await setCookie(page, "mlk_role", "admin");
    await page.goto(`/o/${ORG}/settings`);
    await expect(page.getByLabel("Название организации")).toBeVisible();
    await expect(page.getByRole("link", { name: "Открыть журнал аудита", exact: true })).toHaveCount(0);
    await page.goto(`/o/${ORG}/settings/audit`);
    await expect(page.getByText("Недостаточно прав")).toBeVisible();
    await expect(page.getByText("Анна Коваль")).toHaveCount(0);
  });
});

test("realtime: from the sidebar; a refresh keeps the focus and the environment", async ({ page }) => {
  await page.clock.install({ time: START });
  // The environment chosen on another screen comes along with the sidebar's link.
  await page.goto(`${BASE}/overview?env=staging`);
  await page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Недавняя активность", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Недавняя активность" })).toBeVisible();
  await expect(page).toHaveURL(/[?&]env=staging/u);
  await expect(page.getByText("Данных пока нет")).toBeVisible();
  const staging = page.getByRole("radio", { name: "Staging", exact: true });
  await expect(staging).toBeChecked();
  await staging.focus();
  const asked = await reportRequests(page, "getRealtimeReport");
  await page.clock.runFor(61_000);
  await expect.poll(() => reportRequests(page, "getRealtimeReport")).toBeGreaterThan(asked);
  await expect(staging).toBeFocused();
  await expect(staging).toBeChecked();
  await expect(page).toHaveURL(/[?&]env=staging/u);
});

test.describe("registry hold", () => {
  for (const screen of SCREENS.filter((item) => item.name !== "audit")) {
    test(`a project on hold: ${screen.name} shows the hold screen, no data and no word about deletion`, async ({ page, context, baseURL }) => {
      await holdEntity(context, baseURL, PROJECT);
      await page.goto(screen.path);
      const main = page.getByRole("main");
      await expect(main.getByText(/^Проект временно недоступен/u)).toBeVisible();
      await expect(main).not.toContainText(/удал/iu);
      await expect(main).not.toContainText(PROJECT_NAME);
      await expect(main.getByText(screen.ready)).toHaveCount(0);
    });
  }

  test("an organization on hold: the audit page shows the organization's hold screen", async ({ page, context, baseURL }) => {
    await holdEntity(context, baseURL, ORG);
    await page.goto(`/o/${ORG}/settings/audit`);
    const main = page.getByRole("main");
    await expect(main.getByText(/^Организация временно недоступна/u)).toBeVisible();
    await expect(main).not.toContainText(/удал/iu);
    await expect(main.getByText("Анна Коваль")).toHaveCount(0);
  });
});

for (const theme of ["light", "dark"] as const) {
  for (const screen of SCREENS) {
    test(`axe AA: ${screen.name}, ${theme} theme`, async ({ page }) => {
      await page.goto(screen.path);
      await expect(page.getByText(screen.ready).first()).toBeVisible();
      await selectTheme(page, theme);
      await expectNoAxeViolations(page);
    });
  }
}
