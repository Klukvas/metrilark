import { expect, type APIRequestContext } from "@playwright/test";
import { z } from "zod";

import type { DemoStand } from "./report-live-flow";

/**
 * The live export (4-13 S10): the demo organization's export jobs read
 * through the API as the demo owner, the wait for a job to settle, and the
 * check of a downloaded file without new dependencies — its length against
 * the job's `size_bytes`, the zip's first local header and its end of
 * central directory record.
 */

/** A small demo export builds in seconds; the stand's runner polls its queue every few seconds. */
export const EXPORT_READY_TIMEOUT_MS = 120_000;
/** The audit entry is written before the file's first byte; the poll only covers the list's way back. */
const AUDIT_TIMEOUT_MS = 30_000;
const POLL_INTERVALS_MS = [1_000, 2_000, 5_000];

const ZIP_LOCAL_HEADER = 0x04034b50;
const ZIP_CENTRAL_HEADER = 0x02014b50;
const ZIP_END_OF_DIRECTORY = 0x06054b50;
/** The end of central directory record without its comment; the comment is at most 65 535 bytes. */
const ZIP_END_RECORD_BYTES = 22;
const ZIP_MAX_COMMENT_BYTES = 0xffff;

const jobSchema = z.object({
  id: z.string().regex(/^exp_[0-9a-z]{26}$/u),
  state: z.enum(["queued", "running", "ready", "failed", "expired"]),
  size_bytes: z.number().int().nonnegative().nullable().optional(),
  expires_at: z.string().nullable().optional(),
  error_code: z.string().nullable().optional(),
}).passthrough();
const pageSchema = z.object({ items: z.array(jobSchema), next_cursor: z.string().nullable().optional() }).passthrough();
const auditSchema = z.object({
  items: z.array(z.object({
    action: z.string(),
    actor: z.object({ kind: z.string() }).passthrough(),
    target: z.object({ type: z.string(), id: z.string() }).passthrough(),
    details: z.unknown().optional(),
  }).passthrough()),
}).passthrough();

export type LiveExportJob = z.infer<typeof jobSchema>;
/** A `ready` job: its size is known. */
export type ReadyExportJob = LiveExportJob & { readonly size_bytes: number };

export const exportsPath = (stand: DemoStand): string => `/o/${stand.organization}/p/${stand.project}/settings/exports`;
export const createExportApi = (stand: DemoStand): string => `/api/v1/orgs/${stand.organization}/projects/${stand.project}/exports`;
export const exportFileApi = (stand: DemoStand, exportId: string): string => `/api/v1/orgs/${stand.organization}/exports/${exportId}/file`;

/** The job of a `createExport` answer (202). */
export const parseExportJob = (body: unknown): LiveExportJob => jobSchema.parse(body);

export async function exportJob(request: APIRequestContext, stand: DemoStand, exportId: string): Promise<LiveExportJob> {
  const response = await request.get(`/api/v1/orgs/${stand.organization}/exports/${exportId}`);
  expect(response.status(), `getExport: ${await response.text()}`).toBe(200);
  return jobSchema.parse(await response.json());
}

/** `getExport` until the job leaves `queued` and `running`; it must end `ready`, with its size. */
export async function waitForReady(request: APIRequestContext, stand: DemoStand, exportId: string): Promise<ReadyExportJob> {
  await expect.poll(async () => (await exportJob(request, stand, exportId)).state,
    { timeout: EXPORT_READY_TIMEOUT_MS, intervals: POLL_INTERVALS_MS, message: `${exportId} settles` }).not.toMatch(/^(queued|running)$/u);
  const settled = await exportJob(request, stand, exportId);
  expect(settled.state, `${exportId} ends ready (error_code ${settled.error_code ?? "none"})`).toBe("ready");
  const size = settled.size_bytes;
  if (typeof size !== "number") throw new Error(`${exportId} is ready without size_bytes`);
  return { ...settled, size_bytes: size };
}

/**
 * Until none of the organization's jobs is `queued` or `running`: both count
 * toward its two at a time, so the limit journey starts from zero. The first
 * page is enough — jobs are newest first and the limit keeps at most two going.
 */
export async function waitForNoJobsInFlight(request: APIRequestContext, stand: DemoStand): Promise<void> {
  await expect.poll(async () => {
    const response = await request.get(`/api/v1/orgs/${stand.organization}/exports`);
    expect(response.status(), "listExports").toBe(200);
    return pageSchema.parse(await response.json()).items.filter((job) => job.state === "queued" || job.state === "running").map((job) => job.id);
  }, { timeout: EXPORT_READY_TIMEOUT_MS, intervals: POLL_INTERVALS_MS, message: "no export of the demo organization in flight" }).toEqual([]);
}

/** The organization's journal has the `export.downloaded` of this export by a user, without details (ADR-0003 п. 14). */
export async function expectDownloadAudited(request: APIRequestContext, stand: DemoStand, exportId: string): Promise<void> {
  await expect.poll(async () => {
    const response = await request.get(`/api/v1/orgs/${stand.organization}/audit`);
    expect(response.status(), "listAuditEvents").toBe(200);
    return auditSchema.parse(await response.json()).items
      .filter((item) => item.action === "export.downloaded" && item.target.type === "export" && item.target.id === exportId)
      .map((item) => ({ actor: item.actor.kind, hasDetails: item.details !== undefined }))
      .at(0) ?? null;
  }, { timeout: AUDIT_TIMEOUT_MS, intervals: POLL_INTERVALS_MS, message: `export.downloaded of ${exportId}` }).toEqual({ actor: "user", hasDetails: false });
}

/**
 * The downloaded file is the job's whole zip: exactly `size_bytes` long, a
 * local file header first, and an end of central directory record whose
 * directory lies right before it, starts with a central header and lists at
 * least one entry.
 */
export function expectZipFile(file: Buffer, sizeBytes: number): void {
  expect(file.length, "the file's length is the job's size_bytes").toBe(sizeBytes);
  expect(file.length, "a zip holds at least its end record").toBeGreaterThanOrEqual(ZIP_END_RECORD_BYTES);
  expect(file.readUInt32LE(0), "the zip's first local file header").toBe(ZIP_LOCAL_HEADER);
  const searchFrom = Math.max(0, file.length - ZIP_END_RECORD_BYTES - ZIP_MAX_COMMENT_BYTES);
  let end = -1;
  for (let at = file.length - ZIP_END_RECORD_BYTES; at >= searchFrom && end < 0; at -= 1) {
    if (file.readUInt32LE(at) === ZIP_END_OF_DIRECTORY) end = at;
  }
  expect(end, "the zip's end of central directory record").toBeGreaterThan(0);
  const entries = file.readUInt16LE(end + 10);
  const directorySize = file.readUInt32LE(end + 12);
  const directoryOffset = file.readUInt32LE(end + 16);
  const commentLength = file.readUInt16LE(end + 20);
  expect(end + ZIP_END_RECORD_BYTES + commentLength, "the end record closes the file").toBe(file.length);
  expect(entries, "the zip lists its files").toBeGreaterThan(0);
  expect(directoryOffset + directorySize, "the central directory ends at the end record").toBe(end);
  expect(file.readUInt32LE(directoryOffset), "the central directory's first header").toBe(ZIP_CENTRAL_HEADER);
}
