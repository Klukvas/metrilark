// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { EmailChangeForm } from "@/components/account/profile-forms";
import { LoginForm, RecoveryForm, RegisterForm, useEmailRequest } from "@/components/auth/forms";
import { TeamInvitations } from "@/components/management/team-invitations";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { createCsrfFetch, type BaseFetch } from "@/lib/api/csrf-fetch";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { mockSession } from "../../fixtures/dto/session";

const organizationId = "org_01j3tw4000e00800000000005h";
const invitation: components["schemas"]["Invitation"] = {
  id: "inv_01j3tw4000e00800000000005h", email: "user@xn--e1afmkfd.xn--p1ai", email_display: "user@пример.рф", role: "viewer", state: "pending",
  created_at: "2026-11-14T00:00:00Z", expires_at: "2026-11-21T00:00:00Z", delivery: "queued",
};
const invitations: components["schemas"]["InvitationList"] = { items: [] };
/** The dialog owns the request in the app; here the form stands alone. */
function Registration() {
  return <RegisterForm request={useEmailRequest("register")} sentTitleId="sent" />;
}

const forms = [
  { name: "login", element: <LoginForm />, label: "Email", button: "Войти", path: "/auth/login", autoComplete: "username" },
  { name: "registration", element: <Registration />, label: "Email", button: "Зарегистрироваться", path: "/auth/register", autoComplete: "email" },
  { name: "recovery", element: <RecoveryForm />, label: "Email", button: "Восстановить доступ", path: "/auth/recovery", autoComplete: "email" },
  { name: "email change", element: <EmailChangeForm user={{ ...mockSession.user, email_change_pending: false }} onChanged={() => Promise.resolve()} />, label: "Новый email", button: "Отправить письмо подтверждения", path: "/me/email", autoComplete: "email" },
  { name: "team invitation", element: <TeamInvitations organizationId={organizationId} />, label: "Email приглашения", button: "Отправить приглашение", path: `/v1/orgs/${organizationId}/invitations`, autoComplete: "email" },
] as const;

afterEach(() => { cleanup(); window.history.replaceState(null, "", "/"); });

function setup(children: ReactNode, response: () => Response) {
  const writes: Request[] = [];
  const fetcher = vi.fn<BaseFetch>((request) => {
    if (request.method === "GET") return Promise.resolve(Response.json(invitations));
    writes.push(request);
    return Promise.resolve(response());
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  const services: AppServices = {
    api: createApiClient(createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "csrf", refreshCsrfToken: () => Promise.resolve("csrf") }), "https://app.test/api"),
    queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: "csrf" }, loseAccess: vi.fn(),
  };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  const password = screen.queryByLabelText("Пароль");
  if (password) fireEvent.change(password, { target: { value: "a valid current password" } });
  return { writes, services };
}

describe.each(forms)("$name email input", (form) => {
  it("keeps email keyboard, autofill and typing hints without native email validation", () => {
    setup(form.element, () => new Response(null, { status: 202 }));
    const input = screen.getByLabelText<HTMLInputElement>(form.label);
    expect(input.type).toBe("text");
    expect(input.inputMode).toBe("email");
    expect(input.autocomplete).toBe(form.autoComplete);
    expect(input.getAttribute("autocapitalize")).toBe("none");
    expect(input.getAttribute("spellcheck")).toBe("false");
  });

  it("submits a Unicode domain by clicking the button and receives the API response", async () => {
    const response = () => form.name === "login"
      ? Response.json({ code: "invalid_credentials" }, { status: 401 })
      : form.name === "team invitation" ? Response.json(invitation, { status: 201 }) : new Response(null, { status: 202 });
    const { writes, services } = setup(form.element, response);
    fireEvent.change(screen.getByLabelText(form.label), { target: { value: "user@пример.рф" } });
    fireEvent.click(screen.getByRole("button", { name: form.button }));
    await waitFor(() => expect(writes).toHaveLength(1));
    const request = writes[0];
    if (!request) throw new Error("Missing email request");
    expect(new URL(request.url).pathname).toBe(`/api${form.path}`);
    expect(request.method).toBe("POST");
    expect(request.headers.get("X-CSRF-Token")).toBe("csrf");
    const body: unknown = await request.clone().json();
    expect(body).toMatchObject({ email: "user@пример.рф" });
    if (form.name === "login") await screen.findByText("Неверный email или пароль");
    else if (form.name === "email change") await screen.findByText("Письмо отправлено на user@пример.рф");
    else if (form.name === "team invitation") await waitFor(() => expect(screen.getByLabelText<HTMLInputElement>(form.label).value).toBe(""));
    else await screen.findByText("Проверьте почту");
    expect(services.loseAccess).not.toHaveBeenCalled();
  });

  it.each(["", "person.example.com"])("blocks %j before a request when the button is clicked", async (email) => {
    const { writes } = setup(form.element, () => new Response(null, { status: 202 }));
    const input = screen.getByLabelText<HTMLInputElement>(form.label);
    fireEvent.change(input, { target: { value: email } });
    fireEvent.click(screen.getByRole("button", { name: form.button }));
    expect(input.checkValidity()).toBe(false);
    expect(writes).toHaveLength(0);
    // Let the invitation list GET settle without interpreting it as an email write.
    if (form.name === "team invitation") await screen.findByText("Приглашений пока нет. Пригласите коллегу по email выше.");
  });

  it.each([
    { email: "пользователь@пример.рф", code: "email_unsupported", message: "Адреса с не-ASCII символами до @ пока не поддерживаются." },
    { email: " User Name@пример.РФ ", code: "email_invalid", message: "Проверьте адрес электронной почты." },
  ])("preserves $email and associates the server's 422 field error", async ({ email, code, message }) => {
    const { writes } = setup(form.element, () => Response.json({ code: "validation_failed", details: { fields: [{ path: "/email", code }] } }, { status: 422 }));
    const input = screen.getByLabelText<HTMLInputElement>(form.label);
    fireEvent.change(input, { target: { value: email } });
    fireEvent.click(screen.getByRole("button", { name: form.button }));
    const error = await screen.findByText(message);
    expect(writes).toHaveLength(1);
    const request = writes[0];
    if (!request) throw new Error("Missing email request");
    const body: unknown = await request.clone().json();
    expect(body).toMatchObject({ email });
    expect(input.value).toBe(email);
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(input.getAttribute("aria-describedby")).toBe(error.id);
    expect(error.id).not.toBe("");
    expect(screen.getByRole("alert").textContent).toBe("Проверьте отмеченные поля.");
  });
});
