import type { Request, Response } from "@playwright/test";
import { gateHeaderProblems, gateIsEmptyNormalization, gateIsPrefetch, gateIsRscNormalization, gateRedirectProblems, gateResponseKind, type GateHeader, type GateResponseKind } from "./gate-response-headers";
import { gateBeforeDeadline, gateFailureProblem } from "./gate-observation-deadline";

type ObservableResponse = Pick<Response, "url" | "status" | "headersArray" | "text"> & {
  request(): Pick<Request, "headersArray">;
};
type BodyState = "empty-status" | "captured" | "redirect-body-unavailable" | "unavailable" | "cancelled-before-route" | "cancelled-redirect-tail";
type CapturedResponse = {
  readonly requestId?: number;
  readonly path: string; readonly status: number; readonly kind: GateResponseKind | null; readonly prefetch: boolean; readonly rscRequest: boolean;
  readonly problems: readonly string[]; readonly bodyProblems: readonly string[];
  readonly observations: readonly string[];
  readonly body: BodyState;
  readonly emptyNormalization?: true;
};
/** Private input: full URL is used for normalization matching, never diagnostics. */
export type GateFetchedResponse = {
  readonly url: string; readonly path: string; readonly status: number; readonly responseHeaders: readonly GateHeader[];
  readonly requestHeaders: readonly GateHeader[]; readonly text: string;
};
type ResponseObservation = {
  record(response: ObservableResponse, requestId?: number, options?: { readonly duringSetup?: boolean; readonly deadline?: number }): Promise<void>;
  recordFetched(response: Promise<GateFetchedResponse | null>, path: string, requestId?: number): void;
  expectDocumentTail(response: Promise<void>, path: string, requestId?: number, deadline?: number): void;
  recordRedirectCancelled(path: string, requestId: number): void;
  recordRetainedInterception(): void;
  recordUnrouted(path: string, requestId: number, cancelled: boolean): void;
  recordNativeMissing(path: string, requestId: number, cancelled: boolean): void;
  finish(markers?: readonly string[]): Promise<readonly CapturedResponse[]>;
};

type PrivateCapture = { readonly entry: CapturedResponse; readonly text?: string; readonly responseHeaders?: readonly GateHeader[] };
type CapturedBody = { readonly state: BodyState; readonly problems: readonly string[]; readonly text?: string };

// A protocol body that never settles is a failed observation, not a hang until
// the 180 s test timeout: report it explicitly and keep the check failing.
export const GATE_BODY_SETTLE_TIMEOUT_MS = 20_000;
const BODY_UNAVAILABLE = "expected response body unavailable";
const BODY_NOT_SETTLED = "response body did not settle before observation deadline";

function isRedirect(status: number): boolean {
  return status === 301 || status === 302 || status === 303 || status === 307 || status === 308;
}

function settleBody(response: ObservableResponse, status: number, deadline: number): Promise<CapturedBody> {
  // 204/205/304 have no representation; Playwright can withhold redirect
  // bodies, but any redirect body it does expose must still pass the scan.
  if (status === 204 || status === 205 || status === 304) return Promise.resolve({ state: "empty-status", problems: [] });
  return gateBeforeDeadline(() => response.text().then((value): CapturedBody => ({ state: "captured", problems: [], text: value }),
    (): CapturedBody => isRedirect(status) ? { state: "redirect-body-unavailable", problems: [] } : { state: "unavailable", problems: [BODY_UNAVAILABLE] }), deadline)
    .catch(() => ({ state: "unavailable", problems: [BODY_NOT_SETTLED] }));
}

function capture(path: string, status: number, requestId: number | undefined, responseHeaders: readonly GateHeader[] | null,
  requestHeaders: readonly GateHeader[] | null, body: CapturedBody, url: string): PrivateCapture {
  const kind = gateResponseKind(path, responseHeaders ?? []);
  const rscRequest = requestHeaders?.some(({ name, value }) => name.toLowerCase() === "rsc" && value === "1") ?? false;
  const nextRedirect = !path.startsWith("/api/") && status >= 300 && status < 400;
  const normalization = gateIsRscNormalization(url, status, responseHeaders ?? [], requestHeaders ?? []);
  const emptyNormalization = body.state === "redirect-body-unavailable" && gateIsEmptyNormalization(status, responseHeaders ?? [], normalization, body.text, true);
  const redirect = path.startsWith("/api/") ? { headerProblems: [], bodyProblems: [] }
    : gateRedirectProblems(status, responseHeaders ?? [], normalization, body.text, body.state === "redirect-body-unavailable");
  return { responseHeaders: responseHeaders ?? [], ...(body.text === undefined ? {} : { text: body.text }), entry: { ...(requestId === undefined ? {} : { requestId }), path, status, kind,
    prefetch: (kind === "html" || kind === "rsc" || rscRequest) && gateIsPrefetch(requestHeaders ?? []), rscRequest,
    problems: [...new Set([...(responseHeaders === null ? ["response headers unavailable"] : kind === null || nextRedirect ? [] : gateHeaderProblems(kind, responseHeaders)),
      ...(requestHeaders === null ? ["request headers unavailable"] : []), ...redirect.headerProblems])],
    ...(emptyNormalization ? { emptyNormalization: true } : {}), body: body.state, bodyProblems: [...body.problems, ...redirect.bodyProblems], observations: [] } };
}

async function captureResponse(response: ObservableResponse, path: string, status: number, deadline: number, requestId?: number,
  observeSetupAuthBody = false): Promise<PrivateCapture> {
  // Start before header awaits or navigation can discard the protocol body.
  const body = settleBody(response, status, deadline);
  const [responseHeaders, requestHeaders] = await Promise.all([
    gateBeforeDeadline(() => response.headersArray(), deadline).catch(() => null),
    gateBeforeDeadline(() => response.request().headersArray(), deadline).catch(() => null),
  ]);
  const capturedBody = await body;
  const result = capture(path, status, requestId, responseHeaders, requestHeaders, capturedBody, response.url());
  // Only body unavailability in known setup AUTH traffic is observational.
  // Keep its state honest; available bodies and all header errors stay strict.
  return observeSetupAuthBody && capturedBody.state === "unavailable"
    ? { ...result, entry: { ...result.entry, bodyProblems: [], observations: capturedBody.problems.map((problem) => `SETUP auth: ${problem}`) } }
    : result;
}

function unavailable(path: string, status: number, requestId: number | undefined, problem: string): PrivateCapture {
  return { entry: { ...(requestId === undefined ? {} : { requestId }), path, status, kind: null, prefetch: false, rscRequest: false,
    problems: [problem], body: "unavailable", bodyProblems: [BODY_UNAVAILABLE], observations: [] } };
}

function missingCapture(path: string, requestId: number, problem: string, cancelled: boolean,
  observation: string, body: BodyState = "cancelled-before-route"): Promise<PrivateCapture> {
  const result = unavailable(path, 0, requestId, problem);
  return Promise.resolve(cancelled ? { entry: { ...result.entry, body, problems: [], bodyProblems: [], observations: [observation] } } : result);
}

async function finishCaptures(responses: readonly Promise<PrivateCapture | null>[], foreignMarkers: readonly string[]): Promise<readonly CapturedResponse[]> {
  const captures: (PrivateCapture | null)[] = [];
  // An in-flight routed request can register its redirect hops while the
  // first batch settles. Include those bodies in this same cutoff.
  let offset = 0;
  while (offset < responses.length) {
    const pending = responses.slice(offset);
    offset += pending.length;
    captures.push(...await Promise.all(pending));
  }
  return captures.filter((capture): capture is PrivateCapture => capture !== null).map(({ entry, text, responseHeaders = [] }) => ({ ...entry,
    problems: [...entry.problems, ...(responseHeaders.some(({ name, value }) => foreignMarkers.some((marker) => name.includes(marker) || value.includes(marker)))
      ? ["foreign tenant marker in response headers"] : [])], bodyProblems: [
    ...entry.bodyProblems, ...(text !== undefined && foreignMarkers.some((marker) => text.includes(marker)) ? ["foreign tenant marker in response body"] : []),
  ] }));
}

/** Keep diagnostics credential-free: no bodies, header values or native errors. */
export function createGateResponseObservation(foreignMarker: string | readonly string[], timeoutMs = GATE_BODY_SETTLE_TIMEOUT_MS): ResponseObservation {
  const responses: Promise<PrivateCapture | null>[] = [];
  return {
    record(response: ObservableResponse, requestId?: number, options = {}): Promise<void> {
      const path = new URL(response.url()).pathname;
      const status = response.status();
      const observeSetupAuthBody = options.duringSetup === true && path.startsWith("/api/auth/");
      const pending = captureResponse(response, path, status, options.deadline ?? Date.now() + timeoutMs, requestId, observeSetupAuthBody)
        .catch(() => unavailable(path, status, requestId, "response observation unavailable"));
      responses.push(pending);
      return pending.then(() => undefined);
    },
    recordFetched(response: Promise<GateFetchedResponse | null>, path: string, requestId?: number): void {
      // The route handler holds the complete server bytes, so even an empty
      // redirect body is a captured representation.
      responses.push(gateBeforeDeadline(() => response, Date.now() + timeoutMs, "fetch").then((fetched) => fetched === null ? null : capture(fetched.path, fetched.status, requestId, fetched.responseHeaders, fetched.requestHeaders,
        { state: "captured", problems: [], text: fetched.text }, fetched.url),
      (error: unknown) => unavailable(path, 0, requestId, gateFailureProblem(error, "fetch"))));
    },
    expectDocumentTail(response: Promise<void>, path: string, requestId?: number, deadline = Date.now() + timeoutMs): void {
      responses.push(gateBeforeDeadline(() => response, deadline, "redirect").then(() => null,
        (error: unknown) => unavailable(path, 0, requestId, `document redirect tail not observed at cutoff; ${gateFailureProblem(error, "redirect")}`)));
    },
    recordRetainedInterception(): void {
      responses.push(Promise.resolve(unavailable("/", 0, undefined, "gate route cleanup failed: abort unconfirmed; interception retained")));
    },
    recordUnrouted(path: string, requestId: number, cancelled: boolean): void {
      responses.push(missingCapture(path, requestId, "admitted tenant request was not routed", cancelled, "admitted tenant request cancelled before route"));
    },
    recordNativeMissing(path: string, requestId: number, cancelled: boolean): void {
      responses.push(missingCapture(path, requestId, "native tenant response not observed at cutoff", cancelled, "native tenant request cancelled before response; no body captured"));
    },
    recordRedirectCancelled(path: string, requestId: number): void {
      responses.push(missingCapture(path, requestId, "", true, "native redirect tail cancelled before response; no body captured", "cancelled-redirect-tail"));
    },
    finish: (markers = []) => finishCaptures(responses, [...(typeof foreignMarker === "string" ? [foreignMarker] : foreignMarker), ...markers]),
  };
}
