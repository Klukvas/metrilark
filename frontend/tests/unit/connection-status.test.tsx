// @vitest-environment jsdom
import {
  onlineManager,
  QueryClient,
  QueryClientProvider,
  useQuery,
} from "@tanstack/react-query";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ConnectionStatus } from "@/components/integration/connection-status";
import type { DataQuery } from "@/components/reports/data-block";
import { LifecycleGate } from "@/components/reports/lifecycle-gate";
import { createApiClient, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import {
  NEXT_STEP_TEXT,
  REASON_TEXT,
  STATUS_TEXT,
} from "@/lib/integration/diagnostics-text";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectScope } from "@/lib/query/keys";
import { useDiagnostics } from "@/lib/queries";
import type { Diagnostics } from "@/lib/reports/types";
import { formatDateTime } from "@/lib/time/format";
import {
  createServices,
  ServicesContext,
  type AppServices,
} from "@/lib/services";
import { handleAccessLoss } from "@/lib/session/access-loss";
import type * as AccessLoss from "@/lib/session/access-loss";

import { diagnostics } from "../../fixtures/dto/diagnostics";
import { tokenReplaced } from "../../fixtures/dto/diagnostics-token-reasons";
import { allErrorCases, type ErrorCase } from "../../fixtures/dto/errors";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

vi.mock("@/lib/session/access-loss", async (importOriginal) => ({
  ...(await importOriginal<typeof AccessLoss>()),
  handleAccessLoss: vi.fn(() => Promise.resolve()),
}));

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  onlineManager.setOnline(true);
});

const ORGANIZATION = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const SCOPE: ProjectScope = {
  organizationId: ORGANIZATION,
  projectId: PROJECT,
  environment: "production",
};
const DIAGNOSTICS_PATH = `/api/v1/orgs/${ORGANIZATION}/projects/${PROJECT}/diagnostics`;
const TIMEZONE = "Asia/Tokyo";
const POLLING = { stopped: false, restart: vi.fn() };

const caseOf = (id: string): Diagnostics => {
  const found = diagnostics.cases.find((item) => item.id === id)?.response;
  if (!found) throw new Error(`Missing diagnostics fixture ${id}`);
  return found;
};
const errorCaseOf = (id: string): ErrorCase => {
  const found = allErrorCases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing error fixture ${id}`);
  return found;
};

/** The same path as a real answer: openapi-fetch result → `unwrap` → ApiError. */
function apiErrorOf(item: ErrorCase): ApiError {
  try {
    unwrap({
      error: item.response,
      response: new Response(null, {
        status: item.status,
        headers: item.headers,
      }),
    });
  } catch (error) {
    if (error instanceof ApiError) return error;
    throw error;
  }
  throw new Error(`${item.id} did not fail`);
}

function queryOf(
  state: Partial<DataQuery<Diagnostics>>,
): DataQuery<Diagnostics> {
  return {
    data: undefined,
    error: null,
    isError: false,
    isFetching: false,
    isPlaceholderData: false,
    errorUpdatedAt: 0,
    refetch: vi.fn(() => Promise.resolve()),
    ...state,
  };
}

const renderStatus = (data: Diagnostics) =>
  render(
    <ConnectionStatus
      query={queryOf({ data })}
      polling={POLLING}
      timezone={TIMEZONE}
    />,
  );
/** The status is the block's first heading; the times and counters follow it. */
const statusHeading = (): HTMLElement => {
  const [first] = screen.getAllByRole("heading", { level: 2 });
  if (!first) throw new Error("No status heading");
  return first;
};

describe("every diagnostics case of the contract", () => {
  const cases = [
    ...diagnostics.cases.map((item) => [item.id, item.response] as const),
    ["local-token-replaced", tokenReplaced] as const,
  ];

  it.each(cases)(
    "%s: the status in words, its reason and next steps in the answer's order",
    (_id, response) => {
      const { container } = renderStatus(response);
      expect(statusHeading().textContent).toBe(
        STATUS_TEXT[response.status].title,
      );
      expect(
        screen.getByText(STATUS_TEXT[response.status].description),
      ).toBeTruthy();
      if (response.reason_code) {
        const reason = screen.getAllByText(
          REASON_TEXT[response.reason_code],
        )[0] as HTMLElement;
        const code = within(reason.parentElement ?? container).getByText(
          response.reason_code,
        );
        expect(code.closest("code")).not.toBeNull();
        expect(
          reason.compareDocumentPosition(code) &
            Node.DOCUMENT_POSITION_FOLLOWING,
        ).toBeTruthy();
      } else {
        expect(screen.queryByText(/Причина/)).toBeNull();
      }
      const steps = screen.queryByRole("list", { name: "Что сделать" });
      expect(
        steps === null
          ? []
          : within(steps)
              .getAllByRole("listitem")
              .map((item) => item.textContent),
      ).toEqual(response.next_steps.map((step) => NEXT_STEP_TEXT[step]));
    },
  );
});

describe("tone", () => {
  it.each([
    "diag-no-traffic",
    "diag-no-traffic-after-check",
    "diag-not-checked",
    "diag-check-unavailable",
  ])("%s is neutral: no error or warning look, no alert", (id) => {
    const { container } = renderStatus(caseOf(id));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(
      container.querySelector("[class*='danger'], [class*='warning']"),
    ).toBeNull();
    expect(statusHeading().className).not.toMatch(/positive/);
  });

  it("accepted is a success, rejected and processing_delayed warn", () => {
    renderStatus(caseOf("diag-accepted-with-active-checks"));
    expect(statusHeading().className).toMatch(/text-positive/);
    cleanup();
    renderStatus(caseOf("diag-rejected-browser"));
    expect(statusHeading().className).toMatch(/text-warning/);
    cleanup();
    renderStatus(caseOf("diag-processing-delayed"));
    expect(statusHeading().className).toMatch(/text-warning/);
  });
});

describe("details", () => {
  it("shows the times in the project timezone and the 24-hour counters with their keys as data, leaving the active checks to the check block", () => {
    const response = caseOf("diag-accepted-with-active-checks");
    renderStatus(response);
    const format = (value: string) => formatDateTime(value, TIMEZONE);
    // The minute is the finest the screen shows now, so the check and the last event may read alike.
    expect(
      screen.getAllByText(plain(format(response.last_accepted_at ?? ""))).length,
    ).toBeGreaterThan(0);
    expect(screen.getByText(TIMEZONE, { exact: false })).toBeTruthy();
    expect(screen.queryByText(/ждём событие/)).toBeNull();
    expect(screen.getByText("hostname_not_allowed").tagName).toBe("BDI");
    expect(screen.getByText("email_in_url").tagName).toBe("BDI");
    expect(screen.getByText("41")).toBeTruthy();
  });

  it("says a rejection and a redaction in words, keeping the raw code as a monospace hint", () => {
    renderStatus(caseOf("diag-accepted-with-active-checks"));
    const rejected = screen
      .getByText("hostname_not_allowed")
      .closest("li") as HTMLElement;
    expect(
      within(rejected).getByText(REASON_TEXT.hostname_not_allowed),
    ).toBeTruthy();
    expect(
      screen.getByText("hostname_not_allowed").closest("code"),
    ).not.toBeNull();
    const redacted = screen
      .getByText("email_in_url")
      .closest("li") as HTMLElement;
    expect(
      within(redacted).getByText(
        "Адрес почты в ссылке страницы заменён на метку.",
      ),
    ).toBeTruthy();
    expect(screen.getByText("Без идентификатора посетителя")).toBeTruthy();
    expect(screen.queryByText("Без visitor")).toBeNull();
  });

  it("check_unavailable reads nothing as known", () => {
    renderStatus(caseOf("diag-check-unavailable"));
    expect(
      screen.getAllByText("Данные недоступны").length,
    ).toBeGreaterThanOrEqual(3);
    expect(screen.queryByText("0")).toBeNull();
  });

  it("has no axe violations", async () => {
    const { container } = renderStatus(caseOf("diag-rejected-hourly-no-check"));
    await expectNoAxeViolations(container);
  });
});

function pollingSetup(answers: () => Diagnostics) {
  const requests: string[] = [];
  const fetcher = vi.fn((request: Request) => {
    requests.push(new URL(request.url).pathname);
    return Promise.resolve(
      new URL(request.url).pathname === DIAGNOSTICS_PATH
        ? Response.json(answers())
        : Response.json({ code: "not_found", message: "x" }, { status: 404 }),
    );
  });
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const services: AppServices = {
    api: createApiClient(fetcher, "https://app.test/api"),
    queryClient,
    epoch: new CacheEpoch(),
    csrfTokenRef: { current: null },
    loseAccess: vi.fn(),
  };
  function Screen() {
    const { query, polling } = useDiagnostics(SCOPE, true);
    return (
      <ConnectionStatus query={query} polling={polling} timezone={TIMEZONE} />
    );
  }
  render(
    <ServicesContext value={services}>
      <QueryClientProvider client={queryClient}>
        <Screen />
      </QueryClientProvider>
    </ServicesContext>,
  );
  return {
    requests: () => requests.filter((path) => path === DIAGNOSTICS_PATH).length,
  };
}

const advance = async (milliseconds: number) => {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(milliseconds);
  });
};

describe("polling on a controlled clock", () => {
  it("no_traffic: polled every 30 s without looking broken, stopped after 10 minutes, «Проверить ещё раз» asks again", async () => {
    vi.useFakeTimers();
    const { requests } = pollingSetup(() => caseOf("diag-no-traffic"));
    await advance(0);
    expect(statusHeading().textContent).toBe(STATUS_TEXT.no_traffic.title);
    expect(requests()).toBe(1);
    await advance(30_000);
    expect(requests()).toBe(2);
    expect(
      screen.queryByRole("button", { name: "Проверить ещё раз" }),
    ).toBeNull();

    await advance(10 * 60_000);
    const stoppedAt = requests();
    expect(
      screen.getByText(
        "Автоматическая проверка остановлена: за 10 минут состояние не менялось.",
      ),
    ).toBeTruthy();
    await advance(5 * 60_000);
    expect(requests()).toBe(stoppedAt);
    expect(screen.queryByRole("alert")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Проверить ещё раз" }));
    await advance(0);
    expect(requests()).toBe(stoppedAt + 1);
    expect(
      screen.queryByRole("button", { name: "Проверить ещё раз" }),
    ).toBeNull();
    await advance(30_000);
    expect(requests()).toBe(stoppedAt + 2);
  });

  it("check_unavailable keeps asking: «Проверка сейчас недоступна» is not a dead end", async () => {
    vi.useFakeTimers();
    const { requests } = pollingSetup(() => caseOf("diag-check-unavailable"));
    await advance(0);
    expect(statusHeading().textContent).toBe("Проверка сейчас недоступна");
    await advance(5 * 30_000);
    expect(requests()).toBe(6);
  });

  it("an active check is polled every 5 s", async () => {
    vi.useFakeTimers();
    const { requests } = pollingSetup(() =>
      caseOf("diag-accepted-with-active-checks"),
    );
    await advance(0);
    await advance(15_000);
    expect(requests()).toBe(4);
  });
});

describe("shared states (DataBlock)", () => {
  const failed = (id: string) =>
    queryOf({
      isError: true,
      error: apiErrorOf(errorCaseOf(id)),
      errorUpdatedAt: Date.now(),
    });

  it("Загрузка: a skeleton, no status", () => {
    render(
      <ConnectionStatus
        query={queryOf({})}
        polling={POLLING}
        timezone={TIMEZONE}
      />,
    );
    expect(
      screen.getByRole("status", { name: "Загрузка диагностики" }),
    ).toBeTruthy();
    expect(screen.queryByRole("heading", { level: 2 })).toBeNull();
  });

  it.each([
    ["err-diagnostics-restoring", "Отчёты восстанавливаются после сбоя"],
    ["err-diagnostics-unavailable", "Временно недоступно"],
    ["err-diagnostics-internal-error", "Ошибка сервера"],
  ])("%s says what happened instead of a status", (id, text) => {
    vi.useFakeTimers();
    const query = failed(id);
    render(
      <ConnectionStatus query={query} polling={POLLING} timezone={TIMEZONE} />,
    );
    expect(screen.getByRole("alert").textContent).toContain(text);
    expect(screen.queryByRole("heading", { level: 2 })).toBeNull();
  });

  it("503 reports_restoring is not asked again before Retry-After", async () => {
    vi.useFakeTimers();
    const query = failed("err-diagnostics-restoring");
    render(
      <ConnectionStatus query={query} polling={POLLING} timezone={TIMEZONE} />,
    );
    const waitMs =
      Number(errorCaseOf("err-diagnostics-restoring").headers["Retry-After"]) *
      1_000;
    await advance(waitMs - 1);
    expect(query.refetch).not.toHaveBeenCalled();
    await advance(1);
    expect(query.refetch).toHaveBeenCalledTimes(1);
  });

  it("Офлайн: «Не удалось загрузить данные.» with a repeat, never a status", () => {
    onlineManager.setOnline(false);
    render(
      <ConnectionStatus
        query={queryOf({
          isError: true,
          error: new TypeError("Failed to fetch"),
          errorUpdatedAt: Date.now(),
        })}
        polling={POLLING}
        timezone={TIMEZONE}
      />,
    );
    expect(screen.getByText("Не удалось загрузить данные.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Повторить" })).toBeTruthy();
    expect(screen.queryByRole("heading", { level: 2 })).toBeNull();
  });

  it("409 project_deleting closes the lifecycle gate", async () => {
    const services = createServices(
      vi.fn(() =>
        Promise.resolve(
          Response.json({ code: "not_found", message: "x" }, { status: 404 }),
        ),
      ),
      "https://app.test/api",
    );
    const view = render(
      <ServicesContext value={services}>
        <QueryClientProvider client={services.queryClient}>
          <LifecycleGate organizationId={ORGANIZATION} projectId={PROJECT}>
            <div data-testid="inside">
              <ConnectionStatus
                query={failed("err-diagnostics-project-deleting")}
                polling={POLLING}
                timezone={TIMEZONE}
              />
            </div>
          </LifecycleGate>
        </QueryClientProvider>
      </ServicesContext>,
    );
    await act(async () => {
      await Promise.resolve();
    });
    expect(view.queryByTestId("inside")).toBeNull();
    services.queryClient.clear();
  });

  it("Не участник: 403 not_member goes to the access-loss path and draws nothing", async () => {
    const services = createServices(vi.fn(), "https://app.test/api");
    const failure = apiErrorOf(errorCaseOf("err-diagnostics-not-member"));
    function NotMember() {
      const query = useQuery<Diagnostics>({
        queryKey: ["diagnostics", "not-member"],
        queryFn: () => Promise.reject(failure),
        retry: false,
      });
      return (
        <div data-testid="block">
          <ConnectionStatus
            query={query}
            polling={POLLING}
            timezone={TIMEZONE}
          />
          {query.isError ? <span>failed</span> : null}
        </div>
      );
    }
    const wrap = (children: ReactNode) => (
      <QueryClientProvider client={services.queryClient}>
        {children}
      </QueryClientProvider>
    );
    render(wrap(<NotMember />));
    await screen.findByText("failed");
    expect(handleAccessLoss).toHaveBeenCalledWith(
      "not_member",
      expect.anything(),
      { fromOtherTab: false },
    );
    expect(screen.getByTestId("block").textContent).toBe("failed");
    services.queryClient.clear();
  });
});
