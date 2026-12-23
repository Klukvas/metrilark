import { readFileSync } from "node:fs";

import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import { answerReportsWith, BASE, clearReportError, expectNoAxeViolations, holdEntity, PROJECT, reportRequests } from "./helpers/report-mock";

/**
 * The assembled connection screen in the mock build (4-03 S7): polling on the
 * page clock, the one-time tokens, the 429 cooldown, a viewer, the project's
 * lifecycle screens and the stack in the URL.
 */

const SCREEN = `${BASE}/integration`;
const START = new Date("2026-11-11T10:00:00Z");
/** The mock's production token: the `dt-prod` vector of the shared identifiers (`fixtures/dto/diagnostic-token.ts`). */
const PRODUCTION_TOKEN = productionTokenVector();
const POLLING_WINDOW_MS = 10 * 60_000;

function productionTokenVector(): string {
  const vectors = JSON.parse(readFileSync(new URL("../../docs/contracts/fixtures/vectors/ids.json", import.meta.url), "utf8")) as { readonly public_ids?: readonly { readonly id: string; readonly valid: boolean; readonly normalized?: string }[] };
  const token = vectors.public_ids?.find((item) => item.id === "dt-prod" && item.valid)?.normalized;
  if (token === undefined) throw new Error("The shared dt-prod vector is missing");
  return token;
}

async function setCookie(context: BrowserContext, baseURL: string | undefined, name: string, value: string): Promise<void> {
  if (baseURL === undefined) throw new Error("playwright.config.ts must set use.baseURL");
  await context.addCookies([{ name, value, url: baseURL }]);
}

async function openScreen(page: Page, query = ""): Promise<void> {
  await page.goto(`${SCREEN}${query}`);
  await expect(page.getByRole("heading", { name: "Подключение и диагностика", exact: true })).toBeVisible();
  await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
}

/** The token value is nowhere a script or an extension could read it back. */
async function expectTokenNowhere(page: Page, token: string): Promise<void> {
  expect(await page.content()).not.toContain(token);
  expect(page.url()).not.toContain(token);
  const stored = await page.evaluate(() => JSON.stringify({ ...sessionStorage }) + JSON.stringify({ ...localStorage }));
  expect(stored).not.toContain(token);
}

const serverButton = (page: Page) => page.getByRole("button", { name: /токен для сервера$/ });

test.beforeEach(async ({ page }) => {
  await page.clock.install({ time: START });
});

test("(а) polling stops 10 minutes after the last change; «Проверить ещё раз» asks again", async ({ page }) => {
  await openScreen(page);
  await expect(page.getByRole("button", { name: "Проверить ещё раз" })).toHaveCount(0);
  await page.clock.runFor(POLLING_WINDOW_MS + 1_000);
  await expect(page.getByText("Автоматическая проверка остановлена: за 10 минут состояние не менялось.")).toBeVisible();
  const stopped = await reportRequests(page, "getDiagnostics");
  await page.clock.runFor(5 * 60_000);
  expect(await reportRequests(page, "getDiagnostics")).toBe(stopped);
  await page.getByRole("button", { name: "Проверить ещё раз" }).click();
  await expect.poll(() => reportRequests(page, "getDiagnostics")).toBe(stopped + 1);
  await expect(page.getByRole("button", { name: "Проверить ещё раз" })).toHaveCount(0);
});

test("(б) the browser token opens the site with #mlk_diag= and never lands in the screen", async ({ page, context, baseURL }) => {
  await setCookie(context, baseURL, "mlk_project_domains", "1");
  // The project's site: answered here, the CI image has no network.
  await context.route("https://example.com/**", (route) => route.fulfill({ status: 200, contentType: "text/html", body: "<!doctype html><title>site</title>" }));
  await openScreen(page);
  const popup = context.waitForEvent("page");
  await page.getByRole("button", { name: "Выдать токен и открыть сайт" }).click();
  const site = await popup;
  expect(site.url()).toBe(`https://example.com/#mlk_diag=${PRODUCTION_TOKEN}`);
  // noopener: the site gets no handle back to the screen.
  expect(await site.evaluate(() => window.opener === null)).toBe(true);
  await expect(page.getByRole("button", { name: "Открыть сайт ещё раз" })).toBeVisible();
  await expect(page.getByText(/^Браузер: ждём событие до \d\d:\d\d\.$/)).toBeVisible();
  await expectTokenNowhere(page, PRODUCTION_TOKEN);
});

test("(в) the server token is shown once and gone after another environment", async ({ page }) => {
  await openScreen(page);
  await serverButton(page).click();
  await expect(page.getByLabel("Токен для сервера")).toHaveValue(PRODUCTION_TOKEN);
  expect(page.url()).not.toContain(PRODUCTION_TOKEN);
  await page.getByRole("radio", { name: "Staging" }).click();
  await expect(page).toHaveURL(/[?&]env=staging/);
  await expect(page.getByRole("radio", { name: "Staging" })).toBeChecked();
  await expect(page.getByLabel("Токен для сервера")).toHaveCount(0);
  await page.getByRole("radio", { name: "Production" }).click();
  await expect(page.getByRole("radio", { name: "Production" })).toBeChecked();
  await expect(page.getByRole("heading", { name: "Проверка подключения" })).toBeVisible();
  await expect(page.getByLabel("Токен для сервера")).toHaveCount(0);
  await expectTokenNowhere(page, PRODUCTION_TOKEN);
});

test("(г) 429: the limit and a countdown, both buttons off until Retry-After", async ({ page, context, baseURL }) => {
  await setCookie(context, baseURL, "mlk_project_domains", "1");
  await answerReportsWith(context, baseURL, "err-diag-token-rate-limited");
  await openScreen(page);
  await serverButton(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "Лимит проверок: 20 в час. Новый токен можно выдать позже." })).toBeVisible();
  await expect(page.getByText("Осталось 30 мин.")).toBeVisible();
  await expect(serverButton(page)).toBeDisabled();
  await expect(page.getByRole("button", { name: "Выдать токен и открыть сайт" })).toBeDisabled();
  await page.clock.runFor(60_000);
  await expect(page.getByText("Осталось 29 мин.")).toBeVisible();
  await expect(serverButton(page)).toBeDisabled();
  await clearReportError(context);
  // A jump, not a tick-by-tick run: the countdown reads the clock on its next tick.
  await page.clock.fastForward(1_800_000);
  await expect(serverButton(page)).toBeEnabled();
  await serverButton(page).click();
  await expect(page.getByLabel("Токен для сервера")).toHaveValue(PRODUCTION_TOKEN);
});

test("(д) a viewer reads the status and the code, but issues no token and rotates nothing", async ({ page, context, baseURL }) => {
  await setCookie(context, baseURL, "mlk_role", "viewer");
  await openScreen(page);
  await expect(page.getByText("Проверку запускает администратор.")).toBeVisible();
  await expect(page.getByTestId("snippet-code")).toBeVisible();
  await expect(page.getByRole("button", { name: /токен/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Сменить публичный идентификатор" })).toHaveCount(0);
});

test.describe("(е) 409 project_deleting", () => {
  test("the deletion screen without the project's connection data", async ({ page, context, baseURL }) => {
    await answerReportsWith(context, baseURL, "err-diagnostics-project-deleting");
    await page.goto(SCREEN);
    await expect(page.getByRole("heading", { name: "Проект удаляется" })).toBeVisible();
    await expect(page.getByTestId("snippet-code")).toHaveCount(0);
    await expect(page.getByRole("button", { name: /токен/ })).toHaveCount(0);
    await expectNoAxeViolations(page);
  });

  test("under registry hold: the hold screen, no word about deletion", async ({ page, context, baseURL }) => {
    await answerReportsWith(context, baseURL, "err-diagnostics-project-deleting");
    await holdEntity(context, baseURL, PROJECT);
    await page.goto(SCREEN);
    await expect(page.getByText(/^Проект временно недоступен/)).toBeVisible();
    await expect(page.getByRole("main")).not.toContainText(/удал/i);
    await expect(page.getByTestId("snippet-code")).toHaveCount(0);
    await expectNoAxeViolations(page);
  });
});

test("(ж) the stack from the keyboard lives in the URL; Back and Forward bring it back; no axe violation", async ({ page }) => {
  await openScreen(page);
  const radio = (name: string) => page.getByRole("radio", { name, exact: true });
  await radio("Обычный JS").focus();
  await page.keyboard.press("ArrowRight");
  await expect(page).toHaveURL(/[?&]stack=nextjs/);
  await expect(radio("Next.js")).toBeFocused();
  await expect(page.getByTestId("snippet-code")).toContainText("next/script");
  await page.keyboard.press("ArrowRight");
  await expect(page).toHaveURL(/[?&]stack=server/);
  await expect(radio("Сервер (Node)")).toHaveAttribute("aria-checked", "true");
  await page.goBack();
  await expect(page).toHaveURL(/[?&]stack=nextjs/);
  await expect(radio("Next.js")).toHaveAttribute("aria-checked", "true");
  await page.goBack();
  await expect(page).not.toHaveURL(/stack=/);
  await expect(radio("Обычный JS")).toHaveAttribute("aria-checked", "true");
  await page.goForward();
  await expect(radio("Next.js")).toHaveAttribute("aria-checked", "true");
  await expectNoAxeViolations(page);
});
