// @vitest-environment jsdom
import ids from "@fixtures/vectors/ids.json";
import { cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ingestOriginFrom, type IngestOrigin } from "@/lib/integration/ingest-origin";
import { SDK_RELEASE } from "@/lib/integration/sdk-release";
import { buildSnippet } from "@/lib/integration/snippets";

import { NEXT_PROJECT, runSnippet, sdkPackage, snippetTypeErrors } from "./support/snippet-module";

/**
 * The browser snippets of the instruction start the real tracker
 * (`sdk/browser/src/script.ts`, 4-03 S2): the tag becomes
 * `document.currentScript`, the SDK source runs, and its first request must go
 * to the ingest origin with the snippet's PublicId and the SDK version of the
 * script path.
 */

type Tracker = Readonly<{ track: (name: string) => unknown; flush: () => Promise<void>; destroy: () => void }>;
type TrackerWindow = Window & { metrilark?: Tracker };

const INGEST = ingestOriginFrom({ METRILARK_INGEST_ORIGIN: "https://ingest.example.com" });
const PUBLIC_IDS = ids.public_ids.filter((item) => item.kind === "pk" && item.valid && item.input === item.normalized).map((item) => item.input);
const browserVersion = sdkPackage("browser").version;
const trackerWindow = window as TrackerWindow;

/** The tracker sends JSON text (`text/plain`), never a stream or form data. */
function bodyOf(init: RequestInit | undefined): unknown {
  if (typeof init?.body !== "string") throw new Error("The tracker sent a body that is not text");
  return JSON.parse(init.body);
}

const fetchMock = vi.fn((_url: string, init?: RequestInit) => {
  const { events } = bodyOf(init) as { events: { event_id: string }[] };
  return Promise.resolve(Response.json({ results: events.map((event, index) => ({ index, event_id: event.event_id, status: "accepted" })) }, { status: 202 }));
});

function snippetCode(stack: "js" | "nextjs", publicId: string, ingestOrigin: IngestOrigin = INGEST): string {
  const snippet = buildSnippet(stack, { publicId, ingestOrigin });
  if (snippet === null) throw new Error(`No ${stack} snippet for ${publicId}`);
  return snippet.code;
}

/** What the page does when it meets the tag: the script runs with it as `document.currentScript`. */
async function runTrackerFor(script: HTMLScriptElement): Promise<Tracker | undefined> {
  Object.defineProperty(document, "currentScript", { value: script, configurable: true });
  await import("../../../sdk/browser/src/script");
  return trackerWindow.metrilark;
}

/** The first request the tracker sends: the initial pageview of `data-mode` auto. */
async function firstRequest(tracker: Tracker): Promise<Readonly<{ url: URL; init: RequestInit | undefined }>> {
  await tracker.flush();
  const [url, init] = fetchMock.mock.calls[0] ?? [];
  if (url === undefined) throw new Error("The tracker sent nothing");
  return { url: new URL(url), init };
}

function expectIngestRequest(request: Readonly<{ url: URL; init: RequestInit | undefined }>, publicId: string, ingestOrigin: IngestOrigin = INGEST): void {
  expect(`${request.url.origin}${request.url.pathname}`).toBe(`${ingestOrigin}/v1/events`);
  expect(request.url.searchParams.get("pid")).toBe(publicId);
  expect(request.url.searchParams.get("sdk")).toBe(`browser/${browserVersion}`);
  expect(request.init?.method).toBe("POST");
  const { events } = bodyOf(request.init) as { events: { name: string }[] };
  expect(events.map((event) => event.name)).toEqual(["pageview"]);
}

beforeEach(() => {
  vi.resetModules();
  vi.stubGlobal("fetch", fetchMock);
});

afterEach(() => {
  cleanup();
  trackerWindow.metrilark?.destroy();
  Reflect.deleteProperty(trackerWindow, "metrilark");
  Reflect.deleteProperty(document, "currentScript");
  document.body.replaceChildren();
  fetchMock.mockClear();
  vi.unstubAllGlobals();
});

describe("the SDK release of the snippets", () => {
  it("is the version of sdk/browser, in the path the SDK build writes", () => {
    expect(SDK_RELEASE.browser.version).toBe(browserVersion);
    expect(SDK_RELEASE.browser.scriptPath).toBe(`/js/v${browserVersion}/script.js`);
  });
});

describe("plain JavaScript snippet", () => {
  function parseTag(code: string): HTMLScriptElement {
    const parsed = new DOMParser().parseFromString(code, "text/html");
    const elements = [...parsed.head.children, ...parsed.body.children];
    expect(elements).toHaveLength(1);
    const [script] = elements;
    if (!(script instanceof HTMLScriptElement)) throw new Error("The snippet is not a script tag");
    return script;
  }

  it.each(PUBLIC_IDS)("starts the real tracker, which reports to ingest as %s", async (publicId) => {
    const script = parseTag(snippetCode("js", publicId));
    expect(script.hasAttribute("async")).toBe(true);
    expect(script.src).toBe(`${INGEST}/js/v${browserVersion}/script.js`);
    expect(script.getAttribute("integrity")).toBe(SDK_RELEASE.browser.integrity);
    expect(script.getAttribute("crossorigin")).toBe("anonymous");

    const tracker = await runTrackerFor(script);
    expect(typeof tracker?.track).toBe("function");
    if (tracker === undefined) return;
    expectIngestRequest(await firstRequest(tracker), publicId);
  });

  it("leaves the tracker off when the tag's data-project is not a PublicId", async () => {
    const [publicId = ""] = PUBLIC_IDS;
    const script = parseTag(snippetCode("js", publicId).replace(publicId, "mlk_prod_pk_typo"));
    expect(await runTrackerFor(script)).toBeUndefined();
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("Next.js snippet", () => {
  async function renderSnippet(code: string, ingestOrigin: IngestOrigin): Promise<HTMLScriptElement> {
    const [{ default: Script }, jsxRuntime] = await Promise.all([import("next/script"), import("react/jsx-runtime")]);
    const moduleExports = await runSnippet(code, { "next/script": { __esModule: true, default: Script }, "react/jsx-runtime": jsxRuntime });
    const Component = moduleExports.MetrilarkScript;
    if (typeof Component !== "function") throw new Error("The snippet exports no MetrilarkScript component");
    render(jsxRuntime.jsx(Component as () => null, {}));
    return waitFor(() => {
      const script = document.querySelector(`script[src^="${ingestOrigin}"]`);
      if (!(script instanceof HTMLScriptElement)) throw new Error("next/script has not inserted the tag yet");
      return script;
    });
  }

  it("compiles against next/script", () => {
    for (const publicId of PUBLIC_IDS) expect(snippetTypeErrors(snippetCode("nextjs", publicId), NEXT_PROJECT)).toEqual([]);
  });

  // next/script loads a src once per page, so every case has an ingest host of its own.
  const cases = PUBLIC_IDS.map((publicId, index) => [publicId, ingestOriginFrom({ METRILARK_INGEST_ORIGIN: `https://ingest-${index}.example.com` })] as const);

  it.each(cases)("makes next/script insert a tag that starts the real tracker as %s", async (publicId, ingestOrigin) => {
    const script = await renderSnippet(snippetCode("nextjs", publicId, ingestOrigin), ingestOrigin);
    expect(script.src).toBe(`${ingestOrigin}/js/v${browserVersion}/script.js`);
    expect(script.getAttribute("integrity")).toBe(SDK_RELEASE.browser.integrity);
    expect(script.getAttribute("crossorigin")).toBe("anonymous");

    const tracker = await runTrackerFor(script);
    expect(typeof tracker?.track).toBe("function");
    if (tracker === undefined) return;
    expectIngestRequest(await firstRequest(tracker), publicId, ingestOrigin);
  });
});
