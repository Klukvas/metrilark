import { setTimeout as delay } from "node:timers/promises";
import type { Config } from "../config.js";
import { describeApiError, ToolError } from "./errors.js";
import type { paths } from "./schema.gen.js";

export type ApiPath = keyof paths;
export type QueryValue = string | number | readonly string[];
export type Query = Readonly<Record<string, QueryValue>>;

export interface ClientOptions {
  /** Limit of one HTTP attempt. */
  readonly timeoutMs?: number;
  /** Limit of a whole tool call: queue, `Retry-After` wait and every attempt. */
  readonly totalMs?: number;
  readonly sleep?: (ms: number, signal: AbortSignal) => Promise<unknown>;
}

/** The bounds shared by every request of one tool call. */
export interface Call {
  /** Aborts when the MCP client cancels or the total time is up. */
  readonly signal: AbortSignal;
  /** On the `performance.now()` clock. */
  readonly deadline: number;
}

export interface ApiClient {
  /** GET an organization-scoped path; `{org_id}` always comes from the configuration. */
  get(path: ApiPath, params?: Readonly<Record<string, string>>, query?: object): Promise<unknown>;
}

export interface Api {
  forCall(cancelled: AbortSignal): ApiClient;
}

// The server gives a report 10 s after up to 10 s in its queue.
const DEFAULT_TIMEOUT_MS = 25_000;
// Below the 60 s after which MCP clients commonly give up on a call.
export const DEFAULT_TOTAL_MS = 50_000;
const MAX_RETRY_WAIT_S = 30;
const MAX_RESPONSE_CHARS = 5_000_000;

function buildUrl(
  config: Config,
  path: ApiPath,
  params: Readonly<Record<string, string>>,
  query: Query,
): URL {
  const values: Record<string, string> = { ...params, org_id: config.organizationId };
  const filled = path.replace(/\{([a-z_]+)\}/g, (_match, name: string) => {
    const value = values[name];
    if (value === undefined) throw new Error(`No value for the path parameter ${name}`);
    return encodeURIComponent(value);
  });
  const url = new URL(`/api${filled}`, config.apiOrigin);
  for (const [name, value] of Object.entries(query)) {
    for (const item of typeof value === "object" ? value : [value]) {
      url.searchParams.append(name, String(item));
    }
  }
  return url;
}

function retryAfterSeconds(response: Response): number | null {
  const header = response.headers.get("retry-after");
  return header !== null && /^\d{1,6}$/.test(header) ? Number(header) : null;
}

const isTimeout = (error: unknown) => error instanceof Error && error.name === "TimeoutError";

/** Why a call was aborted, in words for the assistant. */
function aborted(signal: AbortSignal, totalMs: number): ToolError {
  return new ToolError(
    isTimeout(signal.reason)
      ? `No answer within ${String(totalMs)} ms in total. Try again shortly.`
      : "The request was cancelled.",
  );
}

/** Settles with `work`, or as soon as the call is aborted, even while still queued. */
function unlessAborted(work: Promise<unknown>, call: Call, totalMs: number): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const abort = () => {
      reject(aborted(call.signal, totalMs));
    };
    if (call.signal.aborted) abort();
    call.signal.addEventListener("abort", abort, { once: true });
    void work.then(resolve, reject).finally(() => {
      call.signal.removeEventListener("abort", abort);
    });
  });
}

export function createClient(config: Config, options: ClientOptions = {}): Api {
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const totalMs = options.totalMs ?? DEFAULT_TOTAL_MS;
  const sleep =
    options.sleep ?? ((ms: number, signal: AbortSignal) => delay(ms, undefined, { signal }));
  let queue: Promise<unknown> = Promise.resolve();

  async function send(url: URL, call: Call): Promise<{ response: Response; text: string }> {
    const attempt = AbortSignal.timeout(timeoutMs);
    try {
      const response = await fetch(url, {
        headers: { authorization: `Bearer ${config.token}`, accept: "application/json" },
        // The token must not follow a redirect to another place.
        redirect: "error",
        signal: AbortSignal.any([call.signal, attempt]),
      });
      return { response, text: await response.text() };
    } catch {
      if (call.signal.aborted) throw aborted(call.signal, totalMs);
      if (attempt.aborted) {
        throw new ToolError(`The API did not answer within ${String(timeoutMs)} ms.`);
      }
      throw new ToolError("Could not reach the API: check METRILARK_API_URL and the network.");
    }
  }

  /** Waits out a 429, unless the wait would not leave time for the second attempt. */
  async function sendWithRetry(url: URL, call: Call) {
    const first = await send(url, call);
    const wait = retryAfterSeconds(first.response);
    const worthWaiting =
      first.response.status === 429 &&
      wait !== null &&
      wait <= MAX_RETRY_WAIT_S &&
      wait * 1000 < call.deadline - performance.now();
    if (!worthWaiting) return first;
    try {
      await sleep(wait * 1000, call.signal);
    } catch (error) {
      if (call.signal.aborted) throw aborted(call.signal, totalMs);
      throw error;
    }
    return send(url, call);
  }

  async function request(url: URL, call: Call): Promise<unknown> {
    // A call given up while queued must not reach the API.
    if (call.signal.aborted) throw aborted(call.signal, totalMs);
    const { response, text } = await sendWithRetry(url, call);
    if (!response.ok) throw describeApiError(response.status, text, retryAfterSeconds(response));
    if (text.length > MAX_RESPONSE_CHARS) {
      throw new ToolError("The response is too large: narrow the period or lower the limit.");
    }
    try {
      return JSON.parse(text) as unknown;
    } catch {
      throw new ToolError("The API returned something that is not JSON: check METRILARK_API_URL.");
    }
  }

  return {
    forCall(cancelled) {
      const call: Call = {
        signal: AbortSignal.any([cancelled, AbortSignal.timeout(totalMs)]),
        deadline: performance.now() + totalMs,
      };
      return {
        get(path, params = {}, query = {}) {
          const url = buildUrl(config, path, params, query as Query);
          // One request at a time: report queue limits are shared with the panel user.
          const result = queue.then(() => request(url, call));
          queue = result.catch(() => undefined);
          return unlessAborted(result, call, totalMs);
        },
      };
    },
  };
}
