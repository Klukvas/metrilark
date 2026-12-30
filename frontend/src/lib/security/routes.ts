/**
 * Pages that receive a one-time token in the URL fragment (ADR-0003 п. 9:
 * `…/recover#t=…`). They are served with `Referrer-Policy: no-referrer`
 * so nothing about the link leaks to another origin. Caddy keeps the header
 * it finds instead of its `same-origin` default (ADR-0010 §5).
 *
 * The pages themselves arrive in 1-09; the paths are fixed here so the proxy
 * and its tests do not have to change when they land.
 */
export const TOKEN_PAGE_PREFIXES = ["/recover", "/confirm-email", "/invite", "/confirm-email-change"] as const;

/** Google returns here with a one-time code in the query (ADR-0014); no mail links to it. */
export const GOOGLE_CALLBACK_PATH = "/auth/google/callback";

export function isTokenPage(pathname: string): boolean {
  return [...TOKEN_PAGE_PREFIXES, GOOGLE_CALLBACK_PATH].some(
    (prefix) => pathname === prefix || pathname.startsWith(`${prefix}/`),
  );
}
