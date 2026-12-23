// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ActionFeedback, QueryState } from "@/components/management/ui";
import { StepUpProvider } from "@/lib/actions/step-up";
import { useAction } from "@/lib/actions/use-action";
import { createApiClient } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(() => { cleanup(); vi.useRealTimers(); });

function setup(children: ReactNode) {
  const fetcher = vi.fn(() => Promise.resolve(Response.json({ reauth_at: "2026-11-14T12:00:00Z", valid_until: "2026-11-14T12:10:00Z" })));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  return { fetcher, services, queryClient };
}

function Form({ operation }: { readonly operation: () => Promise<void> }) {
  const action = useAction();
  return <form onSubmit={(event) => { event.preventDefault(); void action.run(operation); }}><button disabled={action.pending || action.remaining > 0}>Сохранить</button><ActionFeedback action={action} /></form>;
}

describe("mutation boundary", () => {
  it("ignores duplicate submits before the render and keeps secrets out of mutation cache", async () => {
    let finish: () => void = () => undefined;
    const operation = vi.fn(() => new Promise<void>((resolve) => { finish = resolve; }));
    const { queryClient } = setup(<Form operation={operation} />);
    const form = screen.getByRole("button", { name: "Сохранить" }).closest("form");
    if (!form) throw new Error("Form missing");
    fireEvent.submit(form); fireEvent.submit(form);
    expect(operation).toHaveBeenCalledTimes(1); expect(queryClient.getMutationCache().getAll()).toHaveLength(0);
    await act(async () => { finish(); await Promise.resolve(); });
  });
  it("reauthenticates once, then waits for an explicit repeat of the original action", async () => {
    const operation = vi.fn().mockRejectedValueOnce(new ApiError(403, "reauth_required", "reauth")).mockResolvedValueOnce(undefined);
    const { fetcher } = setup(<Form operation={operation} />);
    fireEvent.click(screen.getByRole("button", { name: "Сохранить" }));
    await screen.findByRole("dialog");
    fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
    expect(operation).toHaveBeenCalledTimes(1); expect(fetcher).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    await waitFor(() => expect(operation).toHaveBeenCalledTimes(2));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
  it("the password dialog opens with focus in the password field, not on «Закрыть»", async () => {
    const operation = vi.fn().mockRejectedValueOnce(new ApiError(403, "reauth_required", "reauth"));
    setup(<Form operation={operation} />);
    fireEvent.click(screen.getByRole("button", { name: "Сохранить" }));
    await screen.findByRole("dialog");
    expect(document.activeElement).toBe(screen.getByLabelText("Пароль"));
  });
  it("cancelling a challenge never retries the mutation", async () => {
    const operation = vi.fn(() => Promise.reject(new ApiError(403, "reauth_required", "reauth")));
    setup(<Form operation={operation} />);
    fireEvent.click(screen.getByRole("button", { name: "Сохранить" })); await screen.findByRole("dialog");
    fireEvent.click(screen.getByRole("button", { name: "Закрыть диалог" }));
    expect(operation).toHaveBeenCalledTimes(1); expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByRole("button", { name: "Сохранить" }).hasAttribute("disabled")).toBe(false);
  });
  it("keeps a renewed challenge open and requires another explicit repeat", async () => {
    const operation = vi.fn()
      .mockRejectedValueOnce(new ApiError(403, "reauth_required", "reauth"))
      .mockRejectedValueOnce(new ApiError(403, "reauth_required", "reauth"))
      .mockResolvedValueOnce(undefined);
    const { services } = setup(<Form operation={operation} />);
    fireEvent.click(screen.getByRole("button", { name: "Сохранить" }));
    await screen.findByRole("dialog");
    fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Повторить" })); await Promise.resolve(); });
    expect(screen.queryByRole("dialog")).not.toBeNull();
    expect(screen.getByLabelText<HTMLInputElement>("Пароль").value).toBe("");
    expect(operation).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "Сохранить" }).hasAttribute("disabled")).toBe(true);
    fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
    expect(operation).toHaveBeenCalledTimes(2);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Повторить" })); await Promise.resolve(); });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(operation).toHaveBeenCalledTimes(3);
    expect(services.loseAccess).not.toHaveBeenCalled();
  });
  it("shows a repeated mutation failure on the original form without repeating it again", async () => {
    const operation = vi.fn()
      .mockRejectedValueOnce(new ApiError(403, "reauth_required", "reauth"))
      .mockRejectedValueOnce(new ApiError(503, "temporarily_unavailable", "unavailable"));
    const { services } = setup(<Form operation={operation} />);
    fireEvent.click(screen.getByRole("button", { name: "Сохранить" }));
    await screen.findByRole("dialog");
    fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Повторить" })); await Promise.resolve(); });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByRole("alert").textContent).toBe("Сервис временно недоступен");
    expect(screen.getByRole("button", { name: "Сохранить" }).hasAttribute("disabled")).toBe(true);
    expect(operation).toHaveBeenCalledTimes(2);
    expect(services.loseAccess).not.toHaveBeenCalled();
  });
  it("cancels after password confirmation and releases the form without retrying", async () => {
    const operation = vi.fn().mockRejectedValueOnce(new ApiError(403, "reauth_required", "reauth")).mockResolvedValueOnce(undefined);
    setup(<Form operation={operation} />);
    fireEvent.click(screen.getByRole("button", { name: "Сохранить" }));
    await screen.findByRole("dialog");
    fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
    fireEvent.click(screen.getByRole("button", { name: "Закрыть диалог" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(operation).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "Сохранить" }).hasAttribute("disabled")).toBe(false);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Сохранить" })); await Promise.resolve(); });
    expect(operation).toHaveBeenCalledTimes(2);
  });
  it("503 blocks mutation for at most sixty seconds and never automatically repeats", async () => {
    vi.useFakeTimers();
    const operation = vi.fn(() => Promise.reject(new ApiError(503, "temporarily_unavailable", "unavailable", { retryAfterMs: 300000 })));
    setup(<Form operation={operation} />);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Сохранить" })); await Promise.resolve(); });
    expect(screen.getByText("Сервис временно недоступен")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Сохранить" }).hasAttribute("disabled")).toBe(true);
    await act(async () => { await vi.advanceTimersByTimeAsync(60000); });
    expect(screen.getByRole("button", { name: "Сохранить" }).hasAttribute("disabled")).toBe(false);
    expect(operation).toHaveBeenCalledTimes(1);
  });
  it("a project-creation 429 retains the server deadline beyond the 503 sixty second cap", async () => {
    vi.useFakeTimers();
    const operation = vi.fn(() => Promise.reject(new ApiError(429, "rate_limited", "limit", { retryAfterMs: 86_400_000 })));
    setup(<Form operation={operation} />);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Сохранить" })); await Promise.resolve(); });
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
    expect(screen.getByRole("button", { name: "Сохранить" }).hasAttribute("disabled")).toBe(true);
    expect(operation).toHaveBeenCalledTimes(1);
  });
});

describe("forbidden is not empty", () => {
  it("renders insufficient_role without the empty call to action", () => {
    const query = { isPending: false, isError: true, error: new ApiError(403, "insufficient_role", "forbidden"), refetch: vi.fn() };
    setup(<QueryState query={query} isEmpty empty={<p>Создать первую запись</p>}>data</QueryState>);
    expect(screen.getByText("Недостаточно прав")).toBeTruthy(); expect(screen.queryByText("Создать первую запись")).toBeNull();
  });
  it("keeps successful data under a 503 banner, but hides it on insufficient_role", () => {
    const query = { isPending: false, isError: true, error: new ApiError(503, "temporarily_unavailable", "unavailable"), data: { items: [1] }, refetch: vi.fn() };
    const { unmount } = render(<QueryState query={query}><p>Последние данные</p></QueryState>);
    expect(screen.getByText("Последние данные")).toBeTruthy(); expect(screen.getByText("Сервис временно недоступен")).toBeTruthy();
    unmount();
    render(<QueryState query={{ ...query, error: new ApiError(403, "insufficient_role", "forbidden") }}><p>Последние данные</p></QueryState>);
    expect(screen.queryByText("Последние данные")).toBeNull(); expect(screen.getByText("Недостаточно прав")).toBeTruthy();
  });
});
