import { setTimeout as delay } from "node:timers/promises";
import type { Config } from "../config.js";
import { describeApiError, ToolError } from "./errors.js";
import type { paths } from "./schema.gen.js";

export type ApiPath = keyof paths;
export type QueryValue = string | number | readonly string[];
export type Query = Readonly<Record<string, QueryValue>>;

export interface ClientOptions {
  readonly timeoutMs?: number;
  readonly sleep?: (ms: number) => Promise<unknown>;
}

export interface ApiClient {
  /** GET an organization-scoped path; `{org_id}` always comes from the configuration. */
  get(path: ApiPath, params?: Readonly<Record<string, string>>, query?: object): Promise<unknown>;
}

// The server gives a report 10 s after up to 10 s in its queue.
const DEFAULT_TIMEOUT_MS = 25_000;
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

export function createClient(config: Config, options: ClientOptions = {}): ApiClient {
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const sleep = options.sleep ?? delay;
  let queue: Promise<unknown> = Promise.resolve();

  async function send(url: URL): Promise<{ response: Response; text: string }> {
    try {
      const response = await fetch(url, {
        headers: { authorization: `Bearer ${config.token}`, accept: "application/json" },
        // The token must not follow a redirect to another place.
        redirect: "error",
        signal: AbortSignal.timeout(timeoutMs),
      });
      return { response, text: await response.text() };
    } catch (error) {
      if (error instanceof Error && error.name === "TimeoutError") {
        throw new ToolError(`The API did not answer within ${String(timeoutMs)} ms.`);
      }
      throw new ToolError("Could not reach the API: check METRILARK_API_URL and the network.");
    }
  }

  async function request(url: URL): Promise<unknown> {
    let { response, text } = await send(url);
    const wait = retryAfterSeconds(response);
    if (response.status === 429 && wait !== null && wait <= MAX_RETRY_WAIT_S) {
      await sleep(wait * 1000);
      ({ response, text } = await send(url));
    }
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
    get(path, params = {}, query = {}) {
      const url = buildUrl(config, path, params, query as Query);
      // One request at a time: report queue limits are shared with the panel user.
      const result = queue.then(() => request(url));
      queue = result.catch(() => undefined);
      return result;
    },
  };
}
