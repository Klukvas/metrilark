// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { StrictMode, type ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { PasswordForm } from "@/components/account/profile-forms";
import { SignInMethodsSection } from "@/components/account/sign-in-methods";
import { GoogleCallback } from "@/components/auth/google-callback";
import { GoogleSignIn } from "@/components/auth/google-sign-in";
import { StepUpProvider } from "@/lib/actions/step-up";
import { useAction } from "@/lib/actions/use-action";
import { createApiClient, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { takeGoogleAnswer } from "@/lib/auth/google-answer";
import { GMAIL_RELINK_TEXT, googleErrorText } from "@/lib/auth/google-texts";
import { useSignInMethods, type SignInMethods } from "@/lib/auth/sign-in-methods";
import { CacheEpoch } from "@/lib/query/epoch";
import { isTokenPage } from "@/lib/security/routes";
import { ServicesContext, useServices, type AppServices } from "@/lib/services";
import { safeReturnPath } from "@/lib/session/return-address";

HTMLDialogElement.prototype.showModal = function showModal() { this.setAttribute("open", ""); };
HTMLDialogElement.prototype.close = function close() { this.removeAttribute("open"); };

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

interface Sent { readonly route: string; readonly body: unknown }
type Answers = Readonly<Record<string, () => Response>>;

const LINKED: SignInMethods = { password: true, google: { connected_at: "2026-11-14T10:00:00Z" }, google_available: true, step_up: "password" };
const failureOf = (status: number, code: string) => () => Response.json({ code, message: "refused" }, { status });
const json = (body: unknown) => () => Response.json(body);

function setup(children: ReactNode, answers: Answers, session?: unknown) {
  const sent: Sent[] = [];
  const fetcher = async (request: Request) => {
    const route = `${request.method} ${new URL(request.url).pathname.replace(/^\/api/, "")}`;
    sent.push({ route, body: request.body === null ? null : await request.json() });
    return answers[route]?.() ?? failureOf(404, "not_found")();
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  if (session !== undefined) queryClient.setQueryDefaults(["session"], { gcTime: Infinity });
  if (session !== undefined) queryClient.setQueryData(["session"], session);
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  return { sent, routes: () => sent.map((item) => item.route) };
}

/** The page's address as the browser would have it, with navigation recorded. */
function stubLocation(search: string) {
  const location = { pathname: "/auth/google/callback", search, origin: "https://app.test", assign: vi.fn(), replace: vi.fn() };
  const history = { state: null, replaceState: vi.fn() };
  Object.defineProperty(window, "location", { configurable: true, value: location });
  vi.spyOn(window.history, "replaceState").mockImplementation(history.replaceState);
  return { ...location, replaceState: history.replaceState };
}

function Section() {
  const query = useSignInMethods("usr_test");
  return <SignInMethodsSection query={query} onChanged={async () => { await query.refetch(); }} />;
}

describe("Google button", () => {
  const BUTTON = { name: "Продолжить с Google" };

  it("draws nothing while the server says the sign-in is off", async () => {
    const { sent } = setup(<GoogleSignIn />, { "GET /auth/methods": json({ google: false }) });
    await waitFor(() => expect(sent).toHaveLength(1));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(screen.queryByRole("button", BUTTON)).toBeNull();
    expect(document.body.textContent).toBe("");
  });

  it("starts a sign-in and leaves for the address the server gave", async () => {
    const location = stubLocation("?next=%2Faccount");
    const { sent } = setup(<GoogleSignIn />, {
      "GET /auth/methods": json({ google: true }),
      "POST /auth/google/start": json({ authorization_url: "https://accounts.google.com/o/oauth2/v2/auth?x=1" }),
    });
    fireEvent.click(await screen.findByRole("button", BUTTON));
    await waitFor(() => expect(location.assign).toHaveBeenCalledWith("https://accounts.google.com/o/oauth2/v2/auth?x=1"));
    expect(sent.at(-1)).toEqual({ route: "POST /auth/google/start", body: { intent: "sign_in", return_to: "/account" } });
  });
});

describe("account sign-in methods", () => {
  const DISCONNECT = { name: "Отключить Google" };

  it("is absent while the sign-in is off and nothing is connected", async () => {
    const { sent } = setup(<Section />, { "GET /me/sign-in-methods": json({ password: true, google: null, google_available: false, step_up: "password" }) });
    await waitFor(() => expect(sent).toHaveLength(1));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(document.body.textContent).toBe("");
  });

  it("disconnects and then offers to connect again, with the gmail notice beside the button", async () => {
    let current = LINKED;
    const { routes } = setup(<Section />, {
      "GET /me/sign-in-methods": () => Response.json(current),
      "DELETE /me/google": () => { current = { ...LINKED, google: null }; return new Response(null, { status: 204 }); },
    });
    const button = await screen.findByRole("button", DISCONNECT);
    expect(screen.getByText(GMAIL_RELINK_TEXT)).toBeTruthy();
    fireEvent.click(button);
    expect(await screen.findByRole("button", { name: "Подключить Google" })).toBeTruthy();
    expect(screen.getByText("Google отключён")).toBeTruthy();
    expect(routes()).toContain("DELETE /me/google");
  });

  it("does not offer to disconnect an account without a password", async () => {
    setup(<Section />, { "GET /me/sign-in-methods": json({ ...LINKED, password: false, step_up: "google" }) });
    expect((await screen.findByRole<HTMLButtonElement>("button", DISCONNECT)).disabled).toBe(true);
  });
});

describe("password change with Google connected", () => {
  const change = async (keep: boolean, methods: SignInMethods | undefined) => {
    const { sent } = setup(<PasswordForm methods={methods} onChanged={async () => {}} />, { "POST /me/password": () => new Response(null, { status: 204 }) });
    for (const label of ["Новый пароль", "Повторите пароль"]) fireEvent.change(screen.getByLabelText(label), { target: { value: "a long passphrase here" } });
    if (keep) fireEvent.click(screen.getByLabelText("Оставить вход через Google"));
    fireEvent.click(screen.getByRole("button", { name: "Сменить пароль" }));
    await screen.findByText("Пароль изменён");
    return sent[0]?.body;
  };

  it("drops Google unless asked to keep it", async () => {
    expect(await change(false, LINKED)).toEqual({ new_password: "a long passphrase here" });
  });

  it("sends keep_google when asked", async () => {
    expect(await change(true, LINKED)).toEqual({ new_password: "a long passphrase here", keep_google: true });
  });

  it("says nothing about Google when none is connected", async () => {
    await change(false, undefined);
    expect(screen.queryByLabelText("Оставить вход через Google")).toBeNull();
  });
});

describe("step-up of an account without a password", () => {
  function Sensitive() {
    const { api } = useServices();
    const action = useAction();
    return <button type="button" onClick={() => void action.run(async () => { unwrap(await api.DELETE("/me")); })}>Удалить</button>;
  }

  it("goes through Google and comes back to the same page", async () => {
    const location = stubLocation("?tab=1");
    const { sent } = setup(<Sensitive />, {
      "DELETE /me": failureOf(403, "reauth_required"),
      "GET /me/sign-in-methods": json({ ...LINKED, password: false, step_up: "google" }),
      "POST /auth/google/start": json({ authorization_url: "https://accounts.google.com/x" }),
    }, {});
    fireEvent.click(screen.getByRole("button", { name: "Удалить" }));
    fireEvent.click(await screen.findByRole("button", { name: "Подтвердить через Google" }));
    await waitFor(() => expect(location.assign).toHaveBeenCalled());
    expect(sent.at(-1)?.body).toEqual({ intent: "step_up", return_to: "/auth/google/callback?tab=1" });
    expect(screen.queryByLabelText("Пароль")).toBeNull();
  });
});

describe("Google callback page", () => {
  const complete = (answers: Answers, search = "?code=c1&state=s1") => {
    const location = stubLocation(search);
    return { location, ...setup(<StrictMode><GoogleCallback /></StrictMode>, answers) };
  };

  it("cleans the address, posts once and enters the cabinet", async () => {
    const { location, sent } = complete({ "POST /auth/google/complete": json({ outcome: "signed_in", return_to: "/account", session: { csrf_token: "t" } }) });
    await waitFor(() => expect(location.replace).toHaveBeenCalledWith("https://app.test/account"));
    expect(location.replaceState).toHaveBeenCalledWith(null, "", "/auth/google/callback");
    expect(sent).toEqual([{ route: "POST /auth/google/complete", body: { code: "c1", state: "s1" } }]);
  });

  it("says where to connect Google after a confirmation letter", async () => {
    complete({ "POST /auth/google/complete": json({ outcome: "confirmation_sent", return_to: "/" }) });
    expect(await screen.findByText(/подключите Google в разделе «Аккаунт»/)).toBeTruthy();
  });

  it.each([
    [422, "google_sign_in_failed", /Начните вход заново/],
    [409, "google_account_conflict", /Войдите с паролем или восстановите доступ/],
    [503, "temporarily_unavailable", /сейчас недоступен/],
  ])("explains a %i %s", async (status, code, text) => {
    complete({ "POST /auth/google/complete": failureOf(status, code) });
    expect(await screen.findByText(text)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Вернуться ко входу" })).toBeTruthy();
  });

  it.each([["?error=access_denied&state=s1", "Вход через Google отменён."], ["", "Этот вход уже завершён или устарел. Начните заново."]])("sends nothing for %j", async (search, text) => {
    const { sent } = complete({}, search);
    expect(await screen.findByText(text)).toBeTruthy();
    expect(sent).toEqual([]);
  });
});

describe("Google helpers", () => {
  const answer = (search: string) => takeGoogleAnswer({ pathname: "/auth/google/callback", search }, { state: null, replaceState: vi.fn() });

  it("refuses repeated or empty parameters", () => {
    expect(answer("?code=a&code=b&state=s")).toEqual({ kind: "missing" });
    expect(answer("?code=&state=s")).toEqual({ kind: "missing" });
  });

  it("maps the contract codes and leaves the rest to the shared texts", () => {
    for (const code of ["google_sign_in_failed", "google_account_conflict", "password_required", "not_found", "temporarily_unavailable"] as const) {
      expect(googleErrorText(new ApiError(409, code, "refused")), code).toBeTruthy();
    }
    expect(googleErrorText(new ApiError(429, "rate_limited", "refused"))).toBeUndefined();
    expect(googleErrorText(new Error("offline"))).toBeUndefined();
  });

  it("keeps the callback out of referrers and return addresses", () => {
    expect(isTokenPage("/auth/google/callback")).toBe(true);
    expect(safeReturnPath("/auth/google/callback?code=x")).toBe("/");
  });
});
