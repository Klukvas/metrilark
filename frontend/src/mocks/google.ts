import type { components } from "@/lib/api/schema.gen";
import { MOCK_NOW } from "../../fixtures/dto/auth-management";
import { cookie, readState, response, setSignedIn, failure } from "./state";

type Schemas = components["schemas"];

/**
 * Google sign-in of the mock build: off unless `mlk_google` is `on` (available)
 * or `linked` (available and connected), so the reference screens do not change.
 * The «consent page» is the callback page itself; the code it gets back names
 * the outcome. `code=mock-confirm` opened by hand gives `confirmation_sent`.
 */
function mode(): "off" | "on" | "linked" {
  const value = cookie("mlk_google");
  return value === "on" || value === "linked" ? value : "off";
}

function methods(): Schemas["MySignInMethods"] {
  const current = mode();
  return { password: true, google: current === "linked" ? { connected_at: MOCK_NOW } : null, google_available: current !== "off", step_up: "password" };
}

function setMode(value: "on" | "linked"): void {
  if (typeof document !== "undefined") document.cookie = `mlk_google=${value}; path=/; SameSite=Lax`;
}

const CODES: Readonly<Record<Schemas["GoogleStartRequest"]["intent"], string>> = { sign_in: "mock-code", link: "mock-link", step_up: "mock-step-up" };

function start(body: unknown): Response {
  const { intent } = body as Schemas["GoogleStartRequest"];
  return response(200, { authorization_url: `/auth/google/callback?code=${CODES[intent]}&state=mock-state` } satisfies Schemas["GoogleStarted"]);
}

function complete(body: unknown): Response {
  const { code } = body as Schemas["GoogleCompleteRequest"];
  if (code === CODES.link) {
    setMode("linked");
    return response(200, { outcome: "linked", return_to: "/account" } satisfies Schemas["GoogleCompleted"]);
  }
  if (code === CODES.step_up) return response(200, { outcome: "reauthenticated", return_to: "/account" } satisfies Schemas["GoogleCompleted"]);
  if (code === "mock-confirm") return response(200, { outcome: "confirmation_sent", return_to: "/" } satisfies Schemas["GoogleCompleted"]);
  setSignedIn(true);
  return response(200, { outcome: "signed_in", return_to: "/", session: readState().session } satisfies Schemas["GoogleCompleted"]);
}

export function handleGoogle(method: string, path: string, body?: unknown): Response | undefined {
  const route = `${method} ${path}`;
  if (route === "GET /auth/methods") return response(200, { google: mode() !== "off" } satisfies Schemas["AuthMethods"]);
  if (route === "POST /auth/google/start" || route === "POST /auth/google/complete") {
    if (mode() === "off") return failure(404, "not_found");
    return path.endsWith("start") ? start(body) : complete(body);
  }
  if (cookie("mlk_mock_session") === "none") return undefined;
  if (route === "GET /me/sign-in-methods") return response(200, methods());
  if (route === "DELETE /me/google") {
    setMode("on");
    return response(204);
  }
  return undefined;
}
