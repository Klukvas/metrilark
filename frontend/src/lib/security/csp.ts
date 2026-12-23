/**
 * Content-Security-Policy of the dashboard's HTML pages (ADR-0010 §5).
 *
 * Kept as data so the proxy, the unit tests and the Playwright gate read one
 * definition. `/api/*` gets its own policy from Caddy, not from here.
 */

export interface CspOptions {
  readonly nonce: string;
  /** Development builds need eval for React refresh; never production. */
  readonly isDev: boolean;

}

const NONCE_BYTES = 16;

export function createNonce(): string {
  const bytes = new Uint8Array(NONCE_BYTES);
  crypto.getRandomValues(bytes);
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

function styleDirectives(nonce: string, isDev: boolean): readonly string[] {
  if (!isDev) {
    return [`style-src 'self' 'nonce-${nonce}'`, "style-src-attr 'unsafe-inline'"];
  }
  return ["style-src 'self' 'unsafe-inline'"];
}

export function buildCsp({ nonce, isDev }: CspOptions): string {
  const scriptSrc = ["'self'", `'nonce-${nonce}'`, "'strict-dynamic'"];
  if (isDev) {
    scriptSrc.push("'unsafe-eval'");
  }
  const directives = [
    "default-src 'none'",
    `script-src ${scriptSrc.join(" ")}`,
    ...styleDirectives(nonce, isDev),
    "img-src 'self' data:",
    "font-src 'self'",
    // Dev needs the HMR websocket on the same origin; 'self' covers ws: only
    // in newer browsers, so it is spelled out for dev builds alone.
    isDev ? "connect-src 'self' ws: wss:" : "connect-src 'self'",
    "manifest-src 'self'",
    "worker-src 'self'",
    "frame-src 'none'",
    "frame-ancestors 'none'",
    "object-src 'none'",
    "base-uri 'none'",
    "form-action 'self'",
  ];
  return directives.join("; ");
}
