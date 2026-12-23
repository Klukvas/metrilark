import type { APIResponse, BrowserContext, Request, Response, Route } from "@playwright/test";
import { createGateResponseObservation, type GateFetchedResponse } from "./gate-response-observation";
import { gateIsPrefetch } from "./gate-response-headers";
import { createGateRouteDrain } from "./gate-route-drain";
import { createGateRouteAdmission } from "./gate-route-admission";
import { createGateNativeResponseArrival } from "./gate-native-response-arrival";
import { gateBeforeDeadline, gateFailure } from "./gate-observation-deadline";

type SessionContext = Pick<BrowserContext, "on" | "off" | "route" | "unroute">;
type SessionRequest = { readonly requestId: number; readonly path: string; readonly prefetch: boolean; readonly rscRequest: boolean };
type SidebarPrefetchEvidence = { readonly status: "INCOMPLETE_BODY" | "SEEN" | "NONE_OBSERVED"; readonly requests: number;
  readonly capturedBodies: number; readonly missingBodyPaths: readonly string[]; readonly qualification: string };

// One original deadline covers fetch, body, delivery and native redirect tails.
export const GATE_ROUTE_FETCH_TIMEOUT_MS = 30_000;
const MAX_REDIRECTS = 3;
const CLEANUP_TIMEOUT_MS = 5_000;

type FetchedPage = { readonly response: APIResponse; readonly body: Buffer; readonly capture: GateFetchedResponse };

async function fetchPage(route: Route, entry: Request, url: URL, deadline: number): Promise<FetchedPage> {
  const response = await gateBeforeDeadline(() => route.fetch({ maxRedirects: 0,
    timeout: Math.max(1, deadline - Date.now()) }), deadline, "fetch");
  const body = await gateBeforeDeadline(() => response.body(), deadline, "body");
  if (!Buffer.isBuffer(body)) throw gateFailure(new Error("body unavailable"), "body");
  return { response, body, capture: { url: url.href, path: url.pathname, status: response.status(), responseHeaders: response.headersArray(),
    requestHeaders: headerList(entry), text: body.toString("utf8") } };
}

function redirectTarget(page: Pick<GateFetchedResponse, "status" | "responseHeaders">, current: URL, origin: string, redirects: number): URL | null {
  if (![301, 302, 303, 307, 308].includes(page.status)) return null;
  const locations = page.responseHeaders.filter(({ name }) => name.toLowerCase() === "location");
  if (redirects >= MAX_REDIRECTS || locations.length !== 1 || !locations[0]?.value.trim()) throw new Error("gate redirect unavailable");
  const target = new URL(locations[0].value, current);
  if (target.origin !== origin || target.username || target.password) throw new Error("gate redirect unavailable");
  return target;
}

function headerList(entry: Pick<Request, "headers">): { name: string; value: string }[] {
  return Object.entries(entry.headers()).map(([name, value]) => ({ name, value }));
}

function isTenantPagePath(pathname: string): boolean {
  return pathname.startsWith("/o/") || pathname === "/account";
}

function isTenantApiPath(pathname: string): boolean {
  return pathname === "/api/v1/orgs" || pathname.startsWith("/api/v1/orgs/") || pathname === "/api/session"
    || pathname === "/api/me" || pathname.startsWith("/api/me/");
}

/** Documents and RSC (incl. Next prefetch) reads; everything else stays native. */
function isRoutedPageRequest(entry: Pick<Request, "method" | "resourceType" | "headers">): boolean {
  return entry.method() === "GET" && (entry.resourceType() === "document" || entry.headers()["rsc"] === "1");
}

type RedirectTail = { readonly done: Promise<void>; readonly resolve: () => void; readonly reject: () => void };

class GateTenantSession {
  readonly observation: ReturnType<typeof createGateResponseObservation>;
  readonly traffic: SessionRequest[] = [];
  private readonly drain = createGateRouteDrain();
  private readonly nativeArrival = createGateNativeResponseArrival(this.drain,
    (entry, cancelled) => this.observation.recordNativeMissing(new URL(entry.url()).pathname, this.identify(this.roots.get(entry) ?? entry), cancelled));
  private readonly admission = createGateRouteAdmission(this.drain,
    (entry) => this.observation.recordUnrouted(new URL(entry.url()).pathname, this.identify(entry), true),
    (entry) => {
      this.hasUnconfirmedAbort = true;
      this.observation.recordUnrouted(new URL(entry.url()).pathname, this.identify(entry), false);
    });
  private readonly requestIds = new Map<Request, number>();
  private readonly admitted = new Set<Request>();
  private readonly routed = new Set<Request>();
  private readonly redirects = new Set<Request>();
  private readonly responded = new Set<Request>();
  private readonly cancelledTails = new Set<RedirectTail>();
  private readonly roots = new Map<Request, Request>();
  private readonly depths = new Map<Request, number>();
  private readonly deadlines = new Map<Request, number>();
  private readonly tails = new Map<Request, RedirectTail>();
  private isDuringSetup = true;
  private isRouteInstalled = false;
  private hasUnconfirmedAbort = false;

  constructor(private readonly context: SessionContext, private readonly origin: string, private readonly timeoutMs: number) {
    this.observation = createGateResponseObservation([], timeoutMs);
  }

  private identify(entry: Request): number {
    const existing = this.requestIds.get(entry);
    if (existing !== undefined) return existing;
    const id = this.requestIds.size + 1;
    this.requestIds.set(entry, id);
    return id;
  }

  private deadline(root: Request): number {
    const existing = this.deadlines.get(root);
    if (existing !== undefined) return existing;
    const deadline = Date.now() + this.timeoutMs;
    this.deadlines.set(root, deadline);
    return deadline;
  }

  private failRedirect(entry: Request, path: string): void {
    const root = this.roots.get(entry) ?? entry;
    this.observation.recordFetched(Promise.reject(gateFailure(new Error("redirect unavailable"), "redirect")), path, this.identify(root));
    this.tails.get(entry)?.reject();
  }

  private readonly request = (entry: Request): void => {
    const url = new URL(entry.url());
    const previous = entry.redirectedFrom?.();
    if (previous && this.redirects.has(previous)) {
      const root = this.roots.get(previous) ?? previous;
      this.redirects.add(entry);
      this.roots.set(entry, root);
      this.requestIds.set(entry, this.identify(root));
      this.depths.set(entry, (this.depths.get(previous) ?? 0) + 1);
      const tail = this.tails.get(previous);
      if (tail) this.tails.set(entry, tail);
      if (url.origin !== this.origin || url.username || url.password || (this.depths.get(entry) ?? 0) > MAX_REDIRECTS) {
        this.failRedirect(entry, url.pathname);
      }
    } else {
      if (!this.drain.accepting()) return;
      this.admitted.add(entry);
      const root = previous ? this.roots.get(previous) ?? previous : entry;
      this.roots.set(entry, root);
      this.depths.set(entry, previous ? (this.depths.get(previous) ?? 0) + 1 : 0);
      const deadline = this.deadline(root);
      if (!this.routed.has(entry) && this.matcher(url) && this.eligible(entry, url)) {
        if (!previous && this.isRouteInstalled) this.admission.reserve(entry, deadline);
        else this.nativeArrival.expect(entry, deadline);
      }
    }
    const root = this.roots.get(entry) ?? entry;
    if (url.origin === this.origin) this.traffic.push({ requestId: this.identify(root), path: url.pathname,
      prefetch: gateIsPrefetch(headerList(root)), rscRequest: root.headers()["rsc"] === "1" });
  };

  private readonly requestFailed = (entry: Request): void => {
    this.admission.cancel(entry);
    this.nativeArrival.cancel(entry);
    const tail = this.tails.get(entry);
    // Only an unresponded native hop confirms browser cancellation. A routed
    // harness abort or a late failure cannot excuse captured body errors.
    if (!tail || !entry.redirectedFrom?.() || this.routed.has(entry) || this.responded.has(entry) || this.cancelledTails.has(tail)) return;
    this.cancelledTails.add(tail);
    this.observation.recordRedirectCancelled(new URL(entry.url()).pathname, this.identify(this.roots.get(entry) ?? entry));
    tail.resolve();
  };

  private readonly response = (entry: Response): void => {
    const request = entry.request();
    if (this.routed.has(request) || (!this.drain.accepting() && !this.admitted.has(request) && !this.redirects.has(request))) return;
    const url = new URL(entry.url());
    if (url.origin !== this.origin || !(this.redirects.has(request) || isTenantPagePath(url.pathname) || url.pathname.startsWith("/api/"))) return;
    this.responded.add(request);
    const root = this.roots.get(request) ?? request;
    const deadline = this.deadline(root);
    const captured = this.observation.record(entry, this.identify(root), { deadline,
      duringSetup: this.isDuringSetup && url.pathname.startsWith("/api/auth/") });
    if ([301, 302, 303, 307, 308].includes(entry.status())) {
      if (this.nativeArrival.pending(request) && !this.redirects.has(request)) this.expectTail(request, url.pathname, deadline);
      this.observation.recordFetched(gateBeforeDeadline(async () => {
        redirectTarget({ status: entry.status(), responseHeaders: await entry.headersArray() }, url, this.origin, this.depths.get(request) ?? 0);
        return null;
      }, deadline, "redirect").catch((error: unknown) => {
        this.tails.get(request)?.reject();
        throw error;
      }), url.pathname, this.identify(root));
    } else if (this.redirects.has(request)) {
      void this.drain.track(captured.then(() => this.tails.get(request)?.resolve()));
    }
    void this.nativeArrival.claim(request, () => captured);
  };

  private expectTail(entry: Request, path: string, deadline: number): void {
    this.redirects.add(entry);
    this.roots.set(entry, this.roots.get(entry) ?? entry);
    this.depths.set(entry, this.depths.get(entry) ?? 0);
    let resolve = (): void => {};
    let reject = (): void => {};
    const done = gateBeforeDeadline(() => new Promise<void>((yes, no) => {
      resolve = yes;
      reject = () => no(gateFailure(new Error("redirect tail unavailable"), "redirect"));
    }), deadline, "redirect");
    this.tails.set(entry, { done, resolve, reject });
    void this.drain.track(done);
    this.observation.expectDocumentTail(done, path, this.identify(this.roots.get(entry) ?? entry), deadline);
  }

  private async capture(route: Route, entry: Request, deadline: number): Promise<null> {
    const url = new URL(entry.url());
    const page = await fetchPage(route, entry, url, deadline);
    // Preserve the complete representation independently of delivery. A failed
    // fulfill must still expose bad cache headers and foreign tenant markers.
    this.observation.recordFetched(Promise.resolve(page.capture), url.pathname, this.identify(entry));
    let target: URL | null;
    try { target = redirectTarget(page.capture, url, this.origin, 0); }
    catch (error) { throw gateFailure(error, "redirect"); }
    if (target) this.expectTail(entry, url.pathname, deadline);
    await gateBeforeDeadline(() => route.fulfill({ response: page.response, body: page.body }), deadline, "fulfill");
    return null;
  }

  private async handle(route: Route, entry: Request, deadline: number): Promise<void> {
    const path = new URL(entry.url()).pathname;
    this.routed.add(entry);
    const capture = this.capture(route, entry, deadline);
    this.observation.recordFetched(capture, path, this.identify(entry));
    try { await capture; }
    catch {
      // Delivery failure is already a strict observation; cleanup must never
      // acquire a new request budget or allow an unobserved network fallback.
      await this.abort(route, deadline);
    }
  }

  private async abort(route: Route, deadline: number): Promise<void> {
    let confirmed = false;
    try {
      const aborted = route.abort("failed").then(() => { confirmed = true; }, () => undefined);
      // Let an already settled abort confirm without acquiring a fresh budget.
      await Promise.resolve();
      if (!confirmed && Date.now() < deadline) await gateBeforeDeadline(() => aborted, deadline).catch(() => undefined);
    } catch {
      this.hasUnconfirmedAbort = true;
      return;
    }
    if (!confirmed) this.hasUnconfirmedAbort = true;
  }

  private readonly matcher = (url: URL): boolean => url.origin === this.origin && (isTenantPagePath(url.pathname) || isTenantApiPath(url.pathname));
  private eligible(entry: Request, url: URL): boolean { return isTenantApiPath(url.pathname) || isRoutedPageRequest(entry); }
  private readonly handler = (route: Route): Promise<void> => {
    const entry = route.request();
    const state = this.admission.state(entry);
    if (state === "cancelled" || state === "expired") return this.drain.track(this.abort(route, this.deadline(entry)));
    const claimed = this.admission.claim(entry, (deadline) => this.handle(route, entry, deadline));
    if (claimed) return claimed;
    const nativeClaimed = this.nativeArrival.claim(entry, (deadline) => this.handle(route, entry, deadline));
    if (nativeClaimed) return nativeClaimed;
    if (!this.drain.accepting() || !this.eligible(entry, new URL(entry.url()))) return route.fallback();
    return this.drain.track(this.handle(route, entry, this.deadline(entry)));
  };

  private stop(): Promise<void> {
    return this.drain.stop(async () => {
      this.context.off("request", this.request);
      this.context.off("requestfailed", this.requestFailed);
      this.context.off("response", this.response);
      if (this.hasUnconfirmedAbort) {
        this.observation.recordRetainedInterception();
        return;
      }
      await gateBeforeDeadline(() => this.context.unroute(this.matcher, this.handler), Date.now() + Math.min(this.timeoutMs, CLEANUP_TIMEOUT_MS))
        .catch(() => { throw new Error("gate route cleanup failed or timed out"); });
    });
  }

  async run<T>(setup: () => Promise<T>, exercise: (fixture: T, observation: ReturnType<typeof createGateResponseObservation>, traffic: readonly SessionRequest[]) => Promise<void>): Promise<void> {
    this.context.on("request", this.request);
    this.context.on("requestfailed", this.requestFailed);
    this.context.on("response", this.response);
    try {
      await gateBeforeDeadline(() => this.context.route(this.matcher, this.handler), Date.now() + this.timeoutMs);
      this.isRouteInstalled = true;
      const fixture = await setup();
      this.isDuringSetup = false;
      await exercise(fixture, { ...this.observation, finish: async (markers) => {
        await this.stop();
        return this.observation.finish(markers);
      } }, this.traffic);
    } finally { await this.stop(); }
  }
}

/** Fetch and fulfill accepted tenant routes before removing interception. */
export function runGateTenantSession<T>(context: SessionContext, origin: string, setup: () => Promise<T>,
  exercise: (fixture: T, observation: ReturnType<typeof createGateResponseObservation>, traffic: readonly SessionRequest[]) => Promise<void>,
  options: { readonly timeoutMs?: number } = {}): Promise<void> {
  return new GateTenantSession(context, origin, options.timeoutMs ?? GATE_ROUTE_FETCH_TIMEOUT_MS).run(setup, exercise);
}

/** NONE is a qualified observation, never invented prefetch-body evidence. */
export function gateSidebarPrefetchEvidence(paths: ReadonlySet<string>, traffic: readonly { requestId?: number; path: string; prefetch: boolean; rscRequest?: boolean }[],
  responses: Awaited<ReturnType<ReturnType<typeof createGateResponseObservation>["finish"]>>): SidebarPrefetchEvidence {
  const requests = traffic.filter((entry) => paths.has(entry.path) && entry.prefetch);
  const observed = responses.filter((entry) => (paths.has(entry.path) && entry.prefetch)
    || requests.some((request) => request.requestId !== undefined && request.requestId === entry.requestId));
  type Captured = typeof observed[number];
  const sameRequest = (first: Captured, second: Captured): boolean => first.requestId === undefined ? first === second : first.requestId === second.requestId;
  const isCancelled = (entry: Captured): boolean => entry.status === 0
    && (entry.body === "cancelled-before-route" || entry.body === "cancelled-redirect-tail");
  const rscRequest = (entry: Captured): boolean => entry.rscRequest || requests.some((request) => request.rscRequest
    && request.requestId !== undefined && request.requestId === entry.requestId);
  // Intent comes from the original request, so an HTML/API error cannot
  // masquerade as an RSC prefetch. All redirect-hop checks must also pass.
  const captured = observed.filter((entry) => entry.body === "captured" && ![301, 302, 303, 307, 308].includes(entry.status)
    && (!rscRequest(entry) || (entry.status === 200 && entry.kind === "rsc"
      && observed.filter((hop) => sameRequest(entry, hop)).every((hop) => hop.problems.length === 0 && hop.bodyProblems.length === 0
        && ([301, 302, 303, 307, 308].includes(hop.status) || (hop.status === 200 && hop.kind === "rsc") || isCancelled(hop))))));
  // A previous body at the same path cannot cover a new in-flight request.
  // Unidentified requests fail closed; path deduplication is diagnostics only.
  const cancelled = (requestId: number | undefined): boolean => requestId !== undefined
    && observed.some((entry) => entry.requestId === requestId && isCancelled(entry))
    && observed.filter((entry) => entry.requestId === requestId).every((entry) => entry.problems.length === 0 && entry.bodyProblems.length === 0);
  const missingRequests = requests.filter((request) => !cancelled(request.requestId) && (request.requestId === undefined
    || !captured.some((entry) => entry.requestId === request.requestId)));
  // Cancellation settles waiting, not received bytes. Only a checked redirect
  // can end without a final body, and it never supplies captured-body proof.
  const missingResponses = observed.filter((entry) => !(isCancelled(entry) && cancelled(entry.requestId))
    && !(cancelled(entry.requestId) && [301, 302, 303, 307, 308].includes(entry.status)
      && (entry.body === "captured" || (entry.body === "redirect-body-unavailable" && entry.emptyNormalization)))
    && !(entry.body === "redirect-body-unavailable" && entry.emptyNormalization && captured.some((final) => sameRequest(entry, final)))
    && (entry.body !== "captured" || (rscRequest(entry) && !captured.some((final) => sameRequest(entry, final)))));
  const missingBodyPaths = [...new Set([...missingRequests.map((entry) => entry.path), ...missingResponses.map((entry) =>
    requests.find((request) => request.requestId !== undefined && request.requestId === entry.requestId)?.path ?? entry.path)])];
  return { status: missingBodyPaths.length ? "INCOMPLETE_BODY" : captured.length ? "SEEN" : "NONE_OBSERVED", requests: requests.length,
    capturedBodies: captured.length, missingBodyPaths,
    qualification: missingBodyPaths.length ? "Incomplete prefetch evidence: an observed request has no qualifying final body at the cutoff; RSC requires HTTP 200 text/x-component with passing cache and body checks; earlier bodies do not cover later requests."
      : captured.length ? "Observed real own sidebar prefetch bodies; body and cache checks apply"
      : requests.length ? "Observed sidebar prefetch requests cancelled before a final response; no final body was captured. This does not prove prefetch-body isolation or disablement."
      : "No own sidebar prefetch observed over the full session; source uses default NextLink behavior. This does not prove prefetch-body isolation or disablement." };
}

/** Final live assertion seam; diagnostics are attached before calling it. */
export function gateRequireSidebarPrefetchEvidence(evidence: SidebarPrefetchEvidence): void {
  if (evidence.status !== "SEEN" || evidence.capturedBodies < 1 || evidence.missingBodyPaths.length) throw new Error("INCOMPLETE FAIL: sidebar prefetch body evidence unavailable");
}
