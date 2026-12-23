import type { ProviderOrigin } from "./provider-origins";

/**
 * Whether the dashboard may send the owner to `Checkout.url` (находка S-17):
 * only an absolute `https:` URL without user info whose origin is one of the
 * configured provider origins. The URL is parsed by the WHATWG parser — the
 * one the browser navigates with — and the caller navigates to the parsed
 * `href`, never to the raw string, so what was checked is what is opened.
 */

export type CheckoutRefusal = "missing" | "not_a_url" | "not_https" | "credentials" | "foreign_origin";
export type CheckoutTarget = { readonly ok: true; readonly href: string } | { readonly ok: false; readonly reason: CheckoutRefusal };

// The parser silently drops tabs and newlines and trims C0 controls and
// spaces; a URL from the API never has them, so their presence is refused
// rather than repaired.
const CONTROL_OR_SPACE = /[\u0000- \u007f]/;

function parse(url: string): URL | null {
  if (CONTROL_OR_SPACE.test(url)) return null;
  try {
    return new URL(url);
  } catch {
    // A relative or malformed URL: there is nothing to navigate to.
    return null;
  }
}

export function checkoutTarget(url: string | null | undefined, origins: readonly ProviderOrigin[]): CheckoutTarget {
  if (url === null || url === undefined || url === "") return { ok: false, reason: "missing" };
  const parsed = parse(url);
  if (parsed === null) return { ok: false, reason: "not_a_url" };
  if (parsed.protocol !== "https:") return { ok: false, reason: "not_https" };
  if (parsed.username !== "" || parsed.password !== "") return { ok: false, reason: "credentials" };
  if (!origins.includes(parsed.origin as ProviderOrigin)) return { ok: false, reason: "foreign_origin" };
  return { ok: true, href: parsed.href };
}
