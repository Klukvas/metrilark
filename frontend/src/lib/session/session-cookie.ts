/** The session cookie of ADR-0003 п. 5: its value is for the API alone. */
const SESSION_COOKIE = "__Host-mlk_session";
const MOCK_SESSION_COOKIE = "mlk_mock_session";

interface CookieReader {
  readonly get: (name: string) => { readonly value: string } | undefined;
}

/**
 * Whether the browser sent a session cookie at all. The session may be over, so
 * this decides nothing but how a page without data looks (its palette).
 * The mock build has no session cookie: a session is there unless switched off.
 */
export function hasSessionCookie(cookies: CookieReader): boolean {
  if (process.env.METRILARK_MOCK_API === "1") return cookies.get(MOCK_SESSION_COOKIE)?.value !== "none";
  return cookies.get(SESSION_COOKIE) !== undefined;
}
