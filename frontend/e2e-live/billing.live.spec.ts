import { randomUUID } from "node:crypto";
import { expect, test, type BrowserContext, type Page, type Request } from "@playwright/test";

import {
  answerOnProvider, answerStepUp, answerStepUpIfAsked, closeAcceptedChange, createTrialOrganization, inviteMember,
  leaveForProvider, projectRow, registerOwner, reloadUntilVisible, returnFromProvider, subscriptionRegion,
  type BillingOrganization, type BillingProject,
} from "../e2e-shared/billing-live-flow";
import { expectNoAxeViolations } from "../e2e-shared/goals-live-flow";
import { mailpitMail } from "./mailpit";
import { endTrialUnpaid } from "./unpaid-lever";

/**
 * «Потребление и подписка», «Тариф и оплата» and the deletions on the real API
 * with the fake payment provider (4-05 S9). One fresh owner goes through the
 * whole life of one organization, so the steps run in order: unpaid trial →
 * payment → plan changes → a member who loses access → deletions. The demo
 * organization of the other journeys is never touched.
 */

test.describe.configure({ mode: "serial" });

const DAYS_UNPAID = 61;
const MEMBER_REMOVAL_MS = 60_000;

let ownerContext: BrowserContext;
let owner: Page;
let organization: BillingOrganization;
let project: BillingProject;
let suffix: string;
let baseURL: string;

test.beforeAll(async ({ browser }, testInfo) => {
  const configured = testInfo.project.use.baseURL;
  if (configured === undefined) throw new Error("playwright.live.config.ts sets no baseURL");
  baseURL = configured;
  suffix = randomUUID();
  ownerContext = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  owner = await ownerContext.newPage();
  await registerOwner(owner, mailpitMail(ownerContext.request, baseURL), `billing-owner-${suffix}@example.com`);
  ({ organization, project } = await createTrialOrganization(owner, suffix));
});

test.afterAll(async () => {
  await ownerContext.close();
});

const planUrl = (query = "") => `${organization.path}/billing/plan${query}`;

test("live API: an unpaid organization shows its auto-deletion and keeps its data", async () => {
  await endTrialUnpaid(organization.id, DAYS_UNPAID);
  await owner.goto(planUrl());
  await expect(subscriptionRegion(owner).getByRole("status").filter({ hasText: /^Без оплаты организация будет удалена автоматически .+\sUTC\.$/u })).toBeVisible();
  await expect(subscriptionRegion(owner).getByText(/^Пробный период закончился .+\sUTC\. Приём событий начнётся после оформления подписки\.$/u)).toBeVisible();
  await owner.goto(`${organization.path}/billing`);
  const keep = owner.getByRole("region", { name: "Сохранить данные" });
  await expect(keep.getByText(/^Без оплаты организация будет удалена автоматически не раньше .+\sUTC\.$/u)).toBeVisible();
  await expect(owner.getByRole("region", { name: "Квота" })).toBeVisible();
  await expectNoAxeViolations(owner, "the usage of an unpaid organization");
  await keep.getByRole("button", { name: "Сохранить данные", exact: true }).click();
  await expect(keep.getByRole("status")).toHaveText(/^Данные сохранены .+\sUTC: отсчёт автоудаления начат заново\.$/u);
  await owner.goto(planUrl());
  await expect(subscriptionRegion(owner).getByText(/^Данные сохранены по вашему запросу .+\sUTC\.$/u)).toBeVisible();
});

test("live API: a declined payment fails; a paid one goes pending → active; a second return starts nothing", async () => {
  await owner.goto(planUrl());
  const declined = await leaveForProvider(owner, organization, () => owner.getByRole("button", { name: "Выбрать тариф 100 тыс. событий в месяц", exact: true }).click());
  await answerOnProvider(owner, "Отклонить");
  await returnFromProvider(owner, organization, declined);
  await expect(owner.getByRole("alert").filter({ hasText: "Оплата отклонена. Проверьте способ оплаты и попробуйте снова." })).toBeVisible({ timeout: 30_000 });

  const paid = await leaveForProvider(owner, organization, () => owner.getByRole("button", { name: "Оплатить снова", exact: true }).click());
  // Back before paying: the checkout is pending, and the screen says it waits.
  await returnFromProvider(owner, organization, paid);
  await expect(owner.getByRole("status").filter({ hasText: "Ждём подтверждения оплаты." })).toBeVisible();
  await expect(subscriptionRegion(owner).getByText("Оплата тарифа «100 тыс. событий в месяц» не завершена.", { exact: true })).toBeVisible();
  await owner.getByRole("button", { name: "Открыть страницу оплаты", exact: true }).click();
  await expect(owner.getByRole("heading", { name: "Тестовая оплата", exact: true })).toBeVisible();
  await answerOnProvider(owner, "Оплатить");
  await returnFromProvider(owner, organization, paid);
  await expect(owner.getByRole("status").filter({ hasText: "Оплата подтверждена." })).toBeVisible({ timeout: 30_000 });
  await expect(subscriptionRegion(owner).getByText("Подписка активна", { exact: true })).toBeVisible();
  await expect(subscriptionRegion(owner).getByText("Тариф «100 тыс. событий в месяц».", { exact: true })).toBeVisible();

  const checkouts: string[] = [];
  const recordCheckout = (request: Request) => {
    if (request.method() === "POST" && new URL(request.url()).pathname.endsWith("/subscription/checkout")) checkouts.push(request.url());
  };
  owner.on("request", recordCheckout);
  try {
    await returnFromProvider(owner, organization, paid);
    await expect(owner.getByRole("status").filter({ hasText: "Оплата подтверждена." })).toBeVisible();
    await expect(subscriptionRegion(owner).getByText("Тариф «100 тыс. событий в месяц».", { exact: true })).toBeVisible();
  } finally {
    owner.off("request", recordCheckout);
  }
  expect(checkouts, "a second return with the same ?checkout= creates no checkout").toEqual([]);
});

test("live API: an upgrade asks for the password; a cancel ends at the period end and resumes", async () => {
  await owner.goto(planUrl());
  await owner.getByRole("button", { name: "Повысить до этого тарифа: 1 млн событий в месяц" }).click();
  const upgrade = owner.getByRole("dialog", { name: "Повысить до этого тарифа: 1 млн событий в месяц" });
  await expect(upgrade.getByText("Повышение тарифа", { exact: true })).toBeVisible();
  await upgrade.getByRole("button", { name: "Повысить тариф", exact: true }).click();
  // The journey's first protected action: the fresh session has never confirmed its password.
  await answerStepUp(owner);
  await closeAcceptedChange(upgrade);
  await reloadUntilVisible(owner, subscriptionRegion(owner).getByText("Тариф «1 млн событий в месяц».", { exact: true }));
  await expectNoAxeViolations(owner, "«Тариф и оплата» of an active subscription");

  await subscriptionRegion(owner).getByRole("button", { name: "Отменить подписку", exact: true }).click();
  const cancel = owner.getByRole("dialog", { name: "Отмена подписки" });
  await cancel.getByRole("button", { name: "Отменить подписку", exact: true }).click();
  await answerStepUpIfAsked(owner, cancel.getByRole("status").filter({ hasText: "Ждём подтверждения провайдера" }));
  await closeAcceptedChange(cancel);
  await reloadUntilVisible(owner, subscriptionRegion(owner).getByText(/^Подписка отменена\. Доступ до .+\.$/u));

  await subscriptionRegion(owner).getByRole("button", { name: "Возобновить", exact: true }).click();
  const resume = owner.getByRole("dialog", { name: "Возобновление подписки" });
  await resume.getByRole("button", { name: "Возобновить подписку", exact: true }).click();
  await closeAcceptedChange(resume);
  await reloadUntilVisible(owner, subscriptionRegion(owner).getByRole("button", { name: "Отменить подписку", exact: true }));
  await expect(subscriptionRegion(owner).getByText(/^Подписка отменена\./u)).toHaveCount(0);
});

test("live API: a member removed while the usage is open loses the organization", async ({ browser }) => {
  const memberEmail = `billing-member-${suffix}@example.com`;
  const memberContext = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  try {
    const member = await memberContext.newPage();
    await inviteMember(owner, member, mailpitMail(ownerContext.request, baseURL), organization, memberEmail);
    await member.goto(`${organization.path}/billing`);
    await expect(member.getByRole("heading", { level: 1, name: "Потребление и подписка" })).toBeVisible();
    await expect(member.getByRole("region", { name: "Квота" })).toBeVisible();
    await expect(member.getByRole("link", { name: "Тариф и оплата", exact: true })).toHaveCount(0);

    await owner.goto(`${organization.path}/team`);
    await owner.getByRole("row").filter({ hasText: memberEmail }).getByRole("button", { name: "Удалить участника", exact: true }).click();
    const removed = owner.waitForResponse((response) => response.request().method() === "DELETE" && response.url().includes(`/api/v1/orgs/${organization.id}/members/`));
    await owner.getByRole("dialog", { name: "Удалить участника?", exact: true }).getByRole("button", { name: "Подтвердить удаление участника", exact: true }).click();
    expect((await removed).status()).toBe(204);
    // Nothing is reloaded or focused here: the member's own requests find out (403 not_member → cache cleared).
    await expect.poll(() => new URL(member.url()).pathname, { timeout: MEMBER_REMOVAL_MS }).toBe("/no-access");
    await expect(member.locator("body")).not.toContainText(organization.name);
    const usage = await member.request.get(`/api/v1/orgs/${organization.id}/usage`);
    expect(usage.status()).toBe(403);
    expect(await usage.json()).toMatchObject({ code: "not_member" });
  } finally {
    await memberContext.close();
  }
});

test("live API: a project's and the organization's deletion are cancelled", async () => {
  await owner.goto(`${organization.path}/manage-projects`);
  const row = projectRow(owner, project.name);
  await row.getByRole("button", { name: `Удалить проект «${project.name}»`, exact: true }).click();
  const projectDialog = owner.getByRole("dialog", { name: `Удалить проект «${project.name}»?` });
  await projectDialog.getByRole("button", { name: "Подтвердить удаление проекта", exact: true }).click();
  await answerStepUpIfAsked(owner, row.getByText("Проект удаляется.", { exact: true }));
  // F-1: the projects page keeps the project, with its cancel date and the way to the settings where the cancel lives.
  await owner.goto(`${organization.path}/projects`);
  const deleting = owner.getByRole("region", { name: "Проекты в удалении", exact: true });
  await expect(deleting.getByText(/^Удаление запланировано\. Отменить удаление можно до .+\sUTC\.$/u)).toBeVisible();
  await expect(deleting.getByRole("link", { name: `Настройки проекта: ${project.name}`, exact: true })).toBeVisible();
  await owner.goto(`${organization.path}/manage-projects`);
  await row.getByRole("button", { name: "Отменить удаление", exact: true }).click();
  await expect(row.getByRole("button", { name: `Удалить проект «${project.name}»`, exact: true })).toBeVisible();
  await expect(row.getByText("Проект удаляется.", { exact: true })).toHaveCount(0);

  await owner.goto(`${organization.path}/settings`);
  await owner.getByRole("button", { name: "Удалить организацию", exact: true }).click();
  const organizationDialog = owner.getByRole("dialog", { name: "Удалить организацию?" });
  await expect(organizationDialog.getByText(/^Подписка не продлится: следующего списания .+ не будет\.$/u)).toBeVisible();
  await organizationDialog.getByRole("textbox", { name: /введите название организации/u }).fill(organization.name);
  await organizationDialog.getByRole("button", { name: "Подтвердить удаление организации", exact: true }).click();
  await answerStepUpIfAsked(owner, owner.getByRole("heading", { name: "Организация удаляется", exact: true }));
  await expect(owner.getByRole("main").getByRole("status").filter({ hasText: "Организация удаляется." })).toBeVisible();
  await expectNoAxeViolations(owner, "the organization's deletion");
  await owner.getByRole("button", { name: "Отменить удаление", exact: true }).click();
  // The cancelled organization is active again: the dashboard leaves the deletion screen.
  await expect(owner.getByRole("heading", { name: "Организация удаляется", exact: true })).toHaveCount(0);
  await owner.goto(`${organization.path}/settings`);
  await expect(owner.getByRole("button", { name: "Удалить организацию", exact: true })).toBeVisible();
  await expect(owner.getByRole("main").getByRole("status").filter({ hasText: "Организация удаляется." })).toHaveCount(0);
});
