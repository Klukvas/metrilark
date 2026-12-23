import { readFileSync } from "node:fs";
import type { Browser, BrowserContext, Page } from "@playwright/test";
import { z } from "zod";

/**
 * The demo owner's one session for a whole live run (4-02 S12). The live
 * global setup logs in through the form once and leaves the session's
 * storageState in the run's output directory; journeys take its cookies
 * instead of logging in themselves.
 *
 * Login budget: the stand admits 10 attempts per 10 minutes (and 50 per hour)
 * from one address — `crates/identity/src/rate.rs`, `take_window(…, 10, 50)` —
 * and the whole run shares that address. A step-up (`reauthenticate`) is an
 * attempt too (`passwords.rs`, `check_login`); registration confirmation and
 * an accepted invitation open sessions without one. A live-e2e run spends 9:
 * - 1 in this setup;
 * - 1 in audit (4-13 S8): the demo owner's admin invitation asks for a
 *   step-up; the admin comes from the accepted invitation. Realtime and the
 *   realtime part of hostile-strings spend none;
 * - 3 in auth-management: its new account logs in through the form because
 *   the login is what it tests (right after the email confirmation the stand
 *   answers its first attempt 403, then 200; stand logs of 4-02 S12), and
 *   its backend key asks for a step-up;
 * - 1 each in hostile-strings and integration: the step-up of
 *   `deleteLiveProject` (`project-live.ts`);
 * - 1 in billing (4-05 S9): its owner and member come from registration and
 *   an invitation, and the owner's one step-up stays fresh for 10 minutes for
 *   the journey's later protected actions (2 more only on a run that slow);
 * - 1 in property-keys (4-13 S9): the step-up of the admin who deletes a key's
 *   data (the admin and the viewer come from accepted invitations). The demo
 *   owner's admin invitation is under the step-up integration's
 *   `deleteLiveProject` left minutes before, so it asks again (1 more) only
 *   on a run where that is over 10 minutes old. registry-hold and exports
 *   (4-13 S10) spend none.
 * 1 is left for specs of the login itself (a 429, a locked account); a
 * journey never logs in, it calls `useDemoSession`. The mail budget is 5
 * registrations or recoveries per hour (`check_mail`): the stand's bootstrap,
 * auth-management, billing and `stand_billing.py` spend 4.
 */

/** Set by the global setup for the workers; unset when no demo stand runs (gate runs, `--list`). */
export const DEMO_SESSION_ENV = "METRILARK_LIVE_SESSION_FILE";

const cookieSchema = z.object({
  name: z.string(), value: z.string(), domain: z.string(), path: z.string(), expires: z.number(),
  httpOnly: z.boolean(), secure: z.boolean(), sameSite: z.enum(["Strict", "Lax", "None"]),
});
const storageStateSchema = z.object({ cookies: z.array(cookieSchema) }).passthrough();

/** The storageState file of this run's demo session. */
export function demoSessionFile(): string {
  const file = process.env[DEMO_SESSION_ENV];
  if (file === undefined || file === "") {
    throw new Error(`${DEMO_SESSION_ENV} is not set: the live global setup logs the demo owner in only when METRILARK_LIVE_DEMO_EMAIL is set`);
  }
  return file;
}

/** The demo owner's session in this context: its pages and `page.request` act as the owner. */
export async function useDemoSession(target: Page | BrowserContext): Promise<void> {
  const context = "context" in target ? target.context() : target;
  const state = storageStateSchema.parse(JSON.parse(readFileSync(demoSessionFile(), "utf8")));
  await context.addCookies(state.cookies);
}

/** The dashboard API as the demo owner, in a context of its own. */
export async function asDemoOwner<T>(browser: Browser, act: (context: BrowserContext) => Promise<T>): Promise<T> {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, storageState: demoSessionFile() });
  try {
    return await act(context);
  } finally {
    await context.close();
  }
}
