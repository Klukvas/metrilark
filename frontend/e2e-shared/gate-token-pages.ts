import { execFile } from "node:child_process";
import { resolve } from "node:path";
import { promisify } from "node:util";
import { expect, type APIRequestContext, type Page, type Request, type Response } from "@playwright/test";
import { mailpitMail } from "../e2e-live/mailpit";
import { gateHeaderProblems, gateResponseKind } from "./gate-response-headers";

const execute = promisify(execFile);
const redemptionPaths = new Set(["/api/auth/register/confirm", "/api/auth/recovery/confirm", "/api/auth/email/confirm", "/api/auth/invitations/accept"]);
export type GateTokenPath = "/confirm-email" | "/recover" | "/confirm-email-change" | "/invite";

export async function gateMailLink(request: APIRequestContext, origin: string, email: string, path: GateTokenPath): Promise<string> {
  try {
    return await mailpitMail(request, origin)(email, path);
  } catch {
    throw new Error(`Owned Mailpit ${path} link unavailable; mail diagnostics withheld`);
  }
}

/** Only the already-owned live stack is read; stdout contains one digest. */
async function databaseDigest(): Promise<string> {
  const state = process.env.METRILARK_LIVE_STATE_DIR;
  if (!state) throw new Error("Token-page gate requires its owned live state directory");
  try {
    const { stdout } = await execute("python3", ["-I", "-c", [
      "import pathlib, runpy, sys",
      "support = runpy.run_path(sys.argv[1])",
      "stack = support['Stack'](pathlib.Path(sys.argv[2]))",
      "stack.wait_outbox_quiet()",
      "print(stack.snapshot())",
    ].join("\n"), resolve("../tests/stage1_gate/support.py"), state], { timeout: 55_000, maxBuffer: 1024 * 1024 });
    if (!/^[a-f0-9]{64}\s*$/.test(stdout)) throw new Error("Unexpected snapshot output");
    return stdout.trim();
  } catch {
    // Child errors may carry SQL/stderr; never forward them into Playwright.
    throw new Error("Owned token-page database snapshot failed");
  }
}

/** Real Mailpit URL; never pass the opaque fragment to a logged goto/assertion. */
export async function loadGateTokenWithoutClick(page: Page, link: string, path: GateTokenPath, button: string): Promise<void> {
  const token = ownedToken(link, path);
  const origin = new URL(link).origin;
  const before = await databaseDigest();
  const traffic: { readonly method: string; readonly path: string; readonly leaked: boolean }[] = [];
  const responses: Response[] = [];
  const observe = (request: Request): void => {
    const sent = new URL(request.url());
    const isNonConsumingLookup = request.method() === "POST" && sent.origin === origin
      && sent.pathname === "/api/auth/invitations/lookup";
    traffic.push({ method: request.method(), path: sent.pathname,
      leaked: request.url().includes(token) || (!isNonConsumingLookup && (request.postData()?.includes(token) ?? false))
        || Object.values(request.headers()).some((value) => value.includes(token)) });
  };
  const observeResponse = (response: Response): void => {
    if (new URL(response.url()).pathname === path) responses.push(response);
  };
  page.on("request", observe);
  page.on("response", observeResponse);
  try {
    await page.evaluate((destination) => { window.location.assign(destination); }, link);
    await page.getByRole("button", { name: button, exact: true }).waitFor({ state: "visible" });
    // Allow hydration and the real browser/Next scheduler to run without a click.
    await page.waitForTimeout(1500);
    expect(traffic.some((entry) => entry.leaked), "token absent from URLs/headers and unintended request bodies").toBe(false);
    expect(traffic.filter((entry) => entry.method === "POST" && redemptionPaths.has(entry.path)).map(({ method, path }) => ({ method, path })), "no automatic token redemption").toEqual([]);
    expect(responses.length, "real token-page response observed").toBeGreaterThan(0);
    for (const response of responses) {
      const headers = await response.headersArray();
      expect(response.status(), "token page HTML status").toBe(200);
      expect(gateResponseKind(path, headers), "real token page representation").toBe("html");
      expect(gateHeaderProblems("html", headers), "token page cache/cookie contract").toEqual([]);
      expect(headers.filter((header) => header.name.toLowerCase() === "referrer-policy").map((header) => header.value.toLowerCase()), "token page no-referrer").toEqual(["no-referrer"]);
    }
    expect(await databaseDigest(), "browser load preserves token and business/auth/outbox state").toBe(before);
  } catch {
    // Native Playwright navigation errors may contain a full fragment URL.
    throw new Error(`Owned ${path} no-click proof failed; token diagnostics withheld`);
  } finally {
    page.off("request", observe);
    page.off("response", observeResponse);
  }
}

function ownedToken(link: string, path: GateTokenPath): string {
  try {
    const url = new URL(link);
    const token = new URLSearchParams(url.hash.slice(1)).get("t");
    if (url.pathname !== path || !token) throw new Error("Invalid route");
    return token;
  } catch {
    throw new Error("Invalid owned Mailpit route; fragment diagnostics withheld");
  }
}
