import { NextResponse, type NextRequest } from "next/server";

import { buildCsp, createNonce } from "@/lib/security/csp";
import { isTokenPage } from "@/lib/security/routes";

/**
 * Per-request CSP with a fresh nonce for every HTML page (ADR-0010 §5).
 *
 * Next reads the policy from the request headers and stamps the nonce on its
 * own scripts; the response carries the same policy to the browser. Pages are
 * private and dynamic, so they are never stored by a shared cache (ADR-0009).
 */
export function proxy(request: NextRequest): NextResponse {
  const nonce = createNonce();
  const csp = buildCsp({
    nonce,
    isDev: process.env.NODE_ENV === "development",
  });

  const requestHeaders = new Headers(request.headers);
  requestHeaders.set("x-nonce", nonce);
  requestHeaders.set("Content-Security-Policy", csp);

  const response = NextResponse.next({ request: { headers: requestHeaders } });
  response.headers.set("Content-Security-Policy", csp);
  response.headers.set("Cache-Control", "private, no-store");
  if (isTokenPage(request.nextUrl.pathname)) {
    response.headers.set("Referrer-Policy", "no-referrer");
  }
  return response;
}

export const config = {
  matcher: [
    {
      // Static assets carry no inline code and are cached by hash; prefetches
      // reuse the page's policy. `/api` never reaches Next (Caddy routes it).
      source: "/((?!_next/static|_next/image|favicon.ico|fonts/).*)",
      missing: [
        { type: "header", key: "next-router-prefetch" },
        { type: "header", key: "purpose", value: "prefetch" },
      ],
    },
  ],
};
