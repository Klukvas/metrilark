// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { StrictMode, type ReactNode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { InvitationForm } from "@/components/auth/invitation-form";
import { ConfirmEmailForm, TokenPasswordForm } from "@/components/auth/token-forms";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { createCsrfFetch, type BaseFetch } from "@/lib/api/csrf-fetch";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import * as broadcast from "@/lib/session/broadcast";
import { mockSession } from "../../fixtures/dto/session";

const firstToken = "A".repeat(43);
const nextToken = "B".repeat(43);
const navigate = vi.fn();
const realWindow = window;
beforeEach(() => {
  // Observe navigation while retaining real DOM history and events.
  const location = { get href() { return realWindow.location.href; }, get hash() { return realWindow.location.hash; }, get pathname() { return realWindow.location.pathname; }, get search() { return realWindow.location.search; }, get origin() { return realWindow.location.origin; }, assign: navigate };
  vi.stubGlobal("window", new Proxy(realWindow, { get(target, property) { if (property === "location") return location; const value: unknown = Reflect.get(target, property, target); return typeof value === "function" && (property === "addEventListener" || property === "removeEventListener") ? (value as (...args: unknown[]) => unknown).bind(target) : value; } }));
  vi.spyOn(broadcast, "announce").mockImplementation(() => undefined);
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
  navigate.mockClear();
});
afterEach(() => { cleanup(); realWindow.history.replaceState(null, "", "/"); vi.unstubAllGlobals(); });
function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}
function setup(children: ReactNode, fetcher: BaseFetch) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: "initial-csrf" }, loseAccess: vi.fn() };
  render(<StrictMode><ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext></StrictMode>);
  return services;
}
async function changeToken(value = nextToken) {
  await act(async () => {
    window.history.replaceState(null, "", `${window.location.pathname}#t=${value}`);
    window.dispatchEvent(new HashChangeEvent("hashchange"));
    await Promise.resolve();
  });
  expect(window.location.hash).toBe("");
}
function fillPassword() {
  fireEvent.change(screen.getByLabelText("Новый пароль"), { target: { value: "a sufficiently long password" } });
  fireEvent.change(screen.getByLabelText("Повторите пароль"), { target: { value: "a sufficiently long password" } });
}
function submitPassword() {
  const form = screen.getByLabelText("Новый пароль").closest("form");
  if (!form) throw new Error("Missing password form");
  fireEvent.submit(form);
}
function invitation(name = "Old organization", accountExists = false) {
  return Response.json({ organization_name: name, role: "viewer", email: "recipient@example.com", email_display: "recipient@example.com", expires_at: "2026-11-21T00:00:00Z", account_exists: accountExists });
}
it("replaces invitation lookup A with B and ignores the late A response", async () => {
  window.history.replaceState(null, "", `/invite#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockReturnValueOnce(response.promise).mockResolvedValueOnce(invitation("New organization")).mockResolvedValueOnce(Response.json({ code: "unauthorized" }, { status: 401 }));
  const services = setup(<InvitationForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Открыть приглашение" }));
  expect(fetcher.mock.calls[0]?.[0].signal.aborted).toBe(false);
  await changeToken();
  expect(fetcher.mock.calls[0]?.[0].signal.aborted).toBe(true);
  expect(screen.getByRole("button", { name: "Открыть приглашение" }).hasAttribute("disabled")).toBe(false);
  await act(async () => { response.resolve(invitation()); await Promise.resolve(); });
  expect(screen.queryByText("Old organization")).toBeNull();
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(services.csrfTokenRef.current).toBe("initial-csrf");
  fireEvent.click(screen.getByRole("button", { name: "Открыть приглашение" }));
  await screen.findByText("New organization");
  expect(await fetcher.mock.calls[1]?.[0].clone().json()).toEqual({ token: nextToken });
});
it.each(["verify", "recover"] as const)("resets %s passwords on B and ignores successful A navigation and CSRF", async (kind) => {
  window.history.replaceState(null, "", `/confirm-email#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockReturnValueOnce(response.promise).mockResolvedValueOnce(Response.json({ code: "token_invalid" }, { status: 422 }));
  const services = setup(<TokenPasswordForm kind={kind} />, fetcher);
  await screen.findByLabelText("Новый пароль");
  fillPassword(); submitPassword();
  expect(fetcher.mock.calls[0]?.[0].signal.aborted).toBe(false);
  await changeToken();
  expect(fetcher.mock.calls[0]?.[0].signal.aborted).toBe(true);
  expect(screen.getByLabelText<HTMLInputElement>("Новый пароль").value).toBe("");
  expect(screen.getByLabelText<HTMLInputElement>("Повторите пароль").value).toBe("");
  await act(async () => { response.resolve(Response.json(mockSession)); await Promise.resolve(); });
  expect(navigate).not.toHaveBeenCalled();
  expect(broadcast.announce).not.toHaveBeenCalled();
  expect(services.csrfTokenRef.current).toBe("initial-csrf");
  fillPassword(); submitPassword();
  await screen.findByRole("alert");
  expect(await fetcher.mock.calls[1]?.[0].clone().json()).toEqual({ token: nextToken, password: "a sufficiently long password" });
});
it("resets email completion when B arrives", async () => {
  window.history.replaceState(null, "", `/confirm-email-change#t=${firstToken}`);
  const fetcher = vi.fn<BaseFetch>().mockResolvedValue(new Response(null, { status: 204 }));
  setup(<ConfirmEmailForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Подтвердить новый email" }));
  await screen.findByText("Email изменён.");
  await changeToken();
  expect(screen.queryByText("Email изменён.")).toBeNull();
  expect(screen.getByRole("button", { name: "Подтвердить новый email" }).hasAttribute("disabled")).toBe(false);
});
it("does not publish or navigate on a late A success after the hash changes", async () => {
  window.history.replaceState(null, "", `/confirm-email#t=${firstToken}`);
  const response = deferred<Response>();
  const services = setup(<TokenPasswordForm kind="verify" />, vi.fn<BaseFetch>().mockReturnValue(response.promise));
  await screen.findByLabelText("Новый пароль");
  fillPassword(); submitPassword();
  await changeToken();
  await act(async () => { response.resolve(Response.json(mockSession)); await Promise.resolve(); });
  expect(navigate).not.toHaveBeenCalled();
  expect(broadcast.announce).not.toHaveBeenCalled();
  expect(services.csrfTokenRef.current).toBe("initial-csrf");
});

it("ignores A session lookup results after B and clears previous invitation and signed-in state", async () => {
  window.history.replaceState(null, "", `/invite#t=${firstToken}`);
  const session = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockResolvedValueOnce(invitation()).mockReturnValueOnce(session.promise).mockResolvedValueOnce(invitation("New organization", true)).mockResolvedValueOnce(Response.json({ code: "unauthorized" }, { status: 401 }));
  const services = setup(<InvitationForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Открыть приглашение" }));
  await act(async () => { await Promise.resolve(); });
  expect(fetcher).toHaveBeenCalledTimes(2);
  await changeToken();
  expect(fetcher.mock.calls[1]?.[0].signal.aborted).toBe(true);
  await act(async () => { session.resolve(Response.json(mockSession)); await Promise.resolve(); });
  expect(screen.queryByText("Old organization")).toBeNull();
  expect(services.csrfTokenRef.current).toBe("initial-csrf");
  fireEvent.click(screen.getByRole("button", { name: "Открыть приглашение" }));
  await screen.findByLabelText("Пароль");
  expect(screen.queryByRole("button", { name: "Выйти и сменить аккаунт" })).toBeNull();
});

it.each(["login", "logout"] as const)("ignores late invitation %s success after B", async (operation) => {
  window.history.replaceState(null, "", `/invite#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockResolvedValueOnce(invitation("Old organization", true)).mockResolvedValueOnce(operation === "logout" ? Response.json(mockSession) : Response.json({ code: "unauthorized" }, { status: 401 })).mockReturnValueOnce(response.promise);
  const services = setup(<InvitationForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Открыть приглашение" }));
  if (operation === "login") {
    fireEvent.change(await screen.findByLabelText("Пароль"), { target: { value: "a valid existing password" } });
    fireEvent.click(screen.getByRole("button", { name: "Войти для принятия приглашения" }));
  } else {
    fireEvent.click(await screen.findByRole("button", { name: "Выйти и сменить аккаунт" }));
  }
  const csrf = services.csrfTokenRef.current;
  await changeToken();
  expect(fetcher.mock.calls[2]?.[0].signal.aborted).toBe(true);
  await act(async () => { response.resolve(operation === "login" ? Response.json(mockSession) : new Response(null, { status: 204 })); await Promise.resolve(); });
  expect(services.csrfTokenRef.current).toBe(csrf);
  expect(broadcast.announce).not.toHaveBeenCalled();
  expect(screen.getByRole("button", { name: "Открыть приглашение" }).hasAttribute("disabled")).toBe(false);
  expect(screen.queryByText("Old organization")).toBeNull();
});

it("does not accept A after the in-flight session check returns on B", async () => {
  window.history.replaceState(null, "", `/invite#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockResolvedValueOnce(invitation()).mockResolvedValueOnce(Response.json(mockSession)).mockReturnValueOnce(response.promise);
  const services = setup(<InvitationForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Открыть приглашение" }));
  fireEvent.click(await screen.findByRole("button", { name: "Принять приглашение" }));
  await changeToken();
  expect(fetcher.mock.calls[2]?.[0].signal.aborted).toBe(true);
  await act(async () => { response.resolve(Response.json({ ...mockSession, csrf_token: "late-csrf" })); await Promise.resolve(); });
  expect(fetcher).toHaveBeenCalledTimes(3);
  expect(services.csrfTokenRef.current).toBe(mockSession.csrf_token);
  expect(screen.getByRole("button", { name: "Открыть приглашение" })).toBeTruthy();
});

it.each(["already_exists", "temporarily_unavailable", "rate_limited"] as const)("drops %s errors and cooldown when B arrives", async (code) => {
  window.history.replaceState(null, "", `/confirm-email#t=${firstToken}`);
  const status = code === "already_exists" ? 409 : code === "rate_limited" ? 429 : 503;
  const fetcher = vi.fn<BaseFetch>().mockResolvedValueOnce(Response.json({ code }, { status, headers: { "Retry-After": "60" } })).mockResolvedValueOnce(Response.json({ code: "token_invalid" }, { status: 422 }));
  setup(<TokenPasswordForm kind="verify" />, fetcher);
  await screen.findByLabelText("Новый пароль");
  fillPassword(); submitPassword();
  await screen.findByRole("alert");
  await changeToken();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByText("Дождитесь окончания таймера перед повтором.")).toBeNull();
  expect(screen.getByRole("button", { name: /^Подтвердить email/ }).hasAttribute("disabled")).toBe(false);
  fillPassword(); submitPassword();
  await screen.findByText("Ссылка недействительна или срок её действия истёк. Откройте ссылку из нового письма.");
  expect(screen.queryByText(/Возможно, действие уже выполнено/)).toBeNull();
});

it("cancels A step-up and never retries its old token on B", async () => {
  window.history.replaceState(null, "", `/confirm-email#t=${firstToken}`);
  const fetcher = vi.fn<BaseFetch>().mockResolvedValue(Response.json({ code: "reauth_required" }, { status: 403 }));
  setup(<TokenPasswordForm kind="verify" />, fetcher);
  await screen.findByLabelText("Новый пароль");
  fillPassword(); submitPassword();
  await screen.findByRole("dialog");
  await changeToken();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("button", { name: /^Подтвердить email/ }).hasAttribute("disabled")).toBe(false);
});

it("clears mismatch and invalidates A when the replacement fragment is malformed", async () => {
  window.history.replaceState(null, "", `/recover#t=${firstToken}`);
  const fetcher = vi.fn<BaseFetch>();
  setup(<TokenPasswordForm kind="recover" />, fetcher);
  await screen.findByLabelText("Новый пароль");
  fireEvent.change(screen.getByLabelText("Новый пароль"), { target: { value: "different passwords" } });
  submitPassword();
  expect(screen.getByText("Пароли не совпадают")).toBeTruthy();
  await changeToken("invalid");
  expect(screen.queryByLabelText("Новый пароль")).toBeNull();
  expect(screen.queryByText("Пароли не совпадают")).toBeNull();
  expect(screen.getByRole("alert").textContent).toContain("нет действительного токена");
  expect(fetcher).not.toHaveBeenCalled();
});

it("keeps the latest token when native hashchange events are queued together", async () => {
  window.history.replaceState(null, "", `/recover#t=${firstToken}`);
  const fetcher = vi.fn<BaseFetch>().mockResolvedValue(Response.json({ code: "token_invalid" }, { status: 422 }));
  setup(<TokenPasswordForm kind="recover" />, fetcher);
  await screen.findByLabelText("Новый пароль");
  const latestToken = "C".repeat(43);
  await act(async () => {
    realWindow.location.hash = `#t=${nextToken}`;
    realWindow.location.hash = `#t=${latestToken}`;
    await new Promise((resolve) => realWindow.setTimeout(resolve, 10));
  });
  expect(window.location.hash).toBe("");
  expect(screen.queryByRole("alert")).toBeNull();
  fillPassword(); submitPassword();
  await screen.findByRole("alert");
  expect(await fetcher.mock.calls[0]?.[0].clone().json()).toEqual({ token: latestToken, password: "a sufficiently long password" });
});

it("invalidates A when a native hashchange explicitly removes the fragment", async () => {
  window.history.replaceState(null, "", `/recover#t=${firstToken}`);
  setup(<TokenPasswordForm kind="recover" />, vi.fn<BaseFetch>());
  await screen.findByLabelText("Новый пароль");
  await act(async () => {
    realWindow.location.hash = `#t=${nextToken}`;
    realWindow.location.hash = "";
    await new Promise((resolve) => realWindow.setTimeout(resolve, 10));
  });
  expect(screen.queryByLabelText("Новый пароль")).toBeNull();
  expect(screen.getByRole("alert").textContent).toContain("нет действительного токена");
});

it.each([true, false])("ignores late invitation accept success=%s after B", async (success) => {
  window.history.replaceState(null, "", `/invite#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockResolvedValueOnce(invitation()).mockResolvedValueOnce(Response.json(mockSession)).mockResolvedValueOnce(Response.json(mockSession)).mockReturnValueOnce(response.promise);
  const services = setup(<InvitationForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Открыть приглашение" }));
  fireEvent.click(await screen.findByRole("button", { name: "Принять приглашение" }));
  await act(async () => { await Promise.resolve(); });
  expect(fetcher).toHaveBeenCalledTimes(4);
  await changeToken();
  expect(fetcher.mock.calls[3]?.[0].signal.aborted).toBe(true);
  await act(async () => { response.resolve(success ? Response.json({ ...mockSession, csrf_token: "late-csrf" }) : Response.json({ code: "login_required" }, { status: 409 })); await Promise.resolve(); });
  expect(services.csrfTokenRef.current).toBe(mockSession.csrf_token);
  expect(navigate).not.toHaveBeenCalled();
  expect(broadcast.announce).not.toHaveBeenCalled();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByRole("button", { name: "Открыть приглашение" }).hasAttribute("disabled")).toBe(false);
});

it.each(["success", "already_exists", "temporarily_unavailable"] as const)("ignores late email %s after B", async (outcome) => {
  window.history.replaceState(null, "", `/confirm-email-change#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockReturnValueOnce(response.promise).mockResolvedValueOnce(Response.json({ code: "token_invalid" }, { status: 422 }));
  setup(<ConfirmEmailForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Подтвердить новый email" }));
  await changeToken();
  expect(fetcher.mock.calls[0]?.[0].signal.aborted).toBe(true);
  await act(async () => { response.resolve(outcome === "success" ? new Response(null, { status: 204 }) : Response.json({ code: outcome }, { status: outcome === "already_exists" ? 409 : 503, headers: { "Retry-After": "60" } })); await Promise.resolve(); });
  expect(screen.queryByText("Email изменён.")).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(broadcast.announce).not.toHaveBeenCalled();
  const button = screen.getByRole("button", { name: "Подтвердить новый email" });
  expect(button.hasAttribute("disabled")).toBe(false);
  fireEvent.click(button);
  await screen.findByText("Ссылка недействительна или срок её действия истёк. Откройте ссылку из нового письма.");
  expect(await fetcher.mock.calls[1]?.[0].clone().json()).toEqual({ token: nextToken });
});

it("does not refresh CSRF or replay A when its late csrf_invalid arrives after B", async () => {
  window.history.replaceState(null, "", `/confirm-email#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockReturnValueOnce(response.promise).mockResolvedValue(Response.json(mockSession));
  const refresh = vi.fn(() => Promise.resolve("ghost-csrf"));
  setup(<TokenPasswordForm kind="verify" />, createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "initial-csrf", refreshCsrfToken: refresh }));
  await screen.findByLabelText("Новый пароль");
  fillPassword(); submitPassword();
  await changeToken();
  await act(async () => { response.resolve(Response.json({ code: "csrf_invalid" }, { status: 403 })); await Promise.resolve(); });
  expect(refresh).not.toHaveBeenCalled();
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(navigate).not.toHaveBeenCalled();
  expect(broadcast.announce).not.toHaveBeenCalled();
});

it("cancels a pending CSRF refresh on B without replay or ghost CSRF write", async () => {
  window.history.replaceState(null, "", `/confirm-email#t=${firstToken}`);
  const refreshed = deferred<string>();
  const started = deferred<void>();
  const fetcher = vi.fn<BaseFetch>().mockResolvedValueOnce(Response.json({ code: "csrf_invalid" }, { status: 403 })).mockResolvedValue(Response.json(mockSession));
  const refresh = vi.fn(async (signal?: AbortSignal) => {
    started.resolve();
    const token = await refreshed.promise;
    if (signal?.aborted) return null;
    services.csrfTokenRef.current = token;
    return token;
  });
  const services: AppServices = setup(<TokenPasswordForm kind="verify" />, createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "initial-csrf", refreshCsrfToken: refresh }));
  await screen.findByLabelText("Новый пароль");
  fillPassword(); submitPassword();
  await act(async () => { await started.promise; });
  await changeToken();
  await act(async () => { refreshed.resolve("ghost-csrf"); await Promise.resolve(); });
  expect(services.csrfTokenRef.current).toBe("initial-csrf");
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(navigate).not.toHaveBeenCalled();
});

it("aborts the active generation transport on real unmount", async () => {
  window.history.replaceState(null, "", `/recover#t=${firstToken}`);
  const response = deferred<Response>();
  const fetcher = vi.fn<BaseFetch>().mockReturnValue(response.promise);
  setup(<TokenPasswordForm kind="recover" />, fetcher);
  await screen.findByLabelText("Новый пароль");
  fillPassword(); submitPassword();
  const request = fetcher.mock.calls[0]?.[0];
  expect(request?.signal.aborted).toBe(false);
  cleanup();
  expect(request?.signal.aborted).toBe(true);
  await act(async () => { response.resolve(Response.json(mockSession)); await Promise.resolve(); });
  expect(navigate).not.toHaveBeenCalled();
  expect(broadcast.announce).not.toHaveBeenCalled();
});

it("keeps C when an obsolete empty-fragment event is queued between B and C", async () => {
  window.history.replaceState(null, "", `/recover#t=${firstToken}`);
  const fetcher = vi.fn<BaseFetch>().mockResolvedValue(Response.json({ code: "token_invalid" }, { status: 422 }));
  setup(<TokenPasswordForm kind="recover" />, fetcher);
  await screen.findByLabelText("Новый пароль");
  const latestToken = "C".repeat(43);
  await act(async () => {
    realWindow.location.hash = `#t=${nextToken}`;
    realWindow.location.hash = "";
    realWindow.location.hash = `#t=${latestToken}`;
    await new Promise((resolve) => realWindow.setTimeout(resolve, 10));
  });
  expect(window.location.hash).toBe("");
  expect(screen.queryByRole("alert")).toBeNull();
  fillPassword(); submitPassword();
  await screen.findByRole("alert");
  expect(await fetcher.mock.calls[0]?.[0].clone().json()).toEqual({ token: latestToken, password: "a sufficiently long password" });
});
