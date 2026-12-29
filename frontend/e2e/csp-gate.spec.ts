import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

/**
 * Playwright-gate CSP (ADR-0010 §5, §7): every screen loads, runs its client
 * code and fetches its data with zero `securitypolicyviolation` events and no
 * CSP errors in the console. The nonce differs per request, and the policy is
 * present on `/`, `/login`, 404 and 500.
 */

import { selectTheme } from "./helpers/theme";

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const OTHER_PROJECT = "prj_01j3tw4000e008000000000052";


interface Violation {
  readonly directive: string;
  readonly blockedURI: string;
  readonly sample: string;
}

declare global {
  interface Window {
    __cspViolations: Violation[];
  }
}

/** Records violations from the first byte of every document. */
async function watchCsp(page: Page): Promise<string[]> {
  const consoleErrors: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error" && /Content Security Policy/i.test(message.text())) {
      consoleErrors.push(message.text());
    }
  });
  await page.addInitScript(() => {
    window.__cspViolations = [];
    document.addEventListener("securitypolicyviolation", (event) => {
      window.__cspViolations.push({
        directive: event.violatedDirective,
        blockedURI: event.blockedURI,
        sample: event.sample,
      });
    });
  });
  return consoleErrors;
}

async function expectNoViolations(page: Page, consoleErrors: readonly string[]): Promise<void> {
  const violations = await page.evaluate(() => window.__cspViolations);
  expect(violations, JSON.stringify(violations)).toEqual([]);
  expect(consoleErrors).toEqual([]);
}

function cspOf(headers: Record<string, string>): string {
  const csp = headers["content-security-policy"];
  expect(csp, "CSP header").toBeDefined();
  return csp ?? "";
}

const SCREENS = [
  { name: "home", path: "/", ready: "Проекты" },
  { name: "login", path: "/login", ready: "Вход" },
  { name: "register", path: "/register", ready: "Регистрация" },
  { name: "recovery", path: "/recovery", ready: "Восстановление доступа" },
  { name: "verify", path: "/confirm-email#t=mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm", ready: "Новый пароль" },
  { name: "recover", path: "/recover#t=mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm", ready: "Новый пароль" },
  { name: "invite", path: "/invite#t=mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm", ready: "Открыть приглашение" },
  { name: "email-confirm", path: "/confirm-email-change#t=mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm", ready: "Подтвердить новый email" },
  { name: "account", path: "/account", ready: "Аккаунт" },
  { name: "organization-new", path: "/organizations/new", ready: "Новая организация" },
  { name: "organization-settings", path: `/o/${ORG}/settings`, ready: "Настройки организации" },
  { name: "team", path: `/o/${ORG}/team`, ready: "Команда" },
  { name: "read-tokens", path: `/o/${ORG}/read-tokens`, ready: "Ключей пока нет" },
  { name: "manage-projects", path: `/o/${ORG}/manage-projects`, ready: "Управление проектами" },
  { name: "billing", path: `/o/${ORG}/billing`, ready: "Квота" },
  { name: "billing-plan", path: `/o/${ORG}/billing/plan?checkout=chk_01jfdc0000e00800000000c0a1`, ready: "Тарифы" },
  { name: "project-settings", path: `/o/${ORG}/p/${PROJECT}/settings`, ready: "Настройки проекта" },
  { name: "property-keys", path: `/o/${ORG}/p/${PROJECT}/settings/properties`, ready: "referral_code" },
  { name: "exports", path: `/o/${ORG}/p/${PROJECT}/settings/exports`, ready: "Ваши экспорты" },
  { name: "audit", path: `/o/${ORG}/settings/audit`, ready: "Анна Коваль" },
  { name: "realtime", path: `/o/${ORG}/p/${PROJECT}/realtime`, ready: "просмотров" },
  { name: "portfolio", path: `/o/${ORG}/projects`, ready: "Блог Metrilark" },
  { name: "integration", path: `/o/${ORG}/p/${PROJECT}/integration`, ready: "Состояние сбора" },
  { name: "overview", path: `/o/${ORG}/p/${PROJECT}/overview?compare=previous_period`, ready: "Выбранный период" },
  { name: "report-detail", path: `/o/${ORG}/p/${PROJECT}/reports/browser?filter=os:is:Windows`, ready: "Mobile Safari" },
  { name: "events", path: `/o/${ORG}/p/${PROJECT}/events`, ready: "legacy_click" },
  { name: "goals", path: `/o/${ORG}/p/${PROJECT}/goals`, ready: "Отчёт по целям" },
  { name: "funnels", path: `/o/${ORG}/p/${PROJECT}/funnels`, ready: "Путь через документацию" },
  { name: "funnel-new", path: `/o/${ORG}/p/${PROJECT}/funnels/new`, ready: "Окно воронки" },
  { name: "funnel", path: `/o/${ORG}/p/${PROJECT}/funnels/fnl_01j3tw4000e008000000001w02`, ready: "Доля от первого шага" },
] as const;

test("integration after a diagnostic token: no CSP violations", async ({ page, context, baseURL }) => {
  if (baseURL === undefined) throw new Error("playwright.config.ts must set use.baseURL");
  // One domain, so the browser check can open the site; the site itself is answered here (no network in CI).
  await context.addCookies([{ name: "mlk_project_domains", value: "1", url: baseURL }]);
  await context.route("https://example.com/**", (route) => route.fulfill({ status: 200, contentType: "text/html", body: "<!doctype html><title>site</title>" }));
  const consoleErrors = await watchCsp(page);
  await page.goto(`/o/${ORG}/p/${PROJECT}/integration`);
  await expect(page.getByText("Состояние сбора").first()).toBeVisible();
  await page.getByRole("button", { name: /токен для сервера$/ }).click();
  await expect(page.getByLabel("Токен для сервера")).toBeVisible();
  await expect(page.getByTestId("snippet-code").last()).toContainText("METRILARK_DIAGNOSTIC_TOKEN");
  const popup = context.waitForEvent("page");
  await page.getByRole("button", { name: /токен и открыть сайт$/ }).click();
  await popup;
  await page.getByRole("button", { name: "Скопировать токен" }).click();
  await page.waitForLoadState("networkidle");
  await expectNoViolations(page, consoleErrors);
});

for (const screen of SCREENS) {
  test(`${screen.name}: no CSP violations`, async ({ page }) => {
    const consoleErrors = await watchCsp(page);
    const response = await page.goto(screen.path);
    expect(response?.status()).toBe(200);
    const csp = cspOf(response?.headers() ?? {});
    expect(csp).toMatch(/script-src 'self' 'nonce-[A-Za-z0-9+/=]{24}' 'strict-dynamic'/);
    expect(csp.includes("style-src 'self' 'nonce-")).toBe(true);
    expect(csp).toContain("style-src-attr 'unsafe-inline'");
    await expect(page.getByText(screen.ready).first()).toBeVisible();
    await page.waitForLoadState("networkidle");
    await expectNoViolations(page, consoleErrors);
  });
}

test("404 and 500 pages carry the policy and run clean", async ({ page }) => {
  const consoleErrors = await watchCsp(page);
  const notFound = await page.goto("/no-such-page");
  expect(notFound?.status()).toBe(404);
  cspOf(notFound?.headers() ?? {});
  await expect(page.getByText("Страница не найдена")).toBeVisible();

  const serverError = await page.goto("/test/server-error");
  expect(serverError?.status()).toBe(500);
  cspOf(serverError?.headers() ?? {});
  await page.waitForLoadState("networkidle");
  await expectNoViolations(page, consoleErrors);
});

test("the nonce is fresh on every request and on every server-rendered script", async ({ request }) => {
  const nonceOf = (csp: string) => /'nonce-([^']+)'/.exec(csp)?.[1];
  const first = await request.get("/login");
  const second = await request.get("/login");
  const nonce = nonceOf(cspOf(first.headers()));
  expect(nonce).toBeDefined();
  expect(nonce).not.toBe(nonceOf(cspOf(second.headers())));

  // Chunks Next adds at runtime are trusted through 'strict-dynamic' and carry
  // no nonce; every script tag in the server HTML must carry this request's.
  const scriptTags = (await first.text()).match(/<script\b[^>]*>/g) ?? [];
  expect(scriptTags.length).toBeGreaterThan(0);
  for (const tag of scriptTags) {
    expect(tag).toContain(`nonce="${nonce ?? ""}"`);
  }
});

test("private pages are not stored by caches", async ({ request }) => {
  for (const path of ["/", "/login", `/o/${ORG}/projects`]) {
    const cacheControl = (await request.get(path)).headers()["cache-control"] ?? "";
    expect(cacheControl, path).toContain("private");
    expect(cacheControl, path).toContain("no-store");
  }
});

test("interactions stay clean: project switch, theme, environment, mobile drawer", async ({ page }) => {
  const consoleErrors = await watchCsp(page);
  await page.goto(`/o/${ORG}/p/${PROJECT}/overview?filter=prop:plan:is:pro`);
  await expect(page.getByRole("table").first()).toBeVisible();

  const projectButton = page.getByRole("button", { name: /^Проект:/ });
  await projectButton.click();
  await page.getByRole("link", { name: /Северный ветер/ }).click();
  await expect(page).toHaveURL(new RegExp(`/p/${OTHER_PROJECT}/overview$`));
  await expect(page.getByRole("status").filter({ hasText: "сброшены" })).toBeVisible();

  // The radio is controlled by the URL, so it flips after navigation.
  await page.getByLabel("Staging").click();
  await expect(page).toHaveURL(/env=staging/);
  await expect(page.getByLabel("Staging")).toBeChecked();
  await page.goBack();
  await expect(page.getByLabel("Production")).toBeChecked();

  await selectTheme(page, "dark");
  await expect(page.locator("html")).toHaveClass(/dark/);
  await page.reload();
  await expect(page.locator("html")).toHaveClass(/dark/);

  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole("button", { name: "Меню" }).click();
  await expect(page.getByRole("navigation", { name: "Разделы" })).toBeVisible();
  await expect(page.locator("main")).toHaveAttribute("inert", "");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: "Меню" })).toBeFocused();

  // Widening the window closes an open drawer and frees the page; narrowing
  // it again does not reopen the drawer.
  await page.getByRole("button", { name: "Меню" }).click();
  await page.setViewportSize({ width: 1280, height: 800 });
  await expect(page.locator("main")).not.toHaveAttribute("inert");
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByRole("button", { name: "Меню" })).toHaveAttribute("aria-expanded", "false");
  await expect(page.locator("main")).not.toHaveAttribute("inert");
  await page.setViewportSize({ width: 1280, height: 800 });

  await page.waitForLoadState("networkidle");
  await expectNoViolations(page, consoleErrors);
});

test("a project outside the organization ends in an error, not an endless skeleton", async ({ page }) => {
  await page.goto(`/o/${ORG}/p/prj_01j3tw4000e0080000000000zz/overview`);
  await expect(page.getByRole("heading", { name: "Проект не найден" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Загрузка отчёта" })).toHaveCount(0);
});

test("switching organization is a full page load", async ({ page }) => {
  await page.goto(`/o/${ORG}/projects`);
  await expect(page.getByText("Блог Metrilark")).toBeVisible();
  const loads: string[] = [];
  page.on("load", () => loads.push(page.url()));

  await page.getByRole("button", { name: /^Организация:/ }).click();
  await page.getByRole("link", { name: /второй организации/ }).click();
  await expect(page).toHaveURL(/\/o\/org_01j3tw4000e00800000000007a\/projects$/);
  await expect(page.getByRole("heading", { name: "Проектов пока нет" })).toBeVisible();
  expect(loads).toHaveLength(1);
});

test.describe("without a session", () => {
  test.beforeEach(async ({ context }) => {
    await context.addCookies([{ name: "mlk_mock_session", value: "none", url: "http://localhost:3107" }]);
  });

  test("the login page stays put instead of reloading itself", async ({ page }) => {
    const loads: string[] = [];
    page.on("load", () => loads.push(page.url()));
    await page.goto("/login");
    await page.waitForTimeout(1500);
    expect(loads).toHaveLength(1);
    await expect(page).toHaveURL(/\/login$/);
  });

  test("a private page sends the user to login once", async ({ page }) => {
    const loads: string[] = [];
    page.on("load", () => loads.push(new URL(page.url()).pathname));
    await page.goto(`/o/${ORG}/projects`);
    await expect(page).toHaveURL(`/login?next=${encodeURIComponent(`/o/${ORG}/projects`)}`);
    await page.waitForTimeout(1500);
    expect(loads).toEqual([`/o/${ORG}/projects`, "/login"]);
  });
});

test("shell screens have no serious accessibility violations in both themes", async ({ page }) => {
  for (const theme of ["light", "dark"] as const) {
    // Chosen through the UI: the switcher writes the theme cookie itself.
    await page.goto(`/o/${ORG}/projects`);
    await selectTheme(page, theme);
    for (const path of [`/o/${ORG}/projects`, `/o/${ORG}/p/${PROJECT}/overview?compare=previous_period`, `/o/${ORG}/p/${PROJECT}/integration`]) {
      await page.goto(path);
      await expect(page.locator("html")).toHaveClass(new RegExp(theme));
      await page.waitForLoadState("networkidle");
      const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa", "wcag22aa"]).analyze();
      const serious = results.violations.filter((violation) => violation.impact === "serious" || violation.impact === "critical");
      expect(serious.map((violation) => `${violation.id}: ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`), `${theme} ${path}`).toEqual([]);
    }
  }
});

for (const screen of SCREENS.filter((screen) => !["home", "portfolio", "integration", "overview"].includes(screen.name))) {
  for (const theme of ["light", "dark"] as const) {
    test(`${screen.name}: no serious accessibility violations in ${theme}`, async ({ page }) => {
      // Also covers public pages, which have no theme switcher of their own.
      await page.goto(`/o/${ORG}/projects`);
      await selectTheme(page, theme);
      await page.goto(screen.path);
      await expect(page.getByText(screen.ready).first()).toBeVisible();
      await page.waitForLoadState("networkidle");
      await expect(page.locator("html")).toHaveClass(new RegExp(`\\b${theme}\\b`));
      const result = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa", "wcag22aa"]).analyze();
      expect(result.violations.filter((item) => item.impact === "serious" || item.impact === "critical"), `${screen.name} ${theme}`).toEqual([]);
    });
  }
}
