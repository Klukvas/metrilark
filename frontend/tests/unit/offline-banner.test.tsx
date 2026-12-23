// @vitest-environment jsdom
import { onlineManager, QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { OfflineBanner } from "@/components/shell/offline-banner";

afterEach(() => { cleanup(); onlineManager.setOnline(true); });

const setOnline = (isOnline: boolean) => act(async () => { onlineManager.setOnline(isOnline); await Promise.resolve(); });

function Report({ fetchReport }: { readonly fetchReport: () => Promise<string> }) {
  const query = useQuery({ queryKey: ["report"], queryFn: fetchReport });
  return <p>{query.data ?? (query.fetchStatus === "paused" ? "Ждём сеть" : "Загрузка")}</p>;
}

describe("OfflineBanner: «Нет соединения» from react-query's onlineManager only", () => {
  it("renders nothing while online, so the shell's reference pixels stay the same", () => {
    const { container } = render(<OfflineBanner />);
    expect(container.innerHTML).toBe("");
  });

  it("shows «Нет соединения» when the network goes and hides it when it returns", async () => {
    render(<OfflineBanner />);
    await setOnline(false);
    expect(screen.getByRole("status").textContent).toContain("Нет соединения");
    await setOnline(true);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("a query started offline waits and is sent once the network returns", async () => {
    const fetchReport = vi.fn(() => Promise.resolve("Отчёт"));
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    await setOnline(false);
    render(<QueryClientProvider client={client}><OfflineBanner /><Report fetchReport={fetchReport} /></QueryClientProvider>);
    expect(screen.getByText("Ждём сеть").textContent).toBe("Ждём сеть");
    expect(fetchReport).not.toHaveBeenCalled();
    await setOnline(true);
    expect((await screen.findByText("Отчёт")).textContent).toBe("Отчёт");
    expect(fetchReport).toHaveBeenCalledTimes(1);
    expect(screen.queryByText("Нет соединения")).toBeNull();
  });
});
