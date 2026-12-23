// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import timeseriesFixture from "@fixtures/dto/timeseries.json";

import { createApiClient } from "@/lib/api/client";
import { useReport } from "@/lib/reports/report-queries";
import { CacheEpoch, resetClientData } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { ServicesContext, type AppServices } from "@/lib/services";

/**
 * Plan, «Контекст frontend»: answers that arrive in reverse order never mix
 * organizations, projects or environments, and a cleared cache is not
 * refilled by a late answer of the previous generation.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT_A = "prj_01j3tw4000e008000000000051";
const PROJECT_B = "prj_01j3tw4000e008000000000052";
const RANGE = { from: "2026-11-01", to: "2026-11-07" } as const;
const TIMEZONE = "Europe/Kyiv";

interface Pending {
  readonly projectId: string;
  readonly response: Response;
  readonly resolve: () => void;
}

/** A fake API whose answers are released by the test, in any order. */
function controllableApi(queryClient: QueryClient) {
  const pending: Pending[] = [];
  const fetchImpl = (request: Request): Promise<Response> => {
    const projectId =
      /projects\/([^/]+)\//.exec(new URL(request.url).pathname)?.[1] ?? "";
    return new Promise((resolve) => {
      const base = timeseriesFixture.cases[0]?.response;
      const body = {
        ...base,
        scope: {
          organization_id: ORG,
          project_id: projectId,
          environment: "production",
        },
      };
      const response = new Response(JSON.stringify(body), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
      pending.push({
        projectId,
        response,
        resolve: () => resolve(response),
      });
    });
  };
  const isProjectFetching = (projectId: string) =>
    queryClient.isFetching({
      predicate: (query) => query.queryKey.includes(projectId),
    }) > 0;
  const release = async (projectId: string) => {
    // The query starts its request asynchronously; wait until it is pending.
    await vi.waitFor(() => {
      if (!pending.some((item) => item.projectId === projectId)) {
        throw new Error(`No pending request for ${projectId}`);
      }
    });
    const index = pending.findIndex((item) => item.projectId === projectId);
    const [item] = pending.splice(index, 1);
    act(() => item?.resolve());
    // Settled, not a fixed delay: the client has read the body and no query
    // of this project is fetching any more (a fixed 20 ms failed under load).
    await vi.waitFor(() => {
      if (item?.response.bodyUsed !== true || isProjectFetching(projectId)) {
        throw new Error(`The answer for ${projectId} is not settled yet`);
      }
    });
    // react-query notifies observers on a zero-delay timer queued by now.
    await act(async () => {
      await new Promise((tick) => setTimeout(tick, 0));
    });
  };
  return { fetchImpl, pending, release };
}

function setup() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const api = controllableApi(queryClient);
  const services: AppServices = {
    api: createApiClient(api.fetchImpl, "https://app.test/api"),
    queryClient,
    epoch: new CacheEpoch(),
    csrfTokenRef: { current: null },
    loseAccess: vi.fn(),
  };
  const wrapper = ({ children }: { readonly children: ReactNode }) => (
    <ServicesContext value={services}>
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    </ServicesContext>
  );
  return { api, services, queryClient, wrapper };
}

interface ProbeProps {
  readonly projectId: string;
  readonly environment?: "production" | "staging";
  readonly compare?: "none" | "previous_period";
  readonly filters?: readonly string[];
  readonly timezone?: string | null;
}

function Probe({ projectId, environment = "production", compare = "none", filters = [], timezone = TIMEZONE }: ProbeProps) {
  const report = useReport(
    { organizationId: ORG, projectId, environment },
    { operation: "timeseries", params: { range: RANGE, timezone, compare, filters, goal: null, metric: "pageviews", interval: "day" } },
  );
  const shown = report.data === undefined ? "loading" : report.data.scope.project_id;
  return <p data-testid="shown">{report.isPlaceholderData ? `${shown} (updating)` : shown}</p>;
}

afterEach(cleanup);

describe("report cache scope", () => {
  it("shows project B when A's answer arrives after B's", async () => {
    const { api, wrapper } = setup();
    const view = render(<Probe projectId={PROJECT_A} />, { wrapper });
    view.rerender(<Probe projectId={PROJECT_B} />);

    await api.release(PROJECT_B);
    expect(screen.getByTestId("shown").textContent).toBe(PROJECT_B);

    await api.release(PROJECT_A);
    expect(screen.getByTestId("shown").textContent).toBe(PROJECT_B);
  });

  it("hides A's result at once when the project changes", async () => {
    const { api, wrapper } = setup();
    const view = render(<Probe projectId={PROJECT_A} />, { wrapper });
    await api.release(PROJECT_A);
    expect(screen.getByTestId("shown").textContent).toBe(PROJECT_A);

    view.rerender(<Probe projectId={PROJECT_B} />);
    expect(screen.getByTestId("shown").textContent).toBe("loading");
  });

  // react-query already drops the answer of a cancelled, cleared query; the
  // epoch guard (unit-tested in access-loss.test.ts) is the second layer.
  it("keeps a late answer of a cleared generation out of the cache", async () => {
    const { api, services, queryClient, wrapper } = setup();
    render(<Probe projectId={PROJECT_A} />, { wrapper });
    expect(api.pending).toHaveLength(1);

    await act(() => resetClientData(queryClient, services.epoch));
    await api.release(PROJECT_A);

    const key = queryKeys.report(
      { organizationId: ORG, projectId: PROJECT_A, environment: "production" },
      "timeseries",
      {
        ...RANGE,
        timezone: TIMEZONE,
        compare: "none",
        metric: "pageviews",
        interval: "day",
        filters: [],
      },
    );
    expect(queryClient.getQueryData(key)).toBeUndefined();
  });

  it("keeps the previous result, marked as updating, only while a filter changes", async () => {
    const { api, wrapper } = setup();
    const view = render(<Probe projectId={PROJECT_A} />, { wrapper });
    await api.release(PROJECT_A);

    view.rerender(<Probe projectId={PROJECT_A} filters={["path:is:/pricing"]} />);
    expect(screen.getByTestId("shown").textContent).toBe(`${PROJECT_A} (updating)`);
    await api.release(PROJECT_A);
    expect(screen.getByTestId("shown").textContent).toBe(PROJECT_A);
  });

  it.each([
    ["environment", { environment: "staging" }],
    ["comparison", { compare: "previous_period" }],
  ] as const)("hides the previous result when the %s changes", async (_name, change) => {
    const { api, wrapper } = setup();
    const view = render(<Probe projectId={PROJECT_A} />, { wrapper });
    await api.release(PROJECT_A);

    view.rerender(<Probe projectId={PROJECT_A} {...change} />);
    expect(screen.getByTestId("shown").textContent).toBe("loading");
  });

  it("sends nothing until the report timezone is known", async () => {
    const { api, wrapper } = setup();
    const view = render(<Probe projectId={PROJECT_A} timezone={null} />, { wrapper });
    await act(async () => {
      await new Promise((tick) => setTimeout(tick, 20));
    });
    expect(api.pending).toHaveLength(0);

    view.rerender(<Probe projectId={PROJECT_A} />);
    await api.release(PROJECT_A);
    expect(screen.getByTestId("shown").textContent).toBe(PROJECT_A);
  });
});
