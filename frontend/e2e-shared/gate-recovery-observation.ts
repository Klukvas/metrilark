import type { Page, Request, Response } from "@playwright/test";

const recoveryPath = "/api/auth/recovery/confirm";
const recoveryRequestPath = "/api/auth/recovery";
const knownCodes = new Set(["csrf_invalid", "token_invalid", "rate_limited", "unauthorized", "reauth_required", "temporarily_unavailable", "validation_failed"]);
type SessionSummary = { readonly status: number | null; readonly response: Readonly<Record<string, boolean | number | string>> };

/** Allowlisted shape only: no email, public id, cookie, token, timestamp or body excerpt. */
async function sessionSummary(response: { status(): number; json(): Promise<unknown> }): Promise<SessionSummary> {
  try {
    const body: unknown = await response.json();
    if (typeof body !== "object" || body === null) return { status: response.status(), response: { shape: "non-object" } };
    const data = body as Record<string, unknown>;
    return { status: response.status(), response: {
      userPresent: typeof data.user === "object" && data.user !== null,
      sessionPresent: typeof data.session === "object" && data.session !== null,
      stepUpFreshnessPresent: typeof data.session === "object" && data.session !== null
        && "reauth_valid_until" in data.session && typeof data.session.reauth_valid_until === "string",
      csrfTokenPresent: typeof data.csrf_token === "string" && data.csrf_token.length > 0,
      organizationsCount: Array.isArray(data.organizations) ? data.organizations.length : 0,
      ...(typeof data.code === "string" ? { code: knownCodes.has(data.code) ? data.code : "unrecognized-code" } : {}),
    } };
  } catch {
    return { status: response.status(), response: { shape: "unreadable-json" } };
  }
}

export async function gateSessionDiagnostic(page: Page): Promise<SessionSummary> {
  return page.request.get("/api/session").then(sessionSummary).catch(() => ({ status: null, response: { shape: "transport-failed" } }));
}

async function responseSummary(response: Response): Promise<{ readonly status: number; readonly code: string | null }> {
  try {
    const body: unknown = response.ok() ? null : await response.json();
    const code = typeof body === "object" && body !== null && "code" in body ? body.code : null;
    return { status: response.status(), code: typeof code === "string" ? knownCodes.has(code) ? code : "unrecognized-code" : null };
  } catch {
    return { status: response.status(), code: null };
  }
}

/** Observe the application's own retry/refresh; the final diagnostic GET is separately labelled. */
export function observeGateRecovery(page: Page) {
  const requests: { readonly method: string; readonly path: string }[] = [];
  const confirmations: Promise<{ readonly status: number; readonly code: string | null }>[] = [];
  const recoveryRequests: ReturnType<typeof responseSummary>[] = [];
  const sessionReads: Promise<SessionSummary>[] = [];
  const observeRequest = (request: Request): void => {
    const path = new URL(request.url()).pathname;
    if (path === recoveryPath || path === recoveryRequestPath || path === "/api/session") requests.push({ method: request.method(), path });
  };
  const observeResponse = (response: Response): void => {
    const path = new URL(response.url()).pathname;
    if (response.request().method() === "POST") {
      if (path === recoveryPath) confirmations.push(responseSummary(response));
      if (path === recoveryRequestPath) recoveryRequests.push(responseSummary(response));
    }
    if (path === "/api/session" && response.request().method() === "GET") sessionReads.push(sessionSummary(response));
  };
  page.on("request", observeRequest);
  page.on("response", observeResponse);
  return async () => {
    page.off("request", observeRequest);
    page.off("response", observeResponse);
    const confirmResponses = await Promise.all(confirmations);
    const applicationSessionReads = await Promise.all(sessionReads);
    const diagnosticSession = await gateSessionDiagnostic(page);
    return { requests, secondConfirmPostSent: requests.filter((entry) => entry.path === recoveryPath && entry.method === "POST").length >= 2,
      recoveryRequestResponses: await Promise.all(recoveryRequests), confirmResponses, applicationSessionReads, diagnosticSession };
  };
}
