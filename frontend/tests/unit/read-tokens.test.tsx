// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ReadTokenView } from "@/components/read-tokens/read-token-view";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { expiresAt, isAtLimit, tokenStatus, type ReadToken } from "@/lib/read-tokens/token-rules";
import { ServicesContext, type AppServices } from "@/lib/services";

const secret = "one-time-read-secret";
const DAY_MS = 86_400_000;

let sequence = 0;

function token(name: string, over: Partial<ReadToken> = {}): ReadToken {
  return {
    id: `rtk_${(sequence += 1)}`, name, display_prefix: "mlk_rt_ab12", last_used_at: null, revoked_at: null,
    created_at: "2026-01-01T00:00:00Z", expires_at: new Date(Date.now() + 30 * DAY_MS).toISOString(), ...over,
  };
}

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(cleanup);

interface Refusal { readonly status: number; readonly body: unknown; readonly headers?: Record<string, string> }

function setup({ tokens = [] as readonly ReadToken[], createRefusals = [] as readonly Refusal[], revokeRefusal = undefined as Refusal | undefined, holdCreate = false, listRefusal = undefined as Refusal | undefined } = {}) {
  let items = [...tokens];
  let release: () => void = () => undefined;
  const refusals = [...createRefusals];
  const bodies: unknown[] = [];
  const answer = ({ status, body, headers }: Refusal) => Response.json(body, { status, ...(headers ? { headers } : {}) });
  const fetcher = vi.fn(async (request: Request) => {
    if (request.url.endsWith("/auth/reauth")) return new Response(null, { status: 204 });
    if (request.method === "POST") {
      bodies.push(await request.json());
      if (holdCreate) await new Promise<void>((resolve) => { release = resolve; });
      const refusal = refusals.shift();
      if (refusal) return answer(refusal);
      const created = token("Отчётный бот");
      items = [...items, created];
      return Response.json({ token: created, secret }, { status: 201 });
    }
    if (request.method === "DELETE") {
      if (revokeRefusal) return answer(revokeRefusal);
      items = items.map((item) => request.url.endsWith(item.id) ? { ...item, revoked_at: "2026-01-02T00:00:00Z" } : item);
      return new Response(null, { status: 204 });
    }
    return listRefusal ? answer(listRefusal) : Response.json({ items });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><ReadTokenView organizationId="org_fixture" /></StepUpProvider></QueryClientProvider></ServicesContext>);
  const posts = () => fetcher.mock.calls.filter(([request]) => request.method === "POST" && request.url.endsWith("/read-tokens"));
  return { queryClient, fetcher, bodies, posts, services, release: () => release() };
}

const createButton = () => screen.getByRole<HTMLButtonElement>("button", { name: "Создать ключ" });

function submit(name = "Отчётный бот", lifetime?: string) {
  fireEvent.click(createButton());
  fireEvent.change(screen.getByLabelText("Название ключа"), { target: { value: name } });
  if (lifetime) fireEvent.change(screen.getByLabelText("Срок действия"), { target: { value: lifetime } });
  fireEvent.click(screen.getByRole("button", { name: "Создать" }));
}

const empty = "Ключей пока нет. Создайте ключ для программы, которой нужны отчёты.";
const refused = (status: number, code: string, extra: Record<string, unknown> = {}): Refusal => ({ status, body: { code, message: "refused", ...extra } });

describe("read token rules", () => {
  it("counts only unrevoked, unexpired tokens towards the limit of five", () => {
    const now = Date.now();
    const dead = [token("r", { revoked_at: "2026-01-02T00:00:00Z" }), token("e", { expires_at: "2020-01-01T00:00:00Z" })];
    const four = [1, 2, 3, 4].map((index) => token(`a${index}`));
    expect(dead.map((item) => tokenStatus(item, now))).toEqual(["revoked", "expired"]);
    expect(isAtLimit([...four, ...dead], now)).toBe(false);
    expect(isAtLimit([...four, token("a5"), ...dead], now)).toBe(true);
  });
  it("keeps the longest lifetime inside 365 days of a slightly later server clock", () => {
    const now = Date.parse("2026-01-01T00:00:00Z");
    expect(expiresAt(30, now)).toBe("2026-01-31T00:00:00.000Z");
    expect(expiresAt(365, now)).toBe("2026-12-31T23:00:00.000Z");
  });
});

describe("read token creation", () => {
  it("asks for 90 days by default and shows the secret once, outside every cache", async () => {
    const { queryClient, bodies } = setup();
    await screen.findByText(empty);
    const before = Date.now();
    submit();
    expect((await screen.findByTestId("read-token-secret")).textContent).toBe(secret);
    const sent = bodies[0] as { name: string; expires_at: string };
    expect(sent.name).toBe("Отчётный бот");
    expect(Math.round((Date.parse(sent.expires_at) - before) / DAY_MS)).toBe(90);
    expect(screen.getByRole("region", { name: "Переменные окружения для MCP-сервера" }).textContent)
      .toBe(`METRILARK_API_URL=${window.location.origin}\nMETRILARK_ORG=org_fixture\nMETRILARK_READ_TOKEN=${secret}`);
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Скопировать ключ" }));
    await screen.findByRole("heading", { name: "Отчётный бот" });
    expect(JSON.stringify(queryClient.getQueryCache().getAll().map((query) => query.state.data))).not.toContain(secret);
    expect(queryClient.getMutationCache().getAll()).toHaveLength(0);
    expect(JSON.stringify({ ...localStorage, ...sessionStorage })).not.toContain(secret);
    expect(window.location.href).not.toContain(secret);
    fireEvent.click(screen.getByRole("button", { name: "Я сохранил ключ" }));
    expect(document.body.textContent).not.toContain(secret);
    fireEvent.click(createButton());
    expect(screen.queryByTestId("read-token-secret")).toBeNull();
    expect(screen.getByLabelText<HTMLInputElement>("Название ключа").value).toBe("");
  });

  it("sends one request for a double submit and drops a secret that arrives after closing", async () => {
    const { posts, release } = setup({ holdCreate: true });
    await screen.findByText(empty);
    submit("Бот", "30");
    const form = screen.getByLabelText("Название ключа").closest("form");
    if (form === null) throw new Error("Missing form");
    fireEvent.submit(form);
    await waitFor(() => expect(posts()).toHaveLength(1));
    fireEvent.click(screen.getByRole("button", { name: "Закрыть диалог" }));
    await act(async () => { release(); await Promise.resolve(); });
    await screen.findByRole("heading", { name: "Отчётный бот" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.body.textContent).not.toContain(secret);
  });

  it("repeats the request after the password step-up", async () => {
    const { posts } = setup({ createRefusals: [refused(403, "reauth_required")] });
    await screen.findByText(empty);
    submit();
    fireEvent.change(await screen.findByLabelText("Пароль"), { target: { value: "synthetic password value" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    fireEvent.click(await screen.findByRole("button", { name: "Повторить" }));
    expect((await screen.findByTestId("read-token-secret")).textContent).toBe(secret);
    expect(posts()).toHaveLength(2);
    await waitFor(() => expect(screen.queryByText("Подтвердите действие")).toBeNull());
  });

  it("explains a limit reached by a raced request", async () => {
    setup({ createRefusals: [refused(409, "limit_exceeded")] });
    await screen.findByText(empty);
    submit();
    expect((await screen.findByRole("alert")).textContent).toBe("Уже 5 действующих ключей чтения в этой организации. Отзовите ненужный ключ.");
  });

  it.each([
    ["too_far", "Срок действия — не больше 365 дней."],
    ["not_in_future", "Укажите дату в будущем."],
  ])("shows the %s refusal of the lifetime at the field", async (code, text) => {
    setup({ createRefusals: [refused(422, "validation_failed", { details: { fields: [{ path: "/expires_at", code }] } })] });
    await screen.findByText(empty);
    submit();
    await screen.findByText(text);
    expect(screen.getByLabelText("Срок действия").getAttribute("aria-invalid")).toBe("true");
  });

  it("waits out a 429 instead of sending again", async () => {
    setup({ createRefusals: [{ ...refused(429, "rate_limited"), headers: { "Retry-After": "30" } }] });
    await screen.findByText(empty);
    submit();
    await screen.findByText("Повтор станет доступен после ожидания.");
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Создать" }).disabled).toBe(true);
  });

  it("reports an ended session to the shell", async () => {
    const { services } = setup({ createRefusals: [refused(401, "unauthorized")] });
    await screen.findByText(empty);
    window.history.replaceState(null, "", "/o/org_fixture/read-tokens");
    submit();
    await waitFor(() => expect(services.loseAccess).toHaveBeenCalledWith("session_ended"));
    window.history.replaceState(null, "", "/");
  });
});

describe("read token list", () => {
  it("disables creation at five active tokens and says why", async () => {
    setup({ tokens: [1, 2, 3, 4, 5].map((index) => token(`Бот ${index}`)) });
    await screen.findByText("Действующих ключей уже 5 — это предел. Отзовите ненужный ключ, чтобы создать новый.");
    expect(createButton().getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(createButton());
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("offers no revoke for revoked and expired tokens", async () => {
    setup({ tokens: [token("Отозванный", { revoked_at: "2026-01-02T00:00:00Z" }), token("Старый", { expires_at: "2020-01-01T00:00:00Z" })] });
    await screen.findByRole("heading", { name: "Старый" });
    expect(screen.getByText("Отозван")).toBeTruthy();
    expect(screen.getByText("Истёк")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Отозвать ключ/ })).toBeNull();
  });

  it("revokes after a confirmation and keeps the focus on the row", async () => {
    const { fetcher } = setup({ tokens: [token("Бот")] });
    fireEvent.click(await screen.findByRole("button", { name: "Отозвать ключ «Бот»" }));
    expect(fetcher.mock.calls.some(([request]) => request.method === "DELETE")).toBe(false);
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Подтвердить отзыв ключа" }));
    await screen.findByText("Отозван");
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("heading", { name: "Бот" })));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("keeps the dialog open with the reason when revoking is refused", async () => {
    setup({ tokens: [token("Бот")], revokeRefusal: refused(409, "organization_deleting") });
    fireEvent.click(await screen.findByRole("button", { name: "Отозвать ключ «Бот»" }));
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить отзыв ключа" }));
    expect((await screen.findByRole("alert")).textContent).toBe("Организация удаляется: ключи чтения недоступны.");
    expect(screen.getByRole("dialog")).toBeTruthy();
  });

  it("shows a failed list as an error, not as an empty one", async () => {
    setup({ listRefusal: refused(403, "insufficient_role") });
    await screen.findByText("Недостаточно прав");
    expect(screen.queryByText(empty)).toBeNull();
  });
});
