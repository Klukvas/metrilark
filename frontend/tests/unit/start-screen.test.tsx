// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useSyncExternalStore, type ComponentProps } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { StartScreen } from "@/components/start/start-screen";
import { StepUpProvider } from "@/lib/actions/step-up";
import type { BaseFetch } from "@/lib/api/csrf-fetch";
import { createServices, ServicesContext } from "@/lib/services";

import { mockSession } from "../../fixtures/dto/session";

/** A router over jsdom's own history: the tests read the real address. */
const navigation = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  const changed = () => { for (const listener of listeners) listener(); };
  return {
    changed,
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    router: { replace: vi.fn((path: string) => window.history.replaceState(null, "", path)) },
  };
});
vi.mock("next/navigation", () => ({
  useRouter: () => navigation.router,
  usePathname: () => useSyncExternalStore(navigation.subscribe, () => window.location.pathname),
}));

// Outside the bundler `next/link` is the Pages Router's link, which knows no `onNavigate`: this one keeps that part of the contract.
vi.mock("next/link", () => ({
  default: ({ onNavigate, href, className, ref, children }: ComponentProps<"a"> & { onNavigate?: (event: { preventDefault: () => void }) => void }) =>
    <a href={href} className={className} ref={ref} onClick={(event) => { event.preventDefault(); onNavigate?.({ preventDefault: () => undefined }); }}>{children}</a>,
}));

const scrolledTo: string[] = [];
const signedOut = () => Promise.resolve(Response.json({ code: "unauthorized" }, { status: 401 }));

beforeEach(() => {
  // jsdom has no top layer; the browser's own focus containment is checked in e2e/start.spec.ts.
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
  // jsdom does not lay out, so it has nothing to scroll.
  scrolledTo.length = 0;
  Element.prototype.scrollIntoView = function () { scrolledTo.push(this.id); };
  vi.spyOn(window, "scrollTo").mockImplementation(() => undefined);
  window.addEventListener("popstate", navigation.changed);
  // The App Router follows the History API: a changed address reaches `usePathname`.
  for (const method of ["pushState", "replaceState"] as const) {
    const original = window.history[method].bind(window.history);
    vi.spyOn(window.history, method).mockImplementation((...entry) => { original(...entry); navigation.changed(); });
  }
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  window.removeEventListener("popstate", navigation.changed);
  window.history.replaceState(null, "", "/");
});

function open(path: string, fetcher: BaseFetch = signedOut, { hasSessionCookie = false } = {}) {
  window.history.replaceState(null, "", path);
  // The dialog asks, without a session, whether the Google sign-in is on.
  const fetchSpy = vi.fn((request: Request) => new URL(request.url).pathname === "/api/auth/methods"
    ? Promise.resolve(Response.json({ google: false }))
    : fetcher(request));
  const services = { ...createServices(fetchSpy, "https://app.test/api"), loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}><StepUpProvider><StartScreen hasSessionCookie={hasSessionCookie} /></StepUpProvider></QueryClientProvider></ServicesContext>);
  return { fetchSpy, services };
}

const address = () => `${window.location.pathname}${window.location.search}`;
const selectedTab = () => screen.getByRole("tab", { selected: true }).textContent;
const HEADLINE = "Аналитика сайтов и событий внутри приложений";

describe("deep links", () => {
  it.each([["/login", "Вход", "Пароль"], ["/register", "Регистрация", "Email"]])("%s opens the dialog on «%s» without reading the session", async (path, tab, field) => {
    const { fetchSpy } = open(path);
    const dialog = screen.getByRole("dialog", { name: tab });
    expect(selectedTab()).toBe(tab);
    expect(within(dialog).getByLabelText(field)).toBeTruthy();
    expect(document.activeElement).toBe(within(dialog).getByLabelText("Email"));
    expect(screen.getByText(HEADLINE).closest("[inert]")).not.toBeNull();
    await waitFor(() => expect(fetchSpy).toHaveBeenCalled());
    expect(fetchSpy.mock.calls.map(([request]) => new URL(request.url).pathname)).toEqual(["/api/auth/methods"]);
  });

  it("closing goes to `/`, uncovers the page at once and focuses the link to the same dialog", async () => {
    open("/login?next=%2Faccount");
    fireEvent.click(screen.getByRole("button", { name: "Закрыть" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(address()).toBe("/");
    expect(screen.queryByRole("status", { name: "Открываем организацию" })).toBeNull();
    const heading = screen.getByRole("heading", { level: 1, name: HEADLINE });
    expect(heading.closest("[inert]")).toBeNull();
    expect(document.activeElement).toBe(screen.getAllByRole("link", { name: "Войти" })[0]);
  });
});

describe("tabs", () => {
  it("change the address in place and keep the query", async () => {
    open("/login?next=%2Faccount");
    const length = window.history.length;
    fireEvent.click(screen.getByRole("tab", { name: "Регистрация" }));
    await waitFor(() => expect(selectedTab()).toBe("Регистрация"));
    expect(address()).toBe("/register?next=%2Faccount");
    expect(screen.queryByLabelText("Пароль")).toBeNull();
    expect(window.history.length).toBe(length);
  });

  it("follow the arrow keys, with one tab stop", async () => {
    open("/login");
    fireEvent.keyDown(screen.getByRole("tab", { name: "Вход" }), { key: "ArrowRight" });
    await waitFor(() => expect(selectedTab()).toBe("Регистрация"));
    expect(document.activeElement).toBe(screen.getByRole("tab", { name: "Регистрация" }));
    expect(screen.getAllByRole("tab").map((tab) => tab.tabIndex)).toEqual([-1, 0]);
    fireEvent.keyDown(screen.getByRole("tab", { name: "Регистрация" }), { key: "Home" });
    await waitFor(() => expect(address()).toBe("/login"));
  });
});

describe("the start page", () => {
  it("is shown to a signed-out visitor of `/` without a jump to /login", async () => {
    const { services } = open("/");
    expect(screen.getByRole("status", { name: "Открываем организацию" })).toBeTruthy();
    await screen.findByRole("heading", { level: 1, name: HEADLINE });
    expect(address()).toBe("/");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(services.loseAccess).not.toHaveBeenCalled();
  });

  it("opens the dialog from its link; Escape goes back to `/` and returns the focus", async () => {
    open("/");
    const back = vi.spyOn(window.history, "back");
    const link = (await screen.findAllByRole("link", { name: "Регистрация" }))[0];
    if (!link) throw new Error("Missing link");
    link.focus();
    fireEvent.click(link);
    const dialog = await screen.findByRole("dialog", { name: "Регистрация" });
    expect(address()).toBe("/register");
    // Escape reaches a native dialog as `cancel`.
    fireEvent(dialog, new Event("cancel", { cancelable: true }));
    fireEvent(dialog, new Event("cancel", { cancelable: true }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(address()).toBe("/");
    expect(back).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(link);
  });

  it("closes again when opened right after closing, before the way back has settled the screen", async () => {
    open("/");
    const link = (await screen.findAllByRole("link", { name: "Войти" }))[0];
    if (!link) throw new Error("Missing link");
    const escape = () => fireEvent(screen.getByRole("dialog"), new Event("cancel", { cancelable: true }));
    // A slow way back: the address is `/` again, and the screen has not drawn it when the next click comes.
    vi.spyOn(window.history, "back").mockImplementationOnce(() => {
      act(() => { window.history.replaceState(null, "", "/"); link.click(); });
    });
    fireEvent.click(link);
    escape();
    expect(address()).toBe("/login");
    escape();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(address()).toBe("/");
  });

  it("has its history entry before the dialog is drawn, so Back closes it at any moment", async () => {
    open("/");
    const link = (await screen.findAllByRole("link", { name: "Войти" }))[0];
    if (!link) throw new Error("Missing link");
    const push = vi.spyOn(window.history, "pushState");
    act(() => {
      link.click();
      expect(address()).toBe("/login");
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(push).toHaveBeenCalledTimes(1);
    window.history.back();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(address()).toBe("/");
    expect(screen.getByText(HEADLINE)).toBeTruthy();
  });

  it("adds one history entry for a double click, so one closing is enough", async () => {
    open("/");
    const link = (await screen.findAllByRole("link", { name: "Войти" }))[0];
    if (!link) throw new Error("Missing link");
    const push = vi.spyOn(window.history, "pushState");
    act(() => { link.click(); link.click(); });
    expect(push).toHaveBeenCalledTimes(1);
    fireEvent(screen.getByRole("dialog"), new Event("cancel", { cancelable: true }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(address()).toBe("/");
  });

  it("names the page after the open tab", async () => {
    open("/login");
    expect(document.title).toBe("Вход — Metrilark");
    fireEvent.click(screen.getByRole("tab", { name: "Регистрация" }));
    await waitFor(() => expect(document.title).toBe("Регистрация — Metrilark"));
    fireEvent.click(screen.getByRole("button", { name: "Закрыть" }));
    await waitFor(() => expect(document.title).toBe("Metrilark"));
  });

  it("has a target for every link to a part of it, and one heading of the first level", async () => {
    open("/");
    await screen.findByText(HEADLINE);
    const targets = screen.getAllByRole("link").map((item) => item.getAttribute("href") ?? "").filter((href) => href.startsWith("/#"));
    expect(new Set(targets).size).toBe(5);
    for (const target of targets) expect(document.getElementById(target.slice(2))?.tagName, target).toBe("H2");
    expect(screen.getAllByRole("heading", { level: 1 })).toHaveLength(1);
  });

  it("goes to a part of the page on every click and adds one history entry for it", async () => {
    open("/");
    const link = (await screen.findAllByRole("link", { name: "Отчёты" }))[0];
    if (!link) throw new Error("Missing link");
    const push = vi.spyOn(window.history, "pushState");
    const heading = document.getElementById("reports");
    for (const clicks of [1, 2]) {
      fireEvent.click(link);
      expect(window.location.hash).toBe("#reports");
      expect(scrolledTo).toEqual(Array(clicks).fill("reports"));
      expect(document.activeElement).toBe(heading);
      link.focus();
    }
    expect(push).toHaveBeenCalledTimes(1);
  });

  it("closes on a backdrop click, but not when a selection inside ends there", async () => {
    open("/login");
    const dialog = screen.getByRole("dialog");
    fireEvent.mouseDown(screen.getByLabelText("Email"));
    fireEvent.click(dialog);
    expect(screen.queryByRole("dialog")).not.toBeNull();
    fireEvent.mouseDown(dialog);
    fireEvent.click(dialog);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("redirects a signed-in visitor into the organization and never shows itself", async () => {
    const { fetchSpy } = open("/", () => Promise.resolve(Response.json(mockSession)));
    await waitFor(() => expect(navigation.router.replace).toHaveBeenCalled());
    const organization = mockSession.organizations.find((item) => item.lifecycle_state === "active");
    expect(navigation.router.replace.mock.calls[0]?.[0]).toBe(`/o/${organization?.id ?? ""}/projects`);
    expect(screen.queryByText(HEADLINE)).toBeNull();
    expect(new URL(fetchSpy.mock.calls[0]?.[0].url ?? "").pathname).toBe("/api/session");
  });

  it("offers a retry when the session cannot be read", async () => {
    let isDown = true;
    open("/", () => isDown ? Promise.resolve(Response.json({ code: "internal" }, { status: 500 })) : signedOut());
    await screen.findByRole("alert");
    expect(screen.queryByText(HEADLINE)).toBeNull();
    isDown = false;
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    await screen.findByText(HEADLINE);
  });

  it("treats a 401 as the end of the session in a tab that had one", async () => {
    const services = createServices(signedOut, "https://app.test/api");
    services.queryClient.setQueryData(["session"], mockSession);
    const { sessionPresenceQueryOptions } = await import("@/lib/session/session-presence");
    await expect(services.queryClient.query({ ...sessionPresenceQueryOptions(services.api, services.queryClient), retry: false })).rejects.toMatchObject({ status: 401 });
  });
});

describe("the palette", () => {
  const isPublic = () => document.querySelector(".public-surface") !== null;
  const loading = () => screen.getByRole("status", { name: "Открываем организацию" });

  it.each(["/", "/login"])("is the public one on %s for a visitor, from the first paint", async (path) => {
    open(path);
    expect(isPublic()).toBe(true);
    const heading = await screen.findByText(HEADLINE);
    expect(heading.closest(".public-surface")).not.toBeNull();
  });

  it("stays the cabinet's for a member while the organization opens", async () => {
    let answer: (response: Response) => void = () => undefined;
    open("/", () => new Promise((resolve) => { answer = resolve; }), { hasSessionCookie: true });
    expect(loading()).toBeTruthy();
    expect(isPublic()).toBe(false);
    answer(Response.json(mockSession));
    await waitFor(() => expect(navigation.router.replace).toHaveBeenCalled());
    expect(loading()).toBeTruthy();
    expect(isPublic()).toBe(false);
  });

  it("becomes the public one when the session of the cookie is over", async () => {
    open("/", signedOut, { hasSessionCookie: true });
    expect(isPublic()).toBe(false);
    const heading = await screen.findByText(HEADLINE);
    expect(heading.closest(".public-surface")).not.toBeNull();
  });
});

describe("the forms in the dialog", () => {
  it("login returns to the page named by ?next=, even after a look at the other tab", async () => {
    try {
      open("/login?next=%2Faccount", () => Promise.resolve(Response.json(mockSession)));
      fireEvent.click(screen.getByRole("tab", { name: "Регистрация" }));
      await waitFor(() => expect(selectedTab()).toBe("Регистрация"));
      fireEvent.click(screen.getByRole("tab", { name: "Вход" }));
      fireEvent.change(await screen.findByLabelText("Пароль"), { target: { value: "a valid current password" } });
      fireEvent.change(screen.getByLabelText("Email"), { target: { value: "person@example.com" } });
      // jsdom's `location.assign` cannot be replaced: the form reads this copy instead.
      const assign = vi.fn();
      const { search, origin, pathname } = window.location;
      vi.stubGlobal("window", new Proxy(window, { get: (target, key) => key === "location" ? { search, origin, pathname, assign } : Reflect.get(target, key, target) as unknown }));
      fireEvent.click(screen.getByRole("button", { name: "Войти" }));
      await waitFor(() => expect(assign).toHaveBeenCalledWith(`${origin}/account`));
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("keeps the typed address between the tabs", async () => {
    open("/login");
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "anna@example.com" } });
    fireEvent.click(screen.getByRole("tab", { name: "Регистрация" }));
    await waitFor(() => expect(selectedTab()).toBe("Регистрация"));
    const field = screen.getByLabelText<HTMLInputElement>("Email");
    expect(field.value).toBe("anna@example.com");
    fireEvent.change(field, { target: { value: "boris@example.com" } });
    fireEvent.click(screen.getByRole("tab", { name: "Вход" }));
    await waitFor(() => expect(selectedTab()).toBe("Вход"));
    expect(screen.getByLabelText<HTMLInputElement>("Email").value).toBe("boris@example.com");
  });

  it("registration answers «letter sent» in place of the tabs, repeats to the same address and lets it be changed", async () => {
    const bodies: unknown[] = [];
    open("/register", async (request) => { bodies.push(await request.clone().json()); return new Response(null, { status: 202 }); });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "anna@example.com" } });
    fireEvent.click(screen.getByRole("button", { name: "Зарегистрироваться" }));
    const dialog = await screen.findByRole("dialog", { name: "Проверьте почту" });
    expect(within(dialog).getByText("anna@example.com")).toBeTruthy();
    expect(document.activeElement).toBe(within(dialog).getByRole("heading", { name: "Проверьте почту" }));
    expect(screen.queryByRole("tab")).toBeNull();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Отправить заново" })); await Promise.resolve(); });
    await waitFor(() => expect(bodies).toEqual([{ email: "anna@example.com" }, { email: "anna@example.com" }]));
    const change = screen.getByRole("button", { name: "Изменить адрес" });
    await waitFor(() => expect(change.hasAttribute("disabled")).toBe(false));
    fireEvent.click(change);
    const field = screen.getByLabelText<HTMLInputElement>("Email");
    expect(field.value).toBe("anna@example.com");
    expect(document.activeElement).toBe(field);
    expect(selectedTab()).toBe("Регистрация");
  });
});
