import { EventEmitter } from "node:events";
import { expect, type APIResponse, type BrowserContext, type Request, type Route } from "@playwright/test";

export const origin = "https://app.metrilark.localhost";
export const paths = ["/account", ...["projects", "team", "settings", "integration", "manage-projects", "project-settings"].map((path) => `/o/owned/${path}`)];
type Handler = (route: Route) => Promise<void>;
type Header = { readonly name: string; readonly value: string };
export type Outcome = { readonly body?: string; readonly status?: number; readonly location?: string; readonly cache?: string; readonly contentType?: string; readonly omitCache?: boolean;
  readonly fetchError?: Error; readonly bodyError?: Error; readonly missingBody?: boolean; readonly bodyBytes?: Buffer; readonly responseHeaders?: readonly Header[];
  readonly pending?: "fetch" | "body" | "fulfill" | "abort"; readonly fulfillError?: Error; readonly abortError?: Error;
  readonly fetchWait?: Promise<void>; readonly bodyWait?: Promise<void>; readonly tailWait?: Promise<void> };
type Options = { readonly unroutePending?: boolean; readonly browserFollow?: boolean; readonly stripTailIntent?: boolean; readonly handlerFirst?: boolean;
  readonly routeWait?: Promise<void>; readonly routeActiveDuringInstall?: boolean };
type Intent = { readonly method?: string; readonly headers?: readonly Header[]; readonly url?: string; readonly redirectedFrom?: Request };
type Dispatch = { readonly request: Request; readonly outcome: Outcome; readonly tail: readonly Outcome[]; readonly resourceType: string; handled: boolean };
type Fulfilled = { readonly response: APIResponse; readonly body: Buffer };

function responseHeaders(outcome: Outcome, resourceType: string): Header[] {
  return [...(outcome.responseHeaders ?? [{ name: "content-type", value: outcome.contentType ?? (resourceType === "document" ? "text/html" : "text/x-component") },
    ...(outcome.omitCache ? [] : [{ name: "cache-control", value: outcome.cache ?? "private, no-store" }]),
    ...(outcome.location ? [{ name: "location", value: outcome.location }] : [])])];
}

/** Offline model: default unroute native-continues every unhandled route. */
class GateRouteFake {
  readonly events = new EventEmitter();
  readonly context: BrowserContext;
  readonly fulfilled: Fulfilled[] = [];
  readonly fetchedResponses: APIResponse[] = [];
  readonly operations: string[] = [];
  readonly fetchedUrls: string[] = [];
  readonly fetchTimeouts: number[] = [];
  readonly browserResults: { url: string; redirected: boolean; retryEligible: boolean }[] = [];
  readonly requests: Request[] = [];
  readonly aborted: string[] = [];
  readonly installationStarted = deferred();
  private handler: Handler | undefined;
  private matcher: ((url: URL) => boolean) | undefined;
  private readonly inFlight = new Set<Dispatch>();
  private fetchCount = 0;
  private nativeReads = 0;
  private continues = 0;

  constructor(private readonly options: Options) {
    this.context = Object.assign(this.events, {
      route: async (matcher: (url: URL) => boolean, handler: Handler) => {
        if (options.routeActiveDuringInstall) { this.matcher = matcher; this.handler = handler; }
        this.installationStarted.resolve();
        await options.routeWait;
        this.matcher = matcher;
        this.handler = handler;
      },
      unroute: async () => {
        this.operations.push("unroute");
        for (const dispatch of this.inFlight) if (!dispatch.handled) {
          dispatch.handled = true;
          this.continues += 1;
          this.operations.push("native-continue");
          this.nativeResponse(dispatch);
        }
        if (options.unroutePending) await new Promise(() => {});
        this.handler = undefined;
      },
    }) as unknown as BrowserContext;
  }

  fetched(): number { return this.fetchCount; }
  nativeBodyReads(): number { return this.nativeReads; }
  nativeContinues(): number { return this.continues; }
  hasRoute(): boolean { return this.handler !== undefined; }

  emitNativeRequest(path: string, outcome: Outcome = {}, resourceType = "document", intent: Intent = {}) {
    const headers = intent.headers ?? [];
    const request = { url: () => intent.url ?? `${origin}${path}`, method: () => intent.method ?? "GET", resourceType: () => resourceType,
      headers: () => Object.fromEntries(headers.map(({ name, value }) => [name, value])), headersArray: () => Promise.resolve(headers),
      redirectedFrom: () => intent.redirectedFrom ?? null } as unknown as Request;
    this.requests.push(request);
    this.events.emit("request", request);
    return { request, respond: (): void => this.tailResponse(request, outcome, responseHeaders(outcome, resourceType)),
      fail: (): void => { this.events.emit("requestfailed", request); } };
  }

  emitRequest(path: string, outcome: Outcome = { body: "owned tenant" }, tail: readonly Outcome[] = [], resourceType = "fetch", intent: Intent = {}) {
    const headers = intent.headers ?? [{ name: "next-router-prefetch", value: "1" }, { name: "rsc", value: "1" }];
    const request = { url: () => intent.url ?? `${origin}${path}?_rsc=withheld`, headers: () => Object.fromEntries(headers.map(({ name, value }) => [name, value])),
      headersArray: () => Promise.resolve(headers), resourceType: () => resourceType, method: () => intent.method ?? "GET" } as unknown as Request;
    const dispatch: Dispatch = { request, outcome, tail, resourceType, handled: false };
    const handler = this.handler;
    const matched = this.matcher?.(new URL(request.url())) ?? false;
    this.requests.push(request);
    if (matched) this.inFlight.add(dispatch);
    if (!this.options.handlerFirst || !matched) this.events.emit("request", request);
    return { request, releaseRoute: async (): Promise<void> => {
      if (!handler) throw new Error("test route handler missing");
      if (!matched) { this.nativeResponse(dispatch); return; }
      const active = handler(this.route(dispatch));
      if (this.options.handlerFirst) this.events.emit("request", request);
      await active;
      if (dispatch.handled) this.inFlight.delete(dispatch);
    }, fail: (): void => {
      dispatch.handled = true;
      this.inFlight.delete(dispatch);
      this.events.emit("requestfailed", request);
    } };
  }

  async dispatch(path: string, outcome: Outcome = { body: "owned tenant" }, tail: readonly Outcome[] = [], resourceType = "fetch", intent: Intent = {}): Promise<void> {
    await this.emitRequest(path, outcome, tail, resourceType, intent).releaseRoute();
  }

  private route(dispatch: Dispatch): Route {
    return { request: () => dispatch.request, fetch: (options: { maxRedirects: number; timeout: number }) => this.fetch(dispatch, options),
      fulfill: (options: Fulfilled) => this.fulfill(dispatch, options), abort: (code: string) => this.abort(dispatch, code),
      fallback: () => { dispatch.handled = true; this.operations.push("fallback"); this.nativeResponse(dispatch); return Promise.resolve(); },
    } as unknown as Route;
  }

  private nativeResponse(dispatch: Dispatch): void {
    this.events.emit("response", { url: () => dispatch.request.url(), status: () => dispatch.outcome.status ?? 200, request: () => dispatch.request,
      headersArray: () => Promise.resolve([{ name: "cache-control", value: "no-store" }]),
      text: () => { this.nativeReads += 1; return Promise.reject(new Error("protocol body lost after navigation")); } });
  }

  private async fetch(dispatch: Dispatch, options: { maxRedirects: number; timeout: number }): Promise<APIResponse> {
    this.fetchCount += 1;
    this.fetchTimeouts.push(options.timeout);
    this.fetchedUrls.push(dispatch.request.url());
    expect(options.maxRedirects).toBe(0);
    expect(options.timeout).toBeGreaterThan(0);
    expect(Object.keys(options).sort()).toEqual(["maxRedirects", "timeout"]);
    const next = dispatch.outcome;
    await next.fetchWait;
    if (next.fetchError) throw next.fetchError;
    if (next.pending === "fetch") await new Promise(() => {});
    const response = { url: () => dispatch.request.url(), status: () => next.status ?? 200, headersArray: () => responseHeaders(next, dispatch.resourceType),
      body: async () => {
        await next.bodyWait;
        this.operations.push("body");
        if (next.bodyError) throw next.bodyError;
        if (next.pending === "body") await new Promise(() => {});
        return next.missingBody ? undefined : next.bodyBytes ?? Buffer.from(next.body ?? "owned tenant");
      } } as unknown as APIResponse;
    this.fetchedResponses.push(response);
    return response;
  }

  private async fulfill(dispatch: Dispatch, options: Fulfilled): Promise<void> {
    if (dispatch.handled) throw new Error("Route is already handled!");
    if (dispatch.outcome.fulfillError) throw dispatch.outcome.fulfillError;
    if (dispatch.outcome.pending === "fulfill") await new Promise(() => {});
    dispatch.handled = true;
    this.operations.push("fulfill");
    this.fulfilled.push(options);
    this.operations.push("navigation");
    this.events.emit("response", { url: () => dispatch.request.url(), status: () => options.response.status(), request: () => dispatch.request,
      headersArray: () => Promise.resolve(options.response.headersArray()), text: () => {
        this.nativeReads += 1;
        return new URL(dispatch.request.url()).pathname.startsWith("/api/") ? Promise.reject(new Error("protocol body lost after navigation")) : new Promise<string>(() => {});
      } });
    if (this.options.browserFollow ?? true) void this.follow(dispatch, options.response);
  }

  private async follow(dispatch: Dispatch, response: APIResponse): Promise<void> {
    let previous = dispatch.request;
    let url = new URL(previous.url());
    let status = response.status();
    let headers = response.headersArray();
    let redirected = false;
    for (const next of dispatch.tail) {
      if (![301, 302, 303, 307, 308].includes(status)) break;
      const location = headers.find(({ name }) => name === "location")?.value;
      if (!location) break;
      url = new URL(location, url);
      const from = previous;
      const href = url.href;
      const current = { ...dispatch.request, url: () => href, redirectedFrom: () => from,
        ...(this.options.stripTailIntent ? { headers: () => ({}), headersArray: () => Promise.resolve([]) } : {}) } as Request;
      await next.tailWait;
      this.events.emit("request", current);
      status = next.status ?? 200;
      headers = responseHeaders(next, dispatch.resourceType);
      this.tailResponse(current, next, headers);
      previous = current;
      redirected = true;
    }
    this.browserResults.push({ url: url.href, redirected,
      retryEligible: redirected && url.searchParams.get("_rsc") !== new URL(dispatch.request.url()).searchParams.get("_rsc") });
  }

  private tailResponse(request: Request, outcome: Outcome, headers: Header[]): void {
    this.events.emit("response", { url: () => request.url(), status: () => outcome.status ?? 200, request: () => request,
      headersArray: () => Promise.resolve(headers), text: async () => {
        // Playwright Response rejects all native 3xx bodies before reading bytes.
        if ((outcome.status ?? 200) >= 300 && (outcome.status ?? 200) <= 399) throw new Error("Response body is unavailable for redirect responses");
        await outcome.bodyWait;
        if (outcome.bodyError) throw outcome.bodyError;
        return outcome.pending === "body" ? new Promise<string>(() => {}) : outcome.body ?? "owned tenant";
      } });
  }

  private async abort(dispatch: Dispatch, code: string): Promise<void> {
    this.aborted.push(code);
    if (dispatch.outcome.abortError) throw dispatch.outcome.abortError;
    if (dispatch.outcome.pending === "abort") await new Promise(() => {});
    dispatch.handled = true;
  }
}

export function routedContext(options: Options = {}): GateRouteFake { return new GateRouteFake(options); }

export function deferred(): { readonly promise: Promise<void>; readonly resolve: () => void } {
  let resolve = (): void => {};
  const promise = new Promise<void>((done) => { resolve = done; });
  return { promise, resolve };
}
