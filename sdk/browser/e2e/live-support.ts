import {
  expect,
  type BrowserContext,
  type Frame,
  type Page,
  type Request,
} from "@playwright/test";
import { readFile, realpath, rename, writeFile } from "node:fs/promises";
import { dirname, relative, resolve } from "node:path";
import type { Tracker } from "../src/index";
import type { ClientEvent, Notice, Options } from "../src/types";

declare global {
  interface Window {
    tracker: Tracker;
    notices: Notice[];
    ready: boolean;
    liveCreate: (options: Options) => Tracker;
  }
}

export type LivePhase =
  | "healthy"
  | "unavailable"
  | "capacity"
  | "event-race"
  | "rate-limited"
  | "two-tabs"
  | "offline-online"
  | "pagehide-beacon"
  | "gone-one-tab"
  | "quota-stop";
export type LiveEnvironment = Readonly<{
  phase: LivePhase;
  endpoint: string;
  project: string;
  pausedProject: string;
  deletingProject: string;
  origin: string;
  evidence: string;
}>;
export type Evidence = Readonly<{
  phase: string;
  accepted: readonly ClientEvent[];
  rejected: readonly string[];
  unconfirmed: readonly string[];
  notices: readonly Notice[];
}>;
type Arrival = Readonly<{ request: Request; at: number }>;

export async function fixtureControl(
  action: "arm" | "ready" | "release",
  eventId?: string,
): Promise<void> {
  const prefix = process.env.METRILARK_SDK_LIVE_CONTROL;
  const evidence = process.env.METRILARK_SDK_LIVE_EVIDENCE;
  if (
    !prefix ||
    !evidence ||
    dirname(prefix) !== dirname(evidence) ||
    !resolve(prefix).startsWith(`${dirname(evidence)}/control-`)
  ) {
    throw new Error("Live control must be beside the private evidence");
  }
  if (action === "ready") {
    await expect
      .poll(
        async () => {
          try {
            return await readFile(`${prefix}.ready`, "utf8");
          } catch (error) {
            if (
              error instanceof Error &&
              "code" in error &&
              error.code === "ENOENT"
            )
              return "";
            throw error;
          }
        },
        { timeout: 40_000 },
      )
      .toBe("ready\n");
    return;
  }
  const temporary = `${prefix}.${action}.pending`;
  await writeFile(temporary, JSON.stringify({ event_id: eventId }), {
    flag: "wx",
    mode: 0o600,
  });
  await rename(temporary, `${prefix}.${action}`);
}

export function environment(phase: LiveEnvironment["phase"]): LiveEnvironment {
  const required = (name: string): string => {
    const value = process.env[name];
    if (!value) throw new Error(`Live browser contract requires ${name}`);
    return value;
  };
  const endpoint = required("METRILARK_INGEST_URL");
  const url = new URL(endpoint);
  if (
    url.protocol !== "https:" ||
    url.hostname !== "ingest.metrilark.localhost" ||
    url.pathname !== "/v1/events" ||
    url.username ||
    url.password ||
    url.search ||
    url.hash
  ) {
    throw new Error(
      "Live browser endpoint must be the local Caddy ingestion host",
    );
  }
  const origin = required("METRILARK_BROWSER_ORIGIN");
  if (origin !== "https://example.com")
    throw new Error("The tenant owner origin must be https://example.com");
  return {
    phase,
    endpoint,
    origin,
    project: required("METRILARK_BROWSER_PUBLIC_ID"),
    pausedProject: required("METRILARK_BROWSER_PAUSED_PUBLIC_ID"),
    deletingProject: required("METRILARK_BROWSER_DELETING_PUBLIC_ID"),
    evidence: required("METRILARK_SDK_LIVE_EVIDENCE"),
  };
}

export async function ownerPage(
  context: BrowserContext,
  env: LiveEnvironment,
): Promise<void> {
  const bundle = await readFile(
    new URL("../dist/index.js", import.meta.url),
    "utf8",
  );
  // These are only owner-page fixtures. No route handler matches the ingest host.
  await context.route(`${env.origin}/**`, async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/__tracker.js") {
      await route.fulfill({
        contentType: "text/javascript; charset=utf-8",
        headers: {
          "Access-Control-Allow-Origin": "*",
          "Cross-Origin-Resource-Policy": "cross-origin",
        },
        body: bundle,
      });
      return;
    }
    await route.fulfill({
      contentType: "text/html; charset=utf-8",
      body: `<!doctype html>
      <meta charset="utf-8"><title>Real ingestion tracker contract</title>
      <script type="module">
        import { createTracker } from '/__tracker.js';
        // Options exposes no jitter provider. Scope deterministic retry jitter
        // to this synthetic owner page; UUIDs still use crypto.getRandomValues.
        Math.random = () => 0;
        window.liveCreate = createTracker; window.notices = []; window.ready = true;
      </script>`,
    });
  });
  // Chromium's local-network permission is confined to the synthetic owner page.
  await context.grantPermissions(["local-network-access"], {
    origin: env.origin,
  });
}

export async function openTracker(
  page: Page,
  env: LiveEnvironment,
  project = env.project,
  fragment = "",
): Promise<void> {
  await page.goto(`${env.origin}/sdk-live${fragment}`);
  await page.waitForFunction(() => window.ready);
  await page.evaluate(
    ({ project, endpoint }) => {
      window.tracker = window.liveCreate({
        project,
        endpoint,
        mode: "manual",
        onResult: (notice) => {
          window.notices = [...window.notices, notice];
        },
      });
    },
    { project, endpoint: env.endpoint },
  );
}

export async function opaqueFrame(
  page: Page,
  env: LiveEnvironment,
  name: string,
): Promise<Frame> {
  await page.evaluate((name) => {
    const frame = document.createElement("iframe");
    frame.id = name;
    frame.sandbox.add("allow-scripts");
    frame.allow = "local-network-access *; local-network *; loopback-network *";
    frame.src = `/${name}`;
    document.body.append(frame);
  }, name);
  await expect
    .poll(() =>
      page.frames().some((frame) => frame.url() === `${env.origin}/${name}`),
    )
    .toBe(true);
  const frame = page
    .frames()
    .find((frame) => frame.url() === `${env.origin}/${name}`);
  if (!frame) throw new Error("Opaque owner frame did not load");
  // Module load is independent of the frozen animation/timer clock used below.
  await frame.waitForLoadState("load");
  expect(await frame.evaluate(() => window.ready)).toBe(true);
  await frame.evaluate(
    ({ project, endpoint }) => {
      window.tracker = window.liveCreate({ project, endpoint, mode: "manual" });
    },
    { project: env.project, endpoint: env.endpoint },
  );
  return frame;
}

export function requestHasEvent(request: Request, eventId: string): boolean {
  // Step-zero controls deliberately send invalid JSON; do not parse those bodies.
  if (!request.postData()?.includes(eventId)) return false;
  const body = request.postDataJSON() as
    ({ events?: ClientEvent[] } & Partial<ClientEvent>) | null;
  return (
    body?.event_id === eventId ||
    body?.events?.some((event) => event.event_id === eventId) === true
  );
}

export function observe(
  context: BrowserContext,
  endpoint: string,
): () => readonly Arrival[] {
  let arrivals: readonly Arrival[] = [];
  context.on("request", (request) => {
    if (request.url().startsWith(endpoint))
      arrivals = [...arrivals, { request, at: Date.now() }];
  });
  return () => arrivals;
}

export function eventIn(
  arrivals: readonly Arrival[],
  eventId: string,
): ClientEvent {
  const events = arrivals
    .filter(({ request }) => requestHasEvent(request, eventId))
    .flatMap(({ request }) => {
      const body = request.postDataJSON() as {
        events?: ClientEvent[];
      } & Partial<ClientEvent>;
      return body.events ?? (body.event_id ? [body as ClientEvent] : []);
    });
  const event = events.find((candidate) => candidate.event_id === eventId);
  if (!event) throw new Error("Expected tracker event was not sent");
  expect(event.schema_version).toBe(1);
  expect(Number.isFinite(Date.parse(event.occurred_at))).toBe(true);
  return event;
}

export async function writeEvidence(
  env: LiveEnvironment,
  evidence: Evidence,
  arrivals: readonly Arrival[],
  detachedRequests: readonly Request[] = [],
): Promise<void> {
  const root = await realpath(resolve(import.meta.dirname, "../../.."));
  const directory = await realpath(dirname(env.evidence));
  const location = relative(root, directory);
  if (
    !location ||
    location.startsWith("..") ||
    resolve(env.evidence) !== env.evidence
  ) {
    throw new Error(
      "Browser evidence must be an absolute path in a worktree subdirectory",
    );
  }
  const requests = await Promise.all(
    arrivals.map(async ({ request, at }) => {
      // Detached keepalive requests may have no protocol response even after the
      // journal commits. Never wait for one; the driver verifies their exact IDs.
      const response = detachedRequests.includes(request)
        ? null
        : await request.response();
      return {
        method: request.method(),
        at,
        status: response?.status() ?? null,
        request_id: (await response?.headerValue("x-request-id")) ?? null,
        retry_after: (await response?.headerValue("retry-after")) ?? null,
      };
    }),
  );
  // Refuse clobbering evidence from an earlier attempt, including a symlink.
  await writeFile(
    env.evidence,
    `${JSON.stringify({ ...evidence, requests })}\n`,
    { mode: 0o600, flag: "wx" },
  );
}
