/**
 * fetch wrapper for the dashboard's calls to `/api` (ADR-0003 п. 2, п. 15).
 *
 * - Unsafe methods carry `X-CSRF-Token` from the last `GET /api/session`.
 * - On 403 `csrf_invalid` (secret rotation, new session id) the token is
 *   fetched again once and the request repeated once.
 * - Cookies only on the same origin, never stored by any cache.
 */

export type BaseFetch = (request: Request) => Promise<Response>;

export interface CsrfFetchOptions {
  readonly baseFetch: BaseFetch;
  readonly getCsrfToken: () => string | null;
  /** Re-reads the session; resolves to the new token or null if there is none. */
  readonly refreshCsrfToken: (signal?: AbortSignal) => Promise<string | null>;
}

export const CSRF_HEADER = "X-CSRF-Token";

const SAFE_METHODS: ReadonlySet<string> = new Set(["GET", "HEAD", "OPTIONS"]);

export function isUnsafeMethod(method: string): boolean {
  return !SAFE_METHODS.has(method.toUpperCase());
}

function prepare(request: Request, token: string | null): Request {
  const headers = new Headers(request.headers);
  if (isUnsafeMethod(request.method) && token !== null) {
    headers.set(CSRF_HEADER, token);
  }
  return new Request(request, { headers, credentials: "same-origin", cache: "no-store" });
}

async function errorCodeOf(response: Response): Promise<string | null> {
  try {
    const body: unknown = await response.clone().json();
    if (typeof body === "object" && body !== null) {
      const code = (body as { code?: unknown }).code;
      return typeof code === "string" ? code : null;
    }
    return null;
  } catch {
    // A 403 without a JSON body is not the CSRF case; it is returned as is.
    return null;
  }
}

export function createCsrfFetch(options: CsrfFetchOptions): BaseFetch {
  return async (request) => {
    if (!isUnsafeMethod(request.method)) {
      return options.baseFetch(prepare(request, null));
    }
    // The body can be read once; keep a copy for the single retry.
    const retryCopy = request.clone();
    const first = await options.baseFetch(prepare(request, options.getCsrfToken()));
    if (first.status !== 403 || (await errorCodeOf(first)) !== "csrf_invalid") {
      return first;
    }
    // A discarded token generation must not refresh shared session state or
    // replay its POST. Other received 401/403 responses still reach access loss.
    request.signal.throwIfAborted();
    const freshToken = await options.refreshCsrfToken(request.signal);
    request.signal.throwIfAborted();
    if (freshToken === null) {
      return first;
    }
    return options.baseFetch(prepare(retryCopy, freshToken));
  };
}
