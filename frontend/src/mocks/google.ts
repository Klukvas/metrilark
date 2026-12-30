import type { components } from "@/lib/api/schema.gen";
import { MOCK_NOW } from "../../fixtures/dto/auth-management";
import { cookie, readState, response, setSignedIn, failure } from "./state";

type Schemas = components["schemas"];

/**
 * Google sign-in of the mock build: off unless `mlk_google` is `on` (available)
 * or `linked` (available and connected), so the reference screens do not change.
 * The «consent page» is the callback page itself.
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

export function handleGoogle(method: string, path: string): Response | undefined {
  const route = `${method} ${path}`;
  if (route === "GET /auth/methods") return response(200, { google: mode() !== "off" } satisfies Schemas["AuthMethods"]);
  if (route === "POST /auth/google/start") {
    if (mode() === "off") return failure(404, "not_found");
    return response(200, { authorization_url: "/auth/google/callback?code=mock-code&state=mock-state" } satisfies Schemas["GoogleStarted"]);
  }
  if (route === "POST /auth/google/complete") {
    if (mode() === "off") return failure(404, "not_found");
    setSignedIn(true);
    return response(200, { outcome: "signed_in", return_to: "/", session: readState().session } satisfies Schemas["GoogleCompleted"]);
  }
  if (cookie("mlk_mock_session") === "none") return undefined;
  if (route === "GET /me/sign-in-methods") return response(200, methods());
  if (route === "DELETE /me/google") {
    setMode("on");
    return response(204);
  }
  return undefined;
}
