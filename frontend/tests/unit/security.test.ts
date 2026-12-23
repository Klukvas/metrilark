import { describe, expect, it, vi } from "vitest";

import { createCsrfFetch, CSRF_HEADER } from "@/lib/api/csrf-fetch";
import { buildCsp, createNonce } from "@/lib/security/csp";
import { isTokenPage } from "@/lib/security/routes";

describe("buildCsp", () => {
  const directives = (csp: string) => new Map(csp.split("; ").map((item) => [item.split(" ")[0], item]));

  it("matches ADR-0010 §5 in production with the adopted strict style policy", () => {
    const csp = directives(buildCsp({ nonce: "abc", isDev: false }));
    expect(csp.get("default-src")).toBe("default-src 'none'");
    expect(csp.get("script-src")).toBe("script-src 'self' 'nonce-abc' 'strict-dynamic'");
    expect(csp.get("style-src")).toBe("style-src 'self' 'nonce-abc'");
    expect(csp.get("style-src-attr")).toBe("style-src-attr 'unsafe-inline'");
    expect(csp.get("connect-src")).toBe("connect-src 'self'");
    expect(csp.get("frame-ancestors")).toBe("frame-ancestors 'none'");
    expect(csp.get("base-uri")).toBe("base-uri 'none'");
    expect(csp.has("report-uri")).toBe(false);
    expect(csp.has("report-to")).toBe(false);
  });

  it("never allows eval outside development", () => {
    expect(buildCsp({ nonce: "n", isDev: false })).not.toContain("unsafe-eval");
    expect(buildCsp({ nonce: "n", isDev: true })).toContain("'unsafe-eval'");
  });

  it("puts the nonce on styles and keeps attributes inline by default", () => {
    const csp = directives(buildCsp({ nonce: "n", isDev: false }));
    expect(csp.get("style-src")).toBe("style-src 'self' 'nonce-n'");
    expect(csp.get("style-src-attr")).toBe("style-src-attr 'unsafe-inline'");
  });
  it("keeps the development HMR policy isolated from production", () => {
    const dev = directives(buildCsp({ nonce: "n", isDev: true }));
    expect(dev.get("style-src")).toBe("style-src 'self' 'unsafe-inline'");
    expect(dev.get("connect-src")).toBe("connect-src 'self' ws: wss:");
    expect(dev.get("script-src")).toContain("'unsafe-eval'");
    const production = buildCsp({ nonce: "n", isDev: false });
    expect(production).not.toContain("ws:");
    expect(production).not.toContain("unsafe-eval");
  });
});

describe("createNonce", () => {
  it("is 16 random bytes in base64 and differs between calls", () => {
    const nonces = new Set(Array.from({ length: 50 }, createNonce));
    expect(nonces.size).toBe(50);
    for (const nonce of nonces) {
      expect(atob(nonce)).toHaveLength(16);
    }
  });
});

describe("isTokenPage", () => {
  it("matches token pages and their subpaths only", () => {
    expect(isTokenPage("/confirm-email")).toBe(true);
    expect(isTokenPage("/confirm-email-change")).toBe(true);
    expect(isTokenPage("/confirm-email/unrelated-subpath")).toBe(true);
    expect(isTokenPage("/confirm-email-change-other")).toBe(false);
    expect(isTokenPage("/verify")).toBe(false);
    expect(isTokenPage("/email/confirm")).toBe(false);
    expect(isTokenPage("/recover")).toBe(true);
    expect(isTokenPage("/invite/accept")).toBe(true);
    expect(isTokenPage("/recovery-help")).toBe(false);
    expect(isTokenPage("/o/org/projects")).toBe(false);
  });
});

describe("createCsrfFetch", () => {
  const ok = () => new Response("{}", { status: 200 });
  const csrfInvalid = () =>
    new Response(JSON.stringify({ code: "csrf_invalid", message: "stale" }), {
      status: 403,
      headers: { "Content-Type": "application/json" },
    });

  it("adds the token to unsafe methods only", async () => {
    const seen: Request[] = [];
    const wrapped = createCsrfFetch({
      baseFetch: (request) => {
        seen.push(request);
        return Promise.resolve(ok());
      },
      getCsrfToken: () => "token-1",
      refreshCsrfToken: () => Promise.resolve(null),
    });
    await wrapped(new Request("https://app.test/api/session"));
    await wrapped(new Request("https://app.test/api/v1/orgs", { method: "POST", body: "{}" }));
    expect(seen[0]?.headers.get(CSRF_HEADER)).toBeNull();
    expect(seen[1]?.headers.get(CSRF_HEADER)).toBe("token-1");
    expect(seen[1]?.credentials).toBe("same-origin");
  });

  it("refreshes the token once and repeats the request with the same body", async () => {
    const bodies: string[] = [];
    const tokens: (string | null)[] = [];
    const baseFetch = vi.fn(async (request: Request) => {
      bodies.push(await request.text());
      tokens.push(request.headers.get(CSRF_HEADER));
      return tokens.length === 1 ? csrfInvalid() : ok();
    });
    const refresh = vi.fn(() => Promise.resolve("token-2"));
    const wrapped = createCsrfFetch({ baseFetch, getCsrfToken: () => "token-1", refreshCsrfToken: refresh });

    const response = await wrapped(new Request("https://app.test/api/v1/orgs", { method: "POST", body: '{"name":"x"}' }));

    expect(response.status).toBe(200);
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(tokens).toEqual(["token-1", "token-2"]);
    expect(bodies).toEqual(['{"name":"x"}', '{"name":"x"}']);
  });

  it("does not loop when the retried request fails the same way", async () => {
    const baseFetch = vi.fn(() => Promise.resolve(csrfInvalid()));
    const wrapped = createCsrfFetch({ baseFetch, getCsrfToken: () => "t", refreshCsrfToken: () => Promise.resolve("t2") });
    const response = await wrapped(new Request("https://app.test/api/x", { method: "DELETE" }));
    expect(response.status).toBe(403);
    expect(baseFetch).toHaveBeenCalledTimes(2);
  });

  it("leaves other 403 answers alone", async () => {
    const forbidden = new Response(JSON.stringify({ code: "insufficient_role", message: "no" }), { status: 403 });
    const refresh = vi.fn(() => Promise.resolve("t2"));
    const wrapped = createCsrfFetch({
      baseFetch: () => Promise.resolve(forbidden),
      getCsrfToken: () => "t",
      refreshCsrfToken: refresh,
    });
    expect((await wrapped(new Request("https://app.test/api/x", { method: "PATCH", body: "{}" }))).status).toBe(403);
    expect(refresh).not.toHaveBeenCalled();
  });
});
