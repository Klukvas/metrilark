// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import type { ReactElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import BillingPage from "@/app/o/[org]/billing/page";
import PlanPage from "@/app/o/[org]/billing/plan/page";
import ManageProjectsPage from "@/app/o/[org]/manage-projects/page";
import SettingsPage from "@/app/o/[org]/settings/page";
import TeamPage from "@/app/o/[org]/team/page";
import { DeletionBanner } from "@/components/deletion/deletion-banner";
import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";
import { OrganizationProjects } from "@/components/deletion/organization-projects";
import { ErrorBlock } from "@/components/states";
import { useProjects } from "@/lib/queries";
import { StepUpProvider } from "@/lib/actions/step-up";
import { ApiError } from "@/lib/api/errors";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import {
  cancelDeadlineFactText,
  cancelUntilText,
  CANCEL_UNFINISHED_FACT_TEXT,
  CANCEL_UNFINISHED_TEXT,
  ORGANIZATION_CANCEL_OWNER_ONLY_TEXT,
  ORGANIZATION_DATA_CLOSED_TEXT,
  ORGANIZATION_DATA_GONE_TEXT,
  ORGANIZATION_DATA_WAITS_TEXT,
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
 * Stage 5, 5-04: every organization page that reads organization data says one
 * calm thing while the organization is in `deleting.*` and asks for nothing;
 * the banner and the lines agree on who can cancel (Н-12); a permanent
 * «нет доступа» has no «Повторить» and is said once (Н-13).
 */

vi.mock("@/lib/url/use-report-state", () => ({
  useReportState: () => ({
    state: DEFAULT_REPORT_STATE,
    search: "",
    update: () => undefined,
  }),
}));

type Session = components["schemas"]["CurrentSession"];
type Organization = components["schemas"]["OrganizationSummary"];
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

function mount(
  element: ReactElement,
  session: Session | (() => Session),
  answerOther: (path: string) => Response,
  options: { readonly isStranger?: boolean } = {},
) {
  // A person who was never a member (or whose organization is gone): the shell does not handle the denial.
  const membership = options.isStranger
    ? {
        isKnownMember: () => false,
        confirm: () => false,
        generation: () => 0,
        epoch: () => new CacheEpoch(),
        deny: () => undefined,
      }
    : undefined;
  const paths: string[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    paths.push(path);
    return Promise.resolve(
      path === "/session"
        ? Response.json(typeof session === "function" ? session() : session)
        : answerOther(path),
    );
  });
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const services: AppServices = {
    api: createApiClient(fetchImpl, "https://app.test/api", membership),
    queryClient,
    epoch: new CacheEpoch(),
    csrfTokenRef: { current: null },
    loseAccess: vi.fn(),
  };
  render(
    <ServicesContext value={services}>
      <QueryClientProvider client={queryClient}><StepUpProvider>{element}</StepUpProvider></QueryClientProvider>
    </ServicesContext>,
  );
  return { paths };
}

const params = Promise.resolve({ org: LIFECYCLE_ORG_ID });
const PAGES: readonly (readonly [
  string,
  () => Promise<ReactElement>,
  string,
])[] = [
  ["team", () => TeamPage({ params }), "Команда"],
  ["billing", () => BillingPage({ params }), "Потребление и подписка"],
  [
    "billing/plan",
    () => PlanPage({ params, searchParams: Promise.resolve({}) }),
    "Тариф и оплата",
  ],
  [
    "manage-projects",
    () => ManageProjectsPage({ params }),
    "Управление проектами",
  ],
];

const inState = (state: string, extra: Partial<Organization> = {}): Session =>
  sessionWith({
    ...organizationDeleting,
    ...extra,
    lifecycle_state: state,
    deletion: { ...deletion, state },
  } as Organization);

const deletingAnswer = (): Response => refusal(409, "organization_deleting");

describe.each(PAGES)(
  "%s page of an organization being deleted",
  (_name, page, title) => {
    it.each(["deleting.fenced", "deleting.purging", "deleting.verifying"])(
      "%s: the data-closed line, the heading stays, nothing is requested",
      async (state) => {
        const { paths } = mount(await page(), inState(state), deletingAnswer);
        expect(
          await screen.findByText(ORGANIZATION_DATA_GONE_TEXT),
        ).toBeTruthy();
        expect(screen.queryByText(ORGANIZATION_DATA_CLOSED_TEXT)).toBeNull();
        expect(screen.getByRole("heading", { name: title })).toBeTruthy();
        expect(screen.queryByRole("alert")).toBeNull();
        expect(screen.queryByRole("button")).toBeNull();
        expect(screen.queryByRole("link")).toBeNull();
        expect(paths).toEqual(["/session"]);
      },
    );

    it("scheduled, owner: the waiting line with the deadline and the link to the cancel", async () => {
      const { paths } = mount(
        await page(),
        inState("deleting.scheduled", { role: "owner" }),
        deletingAnswer,
      );
      expect(
        await screen.findByText(ORGANIZATION_DATA_WAITS_TEXT, {
          exact: false,
        }),
      ).toBeTruthy();
      expect(
        screen.queryByText(ORGANIZATION_WAITS_FOR_DELETION_TEXT, {
          exact: false,
        }),
      ).toBeNull();
      expect(
        screen.getByText(plain(cancelUntilText(deletion.purge_after)), {
          exact: false,
        }),
      ).toBeTruthy();
      expect(
        screen
          .getByRole("link", { name: "Отменить удаление" })
          .getAttribute("href"),
      ).toBe(`/o/${LIFECYCLE_ORG_ID}/settings`);
      expect(screen.queryByRole("alert")).toBeNull();
      expect(paths).toEqual(["/session"]);
    });

    it("scheduled, not the owner: who can cancel and until when, no link", async () => {
      const { paths } = mount(
        await page(),
        inState("deleting.scheduled", { role: "admin" }),
        deletingAnswer,
      );
      expect(
        await screen.findByText(ORGANIZATION_CANCEL_OWNER_ONLY_TEXT, {
          exact: false,
        }),
      ).toBeTruthy();
      expect(
        screen.getByText(plain(cancelDeadlineFactText(deletion.purge_after)), {
          exact: false,
        }),
      ).toBeTruthy();
      expect(
        screen.queryByText(cancelUntilText(deletion.purge_after), {
          exact: false,
        }),
      ).toBeNull();
      expect(screen.queryByRole("link")).toBeNull();
      expect(paths).toEqual(["/session"]);
    });

    it("an unknown future state is not «data gone»: no state line is shown", async () => {
      const { paths } = mount(
        await page(),
        inState("deleting.unknown"),
        deletingAnswer,
      );
      // The ordinary page is rendered: it asks for its data or shows its own heading.
      await waitFor(() => {
        expect(
          paths.length > 1 ||
            screen.queryByRole("heading", { name: title }) !== null,
        ).toBe(true);
      });
      expect(screen.queryByText(ORGANIZATION_DATA_GONE_TEXT)).toBeNull();
      expect(screen.queryByText(ORGANIZATION_DATA_CLOSED_TEXT)).toBeNull();
      expect(
        screen.queryByText(ORGANIZATION_DATA_WAITS_TEXT, { exact: false }),
      ).toBeNull();
    });
  },
);

describe("organization settings of an organization being deleted", () => {
  const settings = () => SettingsPage({ params });

  it.each(["deleting.scheduled", "deleting.fenced"])(
    "%s: only the deletion panel, read from the deletion endpoint; no name form, no audit link",
    async (state) => {
      const { paths } = mount(
        await settings(),
        inState(state, { role: "owner" }),
        (path) =>
          path.endsWith("/deletion")
            ? Response.json({
                ...deletion,
                state,
                requested_by: { kind: "user" },
              })
            : deletingAnswer(),
      );
      expect(await screen.findByText("Организация удаляется")).toBeTruthy();
      expect(
        screen.getByRole("heading", { name: "Настройки организации" }),
      ).toBeTruthy();
      await waitFor(() => {
        expect(paths.some((path) => path.endsWith("/deletion"))).toBe(true);
      });
      expect(screen.queryByRole("link", { name: /аудит/iu })).toBeNull();
      expect(screen.queryByLabelText("Название организации")).toBeNull();
    },
  );

  it("an unknown state: the ordinary settings page", async () => {
    const { paths } = mount(
      await settings(),
      inState("deleting.unknown"),
      deletingAnswer,
    );
    await waitFor(() => {
      expect(paths.length).toBeGreaterThan(1);
    });
  });
});

describe("the gate on an active organization", () => {
  it("renders its content unchanged and adds no request", async () => {
    const { paths } = mount(
      <OrganizationDeletionGate
        organizationId={LIFECYCLE_ORG_ID}
        title="Команда"
        loadingLabel="Загрузка команды"
      >
        <p>Содержимое страницы</p>
      </OrganizationDeletionGate>,
      mockSession,
      deletingAnswer,
    );
    expect(await screen.findByText("Содержимое страницы")).toBeTruthy();
    expect(screen.queryByRole("status")).toBeNull();
    expect(paths).toEqual(["/session"]);
  });
});

describe("Н-12: the banner and the lines say the same about who can cancel", () => {
  const organization = (role: string, pending: boolean): Organization =>
    ({
      ...organizationDeleting,
      role,
      deletion: {
        ...deletion,
        cancel_pending_at: pending ? "2026-11-12T09:00:00Z" : null,
      },
    }) as Organization;

  it("owner: told what to do and until when", () => {
    mount(
      <DeletionBanner organization={organization("owner", true)} />,
      mockSession,
      deletingAnswer,
    );
    expect(
      screen.getByText(plain(cancelUntilText(deletion.purge_after)), { exact: false }),
    ).toBeTruthy();
    expect(
      screen.getByText(CANCEL_UNFINISHED_TEXT, { exact: false }),
    ).toBeTruthy();
  });

  it("not the owner: who can cancel and until when, no instruction, no «можно до»", () => {
    mount(
      <DeletionBanner organization={organization("member", true)} />,
      mockSession,
      deletingAnswer,
    );
    expect(
      screen.getByText(ORGANIZATION_CANCEL_OWNER_ONLY_TEXT, { exact: false }),
    ).toBeTruthy();
    expect(
      screen.getByText(plain(cancelDeadlineFactText(deletion.purge_after)), {
        exact: false,
      }),
    ).toBeTruthy();
    expect(
      screen.getByText(CANCEL_UNFINISHED_FACT_TEXT, { exact: false }),
    ).toBeTruthy();
    expect(
      screen.queryByText(cancelUntilText(deletion.purge_after), {
        exact: false,
      }),
    ).toBeNull();
    expect(
      screen.queryByText(CANCEL_UNFINISHED_TEXT, { exact: false }),
    ).toBeNull();
  });
});

describe("Н-13: no access to a deleted organization", () => {
  const noAccess = (): Response => refusal(403, "not_member");

  it("the projects page: one calm line, no «Повторить», no report controls", async () => {
    const { paths } = mount(
      <OrganizationProjects organizationId={LIFECYCLE_ORG_ID} />,
      mockSession,
      noAccess,
      { isStranger: true },
    );
    await waitFor(() => {
      expect(paths.some((path) => path.endsWith("/reports/portfolio"))).toBe(
        true,
      );
      expect(paths.some((path) => path.endsWith("/projects"))).toBe(true);
    });
    expect(
      await screen.findAllByText("Нет доступа к этой организации."),
    ).toHaveLength(1);
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByRole("group", { name: "Период" })).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("ErrorBlock: a permanent no-access has no retry", () => {
    render(
      <ErrorBlock
        error={new ApiError(403, "not_member", "x")}
        onRetry={() => undefined}
      />,
    );
    expect(screen.getByRole("status").textContent).toBe(
      "Нет доступа к этой организации.",
    );
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("ErrorBlock: a transient error keeps «Повторить»", () => {
    render(
      <ErrorBlock
        error={new ApiError(503, "temporarily_unavailable", "x")}
        onRetry={() => undefined}
      />,
    );
    expect(screen.getByRole("button", { name: "Повторить" })).toBeTruthy();
  });
});

describe("a stale session: it says active, the API answers 409 organization_deleting", () => {
  function Probe() {
    useProjects(LIFECYCLE_ORG_ID);
    return <p>Страница организации</p>;
  }

  it("the session is read again and the gate takes over from the page", async () => {
    let sessionReads = 0;
    mount(
      <OrganizationDeletionGate
        organizationId={LIFECYCLE_ORG_ID}
        title="Команда"
        loadingLabel="Загрузка команды"
      >
        <Probe />
      </OrganizationDeletionGate>,
      () => {
        sessionReads += 1;
        return sessionReads === 1 ? mockSession : inState("deleting.fenced");
      },
      deletingAnswer,
    );
    expect(await screen.findByText(ORGANIZATION_DATA_GONE_TEXT)).toBeTruthy();
    expect(screen.queryByText("Страница организации")).toBeNull();
    expect(sessionReads).toBe(2);
  });
});

describe("the portfolio summary when it is temporarily unavailable", () => {
  it("is called a summary, says what may help, and keeps the manual retry", async () => {
    mount(
      <OrganizationProjects organizationId={LIFECYCLE_ORG_ID} />,
      mockSession,
      (path) =>
        path.endsWith("/reports/portfolio")
          ? Response.json(
              { code: "temporarily_unavailable", message: "Сбой в тесте." },
              { status: 503, headers: { "Retry-After": "30" } },
            )
          : Response.json({ items: [] }),
    );
    expect(
      await screen.findByText(/Сводка не загрузилась/u),
    ).toBeTruthy();
    expect(screen.queryByText(/Отчёт не загрузился/u)).toBeNull();
    expect(
      screen.getByText(/более короткий период или выключите сравнение/u),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Повторить" })).toBeTruthy();
  });
});
