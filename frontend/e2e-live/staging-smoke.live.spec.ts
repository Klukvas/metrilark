import {
  expect,
  test,
  type APIRequestContext,
  type Response,
} from "@playwright/test";
import { z } from "zod";

import { useDemoSession } from "../e2e-shared/live-session";

/**
 * 4-14 staging-smoke phase 2 on the local staging stand (scripts/dev/staging-up.sh):
 * the demo site's SDK pageview goes through Caddy to ingest (202 accepted), then
 * through the journal, worker and ClickHouse into getOverview of the demo project.
 * The demo account comes from scripts/dev/stand_bootstrap.py via stack.env;
 * the live global setup logs it in through the form once for the run.
 */

const INGEST_TIMEOUT_MS = 60_000;
const OVERVIEW_TIMEOUT_MS = 120_000; // watermark lag ~31 s + flush (4-14 risk R-4)

const ingestResultSchema = z
  .object({
    results: z
      .array(
        z
          .object({
            index: z.number().int(),
            status: z.string(),
            code: z.string().optional(),
          })
          .passthrough(),
      )
      .min(1),
  })
  .passthrough();
const overviewSchema = z
  .object({
    data: z
      .object({
        metrics: z.array(
          z
            .object({ key: z.string(), value: z.number().nullable() })
            .passthrough(),
        ),
      })
      .passthrough(),
  })
  .passthrough();

function standValue(name: string): string {
  const value = process.env[name];
  if (!value)
    throw new Error(
      `${name} is missing: run on the local staging stand (scripts/dev/staging-up.sh up)`,
    );
  return value;
}

const utcDate = (at: Date): string => at.toISOString().slice(0, 10);

async function overviewPageviews(
  request: APIRequestContext,
  path: string,
): Promise<number> {
  const response = await request.get(path);
  // expect.poll retries a thrown probe; the last error is in the timeout report.
  if (response.status() !== 200)
    throw new Error(`getOverview HTTP ${response.status()}`);
  const overview = overviewSchema.parse(await response.json());
  return (
    overview.data.metrics.find((metric) => metric.key === "pageviews")?.value ??
    0
  );
}

test("staging stand: demo site pageview reaches getOverview of its project", async ({
  page,
}) => {
  const demoUrl = standValue("METRILARK_LIVE_DEMO_URL");
  const ingestUrl = standValue("METRILARK_LIVE_INGEST_URL");
  const organization = standValue("METRILARK_LIVE_DEMO_ORG_ID");
  const project = standValue("METRILARK_LIVE_DEMO_PROJECT_ID");

  // The SDK retries a retryable refusal (503 with Retry-After) on its own; a
  // just-created organization may need one quota cycle. Wait for its 202.
  const isEvents = (response: Response): boolean =>
    response.url().startsWith(`${ingestUrl}/v1/events`) &&
    response.request().method() === "POST";
  const refusals: string[] = [];
  page.on("response", (response) => {
    if (isEvents(response) && response.status() !== 202)
      refusals.push(String(response.status()));
  });
  const ingested = page.waitForResponse(
    (response) => isEvents(response) && response.status() === 202,
    { timeout: INGEST_TIMEOUT_MS },
  );
  await page.goto(demoUrl);
  const response = await ingested.catch((error: unknown) => {
    throw new Error(
      `no 202 from ingest; earlier statuses: ${refusals.join(",") || "none"}`,
      { cause: error },
    );
  });
  const sentOn = utcDate(new Date());
  const result = ingestResultSchema.parse(await response.json());
  expect(result.results.map((entry) => entry.status)).toEqual(["accepted"]);

  // The live global setup logged the demo owner in through the form on this stand.
  await useDemoSession(page);

  // The project's timezone is Etc/UTC; the period spans midnight if the test does.
  const overview = () => {
    const query = new URLSearchParams({
      environment: "production",
      from: sentOn,
      to: utcDate(new Date()),
    });
    return `/api/v1/orgs/${organization}/projects/${project}/reports/overview?${query.toString()}`;
  };
  await expect
    .poll(() => overviewPageviews(page.request, overview()), {
      timeout: OVERVIEW_TIMEOUT_MS,
      intervals: [2_000, 5_000],
    })
    .toBeGreaterThanOrEqual(1);
});
