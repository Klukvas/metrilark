// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ExportDownload } from "@/components/exports/export-download";
import { ExportForm } from "@/components/exports/export-form";
import { ExportList } from "@/components/exports/export-list";
import { ExportStatus } from "@/components/exports/export-status";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { EXPORT_DATASET_LABELS, EXPORT_ERROR_TEXTS, EXPORT_EXPIRED_TEXT, EXPORT_NOT_READY_TEXT, type ExportErrorCode } from "@/lib/exports/export-texts";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { allErrorCases } from "../../fixtures/dto/errors";
import { createdExport, exportCases, exportJobOf, exportsPage, type ExportJob } from "../../fixtures/dto/exports";
import { mockProjectsByOrg, mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const PROJECT_ID = exportJobOf("export-ready").project_id;
const SCOPE = { organizationId: ORG, projectId: PROJECT_ID, environment: "production" } as const;
const NOW = new Date("2026-12-15T10:00:00Z");
const RANGE = { from: "2026-11-01", to: "2026-11-30" };
const FILTERS = ["browser:is:Firefox", "utm_source:is:news‮letter"];
const projectTemplate = mockProjectsByOrg[ORG]?.items[0];
if (projectTemplate === undefined) throw new Error("The shared projects fixture is missing");

interface Sent { readonly method: string; readonly path: string; readonly search: string; readonly body: unknown }

function errorAnswer(id: string): Response {
  const found = allErrorCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The error fixture ${id} is missing`);
  return Response.json(found.response, { status: found.status, headers: found.headers });
}

/** `answer` decides per request; projects answer with the export's project named «Магазин». */
function setup(answer: (path: string, count: number) => Response | Promise<Response>) {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn(async (request: Request) => {
    const url = new URL(request.url);
    const path = url.pathname.replace(/^\/api/, "");
    if (path === `/v1/orgs/${ORG}/projects`) return Response.json({ items: [{ ...projectTemplate, id: PROJECT_ID, name: "Магазин" }] });
    const text = request.method === "GET" ? "" : await request.text();
    sent.push({ method: request.method, path, search: url.search, body: text === "" ? undefined : JSON.parse(text) as unknown });
    return answer(path, sent.filter((item) => item.path === path).length);
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const view = (children: ReactNode) => render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  return { sent, view };
}

beforeEach(() => { vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(NOW); });
afterEach(() => { cleanup(); vi.useRealTimers(); });

describe("ExportStatus: every getExport case of 4-06", () => {
  const failedText = (job: ExportJob) => EXPORT_ERROR_TEXTS[job.error_code as ExportErrorCode];
  const EXPECTED: Readonly<Record<string, { readonly label: string; readonly text: (job: ExportJob) => string }>> = {
    "export-queued": { label: "В очереди", text: () => "Статус обновляется сам" },
    "export-running": { label: "Собирается", text: () => "Статус обновляется сам" },
    "export-ready": { label: "Готов", text: () => "Файл доступен до 21 дек. 2026, 09:05 UTC, 1 МБ" },
    "export-expired-by-time": { label: "Файл недоступен", text: () => EXPORT_EXPIRED_TEXT },
    "export-expired-key-shredded": { label: "Файл недоступен", text: () => EXPORT_EXPIRED_TEXT },
    "export-failed-timeout": { label: "Не собран", text: failedText },
    "export-failed-property-deleted": { label: "Не собран", text: failedText },
    "export-failed-account-deleted": { label: "Не собран", text: failedText },
    "export-failed-entity-deleted": { label: "Не собран", text: failedText },
    "export-failed-too-large": { label: "Не собран", text: failedText },
    "export-failed-internal-error": { label: "Не собран", text: failedText },
  };
  const jobCases = exportCases.filter((item) => item.operation === "getExport");

  it("knows every case", () => { expect(Object.keys(EXPECTED).sort()).toEqual(jobCases.map((item) => item.id).sort()); });

  it.each(jobCases.map((item) => [item.id] as const))("%s", (id) => {
    const job = exportJobOf(id);
    const expected = EXPECTED[id];
    if (expected === undefined) throw new Error(`No expectation for ${id}`);
    const { container } = render(<ExportStatus job={job} now={NOW.getTime()} />);
    expect(screen.getByText(expected.label)).toBeTruthy();
    expect(plain(container.textContent ?? "")).toContain(plain(expected.text(job)));
  });

  it("every error_code has its own text, and too_large says not to repeat as is", () => {
    expect(new Set(Object.values(EXPORT_ERROR_TEXTS)).size).toBe(Object.keys(EXPORT_ERROR_TEXTS).length);
    expect(EXPORT_ERROR_TEXTS.too_large).toContain("Сократите период");
  });

  it("a ready file past expires_at is shown as expired", () => {
    const { container } = render(<ExportStatus job={exportJobOf("export-ready")} now={Date.parse("2026-12-21T09:05:00Z")} />);
    expect(container.textContent).toContain(EXPORT_EXPIRED_TEXT);
    expect(screen.queryByText("Готов")).toBeNull();
  });
});

describe("ExportList", () => {
  const firstPage = { ...exportsPage, next_cursor: "cursor-2" };
  const secondPage = { items: [exportJobOf("export-failed-too-large")], next_cursor: null };

  function listAnswer(path: string, count: number): Response {
    if (path === `/v1/orgs/${ORG}/exports`) return Response.json(count === 1 ? firstPage : secondPage);
    return Response.json(exportJobOf("export-queued"));
  }

  it("listExports: newest first with the project's name, «Показать ещё» by cursor", async () => {
    const { sent, view } = setup(listAnswer);
    const { container } = view(<ExportList organizationId={ORG} />);
    const rows = await screen.findAllByRole("listitem");
    expect(rows).toHaveLength(2);
    expect(within(rows[0] as HTMLElement).getByText("В очереди")).toBeTruthy();
    expect(within(rows[1] as HTMLElement).getByText("Готов")).toBeTruthy();
    await waitFor(() => expect(screen.getAllByText("Магазин")).toHaveLength(2));
    expect(within(rows[1] as HTMLElement).getByRole("button", { name: "Скачать" })).toBeTruthy();
    expect(within(rows[0] as HTMLElement).queryByRole("button", { name: "Скачать" })).toBeNull();
    await expectNoAxeViolations(container);
    fireEvent.click(screen.getByRole("button", { name: "Показать ещё" }));
    await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(3));
    expect(sent.filter((item) => item.path.endsWith("/exports")).map((item) => item.search)).toEqual(["?limit=20", "?limit=20&cursor=cursor-2"]);
    expect(screen.queryByRole("button", { name: "Показать ещё" })).toBeNull();
  });

  it("polls only the job that is still running", async () => {
    const { sent, view } = setup(listAnswer);
    view(<ExportList organizationId={ORG} />);
    await screen.findAllByRole("listitem");
    await waitFor(() => expect(sent.some((item) => item.path.endsWith(exportJobOf("export-queued").id))).toBe(true));
    expect(sent.some((item) => item.path.endsWith(exportJobOf("export-ready").id))).toBe(false);
  });

  it("a project missing from the list is «Удалённый проект»", async () => {
    const { view } = setup(() => Response.json({ items: [{ ...exportJobOf("export-ready"), project_id: "prj_01j3tw4000e00800000000zzzz" }], next_cursor: null }));
    view(<ExportList organizationId={ORG} />);
    expect(await screen.findByText("Удалённый проект")).toBeTruthy();
  });

  it("an empty list says so instead of an empty table", async () => {
    const { view } = setup(() => Response.json({ items: [], next_cursor: null }));
    view(<ExportList organizationId={ORG} />);
    expect(await screen.findByText("У вас пока нет экспортов. Запустите первый в форме выше.")).toBeTruthy();
  });
});

describe("repeating a failed or expired export", () => {
  const repeatOf = (onRepeat = vi.fn(), projectId = PROJECT_ID) => ({ projectId, environment: "production" as const, onRepeat });
  const answerWith = (ids: readonly string[]) => (path: string) => Response.json(path === `/v1/orgs/${ORG}/exports` ? { items: ids.map(exportJobOf), next_cursor: null } : exportJobOf("export-queued"));

  it("an expired file and a transient failure offer «Повторить с теми же параметрами», a ready file does not, and it hands over the job's request", async () => {
    const onRepeat = vi.fn();
    const { view } = setup(answerWith(["export-failed-timeout", "export-expired-by-time", "export-ready"]));
    const { container } = view(<ExportList organizationId={ORG} repeat={repeatOf(onRepeat)} />);
    const buttons = await screen.findAllByRole("button", { name: /^Повторить с теми же параметрами: экспорт от /u });
    expect(buttons).toHaveLength(2);
    fireEvent.click(buttons[0] as HTMLElement);
    expect(onRepeat).toHaveBeenCalledWith(exportJobOf("export-failed-timeout").request, false);
    await expectNoAxeViolations(container);
  });

  it("too large and a deleted property cannot succeed as they were: «Изменить параметры и запустить», never an identical retry; a deleted author gets none", async () => {
    const onRepeat = vi.fn();
    const { view } = setup(answerWith(["export-failed-too-large", "export-failed-property-deleted", "export-failed-account-deleted"]));
    view(<ExportList organizationId={ORG} repeat={repeatOf(onRepeat)} />);
    const buttons = await screen.findAllByRole("button", { name: /^Изменить параметры и запустить: экспорт от /u });
    expect(buttons).toHaveLength(2);
    expect(screen.queryByText("Повторить с теми же параметрами")).toBeNull();
    fireEvent.click(buttons[1] as HTMLElement);
    expect(onRepeat).toHaveBeenCalledWith(exportJobOf("export-failed-property-deleted").request, true);
  });

  it("a job of another project has no button: the form below works in one project", async () => {
    const { view } = setup(answerWith(["export-failed-timeout"]));
    view(<ExportList organizationId={ORG} repeat={repeatOf(vi.fn(), "prj_other")} />);
    await screen.findAllByRole("listitem");
    expect(screen.queryByRole("button", { name: /экспорт от/u })).toBeNull();
  });

  it("the form starts from that request: its period, datasets and filters, with a note", () => {
    const request = { environment: "production" as const, from: "2026-10-01", to: "2026-10-05", datasets: ["overview" as const], filters: ["browser:is:Firefox"] };
    const { view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(<ExportForm scope={SCOPE} timezone="Europe/Kyiv" initialRange={RANGE} initialFilters={[]} prefill={{ request, needsChange: false }} />);
    expect(screen.getByLabelText<HTMLInputElement>("Начало периода").value).toBe("2026-10-01");
    expect(screen.getByLabelText<HTMLInputElement>("Конец периода").value).toBe("2026-10-05");
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: EXPORT_DATASET_LABELS.overview }).checked).toBe(true);
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: EXPORT_DATASET_LABELS.goals }).checked).toBe(false);
    expect(screen.getByRole("list", { name: "Фильтры экспорта" }).textContent).toContain("Firefox");
    expect(screen.getByText(/Параметры взяты из прежнего экспорта/u)).toBeTruthy();
  });

  it("when the parameters must change, the note says the same ones will fail again", () => {
    const request = { environment: "production" as const, from: "2026-10-01", to: "2026-10-05", datasets: ["overview" as const] };
    const { view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(<ExportForm scope={SCOPE} timezone="Europe/Kyiv" initialRange={RANGE} initialFilters={[]} prefill={{ request, needsChange: true }} />);
    expect(screen.getByText(/с ними он не соберётся снова/u)).toBeTruthy();
  });
});

describe("ExportDownload (R4)", () => {
  const ready = exportJobOf("export-ready");

  it("offers the API link with download only after a fresh ready getExport", async () => {
    const onFresh = vi.fn();
    const { sent, view } = setup(() => Response.json(ready));
    view(<ExportDownload organizationId={ORG} job={ready} onFresh={onFresh} />);
    expect(screen.queryByRole("link")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Скачать" }));
    const link = await screen.findByRole("link", { name: "Скачать файл, 1 МБ" });
    expect(link.getAttribute("href")).toBe(`/api/v1/orgs/${ORG}/exports/${ready.id}/file`);
    expect(link.hasAttribute("download")).toBe(true);
    expect(document.activeElement).toBe(link);
    expect(sent).toEqual([{ method: "GET", path: `/v1/orgs/${ORG}/exports/${ready.id}`, search: "", body: undefined }]);
    expect(onFresh).toHaveBeenCalledWith(ready);
  });

  it("a job that expired meanwhile becomes the row's state, not a link", async () => {
    const onFresh = vi.fn();
    const { view } = setup(() => Response.json(exportJobOf("export-expired-key-shredded")));
    view(<ExportDownload organizationId={ORG} job={ready} onFresh={onFresh} />);
    fireEvent.click(screen.getByRole("button", { name: "Скачать" }));
    expect(await screen.findByText(EXPORT_EXPIRED_TEXT)).toBeTruthy();
    expect(onFresh).toHaveBeenCalledWith(expect.objectContaining({ state: "expired" }));
    expect(screen.queryByRole("link")).toBeNull();
  });

  it.each([["err-export-expired", EXPORT_EXPIRED_TEXT], ["err-export-not-ready", EXPORT_NOT_READY_TEXT]])("%s becomes the row's state", async (id, text) => {
    const { view } = setup(() => errorAnswer(id));
    view(<ExportDownload organizationId={ORG} job={ready} onFresh={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Скачать" }));
    expect(await screen.findByText(text)).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("an unknown job is an error with its reason, not a link", async () => {
    const { view } = setup(() => errorAnswer("err-export-not-found"));
    view(<ExportDownload organizationId={ORG} job={ready} onFresh={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Скачать" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.queryByRole("link")).toBeNull();
  });
});

describe("ExportForm", () => {
  const submitButton = () => screen.getByRole("button", { name: "Запустить экспорт" });
  const posts = (sent: readonly Sent[]) => sent.filter((item) => item.method === "POST");
  const form = (onCreated = vi.fn()) => <ExportForm scope={SCOPE} timezone="Europe/Kyiv" initialRange={RANGE} initialFilters={FILTERS} onCreated={onCreated} />;

  it("createExport: the current project, environment, period, every dataset and the report's filters", async () => {
    const onCreated = vi.fn();
    const { sent, view } = setup(() => Response.json(createdExport, { status: 202 }));
    const { container } = view(form(onCreated));
    await expectNoAxeViolations(container);
    fireEvent.click(submitButton());
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith(createdExport));
    expect(posts(sent)).toEqual([{
      method: "POST", path: `/v1/orgs/${ORG}/projects/${PROJECT_ID}/exports`, search: "",
      body: { environment: "production", from: RANGE.from, to: RANGE.to, datasets: ["overview", "timeseries_day", "breakdowns", "goals"], filters: FILTERS },
    }]);
  });

  it("a removed filter chip is not sent; a hidden character in a value stays visible", async () => {
    const { sent, view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(form());
    expect(screen.getByRole("img", { name: "Скрытый символ U+202E" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Убрать фильтр: Браузер равно Firefox" }));
    fireEvent.click(submitButton());
    await waitFor(() => expect(posts(sent)).toHaveLength(1));
    expect(posts(sent)[0]?.body).toMatchObject({ filters: [FILTERS[1]] });
  });

  it("does not leave without a dataset", () => {
    const { sent, view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(form());
    for (const name of ["Обзор", "Динамика по дням", "Разбивки", "Цели"]) fireEvent.click(screen.getByRole("checkbox", { name }));
    fireEvent.click(submitButton());
    expect(screen.getByText("Выберите хотя бы один набор данных.")).toBeTruthy();
    expect(sent).toEqual([]);
  });

  it("a double submit creates one job", async () => {
    const { sent, view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(form());
    const element = submitButton().closest("form");
    if (element === null) throw new Error("The form is missing");
    fireEvent.submit(element); fireEvent.submit(element);
    await waitFor(() => expect(posts(sent)).toHaveLength(1));
  });

  it("429 of the organization's limit: the reason and the button locked until Retry-After", async () => {
    const { sent, view } = setup(() => errorAnswer("err-export-two-running"));
    view(form());
    fireEvent.click(submitButton());
    expect((await screen.findByRole("alert")).textContent).toBe("Лимит экспортов организации: не больше 2 идущих одновременно и 20 за сутки. Повторите позже.");
    expect(screen.getByText("Осталось 1 мин.")).toBeTruthy();
    expect(submitButton().getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(submitButton());
    expect(posts(sent)).toHaveLength(1);
  });

  it("503 reports_restoring: the restore, not an outage", async () => {
    const { view } = setup(() => errorAnswer("err-export-restoring"));
    view(form());
    fireEvent.click(submitButton());
    expect((await screen.findByRole("alert")).textContent).toContain("отчёты восстанавливаются после сбоя");
    expect(submitButton().getAttribute("aria-disabled")).toBe("true");
  });

  it("422 lands on its field", async () => {
    const { view } = setup(() => Response.json({ code: "validation_failed", message: "invalid", details: { fields: [{ path: "/to", code: "invalid_format" }] } }, { status: 422 }));
    view(form());
    fireEvent.click(submitButton());
    const field = await screen.findByLabelText("Конец периода");
    await waitFor(() => expect(field.getAttribute("aria-invalid")).toBe("true"));
    expect(screen.getByText("Укажите конец периода датой в формате ГГГГ-ММ-ДД.")).toBeTruthy();
  });

  it("422 filter_not_allowed says which kind of filter is refused, under the filters", async () => {
    const { view } = setup(() => Response.json({ code: "filter_not_allowed", message: "refused", details: { fields: [{ path: "/filters/0", code: "not_allowed" }] } }, { status: 422 }));
    view(form());
    fireEvent.click(submitButton());
    expect((await screen.findAllByText("Один из фильтров нельзя использовать в экспорте. Уберите его или заново откройте отчёт.")).length).toBeGreaterThan(0);
  });

  it("422 on the filters says so under the filters, not only in the generic alert", async () => {
    const { view } = setup(() => Response.json({ code: "validation_failed", message: "invalid", details: { fields: [{ path: "/filters", code: "too_long" }] } }, { status: 422 }));
    view(form());
    fireEvent.click(submitButton());
    expect(await screen.findByText("В экспорте не больше 10 фильтров. Уберите лишние.")).toBeTruthy();
  });

  it("checks the period before sending", () => {
    const { sent, view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(<ExportForm scope={SCOPE} timezone="Europe/Kyiv" initialRange={{ from: "2026-11-30", to: "2026-11-01" }} initialFilters={[]} />);
    expect(screen.getByText("Без фильтров: в экспорт попадут все данные проекта за период.")).toBeTruthy();
    act(() => { fireEvent.click(submitButton()); });
    expect(screen.getByText("Конец периода не может быть раньше начала.")).toBeTruthy();
    expect(sent).toEqual([]);
  });
});

describe("ExportForm and list: states found by the independent QA", () => {
  // The label changes while the request runs, the button itself stays.
  const submitButton = (): HTMLElement => {
    const button = document.querySelector<HTMLElement>("form button[type='submit']");
    if (button === null) throw new Error("The submit button is missing");
    return button;
  };
  const form = () => <ExportForm scope={SCOPE} timezone="Europe/Kyiv" initialRange={RANGE} initialFilters={[]} />;
  const readyPage = { items: [exportJobOf("export-ready")], next_cursor: null };

  it("D-2: creating a job is announced in a region that was already there, and focus stays on the button", async () => {
    const { view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(form());
    const region = screen.getByRole("status");
    expect(region.textContent).toBe("");
    submitButton().focus();
    fireEvent.click(submitButton());
    expect(submitButton().getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(submitButton());
    await waitFor(() => expect(region.textContent).toBe("Экспорт запущен. Его статус появится в списке ниже."));
    expect(document.activeElement).toBe(submitButton());
  });

  it("D-2: a change of a job's state is announced, the first state is not", () => {
    const { rerender } = render(<ExportStatus job={exportJobOf("export-queued")} now={NOW.getTime()} />);
    expect(screen.getByRole("status").textContent).toBe("");
    rerender(<ExportStatus job={exportJobOf("export-ready")} now={NOW.getTime()} />);
    expect(screen.getByRole("status").textContent).toBe("Статус экспорта изменился: Готов.");
  });

  it("D-13: a period that ends before it starts moves focus to the end field", () => {
    const { view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(form());
    fireEvent.change(screen.getByLabelText("Конец периода"), { target: { value: "2026-10-01" } });
    fireEvent.click(submitButton());
    expect(document.activeElement).toBe(screen.getByLabelText("Конец периода"));
  });

  it("D-13: no dataset moves focus into the datasets group", () => {
    const { view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(form());
    for (const name of ["Обзор", "Динамика по дням", "Разбивки", "Цели"]) fireEvent.click(screen.getByRole("checkbox", { name }));
    fireEvent.click(submitButton());
    expect(document.activeElement).toBe(screen.getByRole("checkbox", { name: "Обзор" }));
  });

  it("D-7: after a 410 on download the row says «Файл недоступен» and no longer «Готов» or the expiry date", async () => {
    const { view } = setup((path) => (path === `/v1/orgs/${ORG}/exports` ? Response.json(readyPage) : errorAnswer("err-export-expired")));
    view(<ExportList organizationId={ORG} />);
    fireEvent.click(await screen.findByRole("button", { name: "Скачать" }));
    expect(await screen.findByText("Файл недоступен")).toBeTruthy();
    expect(screen.queryByText("Готов")).toBeNull();
    expect(screen.queryByText(/Файл доступен до/)).toBeNull();
    expect(screen.getAllByText(EXPORT_EXPIRED_TEXT)).toHaveLength(1);
  });

  it("round 2: «Скачать» stays focusable and focused while the file is checked", async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const ready = exportJobOf("export-ready");
    const { view } = setup(async () => { await gate; return Response.json(ready); });
    view(<ExportDownload organizationId={ORG} job={ready} onFresh={vi.fn()} />);
    const button = screen.getByRole("button", { name: "Скачать" });
    button.focus();
    fireEvent.click(button);
    const busy = await screen.findByRole("button", { name: "Проверяем файл…" });
    expect(busy).toBe(button);
    expect(busy.hasAttribute("disabled")).toBe(false);
    expect(busy.getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(button);
    release();
    await screen.findByRole("link", { name: /Скачать файл/ });
  });

  it("round 2: after a 410 focus moves to the row's status and the change is not announced a second time", async () => {
    const { view } = setup((path) => (path === `/v1/orgs/${ORG}/exports` ? Response.json(readyPage) : errorAnswer("err-export-expired")));
    view(<ExportList organizationId={ORG} />);
    fireEvent.click(await screen.findByRole("button", { name: "Скачать" }));
    const label = await screen.findByText("Файл недоступен");
    const block = label.closest("[tabindex='-1']");
    await waitFor(() => expect(document.activeElement).toBe(block));
    expect(block?.className).toContain("focus:outline-focus");
    expect(block?.querySelector("[role='status']")?.textContent).toBe("");
  });

  it("N-1: the hidden live region of a row has a positioned parent, so it cannot be laid out outside a clipped area", () => {
    render(<ExportStatus job={exportJobOf("export-queued")} now={NOW.getTime()} />);
    expect(screen.getByRole("status").parentElement?.classList.contains("relative")).toBe(true);
  });

  it("N-2: the fields script may focus show the ring on plain :focus", () => {
    const { view } = setup(() => Response.json(createdExport, { status: 202 }));
    view(form());
    for (const target of [screen.getByLabelText("Начало периода"), screen.getByLabelText("Конец периода"), screen.getByRole("checkbox", { name: "Обзор" })]) {
      expect(target.className).toContain("focus:outline-focus");
    }
  });

  it("D-5: the list says the jobs are the user's own", async () => {
    const { view } = setup(() => Response.json(readyPage));
    view(<ExportList organizationId={ORG} />);
    expect(await screen.findByRole("heading", { name: "Ваши экспорты" })).toBeTruthy();
    expect(screen.getByText(/Здесь экспорты, которые запустили вы/)).toBeTruthy();
    expect(screen.queryByText(/все экспорты организации/)).toBeNull();
  });

  it("D-11: a list failure uses the same states as the other screens (restore, server error)", async () => {
    const restoring = setup(() => errorAnswer("err-export-restoring"));
    restoring.view(<ExportList organizationId={ORG} />);
    expect(await screen.findByText("Отчёты восстанавливаются после сбоя")).toBeTruthy();
    cleanup();
    const broken = setup(() => Response.json({ code: "internal_error", message: "Down" }, { status: 500 }));
    broken.view(<ExportList organizationId={ORG} />);
    expect(await screen.findByText("Ошибка сервера")).toBeTruthy();
    expect(screen.getByText(/частичных данных нет/)).toBeTruthy();
  });
});
