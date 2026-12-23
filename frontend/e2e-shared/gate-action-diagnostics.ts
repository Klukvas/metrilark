import type { Page, Response } from "@playwright/test";
import { z } from "zod";

export const GATE_ACTION_TIMEOUT = 15_000;

/** Drop credentials, search and fragment; retain only known route segments. */
export function gateSafeUrl(value: string): string {
  if (URL.canParse(value)) {
    const url = new URL(value);
    const segments = url.pathname.split("/").map((segment) => /^(?:api|auth|v1|o|p|team|projects|settings|keys|invitations|accept|lookup|reauth|invite|register|confirm-email|login|organizations|new|org_[a-z0-9]+|prj_[a-z0-9]+)$/.test(segment) ? segment : segment ? "[redacted]" : "");
    return `${url.protocol}${segments.join("/")}`;
  }
  return "URL unavailable";
}

/** Retain the actual mutable Error identity, but never expose native locator
 * messages (fill values), arbitrary properties, or an unsafe nested cause. */
function sanitizeCause(caught: unknown, seen = new Set<unknown>()): Error {
  if (!(caught instanceof Error)) return new Error(`Non-Error thrown (${typeof caught})`);
  if (seen.has(caught)) return new Error("Cyclic error cause");
  seen.add(caught);
  const name = /^(?:Error|TimeoutError|AssertionError|TypeError|RangeError|AggregateError)$/.test(caught.name) ? caught.name : "Error";
  const operation = caught.message.match(/\b(?:locator|page)\.(?:fill|click|selectOption|goto|waitForResponse|waitForURL)\b/)?.[0] ?? "operation";
  const reason = /timeout|timed out/i.test(caught.message) ? "timeout" : /strict mode violation/i.test(caught.message) ? "strict locator violation" : "failure";
  const frameNames = new Set(["gate-authorization-fixtures.ts", "gate-action-diagnostics.ts", "gate-authorization.live.spec.ts", "gate-harness-oracle.live.spec.ts", "gate-fixture.ts", "locator.js", "page.js"]);
  const frames = [...(caught.stack ?? "").matchAll(/\b([a-zA-Z0-9_.-]+\.[cm]?[jt]sx?):(\d+):(\d+)\)?(?:\n|$)/g)]
    .filter((match) => frameNames.has(match[1] ?? "")).slice(0, 5).map((match) => `    at ${match[1]}:${match[2]}:${match[3]}`);
  const cause = caught.cause === undefined ? undefined : sanitizeCause(caught.cause, seen);
  const message = `${operation} failed (${reason})`;
  // Frozen/nonconfigurable errors cannot safely keep identity and drop secrets.
  const reusable = Object.isExtensible(caught) && Reflect.ownKeys(caught).every((key) => Object.getOwnPropertyDescriptor(caught, key)?.configurable);
  const safe = reusable ? caught : new Error(message);
  if (reusable) for (const key of Reflect.ownKeys(safe)) Reflect.deleteProperty(safe, key);
  Object.defineProperties(safe, {
    name: { value: name, configurable: true, writable: true },
    message: { value: message, configurable: true, writable: true },
    stack: { value: `${name}: ${message}${frames.length ? `\n${frames.join("\n")}` : ""}`, configurable: true, writable: true },
    ...(cause ? { cause: { value: cause, configurable: true, writable: true } } : {}),
  });
  return safe;
}

export async function withGateActionDiagnostics<T>(action: "admin invitation" | "password step-up", pages: readonly Page[],
  perform: (step: <R>(name: string, operation: () => Promise<R>) => Promise<R>) => Promise<T>): Promise<T> {
  let currentStep = "start";
  const statuses: { path: string; status: number }[] = [];
  const observe = (response: Response): void => {
    if (/\/(?:invitations(?:\/(?:accept|lookup))?|reauth)$/.test(new URL(response.url()).pathname)) statuses.push({ path: gateSafeUrl(response.url()), status: response.status() });
  };
  for (const page of pages) page.on("response", observe);
  try {
    return await perform(async (name, operation) => { currentStep = name; return operation(); });
  } catch (caught) {
    throw new Error(`Owned ${action} failed; step=${currentStep}; urls=${pages.map((page) => gateSafeUrl(page.url())).join(",")}; statuses=${JSON.stringify(statuses)}`, { cause: sanitizeCause(caught) });
  } finally { for (const page of pages) page.off("response", observe); }
}

/** An action failure cancels the response listener and timer immediately. */
export async function gateResponseDuring(page: Page, path: string, action: () => Promise<void>): Promise<Response> {
  let rejectPending: (error: Error) => void = () => undefined;
  let observe: (response: Response) => void = () => undefined;
  let csrfRetries = 0;
  const pending = new Promise<Response>((resolve, reject) => {
    rejectPending = reject;
    observe = (response) => {
      if (new URL(response.url()).pathname !== path || response.request().method() !== "POST") return;
      if (response.status() !== 403) { resolve(response); return; }
      // The real transport retries exactly one csrf_invalid after refreshing
      // /session. Read only this error code, never a success or key body.
      void response.json().then((body: unknown) => {
        if (csrfRetries === 0 && z.object({ code: z.literal("csrf_invalid") }).safeParse(body).success) { csrfRetries += 1; return; }
        resolve(response);
      }, () => resolve(response));
    };
  });
  const timer = setTimeout(() => rejectPending(new Error("page.waitForResponse: timeout")), GATE_ACTION_TIMEOUT);
  page.on("response", observe);
  try {
    const [response] = await Promise.all([pending, Promise.resolve().then(action)]);
    return response;
  } finally {
    clearTimeout(timer);
    page.off("response", observe);
    rejectPending(new Error("Response observation cancelled after action completion"));
  }
}
