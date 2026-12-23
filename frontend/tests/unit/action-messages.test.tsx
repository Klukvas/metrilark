// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";

import { TokenPasswordForm } from "@/components/auth/token-forms";
import { TeamInvitations } from "@/components/management/team-invitations";
import { actionErrorText, fieldError } from "@/lib/actions/messages";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { KNOWN_ERROR_CODES } from "@/lib/api/error-codes";
import { ApiError, toApiError } from "@/lib/api/errors";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { billingCases } from "../../fixtures/dto/billing";
import { errors } from "../../fixtures/dto/errors";

afterEach(() => { cleanup(); window.history.replaceState(null, "", "/"); });

function setup(children: ReactNode) {
  const fetcher = vi.fn((request: Request) => Promise.resolve(request.method === "GET"
    ? Response.json({ items: [] })
    : Response.json({ code: "already_exists", message: "conflict" }, { status: 409 })));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  return fetcher;
}

it("shows the duplicate invitation explanation after a real create-invitation failure", async () => {
  const fetcher = setup(<TeamInvitations organizationId="org_fixture" />);
  fireEvent.change(screen.getByLabelText("Email приглашения"), { target: { value: "colleague@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Отправить приглашение" }));
  expect((await screen.findByRole("alert")).textContent).toBe("Действующее приглашение на этот адрес уже есть. Его можно отправить повторно.");
  expect(fetcher.mock.calls.some(([request]) => request.method === "POST" && new URL(request.url).pathname === "/api/v1/orgs/org_fixture/invitations")).toBe(true);
});

it("keeps the account explanation when signup confirmation returns already_exists", async () => {
  window.history.replaceState(null, "", `/confirm-email#t=${"B".repeat(43)}`);
  setup(<TokenPasswordForm kind="verify" />);
  fireEvent.change(await screen.findByLabelText("Новый пароль"), { target: { value: "a sufficiently long password" } });
  fireEvent.change(screen.getByLabelText("Повторите пароль"), { target: { value: "a sufficiently long password" } });
  fireEvent.click(screen.getByRole("button", { name: "Подтвердить email и создать аккаунт" }));
  expect((await screen.findByRole("alert")).textContent).toBe("Этот адрес уже привязан к аккаунту. Войдите или восстановите пароль");
});

it.each([
  ["createOrganization", "limit_exceeded", "Достигнут лимит организаций: до 10 в роли владельца или до 100 участий."],
  ["createProject", "limit_exceeded", "В организации уже 100 неудалённых проектов. Удалите ненужный проект, чтобы создать новый."],
  ["createBackendKey", "limit_exceeded", "В этой среде проекта уже 5 активных ключей. Отзовите ненужный ключ."],
  ["createInvitation", "limit_exceeded", "Достигнут лимит: 50 действующих приглашений или 500 участников вместе с приглашениями. Отзовите ненужные приглашения или удалите участников."],
  ["resendInvitation", "invalid_state", "Приглашение уже закрыто. Отправьте новое приглашение."],
  ["revokeInvitation", "invalid_state", "Приглашение уже закрыто. Обновите список приглашений."],
  ["updateMemberRole", "last_owner", "В организации должен остаться хотя бы один владелец."],
  ["removeMember", "last_owner", "В организации должен остаться хотя бы один владелец."],
] as const)("explains %s %s using the operation rather than server fields", (operation, code, expected) => {
  const error = new ApiError(409, code, "untrusted server message", { details: { fields: [{ path: "/email", code: "required" }] } });
  expect(actionErrorText(error, operation)).toBe(expected);
});

const contractError = (id: string): ApiError => {
  const found = errors.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing ${id}`);
  return toApiError(found.status, found.response, KNOWN_ERROR_CODES, 1_000);
};

it.each([
  ["err-create-goal-exists", "createGoal", "Цель с таким условием уже есть. Выберите её в списке или задайте другое условие."],
  ["err-create-goal-limit", "createGoal", "В проекте уже 100 целей. Удалите ненужную цель, чтобы создать новую."],
  ["err-create-funnel-limit", "createFunnel", "В проекте уже 50 воронок. Удалите ненужную воронку, чтобы создать новую."],
  ["err-settings-version-conflict", "updateProjectSettings", "Настройки уже изменил кто-то другой. Мы загрузили текущие — проверьте их и сохраните снова."],
  ["err-settings-precondition-required", "updateProjectSettings", "Не удалось сохранить: неизвестна версия настроек. Обновите страницу и повторите."],
  ["err-update-project-timezone-restoring", "updateProject", "Отчёты восстанавливаются после сбоя — часовой пояс пока нельзя сменить. Повторите позже."],
] as const)("%s of errors.json is explained by %s", (id, operation, expected) => {
  expect(actionErrorText(contractError(id), operation)).toBe(expected);
});

it.each([
  ["err-create-funnel-server-step", "steps/1", "Шаг воронки не может быть серверным событием."],
  ["err-primary-goal-server", "primary_goal_id", "Серверная цель не может быть основной: у неё нет посетителей для конверсии."],
  ["err-settings-domain-public-suffix", "domains/0", "Это публичный суффикс, а не домен сайта. Укажите домен целиком, например example.co.uk."],
  ["err-settings-domain-public-suffix", "domains", "Это публичный суффикс, а не домен сайта. Укажите домен целиком, например example.co.uk."],
] as const)("%s puts its own text at the field %s", (id, field, expected) => {
  expect(fieldError(contractError(id), field)).toBe(expected);
});

it("createExport period codes at /from say what is wrong instead of the generic line", () => {
  const error = (code: string) => new ApiError(422, "validation_failed", "x", { details: { fields: [{ path: "/from", code }] } });
  expect(fieldError(error("period_in_future"), "from")).toBe("Начало периода ещё не наступило. Выберите период, который уже начался.");
  expect(fieldError(error("from_after_to"), "from")).toBe("Начало периода не может быть позже конца.");
  expect(fieldError(error("unknown_code"), "from")).toBe("Проверьте значение поля.");
});

it.each([
  ["/from", "invalid_format", "from", "Укажите начало периода датой в формате ГГГГ-ММ-ДД."],
  ["/to", "invalid_format", "to", "Укажите конец периода датой в формате ГГГГ-ММ-ДД."],
  ["/datasets", "invalid_format", "datasets", "Проверьте выбор наборов данных: нужен хотя бы один, каждый не больше одного раза."],
  ["/filters", "too_long", "filters", "В экспорте не больше 10 фильтров. Уберите лишние."],
  ["/filters/3", "invalid_format", "filters", "Один из фильтров не удалось разобрать. Уберите его или заново откройте отчёт."],
])("createExport %s %s has its own text; an unknown code still falls back", (path, code, name, text) => {
  const error = (value: string) => new ApiError(422, "validation_failed", "x", { details: { fields: [{ path, code: value }] } });
  expect(fieldError(error(code), name)).toBe(text);
  expect(fieldError(error("unknown_code"), name)).toBe("Проверьте значение поля.");
});

it("createExport filter_not_allowed names the filter at the filters, whatever the field code says", () => {
  const refused = new ApiError(422, "filter_not_allowed", "x", { details: { fields: [{ path: "/filters/2", code: "not_allowed" }] } });
  expect(fieldError(refused, "filters")).toBe("Один из фильтров нельзя использовать в экспорте. Уберите его или заново откройте отчёт.");
  expect(actionErrorText(refused, "createExport")).toBe("Один из фильтров нельзя использовать в экспорте. Уберите его или заново откройте отчёт.");
  expect(actionErrorText(refused)).not.toBe("Один из фильтров нельзя использовать в экспорте. Уберите его или заново откройте отчёт.");
});

it("the field text depends on the path: invalid_format of a domain is not that of a funnel step", () => {
  const error = (path: string) => new ApiError(422, "validation_failed", "x", { details: { fields: [{ path, code: "invalid_format" }] } });
  expect(fieldError(error("/domains/2"), "domains/2")).toBe("Проверьте домен: только имя сайта, например example.com, без схемы и пути.");
  expect(fieldError(error("/steps/0/source_class"), "steps/0")).toBe("Шаг воронки не может быть серверным событием.");
  expect(fieldError(error("/steps/0/path"), "steps/0")).toBe("Проверьте формат значения.");
  expect(fieldError(error("/steps/10/source_class"), "steps/1")).toBeUndefined();
  expect(fieldError(new ApiError(422, "validation_failed", "x", { details: { fields: [{ path: "/domains/0", code: "domain_single_label" }] } }), "domains/0"))
    .toBe("Укажите домен целиком, например example.com: одного слова недостаточно.");
  expect(fieldError(new ApiError(422, "validation_failed", "x", { details: { fields: [{ path: "/primary_goal_id", code: "not_found" }] } }), "primary_goal_id"))
    .toBe("Цель не найдена: возможно, её уже удалили. Обновите список целей.");
});

const PAYMENT_CODES = new Set(["billing_restoring", "temporarily_unavailable", "rate_limited", "invalid_state", "insufficient_role"]);

it.each(billingCases
  .filter((item) => (item.operation === "createCheckout" || item.operation === "changePlan") && PAYMENT_CODES.has((item.response as { code?: string }).code ?? ""))
  .map((item) => [item.id, item] as const))("payment refusal %s says why, not the generic text (4-05, A2-14)", (_id, item) => {
  const error = toApiError(item.status, item.response, KNOWN_ERROR_CODES, 1_000);
  const operation = item.operation === "createCheckout" ? "createCheckout" : "changePlan";
  const text = actionErrorText(error, operation);
  expect(text).not.toBe(actionErrorText(error));
  if (error.code === "billing_restoring") expect(text).toBe("Оплата временно недоступна: идёт восстановление. Повторите позже.");
  if (error.code === "temporarily_unavailable") expect(text).toBe("Провайдер оплаты временно недоступен. Повторите позже.");
});

it("a 429 without its own text says the wait as people read it", () => {
  expect(actionErrorText(new ApiError(429, "rate_limited", "limit", { retryAfterMs: 1_501 }))).toBe("Слишком много запросов. Повторите через 2 с.");
  expect(actionErrorText(new ApiError(429, "rate_limited", "limit", { retryAfterMs: 90_000 }))).toBe("Слишком много запросов. Повторите через 2 мин.");
  expect(actionErrorText(new ApiError(429, "rate_limited", "limit", { retryAfterMs: 5_400_000 }))).toBe("Слишком много запросов. Повторите через 1 ч 30 мин.");
});

it("a deletion over the daily limit says so for a project and an organization", () => {
  const error = new ApiError(429, "deletion_rate_limited", "limit", { retryAfterMs: 3_600_000 });
  expect(actionErrorText(error, "requestProjectDeletion")).toBe("Слишком много удалений за сутки. Повторите позже.");
  expect(actionErrorText(error, "requestOrganizationDeletion")).toBe("Слишком много удалений за сутки. Повторите позже.");
});
