// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from "vitest";

import { DiagnosticCheck } from "@/components/integration/diagnostic-check";
import { LifecycleGate } from "@/components/reports/lifecycle-gate";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { ingestOriginFrom } from "@/lib/integration/ingest-origin";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectScope } from "@/lib/query/keys";
import { ServicesContext, type AppServices } from "@/lib/services";
import type { Environment } from "@/lib/url/report-state";

import { productionBrowserToken, productionServerToken } from "../../fixtures/dto/diagnostic-token";
import { diagnostics } from "../../fixtures/dto/diagnostics";
import { tokenExhausted, tokenExpired, tokenReplaced } from "../../fixtures/dto/diagnostics-token-reasons";
import { errors } from "../../fixtures/dto/errors";
import { expectNoAxeViolations } from "./support/axe";

type Diagnostics = components["schemas"]["Diagnostics"];

const ORGANIZATION = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const TOKEN_PATH = `/api/v1/orgs/${ORGANIZATION}/projects/${PROJECT}/diagnostics/token`;
const INGEST = ingestOriginFrom({ METRILARK_INGEST_ORIGIN: "https://ingest.example.com" });
const scopeOf = (environment: Environment): ProjectScope => ({ organizationId: ORGANIZATION, projectId: PROJECT, environment });

const caseOf = (id: string) => {
  const found = diagnostics.cases.find((item) => item.id === id)?.response;
  if (!found) throw new Error(`Missing diagnostics fixture ${id}`);
  return found;
};
const notChecked = caseOf("diag-not-checked");
const withActiveChecks = caseOf("diag-accepted-with-active-checks");

/** The contract error case as the API sends it. */
function errorAnswer(id: string): () => Response {
  const found = errors.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing error fixture ${id}`);
  return () => Response.json(found.response, { status: found.status, headers: found.headers });
}

const tokenAnswer = (token: components["schemas"]["DiagnosticToken"]) => () => Response.json(token, { status: 201, headers: { "Cache-Control": "no-store" } });

interface Props {
  readonly environment?: Environment;
  readonly canManage?: boolean;
  readonly domains?: readonly string[] | undefined;
  readonly diagnostics?: Diagnostics | undefined;
}

let openSite: MockInstance<typeof window.open>;
beforeEach(() => {
  openSite = vi.spyOn(window, "open").mockReturnValue(null);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

function setup(answer: () => Response | Promise<Response>, initial: Props = {}) {
  const sent: { readonly method: string; readonly path: string; readonly body: unknown }[] = [];
  const fetcher = vi.fn(async (request: Request) => {
    const { pathname } = new URL(request.url);
    const text = await request.text();
    sent.push({ method: request.method, path: pathname, body: text === "" ? undefined : JSON.parse(text) as unknown });
    if (request.method === "POST" && pathname === TOKEN_PATH) return answer();
    return Response.json({ code: "not_found", message: "Not found" }, { status: 404 });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const tree = (props: Props): ReactNode => <ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><LifecycleGate organizationId={ORGANIZATION} projectId={PROJECT}>
    <DiagnosticCheck scope={scopeOf(props.environment ?? "production")} canManage={props.canManage ?? true}
      domains={"domains" in props ? props.domains : ["example.com"]} diagnostics={"diagnostics" in props ? props.diagnostics : notChecked} timezone="Etc/UTC" ingestOrigin={INGEST} />
  </LifecycleGate></StepUpProvider></QueryClientProvider></ServicesContext>;
  const view = render(tree(initial));
  return { ...view, sent, queryClient, rerenderWith: (props: Props) => view.rerender(tree({ ...initial, ...props })) };
}

function createServicesForCheck(answer: () => Response = () => Response.json({}, { status: 404 })): AppServices {
  const fetcher = vi.fn(() => Promise.resolve(answer()));
  return { api: createApiClient(fetcher, "https://app.test/api"), queryClient: new QueryClient(), epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
}

const posts = <T extends { readonly method: string }>(sent: readonly T[]): T[] => sent.filter((request) => request.method === "POST");
const browserButton = () => screen.getByRole("button", { name: /токен и открыть сайт/ });
const serverButton = () => screen.getByRole("button", { name: /токен для сервера/ });

describe("viewer", () => {
  it("issues nothing and says who starts the check", () => {
    setup(tokenAnswer(productionBrowserToken), { canManage: false });
    expect(screen.queryByRole("button", { name: /Выдать/ })).toBeNull();
    expect(screen.getByText("Проверку запускает администратор.")).toBeTruthy();
  });
});

describe("browser check", () => {
  it("issues a browser token and opens the project's site with it, keeping the token out of the DOM and the cache", async () => {
    const { sent, container, queryClient } = setup(tokenAnswer(productionBrowserToken));
    fireEvent.click(browserButton());
    await waitFor(() => expect(openSite).toHaveBeenCalledOnce());
    expect(openSite).toHaveBeenCalledWith(`https://example.com/#mlk_diag=${productionBrowserToken.token}`, "_blank", "noopener,noreferrer");
    expect(posts(sent)).toEqual([{ method: "POST", path: TOKEN_PATH, body: { environment: "production", source_class: "public_browser" } }]);
    expect(container.innerHTML).not.toContain(productionBrowserToken.token);
    expect(JSON.stringify(queryClient.getQueryCache().getAll().map((query) => query.state.data))).not.toContain(productionBrowserToken.token);
    expect(screen.getByText(/Сайт открыт в новой вкладке/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Открыть сайт ещё раз" }));
    expect(openSite).toHaveBeenCalledTimes(2);
    expect(posts(sent)).toHaveLength(1);
    expect(container.innerHTML).not.toContain(productionBrowserToken.token);
  });

  it("opens the domain the user picks when the project has several", async () => {
    setup(tokenAnswer(productionBrowserToken), { domains: ["example.com", "shop.example.org", "xn--80ak6aa92e.com"] });
    fireEvent.change(screen.getByLabelText("Домен сайта"), { target: { value: "shop.example.org" } });
    fireEvent.click(browserButton());
    await waitFor(() => expect(openSite).toHaveBeenCalledWith(`https://shop.example.org/#mlk_diag=${productionBrowserToken.token}`, "_blank", "noopener,noreferrer"));
  });

  it("builds no link without domains, explains why and points to the settings (R7)", () => {
    setup(tokenAnswer(productionBrowserToken), { domains: [] });
    expect(screen.queryByRole("button", { name: /токен и открыть сайт/ })).toBeNull();
    expect(screen.getByText("Добавьте домен проекта, чтобы открыть сайт для проверки.")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Добавить домен" }).getAttribute("href")).toBe(`/o/${ORGANIZATION}/p/${PROJECT}/settings`);
    expect(serverButton()).toBeTruthy();
  });

  it("offers a repeat when the domains failed to load", () => {
    const onRetryDomains = vi.fn();
    render(<ServicesContext value={createServicesForCheck()}><StepUpProvider><DiagnosticCheck scope={scopeOf("production")} canManage domains={undefined} onRetryDomains={onRetryDomains} diagnostics={notChecked} timezone="Etc/UTC" ingestOrigin={INGEST} /></StepUpProvider></ServicesContext>);
    expect(screen.getByRole("alert").textContent).toMatch(/Не удалось загрузить домены проекта/);
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    expect(onRetryDomains).toHaveBeenCalledOnce();
    expect(screen.queryByRole("button", { name: /токен и открыть сайт/ })).toBeNull();
  });

  it("keeps the server token without a snippet when the ingest origin is not configured", async () => {
    render(<ServicesContext value={createServicesForCheck(tokenAnswer(productionServerToken))}><QueryClientProvider client={new QueryClient()}><StepUpProvider>
      <DiagnosticCheck scope={scopeOf("production")} canManage domains={["example.com"]} diagnostics={notChecked} timezone="Etc/UTC" ingestOrigin={null} />
    </StepUpProvider></QueryClientProvider></ServicesContext>);
    fireEvent.click(serverButton());
    await screen.findByLabelText("Токен для сервера");
    expect(screen.queryByTestId("snippet-code")).toBeNull();
    expect(screen.getByText(/Адрес приёма событий не настроен/)).toBeTruthy();
  });

  it("waits for the domains before offering the link", () => {
    setup(tokenAnswer(productionBrowserToken), { domains: undefined });
    expect(screen.queryByRole("button", { name: /токен и открыть сайт/ })).toBeNull();
    expect(screen.getByText(/Загружаем домены проекта/)).toBeTruthy();
  });
});

describe("server check", () => {
  it("shows the server token exactly once, with its limits, a snippet that reads it from the environment and copying", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const { sent, container } = setup(tokenAnswer(productionServerToken));
    fireEvent.click(serverButton());
    const field = await screen.findByLabelText<HTMLInputElement>("Токен для сервера");
    expect(field.value).toBe(productionServerToken.token);
    expect(field.readOnly).toBe(true);
    expect(screen.getAllByDisplayValue(productionServerToken.token)).toHaveLength(1);
    expect(container.innerHTML.split(productionServerToken.token)).toHaveLength(2);
    expect(posts(sent)[0]?.body).toEqual({ environment: "production", source_class: "trusted_server" });
    expect(screen.getByText("Действует до 10:15, примет 10 событий.")).toBeTruthy();
    expect(screen.getByTestId("snippet-code").textContent).toContain("process.env.METRILARK_DIAGNOSTIC_TOKEN");
    expect(openSite).not.toHaveBeenCalled();

    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Скопировать токен" })); await Promise.resolve(); });
    expect(writeText).toHaveBeenCalledExactlyOnceWith(productionServerToken.token);
    expect(screen.getByText("Токен скопирован.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Скрыть токен" }));
    expect(container.innerHTML).not.toContain(productionServerToken.token);
  });

  it("forgets the server token when the environment changes, also after coming back", async () => {
    const { container, rerenderWith } = setup(tokenAnswer(productionServerToken));
    fireEvent.click(serverButton());
    await screen.findByLabelText("Токен для сервера");
    rerenderWith({ environment: "staging" });
    expect(container.innerHTML).not.toContain(productionServerToken.token);
    expect(screen.queryByLabelText("Токен для сервера")).toBeNull();
    rerenderWith({ environment: "production" });
    expect(container.innerHTML).not.toContain(productionServerToken.token);
  });

  it("does not show a token that arrives after the environment changed", async () => {
    let release: (response: Response) => void = () => undefined;
    const { sent, container, rerenderWith } = setup(() => new Promise<Response>((resolve) => { release = resolve; }));
    fireEvent.click(serverButton());
    await waitFor(() => expect(posts(sent)).toHaveLength(1));
    rerenderWith({ environment: "staging" });
    await act(async () => { release(tokenAnswer(productionServerToken)()); await Promise.resolve(); });
    await waitFor(() => expect(screen.getByRole("button", { name: /токен для сервера/ }).hasAttribute("disabled")).toBe(false));
    expect(container.innerHTML).not.toContain(productionServerToken.token);
  });
});

describe("active check and token reasons", () => {
  it("says until when each active check waits for an event", () => {
    setup(tokenAnswer(productionBrowserToken), { diagnostics: withActiveChecks });
    expect(screen.getByText("Браузер: ждём событие до 10:10.")).toBeTruthy();
    expect(screen.getByText("Сервер: ждём событие до 10:14.")).toBeTruthy();
  });

  it.each([
    ["diagnostic_token_expired", tokenExpired, "Срок токена истёк."],
    ["diagnostic_token_exhausted", tokenExhausted, "Токен принял 10 событий."],
    ["diagnostic_token_replaced", tokenReplaced, "Выдан новый токен, прежний погашен."],
    ["diagnostic_token_mismatch", { ...tokenExpired, reason_code: "diagnostic_token_mismatch" } as const, "Токен другой среды."],
  ] as const)("explains %s in words, keeps the code on a second line and offers a new token", (code, response, text) => {
    setup(tokenAnswer(productionBrowserToken), { diagnostics: response });
    const reason = screen.getByText(text).closest("div");
    if (!reason) throw new Error("No reason block");
    expect(within(reason).getByText(code).tagName).toBe("BDI");
    expect(screen.getByRole("button", { name: "Выдать новый токен и открыть сайт" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Выдать новый токен для сервера" })).toBeTruthy();
  });

  it("does not speak of tokens for another reason", () => {
    setup(tokenAnswer(productionBrowserToken), { diagnostics: caseOf("diag-rejected-browser") });
    expect(screen.queryByText(/Выдать новый/)).toBeNull();
    expect(screen.queryByText("hostname_not_allowed")).toBeNull();
  });
});

describe("refusals", () => {
  it("429 of the project: the limit, a countdown and both buttons off until Retry-After, no automatic repeat", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const { sent } = setup(errorAnswer("err-diag-token-rate-limited"));
      fireEvent.click(browserButton());
      await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("Лимит проверок: 20 в час. Новый токен можно выдать позже."));
      expect(screen.getByText("Осталось 30 мин.")).toBeTruthy();
      expect(browserButton().hasAttribute("disabled")).toBe(true);
      expect(serverButton().hasAttribute("disabled")).toBe(true);
      await act(async () => { await vi.advanceTimersByTimeAsync(600_000); });
      expect(posts(sent)).toHaveLength(1);
      expect(browserButton().hasAttribute("disabled")).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("503 reports_restoring: says the check waits for the recovery and repeats not earlier than Retry-After", async () => {
    const { sent } = setup(errorAnswer("err-diag-token-restoring"));
    fireEvent.click(serverButton());
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("Проверка временно недоступна: идёт восстановление. Повторите позже."));
    expect(serverButton().hasAttribute("disabled")).toBe(true);
    expect(posts(sent)).toHaveLength(1);
  });

  it("403 insufficient_role: not enough rights", async () => {
    setup(errorAnswer("err-diag-token-insufficient-role"));
    fireEvent.click(serverButton());
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("Недостаточно прав: проверку запускает owner или admin."));
  });

  it("409 project_deleting hands the screen to the lifecycle gate", async () => {
    setup(errorAnswer("err-diag-token-project-deleting"));
    fireEvent.click(serverButton());
    await waitFor(() => expect(screen.queryByRole("button", { name: /токен для сервера/ })).toBeNull());
  });

  it("issues one token for a double click", async () => {
    let release: (response: Response) => void = () => undefined;
    const { sent } = setup(() => new Promise<Response>((resolve) => { release = resolve; }));
    fireEvent.click(serverButton());
    fireEvent.click(serverButton());
    fireEvent.click(browserButton());
    await waitFor(() => expect(posts(sent)).toHaveLength(1));
    await act(async () => { release(tokenAnswer(productionServerToken)()); await Promise.resolve(); });
    await screen.findByLabelText("Токен для сервера");
    expect(posts(sent)).toHaveLength(1);
  });
});

it("has no axe violations with a server token on screen", async () => {
  const { container } = setup(tokenAnswer(productionServerToken), { diagnostics: withActiveChecks, domains: ["example.com", "shop.example.org"] });
  fireEvent.click(serverButton());
  await screen.findByLabelText("Токен для сервера");
  await expectNoAxeViolations(container);
});
