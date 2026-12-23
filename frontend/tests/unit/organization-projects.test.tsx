// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { OrganizationProjects } from "@/components/deletion/organization-projects";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import {
  CANCEL_UNFINISHED_FACT_TEXT,
  CANCEL_UNFINISHED_TEXT,
  cancelUntilText,
  ORGANIZATION_CANCEL_OWNER_ONLY_TEXT,
  ORGANIZATION_DATA_CLOSED_TEXT,
  ORGANIZATION_WAITS_FOR_DELETION_TEXT,
} from "@/lib/deletion/deletion-cancel-rule";
import { CacheEpoch } from "@/lib/query/epoch";
import { DEFAULT_REPORT_STATE } from "@/lib/url/report-state";
import { ServicesContext, type AppServices } from "@/lib/services";

import {
  LIFECYCLE_ORG_ID,
  organizationDeleting,
  sessionWith,
} from "../../fixtures/dto/lifecycle";
import { mockSession } from "../../fixtures/dto/session";
import { plain } from "./support/plain-text";

/**
 * Н-11: an organization whose deletion can no longer be cancelled answers 409
 * `organization_deleting` to the portfolio and the project list. The page says
 * one calm thing from the session's deletion state, not from the failures.
 */

vi.mock("@/lib/url/use-report-state", () => ({
  useReportState: () => ({
    state: DEFAULT_REPORT_STATE,
    search: "",
    update: () => undefined,
  }),
}));

type Session = components["schemas"]["CurrentSession"];
const INSIDE_CANCEL_WINDOW = new Date("2026-11-12T10:00:00Z");
const deletion = organizationDeleting.deletion;
if (deletion === null || deletion === undefined)
  throw new Error("The lifecycle fixture has no deletion");

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(INSIDE_CANCEL_WINDOW);
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const refusal = (status: number, code: string) =>
  Response.json({ code, message: "Отказ сервера в тесте." }, { status });

function view(session: Session, answerOther: (path: string) => Response) {
  const paths: string[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    paths.push(path);
    return Promise.resolve(
      path === "/session" ? Response.json(session) : answerOther(path),
    );
  });
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const services: AppServices = {
    api: createApiClient(fetchImpl, "https://app.test/api"),
    queryClient,
    epoch: new CacheEpoch(),
    csrfTokenRef: { current: null },
    loseAccess: vi.fn(),
  };
  render(
    <ServicesContext value={services}>
      <QueryClientProvider client={queryClient}>
        <OrganizationProjects organizationId={LIFECYCLE_ORG_ID} />
      </QueryClientProvider>
    </ServicesContext>,
  );
  return { paths };
}

const deletingAnswer = (): Response => refusal(409, "organization_deleting");

describe("OrganizationProjects: an organization being deleted", () => {
  it.each([
    "deleting.fenced",
    "deleting.purging",
    "deleting.verifying",
  ] as const)(
    "%s: one neutral line, no error, no retry, no slow-load row, and no report is asked for",
    async (state) => {
      const fenced = {
        ...organizationDeleting,
        lifecycle_state: state,
        deletion: { ...deletion, state },
      };
      const { paths } = view(sessionWith(fenced), deletingAnswer);
      expect(
        await screen.findByText(ORGANIZATION_DATA_CLOSED_TEXT),
      ).toBeTruthy();
      expect(screen.getByRole("heading", { name: "Проекты" })).toBeTruthy();
      expect(screen.queryByRole("alert")).toBeNull();
      expect(screen.queryByRole("button")).toBeNull();
      expect(document.querySelector("[aria-live=polite]")).toBeNull();
      expect(paths).toEqual(["/session"]);
    },
  );

  it("scheduled but past purge_after: the same line", async () => {
    vi.setSystemTime(new Date("2026-11-18T09:00:00Z"));
    view(sessionWith(organizationDeleting), deletingAnswer);
    expect(await screen.findByText(ORGANIZATION_DATA_CLOSED_TEXT)).toBeTruthy();
  });

  it("scheduled and still cancellable, owner: the waiting line with the deadline and the link to the cancel, no report asked for", async () => {
    const { paths } = view(
      sessionWith({ ...organizationDeleting, role: "owner" }),
      deletingAnswer,
    );
    expect(
      await screen.findByText(ORGANIZATION_WAITS_FOR_DELETION_TEXT, {
        exact: false,
      }),
    ).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Проекты" })).toBeTruthy();
    expect(
      screen.getByText(plain(cancelUntilText(deletion.purge_after)), {
        exact: false,
      }),
    ).toBeTruthy();
    const link = screen.getByRole("link", { name: "Отменить удаление" });
    expect(link.getAttribute("href")).toBe(`/o/${LIFECYCLE_ORG_ID}/settings`);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByText(ORGANIZATION_DATA_CLOSED_TEXT)).toBeNull();
    expect(paths).toEqual(["/session"]);
  });

  it("scheduled and still cancellable, not the owner: the line says who can cancel, no link", async () => {
    const { paths } = view(
      sessionWith({ ...organizationDeleting, role: "admin" }),
      deletingAnswer,
    );
    expect(
      await screen.findByText(ORGANIZATION_CANCEL_OWNER_ONLY_TEXT, {
        exact: false,
      }),
    ).toBeTruthy();
    expect(screen.queryByRole("link")).toBeNull();
    expect(paths).toEqual(["/session"]);
  });

  it("scheduled with the cancel in progress, owner: the retry line and the link", async () => {
    const { paths } = view(
      sessionWith({
        ...organizationDeleting,
        role: "owner",
        deletion: { ...deletion, cancel_pending_at: "2026-11-12T09:00:00Z" },
      }),
      deletingAnswer,
    );
    expect(
      await screen.findByText(CANCEL_UNFINISHED_TEXT, { exact: false }),
    ).toBeTruthy();
    expect(
      screen
        .getByRole("link", { name: "Отменить удаление" })
        .getAttribute("href"),
    ).toBe(`/o/${LIFECYCLE_ORG_ID}/settings`);
    expect(paths).toEqual(["/session"]);
  });

  it("scheduled with the cancel in progress, admin: the fact and who can cancel, no retry instruction, no link", async () => {
    const { paths } = view(
      sessionWith({
        ...organizationDeleting,
        role: "admin",
        deletion: { ...deletion, cancel_pending_at: "2026-11-12T09:00:00Z" },
      }),
      deletingAnswer,
    );
    expect(
      await screen.findByText(ORGANIZATION_CANCEL_OWNER_ONLY_TEXT, {
        exact: false,
      }),
    ).toBeTruthy();
    expect(
      screen.getByText(CANCEL_UNFINISHED_FACT_TEXT, { exact: false }),
    ).toBeTruthy();
    expect(
      screen.queryByText(CANCEL_UNFINISHED_TEXT, { exact: false }),
    ).toBeNull();
    expect(screen.queryByRole("link")).toBeNull();
    expect(paths).toEqual(["/session"]);
  });

  it.each([
    ["an unknown state", { ...deletion, state: "deleting.unknown" }],
    ["active with a leftover deletion", { ...deletion, state: "active" }],
  ])("%s: the old page, the portfolio is asked for", async (_name, odd) => {
    const { paths } = view(
      sessionWith({
        ...organizationDeleting,
        deletion: odd as unknown as typeof deletion,
      }),
      deletingAnswer,
    );
    await waitFor(() => {
      expect(paths.some((path) => path.endsWith("/reports/portfolio"))).toBe(
        true,
      );
    });
    expect(screen.queryByText(ORGANIZATION_DATA_CLOSED_TEXT)).toBeNull();
    expect(
      screen.queryByText(ORGANIZATION_WAITS_FOR_DELETION_TEXT, {
        exact: false,
      }),
    ).toBeNull();
  });

  it("an active organization with an unrelated 503: the generic report failure, not the deletion line", async () => {
    const { paths } = view(mockSession, () =>
      refusal(503, "temporarily_unavailable"),
    );
    await waitFor(() => {
      expect(paths.some((path) => path.endsWith("/reports/portfolio"))).toBe(
        true,
      );
    });
    await waitFor(() => {
      expect(
        screen.getAllByRole("button", { name: /Повторить/u }).length,
      ).toBeGreaterThan(0);
    });
    expect(screen.queryByText(ORGANIZATION_DATA_CLOSED_TEXT)).toBeNull();
  });
});
