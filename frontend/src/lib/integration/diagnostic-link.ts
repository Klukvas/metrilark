/**
 * The browser check link (OpenAPI `createDiagnosticToken`, решения 0-14):
 * `https://<домен>/#mlk_diag=<token>`. The domain must be a project domain as
 * the API stores it (`Hostname`) — never text typed on the screen (4-03 R7) —
 * and the token a `DiagnosticTokenValue`, so nothing else can ride along in
 * the URL. The link is opened from script and never rendered: the token stays
 * out of the DOM, the address bar of the dashboard and the referrer.
 */

import { isDiagnosticToken, isHostname } from "./contract-patterns";

declare const diagnosticUrlBrand: unique symbol;
/** A link built by `diagnosticUrl`; only such a link may be opened. */
export type DiagnosticUrl = string & { readonly [diagnosticUrlBrand]: true };

export function diagnosticUrl(domain: string, token: string): DiagnosticUrl | null {
  if (!isHostname(domain) || !isDiagnosticToken(token)) return null;
  return `https://${domain}/#mlk_diag=${token}` as DiagnosticUrl;
}

/** Opens the site in a new tab with neither `window.opener` nor a referrer. */
export function openDiagnosticSite(url: DiagnosticUrl): void {
  window.open(url, "_blank", "noopener,noreferrer");
}
