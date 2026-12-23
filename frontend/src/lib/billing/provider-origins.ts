import { isHttpsOrigin } from "@/lib/url/https-origin";

/**
 * Origins of the payment providers' checkout pages (4-05 R2, находка S-17).
 * The dashboard leaves for `Checkout.url` only when its origin is one of
 * these, so a compromised or misconfigured API cannot send the owner to a
 * look-alike payment page. The web process reads the list on the server from
 * `METRILARK_BILLING_PROVIDER_ORIGINS` (comma-separated `https://` origins);
 * only the mock build falls back to the origin of the 4-04 fake provider in
 * `checkout.json`.
 */

declare const providerOriginBrand: unique symbol;
/** `https://<Hostname>[:port]`, checked. */
export type ProviderOrigin = string & { readonly [providerOriginBrand]: true };

export const MOCK_PROVIDER_ORIGIN = "https://fake-provider.metrilark.localhost" as ProviderOrigin;

const VARIABLE = "METRILARK_BILLING_PROVIDER_ORIGINS";

export function providerOriginsFrom(env: Readonly<Record<string, string | undefined>>): readonly ProviderOrigin[] {
  const value = env[VARIABLE];
  if (value === undefined || value === "") {
    if (env.METRILARK_MOCK_API === "1") return [MOCK_PROVIDER_ORIGIN];
    throw new Error(`${VARIABLE} is not set: checkout needs the payment provider origins`);
  }
  const items = value.split(",");
  const invalid = items.filter((item) => !isHttpsOrigin(item));
  // The value itself stays out of the message: it is configuration, and the
  // count is enough to find the broken entry.
  if (invalid.length > 0) throw new Error(`${VARIABLE} is invalid: ${invalid.length} of ${items.length} entries are not https://<lower-case host>[:port] without a path`);
  return [...new Set(items)] as ProviderOrigin[];
}

/**
 * The origins for the subscription screen, or null when the variable is
 * missing or invalid: the screen then says payment is unavailable instead of
 * failing the page, and the reason goes to the server log.
 */
export function configuredProviderOrigins(env: Readonly<Record<string, string | undefined>>, report: (message: string) => void = console.error): readonly ProviderOrigin[] | null {
  try {
    return providerOriginsFrom(env);
  } catch (error) {
    report(`checkout disabled: ${error instanceof Error ? error.message : String(error)}`);
    return null;
  }
}
