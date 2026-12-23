import { readFile } from "node:fs/promises";
import { expect, test, type Locator, type Page, type Response } from "@playwright/test";
import { z } from "zod";

import {
  createExportApi, expectDownloadAudited, expectZipFile, exportFileApi, exportJob, exportsPath, parseExportJob,
  waitForNoJobsInFlight, waitForReady,
} from "../e2e-shared/export-live-flow";
import { expectNoAxeViolations } from "../e2e-shared/goals-live-flow";
import { useDemoSession } from "../e2e-shared/live-session";
import { demoStand, type DemoStand } from "../e2e-shared/report-live-flow";
import { expireExport, pauseExports, resumeExports } from "./export-lever";

/**
 * 4-13 S10 live «Экспорт» on the local staging stand, as the demo owner of the
 * run's shared session (no login of its own: `live-session.ts`). A job made
 * on the screen goes `queued` or `running` — the runner may claim it before
 * the answer — then `ready`; its file downloads whole through the browser
 * (length = `size_bytes`, a zip with its central directory) and the journal
 * gets `export.downloaded`. Past its week (B4) the file answers 410 and the
 * row says the file is gone. With both runner slots held by the stand (B3)
 * two jobs stay in flight, and a third answers 429 with `Retry-After`: the
 * button waits it out. afterAll resumes the runner whatever failed, so the
 * held jobs build and the next run starts with none in flight. Each run adds
 * three jobs to the organization's 20 per 24 hours.
 */

const IN_FLIGHT = ["queued", "running"];
/** The row follows its job by `getExport` every 10 s (EXPORT_POLL_MS); one poll plus the way back. */
const ROW_TIMEOUT_MS = 20_000;
const CONCURRENT_RETRY_SECONDS = "60";
const EXPIRED_TEXT = "Файл больше недоступен: его срок истёк или данные удалены. Запустите экспорт снова.";

const errorSchema = z.object({ code: z.string(), scope: z.string().optional() }).passthrough();

const exportList = (page: Page): Locator => page.getByRole("region", { name: "Ваши экспорты" });
const exportRows = (page: Page): Locator => exportList(page).getByRole("listitem");
const launch = (page: Page): Locator => page.getByRole("button", { name: "Запустить экспорт", exact: true });
const isCreateExport = (stand: DemoStand) => (response: Response): boolean =>
  response.request().method() === "POST" && new URL(response.url()).pathname === createExportApi(stand);

let readyExport: string | null = null;
let isPaused = false;

test.describe.configure({ mode: "serial" });

test.beforeEach(async ({ page }) => {
  await useDemoSession(page);
});

test.afterAll(async () => {
  if (isPaused) await resumeExports();
});

/** «Запустить экспорт» on the screen; returns the job of its 202, still in flight. */
async function launchExport(page: Page, stand: DemoStand): Promise<string> {
  const created = page.waitForResponse(isCreateExport(stand));
  await launch(page).click();
  const answer = await created;
  expect(answer.status(), `createExport: ${await answer.text()}`).toBe(202);
  const job = parseExportJob(await answer.json());
  expect(IN_FLIGHT, `${job.id} starts in flight`).toContain(job.state);
  return job.id;
}

test("live export: queued|running → ready → the file downloads whole; the journal has export.downloaded; axe", async ({ page }) => {
  const stand = demoStand();
  await waitForNoJobsInFlight(page.request, stand);
  await page.goto(exportsPath(stand));
  await expect(exportList(page)).toBeVisible();
  const id = await launchExport(page, stand);
  const job = await waitForReady(page.request, stand, id);

  // Newest first: the row of this job heads the organization's list.
  const row = exportRows(page).first();
  await expect(row).toContainText("Готов", { timeout: ROW_TIMEOUT_MS });
  await row.getByRole("button", { name: "Скачать", exact: true }).click();
  const link = row.getByRole("link", { name: /^Скачать файл/u });
  await expect(link).toHaveAttribute("href", exportFileApi(stand, id));
  const started = page.waitForEvent("download");
  await link.click();
  const download = await started;
  expect(await download.failure(), "the browser received the whole file").toBeNull();
  expect(download.suggestedFilename()).toBe(`metrilark-export-${id}.zip`);
  expectZipFile(await readFile(await download.path()), job.size_bytes);
  readyExport = id;

  await expectDownloadAudited(page.request, stand, id);
  await expectNoAxeViolations(page, "the export screen with a ready file");
});

test("live export: past its week (B4) the file answers 410 export_expired and the row says the file is gone", async ({ page }) => {
  const stand = demoStand();
  const id = readyExport;
  if (id === null) throw new Error("the download journey left no ready export to expire");
  await expireExport(id);
  const answer = await page.request.get(exportFileApi(stand, id));
  expect(answer.status(), "downloadExport past expires_at").toBe(410);
  expect(errorSchema.parse(await answer.json()).code).toBe("export_expired");

  await page.goto(exportsPath(stand));
  const row = exportRows(page).first();
  await expect(row).toContainText(EXPIRED_TEXT);
  await expect(row.getByRole("button", { name: "Скачать", exact: true })).toHaveCount(0);
  expect((await exportJob(page.request, stand, id)).state, "the job itself stays ready until the janitor").toBe("ready");
});

test("live export: two jobs held in flight by the stand (B3), a third answers 429 with Retry-After and the button waits; axe", async ({ page }) => {
  const stand = demoStand();
  await waitForNoJobsInFlight(page.request, stand);
  await pauseExports();
  isPaused = true;
  await page.goto(exportsPath(stand));
  await expect(exportList(page)).toBeVisible();

  // Each launch asks for other datasets: the same parameters would return the job already in flight.
  const held = [await launchExport(page, stand)];
  await page.getByRole("checkbox", { name: "Цели", exact: true }).uncheck();
  held.push(await launchExport(page, stand));
  expect(new Set(held).size, "two distinct jobs").toBe(2);

  await page.getByRole("checkbox", { name: "Разбивки", exact: true }).uncheck();
  const refused = page.waitForResponse(isCreateExport(stand));
  await launch(page).click();
  const answer = await refused;
  expect(answer.status(), "a third job in flight").toBe(429);
  expect(answer.headers()["retry-after"]).toBe(CONCURRENT_RETRY_SECONDS);
  const error = errorSchema.parse(await answer.json());
  expect([error.code, error.scope]).toEqual(["rate_limited", "organization"]);
  await expect(page.getByText(/^Осталось \d+ с\.$/u)).toBeVisible();
  await expect(launch(page)).toBeDisabled();
  for (const id of held) expect(IN_FLIGHT, `${id} is held`).toContain((await exportJob(page.request, stand, id)).state);
  await expectNoAxeViolations(page, "the export screen at the organization's limit");

  await resumeExports();
  isPaused = false;
  await waitForNoJobsInFlight(page.request, stand);
});
