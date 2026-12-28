// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { EmailChangeForm } from "@/components/account/profile-forms";
import { SessionsSection } from "@/components/account/security-lists";
import { AuthField, AuthFrame } from "@/components/auth/ui";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { sessionDeviceLabel } from "@/lib/session/device-label";

import { mockSession } from "../../fixtures/dto/session";

const navigation = vi.hoisted(() => ({ pathname: "/login" }));
vi.mock("next/navigation", () => ({ usePathname: () => navigation.pathname }));
afterEach(cleanup);

describe("public navigation", () => {
  it("takes the public palette", () => {
    render(<AuthFrame title="Доступ"><p>Содержимое</p></AuthFrame>);
    expect(screen.getByRole("main").closest(".public-surface")).not.toBeNull();
  });

  it.each(["/login", "/register", "/recovery", "/recover", "/invite", "/confirm-email", "/confirm-email-change"])("has no link to the current %s page", (pathname) => {
    navigation.pathname = pathname;
    render(<AuthFrame title="Доступ"><p>Содержимое</p></AuthFrame>);
    const nav = screen.getByRole("navigation", { name: "Доступ к аккаунту" });
    const links = within(nav).getAllByRole("link").map((link) => link.getAttribute("href"));
    expect(links).not.toContain(pathname);
    expect(links).toEqual(["/login", "/register", "/recovery"].filter((target) => target !== pathname));
  });
});

function setup(children: ReactNode) {
  const fetcher = vi.fn((request: Request) => Promise.resolve(request.method === "GET"
    ? Response.json({ items: [{ id: "ses_test", device_label: "Unknown · Unknown", created_at: "2026-11-14T00:00:00Z", last_active_on: "2026-11-14", current: true }] })
    : new Response(null, { status: 204 })));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  return fetcher;
}

describe("password field", () => {
  it("shows and hides the typed text from a button that never submits the form", () => {
    const submit = vi.fn((event: { preventDefault: () => void }) => event.preventDefault());
    render(<form onSubmit={submit}><AuthField label="Пароль" name="password" type="password" defaultValue="длинная фраза" /></form>);
    const field = screen.getByLabelText<HTMLInputElement>("Пароль");
    const toggle = screen.getByRole("button", { name: "Показать пароль: Пароль" });
    expect(toggle.getAttribute("type")).toBe("button");
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(toggle.textContent).toBe("Показать");
    expect(field.type).toBe("password");
    fireEvent.click(toggle);
    expect(field.type).toBe("text");
    expect(field.value).toBe("длинная фраза");
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(toggle.textContent).toBe("Скрыть");
    expect(screen.getByRole("button", { name: "Показать пароль: Пароль" })).toBe(toggle);
    expect(submit).not.toHaveBeenCalled();
    fireEvent.click(toggle);
    expect(field.type).toBe("password");
  });

  it("names each toggle after its field when a form has two", () => {
    render(<form><AuthField label="Новый пароль" type="password" /><AuthField label="Повторите пароль" type="password" /></form>);
    expect(screen.getByRole("button", { name: "Показать пароль: Новый пароль" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Показать пароль: Повторите пароль" })).toBeTruthy();
  });

  it("adds no toggle to other fields", () => {
    render(<AuthField label="Email" name="email" type="email" />);
    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("session device labels", () => {
  it.each([
    ["Unknown · Unknown", "Браузер не определён · ОС не определена"],
    ["Firefox · Unknown", "Firefox · ОС не определена"],
    ["Unknown · macOS", "Браузер не определён · macOS"],
    ["Firefox · macOS", "Firefox · macOS"],
  ])("presents %s as %s", (raw, expected) => expect(sessionDeviceLabel(raw)).toBe(expected));

  it("uses the translated label in the visible session and its revoke action", async () => {
    setup(<SessionsSection userId="usr_test" />);
    await screen.findByText("Браузер не определён · ОС не определена · Это устройство");
    expect(screen.getByRole("button", { name: "Завершить сессию: Браузер не определён · ОС не определена, это устройство" })).toBeTruthy();
    expect(screen.queryByText(/Unknown/)).toBeNull();
  });
});

it("explains and preserves the email cancellation action as a separate button", async () => {
  const fetcher = setup(<EmailChangeForm user={{ ...mockSession.user, email_change_pending: true }} onChanged={() => Promise.resolve()} />);
  const explanation = screen.getByText("Если вы запросили смену по ошибке, отмените её — ссылка из письма перестанет работать");
  const cancel = screen.getByRole("button", { name: "Отменить смену email" });
  expect(cancel.getAttribute("type")).toBe("button");
  expect(cancel.getAttribute("aria-describedby")).toBe(explanation.id);
  fireEvent.click(cancel);
  await screen.findByText("Смена email отменена. Прежние ссылки больше не действуют.");
  expect(fetcher.mock.calls[0]?.[0].method).toBe("DELETE");
});
