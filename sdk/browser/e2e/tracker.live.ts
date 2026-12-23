import { expect, test, type Page } from "@playwright/test";
import type { ClientEvent, Notice } from "../src/types";
import {
  environment,
  eventIn,
  fixtureControl,
  observe,
  opaqueFrame,
  openTracker,
  ownerPage,
  requestHasEvent,
  writeEvidence,
} from "./live-support";

const phase = process.env.METRILARK_SDK_LIVE_PHASE;
const LIVE_PHASES = [
  "healthy",
  "unavailable",
  "capacity",
  "event-race",
  "rate-limited",
  "two-tabs",
  "offline-online",
  "pagehide-beacon",
  "gone-one-tab",
  "quota-stop",
] as const;
if (phase && !(LIVE_PHASES as readonly string[]).includes(phase))
  throw new Error("Unknown browser live phase");
const noticeSnapshot = (page: Page): Promise<Notice[]> =>
  page.evaluate(() => window.notices);
const eventId = (value: string | undefined): string => {
  expect(value).toMatch(/^[0-9a-f-]{36}$/);
  if (!value) throw new Error("Tracker did not enqueue the event");
  return value;
};

if (!phase || phase === "healthy")
  test("healthy tracker contract through real Caddy and ingestion", async ({
    page,
    context,
  }) => {
    const env = environment("healthy");
    await ownerPage(context, env);
    const arrivals = observe(context, env.endpoint);
    let accepted: readonly ClientEvent[] = [];
    let beaconIds: readonly string[] = [];
    let rejected: readonly string[] = [];
    let notices: readonly Notice[] = [];

    await test.step("step 0 precedes lookup and body validation over readable simple CORS", async () => {
      await openTracker(page, env);
      const credentialTail = "&pid=mlk_prod_sk_synthetic";
      const boundaryCases = [
        { rawBytes: 4096, status: 403, code: "wrong_key_type" },
        { rawBytes: 4097, status: 400, code: "invalid_payload" },
      ].map((scenario) => ({
        ...scenario,
        contentType: "text/plain",
        query: `?x=${"a".repeat(scenario.rawBytes - 2 - credentialTail.length)}${credentialTail}`,
      }));
      for (const scenario of boundaryCases) {
        expect(new TextEncoder().encode(scenario.query.slice(1))).toHaveLength(
          scenario.rawBytes,
        );
      }
      const cases = [
        {
          query: "",
          contentType: "text/plain",
          status: 401,
          code: "unauthorized",
        },
        {
          query: "?pid=mlk_prod_sk_synthetic",
          contentType: "text/plain",
          status: 403,
          code: "wrong_key_type",
        },
        {
          query: `?pid=${env.project}&pid=second`,
          contentType: "text/plain",
          status: 400,
          code: "invalid_payload",
        },
        {
          query: `?pid=${env.project}&dt=one&dt=two`,
          contentType: "text/plain",
          status: 400,
          code: "diagnostic_token_invalid",
        },
        {
          query: `?pid=${env.pausedProject}`,
          contentType: "text/plain;charset=iso-8859-1",
          status: 415,
          code: "unsupported_media_type",
        },
        {
          query: `?pid=${env.pausedProject}`,
          contentType: "text/plain",
          status: 429,
          code: "quota_exceeded",
          retryAfter: "300",
        },
        {
          // OpenAPI / 3-06: bad dt is refused before pause so strangers cannot probe it.
          query: `?pid=${env.pausedProject}&dt=any`,
          contentType: "text/plain",
          status: 400,
          code: "diagnostic_token_invalid",
        },
        ...boundaryCases,
      ];
      for (const scenario of cases) {
        const result = await page.evaluate(
          async ({ endpoint, query, contentType }) => {
            const response = await fetch(`${endpoint}${query}`, {
              method: "POST",
              mode: "cors",
              credentials: "omit",
              referrerPolicy: "no-referrer",
              headers: { "Content-Type": contentType },
              body: "{",
            });
            return {
              type: response.type,
              status: response.status,
              body: await response.json(),
              requestId: response.headers.get("X-Request-Id"),
              retryAfter: response.headers.get("Retry-After"),
            };
          },
          { ...scenario, endpoint: env.endpoint },
        );
        expect(result.type).toBe("cors");
        expect(result.status).toBe(scenario.status);
        expect(result.body).toMatchObject({
          code: scenario.code,
          request_id: result.requestId,
        });
        expect(result.requestId).toMatch(/^[0-9a-f-]{36}$/i);
        expect(result.retryAfter).toBe(
          "retryAfter" in scenario ? (scenario.retryAfter ?? null) : null,
        );
        expect(result.body).not.toHaveProperty("details");
      }
    });

    await test.step("the actual tracker receives an accepted ACK with no preflight or credentials", async () => {
      await context.addCookies([
        {
          name: "sdk_live_canary",
          value: "private",
          domain: "ingest.metrilark.localhost",
          path: "/",
          secure: true,
        },
      ]);
      const id = eventId(
        await page.evaluate(async () => {
          const id = window.tracker.track("sdk_live_purchase", {
            plan: "pro",
            quantity: 2,
          });
          await window.tracker.flush();
          return id;
        }),
      );
      const acknowledgements = await noticeSnapshot(page);
      expect(acknowledgements).toContainEqual(
        expect.objectContaining({ event_id: id, status: "accepted" }),
      );
      // Public-browser ACKs intentionally omit the journal timestamp.
      expect(
        acknowledgements.find((notice) => notice.event_id === id),
      ).not.toHaveProperty("accepted_at");
      const event = eventIn(arrivals(), id);
      expect(event).toMatchObject({
        name: "sdk_live_purchase",
        url: "https://example.com/sdk-live",
        properties: { plan: "pro", quantity: 2 },
      });
      const request = arrivals().find(({ request }) =>
        request.postData()?.includes(id),
      )?.request;
      expect(await request?.allHeaders()).toMatchObject({
        origin: env.origin,
        "content-type": "text/plain;charset=UTF-8",
      });
      expect(await request?.headerValue("cookie")).toBeNull();
      expect(await request?.headerValue("referer")).toBeNull();
      expect(await request?.headerValue("x-metrilark-project")).toBeNull();
      expect(new URL(request?.url() ?? "").searchParams.get("sdk")).toBe(
        "browser/0.1.0",
      );
      accepted = [...accepted, event];
      notices = [...notices, ...(await noticeSnapshot(page))];
    });

    await test.step("paused environment exposes 429/300 and stops the tracker until reload", async () => {
      await openTracker(page, env, env.pausedProject);
      const start = arrivals().length;
      const id = eventId(
        await page.evaluate(async () => {
          const id = window.tracker.track("sdk_live_paused");
          await window.tracker.flush();
          return id;
        }),
      );
      const response = await arrivals()[start]?.request.response();
      expect(response?.status()).toBe(429);
      expect(await response?.headerValue("retry-after")).toBe("300");
      expect(await response?.json()).toMatchObject({ code: "quota_exceeded" });
      expect(await noticeSnapshot(page)).toContainEqual(
        expect.objectContaining({
          event_id: id,
          status: "stopped",
          code: "quota_exceeded",
        }),
      );
      expect(
        await page.evaluate(async () => {
          const id = window.tracker.track("after_pause");
          await window.tracker.flush();
          return id;
        }),
      ).toBeUndefined();
      expect(arrivals().length - start).toBe(1);
      rejected = [...rejected, id];
      notices = [...notices, ...(await noticeSnapshot(page))];
    });

    // Issued token before the unknown-token probe: diagnostic EPS is 1/s, so a
    // failed dt immediately followed by a valid one races the same IP bucket.
    await test.step("issued diagnostic dt is accepted once (3-06 S6)", async () => {
      const token = process.env.METRILARK_BROWSER_DIAGNOSTIC_TOKEN;
      expect(token).toMatch(/^mlk_prod_dt_/);
      const start = arrivals().length;
      await openTracker(page, env, env.project, `#tab=keep&mlk_diag=${token}`);
      expect(await page.evaluate(() => location.hash)).toBe("#tab=keep");
      await page.evaluate(() => window.tracker.flush());
      const diagnostic = arrivals()
        .slice(start)
        .find(
          ({ request }) =>
            new URL(request.url()).searchParams.get("dt") === token,
        )?.request;
      expect(new URL(diagnostic?.url() ?? "").searchParams.get("dt")).toBe(
        token,
      );
      const payload = diagnostic?.postDataJSON() as ClientEvent;
      expect(payload).toMatchObject({ schema_version: 1, name: "pageview" });
      expect(payload).not.toHaveProperty("events");
      const response = await diagnostic?.response();
      expect(response?.status()).toBe(202);
      expect(await response?.json()).toMatchObject({
        results: [{ status: "accepted" }],
      });
      await expect
        .poll(() => noticeSnapshot(page))
        .toContainEqual(
          expect.objectContaining({
            event_id: payload.event_id,
            status: "accepted",
          }),
        );
      accepted = [...accepted, eventIn(arrivals(), payload.event_id)];
      notices = [...notices, ...(await noticeSnapshot(page))];
      // Diagnostic EPS is 1/s per IP; let the bucket refill before the unknown probe.
      await page.waitForTimeout(1_100);
    });

    await test.step("dt is sent once as a raw event; unknown token permits ordinary recovery", async () => {
      const token = "mlk_prod_dt_00000000000000000000000000000test";
      const start = arrivals().length;
      await openTracker(page, env, env.project, `#tab=keep&mlk_diag=${token}`);
      expect(await page.evaluate(() => location.hash)).toBe("#tab=keep");
      await page.evaluate(() => window.tracker.flush());
      const diagnostic = arrivals()
        .slice(start)
        .find(
          ({ request }) =>
            new URL(request.url()).searchParams.get("dt") === token,
        )?.request;
      expect(new URL(diagnostic?.url() ?? "").searchParams.get("dt")).toBe(
        token,
      );
      const payload = diagnostic?.postDataJSON() as ClientEvent;
      expect(payload).toMatchObject({ schema_version: 1, name: "pageview" });
      expect(payload).not.toHaveProperty("events");
      const response = await diagnostic?.response();
      expect(response?.status()).toBe(400);
      expect(await response?.json()).toMatchObject({
        code: "diagnostic_token_invalid",
      });
      await expect
        .poll(() => noticeSnapshot(page))
        .toContainEqual(
          expect.objectContaining({
            event_id: payload.event_id,
            status: "dropped",
            code: "diagnostic_token_invalid",
          }),
        );
      const id = eventId(
        await page.evaluate(async () => {
          const id = window.tracker.track("sdk_live_after_diagnostic");
          await window.tracker.flush();
          return id;
        }),
      );
      expect(await noticeSnapshot(page)).toContainEqual(
        expect.objectContaining({ event_id: id, status: "accepted" }),
      );
      const ordinary = arrivals().find(({ request }) =>
        request.postData()?.includes(id),
      )?.request;
      expect(new URL(ordinary?.url() ?? "").searchParams.has("dt")).toBe(false);
      accepted = [...accepted, eventIn(arrivals(), id)];
      rejected = [...rejected, payload.event_id];
      notices = [...notices, ...(await noticeSnapshot(page))];
    });

    await test.step("a connected opaque frame proves Origin:null through the production pagehide handler", async () => {
      await openTracker(page, env);
      await page.evaluate(() => window.tracker.destroy());
      // Freeze the parent and every child timer before enqueueing in either frame:
      // ordinary one-second flushes must not race the pagehide beacon assertions.
      const eventTime = new Date();
      await page.clock.install({ time: new Date(0) });
      await page.clock.pauseAt(eventTime);
      const frame = await opaqueFrame(page, env, "opaque-connected");
      const id = eventId(
        await frame.evaluate(() =>
          window.tracker.track("sdk_live_opaque_connected_beacon"),
        ),
      );
      const answer = context.waitForEvent(
        "response",
        (response) =>
          response.url().startsWith(env.endpoint) &&
          requestHasEvent(response.request(), id),
      );
      // Dispatch the real DOM lifecycle event; do not replace sendBeacon or call
      // queue internals. Keeping the frame attached preserves response/Origin data.
      await frame.evaluate(() =>
        dispatchEvent(new PageTransitionEvent("pagehide")),
      );
      const response = await answer;
      const request = response.request();
      expect(response.status()).toBe(202);
      expect(requestHasEvent(request, id)).toBe(true);
      expect(request.resourceType()).toBe("ping");
      // sendBeacon's Blob type reaches the wire lowercased (charset=utf-8).
      expect(await request.allHeaders()).toMatchObject({
        origin: "null",
        "content-type": expect.stringMatching(/^text\/plain;charset=utf-8$/i),
      });
      expect(new URL(request.url()).searchParams.has("dt")).toBe(false);
      expect(Buffer.byteLength(request.postData() ?? "")).toBeLessThanOrEqual(
        60_000,
      );
      const event = eventIn(arrivals(), id);
      expect(event).toMatchObject({
        name: "sdk_live_opaque_connected_beacon",
        url: "https://example.com/opaque-connected",
      });
      accepted = [...accepted, event];
      beaconIds = [...beaconIds, id];
      await frame.evaluate(() => window.tracker.destroy());
      await page.evaluate(() =>
        document.getElementById("opaque-connected")?.remove(),
      );
    });

    // No step removes a frame to fire a native pagehide: Chromium hands the
    // detached frame's keepalive beacon to the browser process, and under
    // Playwright it was sometimes never issued or never reached ingest (2-34).
    // The step above drives the same production pagehide handler and sendBeacon.
    for (const id of beaconIds)
      expect(
        arrivals().filter(({ request }) => requestHasEvent(request, id)),
      ).toHaveLength(1);
    expect(arrivals().every(({ request }) => request.method() === "POST")).toBe(
      true,
    );
    await writeEvidence(
      env,
      { phase: env.phase, accepted, rejected, unconfirmed: [], notices },
      arrivals(),
    );
  });

for (const scenario of [
  {
    phase: "event-race",
    title:
      "event key lock exposes class 1 and tracker recovers after Retry-After",
    status: 503,
    retryAfter: 1,
  },
  {
    phase: "rate-limited",
    title:
      "organization key share exposes rate_limited and tracker recovers after Retry-After",
    status: 429,
    retryAfter: 60,
  },
] as const)
  if (!phase || phase === scenario.phase)
    test(scenario.title, async ({ page, context }) => {
      // Includes up to 40 s fixture readiness, the normal 60 s Retry-After and ACK.
      test.setTimeout(150_000);
      const env = environment(scenario.phase);
      await ownerPage(context, env);
      const arrivals = observe(context, env.endpoint);
      await openTracker(page, env);
      // The SDK's normal offline guard preserves the generated ID before any
      // automatic flush in either phase. Restore connectivity only after fixture
      // readiness and the first-response subscription, so Node delays lose no ACK.
      await context.setOffline(true);
      await expect
        .poll(() => page.evaluate(() => navigator.onLine))
        .toBe(false);
      if (scenario.phase === "rate-limited") await fixtureControl("ready");
      const id = eventId(
        await page.evaluate(() =>
          window.tracker.track("sdk_live_recovered_retry"),
        ),
      );
      if (scenario.phase === "event-race") {
        await fixtureControl("arm", id);
        await fixtureControl("ready");
      }
      expect(arrivals()).toHaveLength(0);
      const firstAnswer = page
        .waitForResponse(
          (response) =>
            response.url().startsWith(env.endpoint) &&
            requestHasEvent(response.request(), id),
        )
        .then(async (response) => {
          expect(response.status()).toBe(scenario.status);
          // The driver releases the event lock on the server's event_id_race
          // counter, independently of this Node response callback.
          if (scenario.phase === "rate-limited")
            await fixtureControl("release");
          return response;
        });
      await context.setOffline(false);
      await page.evaluate(() => {
        void window.tracker.flush();
      });
      const response = await firstAnswer;
      expect(await response.headerValue("retry-after")).toBe(
        String(scenario.retryAfter),
      );
      expect(await response.json()).toMatchObject(
        scenario.phase === "event-race"
          ? { code: "temporarily_unavailable" }
          : { code: "rate_limited", scope: "organization" },
      );
      const firstTiming = response.request().timing();
      expect(firstTiming.responseStart).toBeGreaterThanOrEqual(0);
      await page.evaluate(() => window.tracker.flush());
      // Poll the retained requests, so Node/IPC delays cannot miss attempt two or
      // turn a premature retry into a false pass. Chromium timings decide the gap.
      await expect
        .poll(
          () =>
            arrivals().filter(({ request }) => requestHasEvent(request, id))
              .length,
          { timeout: 75_000 },
        )
        .toBeGreaterThanOrEqual(2);
      const second = arrivals().filter(({ request }) =>
        requestHasEvent(request, id),
      )[1]?.request;
      if (!second) throw new Error("Tracker retry was not observed");
      const accepted = await second.response();
      expect(accepted?.status()).toBe(202);
      expect(await accepted?.json()).toMatchObject({
        results: [{ event_id: id, status: "accepted" }],
      });
      const secondTiming = second.timing();
      expect(secondTiming.requestStart).toBeGreaterThanOrEqual(0);
      expect(
        secondTiming.startTime +
          secondTiming.requestStart -
          firstTiming.startTime -
          firstTiming.responseStart,
      )
        // Chromium timings and browser timers have millisecond resolution.
        .toBeGreaterThanOrEqual(scenario.retryAfter * 1_000 - 2);
      expect(second.postDataBuffer()).toEqual(
        response.request().postDataBuffer(),
      );
      await expect
        .poll(() => noticeSnapshot(page))
        .toContainEqual(
          expect.objectContaining({ event_id: id, status: "accepted" }),
        );
      await page.evaluate(() => window.tracker.destroy());
      expect(arrivals()).toHaveLength(2);
      await writeEvidence(
        env,
        {
          phase: env.phase,
          accepted: [eventIn(arrivals(), id)],
          rejected: [],
          unconfirmed: [],
          notices: await noticeSnapshot(page),
        },
        arrivals(),
      );
    });

if (!phase || phase === "two-tabs")
  test("two tabs keep independent event IDs through real ingestion", async ({
    page,
    context,
  }) => {
    // G2-10 / G-27: each tab has its own queue and event_id (ADR-0002 §11).
    const env = environment("two-tabs");
    await ownerPage(context, env);
    const arrivals = observe(context, env.endpoint);
    const second = await context.newPage();
    await openTracker(page, env);
    await openTracker(second, env);
    const firstId = eventId(
      await page.evaluate(async () => {
        const id = window.tracker.track("sdk_live_two_tabs");
        await window.tracker.flush();
        return id;
      }),
    );
    const secondId = eventId(
      await second.evaluate(async () => {
        const id = window.tracker.track("sdk_live_two_tabs");
        await window.tracker.flush();
        return id;
      }),
    );
    expect(firstId).not.toBe(secondId);
    await expect
      .poll(() => noticeSnapshot(page))
      .toContainEqual(
        expect.objectContaining({ event_id: firstId, status: "accepted" }),
      );
    await expect
      .poll(() => noticeSnapshot(second))
      .toContainEqual(
        expect.objectContaining({ event_id: secondId, status: "accepted" }),
      );
    const accepted = [
      eventIn(arrivals(), firstId),
      eventIn(arrivals(), secondId),
    ];
    await page.evaluate(() => window.tracker.destroy());
    await second.evaluate(() => window.tracker.destroy());
    await writeEvidence(
      env,
      {
        phase: env.phase,
        accepted,
        rejected: [],
        unconfirmed: [],
        notices: [
          ...(await noticeSnapshot(page)),
          ...(await noticeSnapshot(second)),
        ],
      },
      arrivals(),
    );
  });

if (!phase || phase === "offline-online")
  test("offline then online keeps the same event ID and bytes", async ({
    page,
    context,
  }) => {
    // G2-10: offline spends no attempt; recovery keeps ID/bytes (ADR-0002 §11).
    const env = environment("offline-online");
    await ownerPage(context, env);
    const arrivals = observe(context, env.endpoint);
    await openTracker(page, env);
    await context.setOffline(true);
    await expect.poll(() => page.evaluate(() => navigator.onLine)).toBe(false);
    const id = eventId(
      await page.evaluate(async () => {
        const id = window.tracker.track("sdk_live_offline_online");
        await window.tracker.flush();
        return id;
      }),
    );
    expect(arrivals()).toHaveLength(0);
    expect(
      await page.evaluate(() => ({
        local: localStorage.length,
        session: sessionStorage.length,
      })),
    ).toEqual({ local: 0, session: 0 });
    await context.setOffline(false);
    await page.evaluate(() => {
      void window.tracker.flush();
    });
    await expect
      .poll(
        () =>
          arrivals().filter(({ request }) => requestHasEvent(request, id))
            .length,
      )
      .toBe(1);
    await expect
      .poll(() => noticeSnapshot(page))
      .toContainEqual(
        expect.objectContaining({ event_id: id, status: "accepted" }),
      );
    await page.evaluate(() => window.tracker.destroy());
    await writeEvidence(
      env,
      {
        phase: env.phase,
        accepted: [eventIn(arrivals(), id)],
        rejected: [],
        unconfirmed: [],
        notices: await noticeSnapshot(page),
      },
      arrivals(),
    );
  });

if (!phase || phase === "pagehide-beacon")
  test("pagehide sends one beacon with a stable ID through real ingestion", async ({
    page,
    context,
  }) => {
    // G2-10: production pagehide → one sendBeacon, same ID (ADR-0010 / G-27).
    const env = environment("pagehide-beacon");
    await ownerPage(context, env);
    const arrivals = observe(context, env.endpoint);
    await openTracker(page, env);
    await page.evaluate(() => window.tracker.destroy());
    const eventTime = new Date();
    await page.clock.install({ time: new Date(0) });
    await page.clock.pauseAt(eventTime);
    const frame = await opaqueFrame(page, env, "pagehide-beacon");
    const id = eventId(
      await frame.evaluate(() =>
        window.tracker.track("sdk_live_pagehide_beacon"),
      ),
    );
    const answer = context.waitForEvent(
      "response",
      (response) =>
        response.url().startsWith(env.endpoint) &&
        requestHasEvent(response.request(), id),
    );
    await frame.evaluate(() =>
      dispatchEvent(new PageTransitionEvent("pagehide")),
    );
    const response = await answer;
    expect(response.status()).toBe(202);
    expect(response.request().resourceType()).toBe("ping");
    expect(
      Buffer.byteLength(response.request().postData() ?? ""),
    ).toBeLessThanOrEqual(60_000);
    expect(
      arrivals().filter(({ request }) => requestHasEvent(request, id)),
    ).toHaveLength(1);
    await frame.evaluate(() => window.tracker.destroy());
    await writeEvidence(
      env,
      {
        phase: env.phase,
        accepted: [eventIn(arrivals(), id)],
        rejected: [],
        unconfirmed: [],
        notices: await noticeSnapshot(page),
      },
      arrivals(),
    );
  });

if (!phase || phase === "gone-one-tab")
  test("a 410 in one tab stops that tab only; the other keeps sending", async ({
    page,
    context,
  }) => {
    // G2-10 / ADR-0002 §11: 410 project_unavailable is a per-tab memory flag.
    const env = environment("gone-one-tab");
    await ownerPage(context, env);
    const arrivals = observe(context, env.endpoint);
    const second = await context.newPage();
    await openTracker(page, env, env.deletingProject);
    await openTracker(second, env);
    const stoppedId = eventId(
      await page.evaluate(async () => {
        const id = window.tracker.track("sdk_live_gone_tab");
        await window.tracker.flush();
        return id;
      }),
    );
    await expect
      .poll(() => noticeSnapshot(page))
      .toContainEqual(
        expect.objectContaining({
          event_id: stoppedId,
          status: "stopped",
          code: "project_unavailable",
        }),
      );
    expect(
      await page.evaluate(() => window.tracker.track("after_410")),
    ).toBeUndefined();
    const aliveId = eventId(
      await second.evaluate(async () => {
        const id = window.tracker.track("sdk_live_other_tab");
        await window.tracker.flush();
        return id;
      }),
    );
    await expect
      .poll(() => noticeSnapshot(second))
      .toContainEqual(
        expect.objectContaining({ event_id: aliveId, status: "accepted" }),
      );
    await page.evaluate(() => window.tracker.destroy());
    await second.evaluate(() => window.tracker.destroy());
    await writeEvidence(
      env,
      {
        phase: env.phase,
        accepted: [eventIn(arrivals(), aliveId)],
        rejected: [stoppedId],
        unconfirmed: [],
        notices: [
          ...(await noticeSnapshot(page)),
          ...(await noticeSnapshot(second)),
        ],
      },
      arrivals(),
    );
  });

if (!phase || phase === "quota-stop")
  test("quota_exceeded exposes Retry-After 300 and stops the tracker", async ({
    page,
    context,
  }) => {
    // G2-10 / ADR-0002 §11 + ADR-0004 §13: browser clears queue until reload.
    const env = environment("quota-stop");
    await ownerPage(context, env);
    const arrivals = observe(context, env.endpoint);
    await openTracker(page, env, env.pausedProject);
    const start = arrivals().length;
    const id = eventId(
      await page.evaluate(async () => {
        const id = window.tracker.track("sdk_live_quota_stop");
        await window.tracker.flush();
        return id;
      }),
    );
    const response = await arrivals()[start]?.request.response();
    expect(response?.status()).toBe(429);
    expect(await response?.headerValue("retry-after")).toBe("300");
    expect(await response?.json()).toMatchObject({ code: "quota_exceeded" });
    expect(await noticeSnapshot(page)).toContainEqual(
      expect.objectContaining({
        event_id: id,
        status: "stopped",
        code: "quota_exceeded",
      }),
    );
    expect(
      await page.evaluate(async () => {
        const next = window.tracker.track("after_quota");
        await window.tracker.flush();
        return next;
      }),
    ).toBeUndefined();
    expect(arrivals().length - start).toBe(1);
    await page.evaluate(() => window.tracker.destroy());
    await writeEvidence(
      env,
      {
        phase: env.phase,
        accepted: [],
        rejected: [id],
        unconfirmed: [],
        notices: await noticeSnapshot(page),
      },
      arrivals(),
    );
  });

for (const scenario of [
  {
    phase: "unavailable",
    title: "unavailable journal exposes class 5 and tracker honors Retry-After",
    min: 4,
    max: 6,
  },
  {
    phase: "capacity",
    title: "closed journal exposes class 15 and tracker honors Retry-After",
    min: 12,
    max: 18,
  },
] as const)
  if (!phase || phase === scenario.phase)
    test(scenario.title, async ({ page, context }) => {
      const env = environment(scenario.phase);
      await ownerPage(context, env);
      const arrivals = observe(context, env.endpoint);
      await openTracker(page, env);
      const firstAnswer = page.waitForResponse((response) =>
        response.url().startsWith(env.endpoint),
      );
      const id = eventId(
        await page.evaluate(() => {
          const id = window.tracker.track("sdk_live_retry");
          void window.tracker.flush();
          return id;
        }),
      );
      const response = await firstAnswer;
      expect(response.status()).toBe(503);
      expect(await response.json()).toMatchObject({
        code: "temporarily_unavailable",
      });
      const retryAfter = Number(await response.headerValue("retry-after"));
      expect(retryAfter).toBeGreaterThanOrEqual(scenario.min);
      expect(retryAfter).toBeLessThanOrEqual(scenario.max);
      const firstTiming = response.request().timing();
      expect(firstTiming.responseStart).toBeGreaterThanOrEqual(0);
      const secondArrival = context.waitForEvent("request", {
        predicate: (request) =>
          request.url() === response.url() && request !== response.request(),
        timeout: 30_000,
      });
      // An explicit flush cannot cut the server's pause short. Compare Chromium's
      // network timings, so a delayed Node wake-up cannot produce a false failure.
      await page.evaluate(() => window.tracker.flush());
      const second = await secondArrival;
      // requestStart is populated when headers arrive; a real journal ACK deadline
      // may take 25 s in addition to Retry-After, beyond waitForResponse's default.
      expect(await second.response()).not.toBeNull();
      const secondTiming = second.timing();
      expect(secondTiming.requestStart).toBeGreaterThanOrEqual(0);
      expect(arrivals()).toHaveLength(2);
      expect(
        secondTiming.startTime +
          secondTiming.requestStart -
          firstTiming.startTime -
          firstTiming.responseStart,
      ).toBeGreaterThanOrEqual(retryAfter * 1_000 - 100);
      expect(second.postData()).toBe(response.request().postData());
      expect(eventIn(arrivals(), id)).toMatchObject({
        name: "sdk_live_retry",
        url: "https://example.com/sdk-live",
      });
      expect(
        arrivals().every(({ request }) => request.method() === "POST"),
      ).toBe(true);
      await page.evaluate(() => window.tracker.destroy());
      await writeEvidence(
        env,
        {
          phase: env.phase,
          accepted: [],
          rejected: scenario.phase === "capacity" ? [id] : [],
          unconfirmed: scenario.phase === "unavailable" ? [id] : [],
          notices: await noticeSnapshot(page),
        },
        arrivals(),
      );
    });
