// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { StrictMode, type ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";

import { LoginForm, RegisterForm, useEmailRequest } from "@/components/auth/forms";
import { InvitationForm } from "@/components/auth/invitation-form";
import { TokenPasswordForm } from "@/components/auth/token-forms";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import type { BaseFetch } from "@/lib/api/csrf-fetch";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { mockSession } from "../../fixtures/dto/session";

const token = "B".repeat(43);
afterEach(() => { cleanup(); window.history.replaceState(null, "", "/"); });

/** The dialog owns the request in the app; here the form stands alone. */
function Registration() {
  return <RegisterForm request={useEmailRequest("register")} sentTitleId="sent" />;
}

function setup(children: ReactNode, fetcher: BaseFetch) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<StrictMode><ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext></StrictMode>);
  return { services, queryClient };
}

it("clears the token under StrictMode without sending any request on load", async () => {
  window.history.replaceState(null, "", `/confirm-email#t=${token}`);
  const fetcher = vi.fn(() => Promise.resolve(Response.json({ code: "token_invalid" }, { status: 422 })));
  const { queryClient } = setup(<TokenPasswordForm kind="verify" />, fetcher);
  await screen.findByLabelText("Новый пароль");
  expect(window.location.hash).toBe("");
  expect(fetcher).not.toHaveBeenCalled();
  expect(JSON.stringify(queryClient.getQueryCache().getAll())).not.toContain(token);
  expect(queryClient.getMutationCache().getAll()).toHaveLength(0);
});

it("the password rule is read with the new-password field, not before the form", async () => {
  window.history.replaceState(null, "", `/confirm-email#t=${token}`);
  setup(<TokenPasswordForm kind="verify" />, vi.fn(() => Promise.resolve(Response.json({ code: "token_invalid" }, { status: 422 }))));
  const field = await screen.findByLabelText("Новый пароль");
  const hint = screen.getByText(/^От 15 до 128 символов/);
  expect(field.getAttribute("aria-describedby")).toBe(hint.id);
  expect(field.closest("div.flex-col")?.contains(hint)).toBe(true);
  expect(screen.getByLabelText("Повторите пароль").getAttribute("aria-describedby")).toBeNull();
});

it("requires a click before looking up an invitation or reading a session", async () => {
  window.history.replaceState(null, "", `/invite#t=${token}`);
  const fetcher = vi.fn(() => Promise.resolve(Response.json({ code: "token_invalid" }, { status: 422 })));
  setup(<InvitationForm />, fetcher);
  const button = await screen.findByRole("button", { name: "Открыть приглашение" });
  expect(fetcher).not.toHaveBeenCalled();
  fireEvent.click(button);
  await screen.findByRole("alert");
  expect(fetcher).toHaveBeenCalledTimes(1);
});

it("preserves the password and gives the ambiguous result text on token_invalid after 503", async () => {
  window.history.replaceState(null, "", `/recover#t=${token}`);
  const fetcher = vi.fn()
    .mockResolvedValueOnce(Response.json({ code: "temporarily_unavailable" }, { status: 503, headers: { "Retry-After": "0" } }))
    .mockResolvedValueOnce(Response.json({ code: "token_invalid" }, { status: 422 }));
  setup(<TokenPasswordForm kind="recover" />, fetcher);
  const password = await screen.findByLabelText<HTMLInputElement>("Новый пароль");
  fireEvent.change(password, { target: { value: "a longer new password" } });
  fireEvent.change(screen.getByLabelText("Повторите пароль"), { target: { value: "a longer new password" } });
  const form = password.closest("form");
  if (!form) throw new Error("Missing form");
  fireEvent.submit(form);
  await screen.findByText("Сервис временно недоступен. Повторите действие после окончания таймера.");
  expect(password.value).toBe("a longer new password");
  expect(fetcher).toHaveBeenCalledTimes(1);
  fireEvent.submit(form);
  await screen.findByText("Возможно, действие уже выполнено. Попробуйте войти или откройте ссылку из нового письма");
  expect(fetcher).toHaveBeenCalledTimes(2);
});

it("guards a double login submit and leaves invalid credentials on the form", async () => {
  window.history.replaceState(null, "", "/login");
  let finish: (response: Response) => void = () => undefined;
  const fetcher = vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; }));
  const { services, queryClient } = setup(<LoginForm />, fetcher);
  fireEvent.change(screen.getByLabelText("Email"), { target: { value: "person@example.com" } });
  const password = screen.getByLabelText<HTMLInputElement>("Пароль");
  fireEvent.change(password, { target: { value: "incorrect password" } });
  const form = password.closest("form");
  if (!form) throw new Error("Missing form");
  fireEvent.submit(form); fireEvent.submit(form);
  expect(fetcher).toHaveBeenCalledTimes(1);
  await act(async () => { finish(Response.json({ code: "invalid_credentials" }, { status: 401 })); await Promise.resolve(); });
  await screen.findByText("Неверный email или пароль");
  expect(services.loseAccess).not.toHaveBeenCalled();
  expect(password.value).toBe("incorrect password");
  expect(queryClient.getMutationCache().getAll()).toHaveLength(0);
});

it("registration asks only for email and always shows check mail after 202", async () => {
  const fetcher = vi.fn(() => Promise.resolve(new Response(null, { status: 202 })));
  setup(<Registration />, fetcher);
  expect(screen.queryByLabelText("Пароль")).toBeNull();
  fireEvent.change(screen.getByLabelText("Email"), { target: { value: "person@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Зарегистрироваться" }));
  await waitFor(() => expect(screen.getByText("Проверьте почту")).toBeTruthy());
});

function invitationResponse(accountExists: boolean): Response {
  return Response.json({ organization_name: "Команда", role: "viewer", email: mockSession.user.email, email_display: mockSession.user.email, expires_at: "2026-11-21T00:00:00Z", account_exists: accountExists });
}

async function openInvitation() {
  fireEvent.click(await screen.findByRole("button", { name: "Открыть приглашение" }));
  await screen.findByRole("button", { name: "Выйти и сменить аккаунт" });
}

it.each([true, false])("recovers an expired invitation session before accept, account_exists=%s", async (accountExists) => {
  window.history.replaceState(null, "", `/invite#t=${token}`);
  const fetcher = vi.fn<BaseFetch>()
    .mockResolvedValueOnce(invitationResponse(accountExists))
    .mockResolvedValueOnce(Response.json(mockSession))
    .mockResolvedValueOnce(Response.json({ code: "unauthorized" }, { status: 401 }));
  const { services, queryClient } = setup(<InvitationForm />, fetcher);
  await openInvitation();
  fireEvent.click(screen.getByRole("button", { name: "Принять приглашение" }));
  await screen.findByText("Сессия завершена. Продолжите в форме ниже.");
  expect(fetcher).toHaveBeenCalledTimes(3);
  expect(fetcher.mock.calls.map(([request]) => new URL(request.url).pathname)).toEqual(["/api/auth/invitations/lookup", "/api/session", "/api/session"]);
  expect(services.csrfTokenRef.current).toBeNull();
  expect(window.location.hash).toBe("");
  expect(screen.getByText(mockSession.user.email, { selector: "strong" })).toBeTruthy();
  if (accountExists) {
    fetcher.mockResolvedValueOnce(Response.json(mockSession));
    fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "existing account password" } });
    fireEvent.click(screen.getByRole("button", { name: "Войти для принятия приглашения" }));
    await screen.findByRole("button", { name: "Принять приглашение" });
    fetcher.mockResolvedValueOnce(Response.json(mockSession));
  } else {
    fireEvent.change(screen.getByLabelText("Новый пароль"), { target: { value: "a longer new password" } });
    fireEvent.change(screen.getByLabelText("Повторите пароль"), { target: { value: "a longer new password" } });
    fetcher.mockResolvedValueOnce(Response.json({ code: "unauthorized" }, { status: 401 }));
  }
  fetcher.mockResolvedValueOnce(Response.json({ code: "token_invalid" }, { status: 422 }));
  fireEvent.click(screen.getByRole("button", { name: "Принять приглашение" }));
  await screen.findByRole("alert");
  const request = fetcher.mock.calls.at(-1)?.[0];
  expect(request?.url).toBe("https://app.test/api/auth/invitations/accept");
  if (!request) throw new Error("Missing accept request");
  const body: unknown = await request.clone().json();
  expect(body).toEqual(accountExists ? { token } : { token, password: "a longer new password" });
  expect(services.loseAccess).not.toHaveBeenCalled();
  expect(queryClient.getQueryCache().getAll()).toHaveLength(0);
  expect(queryClient.getMutationCache().getAll()).toHaveLength(0);
});

it("treats invitation logout 401 as already signed out and preserves the token for the password form", async () => {
  window.history.replaceState(null, "", `/invite#t=${token}`);
  const fetcher = vi.fn<BaseFetch>()
    .mockResolvedValueOnce(invitationResponse(false))
    .mockResolvedValueOnce(Response.json(mockSession))
    .mockResolvedValueOnce(Response.json({ code: "unauthorized" }, { status: 401 }))
    .mockResolvedValueOnce(Response.json({ code: "unauthorized" }, { status: 401 }))
    .mockResolvedValueOnce(Response.json({ code: "token_invalid" }, { status: 422 }));
  const { services } = setup(<InvitationForm />, fetcher);
  await openInvitation();
  fireEvent.click(screen.getByRole("button", { name: "Выйти и сменить аккаунт" }));
  await screen.findByLabelText("Новый пароль");
  expect(services.csrfTokenRef.current).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByRole("button", { name: "Выйти и сменить аккаунт" })).toBeNull();
  fireEvent.change(screen.getByLabelText("Новый пароль"), { target: { value: "a longer new password" } });
  fireEvent.change(screen.getByLabelText("Повторите пароль"), { target: { value: "a longer new password" } });
  fireEvent.click(screen.getByRole("button", { name: "Принять приглашение" }));
  await screen.findByRole("alert");
  const request = fetcher.mock.calls.at(-1)?.[0];
  if (!request) throw new Error("Missing accept request");
  const body: unknown = await request.clone().json();
  expect(body).toEqual({ token, password: "a longer new password" });
  expect(window.location.hash).toBe("");
});

it("keeps the signed-in invitation state when a session read or logout returns 503", async () => {
  window.history.replaceState(null, "", `/invite#t=${token}`);
  const unavailable = () => Response.json({ code: "temporarily_unavailable" }, { status: 503, headers: { "Retry-After": "0" } });
  const fetcher = vi.fn<BaseFetch>()
    .mockResolvedValueOnce(invitationResponse(true))
    .mockResolvedValueOnce(Response.json(mockSession))
    .mockResolvedValueOnce(unavailable())
    .mockResolvedValueOnce(unavailable());
  const { services } = setup(<InvitationForm />, fetcher);
  await openInvitation();
  fireEvent.click(screen.getByRole("button", { name: "Принять приглашение" }));
  await screen.findByRole("alert");
  expect(services.csrfTokenRef.current).toBe(mockSession.csrf_token);
  expect(screen.queryByLabelText("Пароль")).toBeNull();
  expect(fetcher).toHaveBeenCalledTimes(3);
  await waitFor(() => expect(screen.getByRole("button", { name: "Выйти и сменить аккаунт" }).hasAttribute("disabled")).toBe(false));
  fireEvent.click(screen.getByRole("button", { name: "Выйти и сменить аккаунт" }));
  await waitFor(() => expect(screen.getAllByRole("alert")).toHaveLength(2));
  expect(screen.getByRole("button", { name: "Принять приглашение" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Выйти и сменить аккаунт" })).toBeTruthy();
  expect(services.csrfTokenRef.current).toBe(mockSession.csrf_token);
  expect(services.loseAccess).not.toHaveBeenCalled();
  expect(fetcher).toHaveBeenCalledTimes(4);
});

it.each([
  ["Alice+Tag@example.com", "Alice+Tag@example.com"],
  ["Alice+Tag@xn--bcher-kva.de", "Alice+Tag@bücher.de"],
])("shows server invitation forms on accept: %s / %s", async (email, emailDisplay) => {
  window.history.replaceState(null, "", `/invite#t=${token}`);
  const fetcher = vi.fn()
    .mockResolvedValueOnce(Response.json({ organization_name: "Команда", role: "viewer", email, email_display: emailDisplay, expires_at: "2026-11-21T00:00:00Z", account_exists: false }))
    .mockResolvedValueOnce(Response.json({ code: "unauthorized" }, { status: 401 }));
  setup(<InvitationForm />, fetcher);
  fireEvent.click(await screen.findByRole("button", { name: "Открыть приглашение" }));
  expect((await screen.findByText(emailDisplay, { selector: "strong" })).textContent).toBe(emailDisplay);
  if (email === emailDisplay) {
    expect(screen.queryByText(/адрес отправки:/)).toBeNull();
    expect(screen.getAllByText(email, { exact: false })).toHaveLength(1);
  } else {
    expect(screen.getByText(`адрес отправки: ${email}`).textContent).toContain(email);
  }
});
