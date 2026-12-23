import checkout from "@fixtures/dto/checkout.json";
import { describe, expect, it } from "vitest";

import { checkoutTarget } from "@/lib/billing/checkout-url";
import { MOCK_PROVIDER_ORIGIN, type ProviderOrigin } from "@/lib/billing/provider-origins";

import { HOSTILE_SCRIPT_URL } from "../../e2e-shared/hostile-strings";

const FAKE = MOCK_PROVIDER_ORIGIN;
const STAND = "https://fake-provider.stand.localhost:8443" as ProviderOrigin;
const ORIGINS = [FAKE, STAND];

describe("checkoutTarget (находка S-17)", () => {
  it("accepts the fake provider page of every pending checkout in the 4-04 fixtures", () => {
    expect(checkout.context.fake_provider_origin).toBe(FAKE);
    const urls = checkout.cases.flatMap(({ response }) => ("url" in response && typeof response.url === "string" ? [response.url] : []));
    expect(urls.length).toBeGreaterThan(0);
    for (const url of urls) expect(checkoutTarget(url, ORIGINS)).toEqual({ ok: true, href: url });
  });

  it.each([
    ["a path and query", `${FAKE}/checkout/cs_1?lang=ru`, `${FAKE}/checkout/cs_1?lang=ru`],
    ["a configured port", `${STAND}/checkout/cs_1`, `${STAND}/checkout/cs_1`],
    ["the default port spelled out", "https://fake-provider.metrilark.localhost:443/checkout/cs_1", `${FAKE}/checkout/cs_1`],
    ["an upper-case host", "https://FAKE-PROVIDER.metrilark.localhost/checkout/cs_1", `${FAKE}/checkout/cs_1`],
  ])("accepts %s and navigates to the parsed href", (_name, url, href) => {
    expect(checkoutTarget(url, ORIGINS)).toEqual({ ok: true, href });
  });

  it.each([
    ["null (completed checkout)", null, "missing"],
    ["undefined", undefined, "missing"],
    ["an empty string", "", "missing"],
    ["a relative path", "/checkout/cs_1", "not_a_url"],
    ["a protocol-relative URL", "//fake-provider.metrilark.localhost/checkout/cs_1", "not_a_url"],
    ["garbage", "not a url", "not_a_url"],
    ["a newline the parser would drop", `${FAKE}/check\nout/cs_1`, "not_a_url"],
    ["a tab the parser would drop", `https://fake-pro\tvider.metrilark.localhost/x`, "not_a_url"],
    ["a leading space the parser would trim", ` ${FAKE}/checkout/cs_1`, "not_a_url"],
    ["a NUL", `${FAKE}/checkout/\u0000`, "not_a_url"],
    ["plain http on the right host", "http://fake-provider.metrilark.localhost/checkout/cs_1", "not_https"],
    ["a script URL", HOSTILE_SCRIPT_URL, "not_https"],
    ["an upper-case script URL", HOSTILE_SCRIPT_URL.toUpperCase(), "not_https"],
    ["data:", "data:text/html,<script>alert(1)</script>", "not_https"],
    ["a blob URL of the provider", `blob:${FAKE}/0b3d`, "not_https"],
    ["ftp", "ftp://fake-provider.metrilark.localhost/x", "not_https"],
    ["user info naming the provider before a foreign host", "https://fake-provider.metrilark.localhost@evil.example/checkout", "credentials"],
    ["user and password", `https://user:pass@fake-provider.metrilark.localhost/checkout`, "credentials"],
    ["a foreign host", "https://evil.example/checkout/cs_1", "foreign_origin"],
    ["a look-alike suffix", "https://fake-provider.metrilark.localhost.evil.example/checkout", "foreign_origin"],
    ["a look-alike prefix", "https://evil-fake-provider.metrilark.localhost/checkout", "foreign_origin"],
    ["a subdomain of the provider", "https://a.fake-provider.metrilark.localhost/checkout", "foreign_origin"],
    ["a homoglyph host", "https://fаke-provider.metrilark.localhost/checkout", "foreign_origin"],
    ["the provider host on another port", "https://fake-provider.metrilark.localhost:8443/checkout", "foreign_origin"],
    ["the stand host without its port", "https://fake-provider.stand.localhost/checkout", "foreign_origin"],
    ["backslashes the parser reads as slashes", "https:\\\\evil.example\\checkout", "foreign_origin"],
    ["the provider only in the fragment", "https://evil.example/#https://fake-provider.metrilark.localhost", "foreign_origin"],
    ["an IP literal", "https://127.0.0.1/checkout", "foreign_origin"],
  ])("refuses %s", (_name, url, reason) => {
    expect(checkoutTarget(url, ORIGINS)).toEqual({ ok: false, reason });
  });

  it("refuses everything when no provider is configured", () => {
    expect(checkoutTarget(`${FAKE}/checkout/cs_1`, [])).toEqual({ ok: false, reason: "foreign_origin" });
  });
});
