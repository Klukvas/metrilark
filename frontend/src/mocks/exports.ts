import type { components } from "@/lib/api/schema.gen";
import { z } from "@/lib/validation";

import { allErrorCases } from "../../fixtures/dto/errors";
import { exportJobOf, exportJobs } from "../../fixtures/dto/exports";
import { MOCK_ORG_ID } from "../../fixtures/dto/session";
import { answerOf, chosenErrorOf } from "./error-cases";
import { schemaFailure } from "./field-errors";
import { resolveProject } from "./project-route";
import { chosenServiceCase } from "./service-cases";
import { failure, mockId, readState, response, writeState, type MockExportJob, type MockState } from "./state";

/**
 * Export routes of the mock build (4-13 S2, contract 4-06):
 * - `createExport` queues a job; the same parameters while it runs return it
 *   again; a third running job of the organization and the 21st in 24 h are
 *   429 as in `errors.json` (the limit is the organization's);
 * - `getExport` moves a job `queued → running → ready`, one step per poll;
 * - `listExports` pages the organization's jobs, newest first, by cursor;
 * - `downloadExport` refuses a job without a file (409, 410). The screen's
 *   link is a navigation, not a `fetch`, so this route never serves the
 *   browser: e2e answers the file with `page.route` (R4).
 * The demo organization starts with the settled fixture jobs (moved to its
 * demo project); its queued and running fixture jobs are left out, or the
 * organization's limit would refuse the first export of every demo.
 */

type Schemas = components["schemas"];
type ExportJob = Schemas["ExportJob"];

export const EXPORT_READY_AFTER_POLLS = 2;
const RUNNING_LIMIT = 2;
const DAILY_LIMIT = 20;
const DAY_MS = 86_400_000;
const FILE_LIFETIME_MS = 7 * DAY_MS;
const READY_SIZE_BYTES = exportJobOf("export-ready").size_bytes ?? 0;
const DEFAULT_PAGE_LIMIT = 20;
const MAX_PAGE_LIMIT = 100;
const CURSOR_PREFIX = "mock-exports-";

const ROUTE = /^\/v1\/orgs\/([^/]+)\/exports(?:\/([^/]+)(\/file)?)?$/;
const CREATE_ROUTE = /^\/v1\/orgs\/[^/]+\/projects\/[^/]+\/exports$/;
const DATE = /^\d{4}-\d{2}-\d{2}$/;
const REQUEST = z.object({
  environment: z.enum(["production", "staging"]),
  from: z.string().regex(DATE),
  to: z.string().regex(DATE),
  timezone: z.string().min(1).optional(),
  filters: z.array(z.string().min(1)).max(10).optional(),
  datasets: z.array(z.enum(["overview", "timeseries_day", "breakdowns", "goals"])).min(1),
}).strict();

const iso = (time: number) => new Date(time).toISOString();
const isRunning = (job: ExportJob) => job.state === "queued" || job.state === "running";
const publicJob = (job: MockExportJob): ExportJob => ({
  id: job.id, project_id: job.project_id, state: job.state, created_at: job.created_at, finished_at: job.finished_at ?? null,
  expires_at: job.expires_at ?? null, size_bytes: job.size_bytes ?? null, request: job.request, error_code: job.error_code ?? null,
});
const errorAnswer = (id: string): Response => {
  const found = allErrorCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The error fixture ${id} is missing`);
  return answerOf(found);
};

function seeded(state: MockState, organizationId: string): readonly MockExportJob[] {
  if (organizationId !== MOCK_ORG_ID) return [];
  const demoProject = state.projects[organizationId]?.items[0]?.id ?? "";
  return exportJobs.filter((job) => !isRunning(job)).map((job) => ({ ...job, project_id: demoProject, polls: 0 }));
}

const jobsOf = (state: MockState, organizationId: string) => state.exports[organizationId] ?? seeded(state, organizationId);
const save = (state: MockState, organizationId: string, jobs: readonly MockExportJob[]) =>
  writeState({ ...state, exports: { ...state.exports, [organizationId]: jobs } });

function sameRequest(left: ExportJob["request"], right: ExportJob["request"]): boolean {
  return JSON.stringify(left) === JSON.stringify(right);
}

function create(path: string, body: unknown): Response {
  const route = resolveProject(path);
  if (route === null) return failure(404, "not_found");
  if (route instanceof Response) return route;
  const fixed = chosenErrorOf("createExport") ?? chosenServiceCase("createExport");
  if (fixed !== null) return fixed;
  const parsed = REQUEST.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const { state, organizationId, project } = route;
  const { filters, ...fields } = parsed.data;
  const exportRequest: ExportJob["request"] = { ...fields, timezone: fields.timezone ?? project.timezone, ...(filters === undefined ? {} : { filters }) };
  const jobs = jobsOf(state, organizationId);
  const running = jobs.filter(isRunning);
  const repeated = running.find((job) => job.project_id === project.id && sameRequest(job.request, exportRequest));
  if (repeated !== undefined) return response(202, publicJob(repeated), { Location: `/v1/orgs/${organizationId}/exports/${repeated.id}` });
  if (running.length >= RUNNING_LIMIT) return errorAnswer("err-export-two-running");
  const now = Date.now();
  if (jobs.filter((job) => now - Date.parse(job.created_at) < DAY_MS).length >= DAILY_LIMIT) return errorAnswer("err-export-daily-limit");
  const sequence = state.sequence + 1;
  const job: MockExportJob = {
    id: mockId("exp", sequence), project_id: project.id, state: "queued", created_at: iso(now),
    finished_at: null, expires_at: null, size_bytes: null, request: exportRequest, error_code: null, polls: 0,
  };
  writeState({ ...state, sequence, exports: { ...state.exports, [organizationId]: [job, ...jobs] } });
  return response(202, publicJob(job), { Location: `/v1/orgs/${organizationId}/exports/${job.id}` });
}

/** One step per poll: `queued → running → ready`. */
function advanced(job: MockExportJob): MockExportJob {
  if (!isRunning(job)) return job;
  const polls = job.polls + 1;
  if (polls < EXPORT_READY_AFTER_POLLS) return { ...job, state: "running", polls };
  const now = Date.now();
  return { ...job, state: "ready", polls, finished_at: iso(now), expires_at: iso(now + FILE_LIFETIME_MS), size_bytes: READY_SIZE_BYTES };
}

function list(jobs: readonly MockExportJob[], url: URL): Response {
  const cursor = url.searchParams.get("cursor");
  const limit = Math.min(Number(url.searchParams.get("limit") ?? DEFAULT_PAGE_LIMIT) || DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
  const offset = cursor === null ? 0 : Number(cursor.slice(CURSOR_PREFIX.length));
  if (cursor !== null && (!cursor.startsWith(CURSOR_PREFIX) || !Number.isInteger(offset) || offset < 0)) return failure(400, "invalid_query");
  const items = jobs.slice(offset, offset + limit).map(publicJob);
  const next = offset + limit < jobs.length ? `${CURSOR_PREFIX}${offset + limit}` : null;
  return response(200, { items, next_cursor: next } satisfies Schemas["ExportJobPage"]);
}

function file(job: MockExportJob | undefined): Response {
  if (job === undefined) return errorAnswer("err-export-not-found");
  if (job.state === "expired" || (job.state === "ready" && Date.parse(job.expires_at ?? "") <= Date.now())) return errorAnswer("err-export-expired");
  if (job.state !== "ready") return errorAnswer("err-export-not-ready");
  // The file itself is served by `page.route` in e2e: a link is a navigation the mock transport never sees.
  return failure(404, "not_found");
}

export function handleExports(request: Request, path: string, body: unknown): Response | null {
  if (CREATE_ROUTE.test(path)) return request.method === "POST" ? create(path, body) : failure(405, "method_not_allowed");
  const match = ROUTE.exec(path);
  if (match === null) return null;
  if (request.method !== "GET") return failure(405, "method_not_allowed");
  const [, organizationId = "", exportId, isFile] = match;
  const state = readState();
  if (!state.session.organizations.some((item) => item.id === organizationId)) return failure(403, "not_member");
  const operation = exportId === undefined ? "listExports" : isFile === undefined ? "getExport" : "downloadExport";
  const fixed = chosenErrorOf(operation) ?? chosenServiceCase(operation);
  if (fixed !== null) return fixed;
  const jobs = jobsOf(state, organizationId);
  if (exportId === undefined) return list(jobs, new URL(request.url));
  const job = jobs.find((item) => item.id === exportId);
  if (isFile !== undefined) return file(job);
  if (job === undefined) return errorAnswer("err-export-not-found");
  const next = advanced(job);
  if (next !== job) save(state, organizationId, jobs.map((item) => (item.id === job.id ? next : item)));
  return response(200, publicJob(next));
}
