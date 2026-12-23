import { createHmac } from "node:crypto";
import { LIMITS } from "./limits.js";
import { jcs } from "./canonical.js";
import { cleanUrl, cleanReferrer, cleanProperties } from "./privacy.js";
import type { EventInput } from "./types.js";
export { jcs } from "./canonical.js";
export { cleanForWire, cleanUrl, cleanProperties, cleanReferrer, pii } from "./privacy.js";

export function fingerprintObject(
  event: EventInput & { occurred_at: string },
  environmentId: string,
  source: "public_browser" | "trusted_server",
): Readonly<Record<string, unknown>> {
  return {
    fp_v: 1,
    env: environmentId.toLowerCase(),
    src: source,
    schema_version: 1,
    name: event.name,
    occurred_at_ms: Date.parse(event.occurred_at),
    url: event.url === undefined ? null : cleanUrl(event.url),
    referrer_host: cleanReferrer(event.referrer),
    properties: cleanProperties(event.properties),
    business_key: event.business_key ?? null,
  };
}
/** Test/interop helper only. Production HMAC keys belong to ingestion and never to SDK configuration. */
export function fingerprintTag(
  event: EventInput & { occurred_at: string },
  environmentId: string,
  source: "public_browser" | "trusted_server",
  key: Uint8Array,
): string {
  if (key.length !== 32) throw new Error("Fingerprint key must contain 32 bytes");
  return createHmac("sha256", key)
    .update(jcs(fingerprintObject(event, environmentId, source)))
    .digest()
    .subarray(0, LIMITS.fingerprintBytes)
    .toString("hex");
}
export function businessKeyTag(
  value: Readonly<{ business_key: string; env: string; name: string }>,
  key: Uint8Array,
): string {
  if (key.length !== 32) throw new Error("Fingerprint key must contain 32 bytes");
  return createHmac("sha256", key)
    .update(jcs({ bk_v: 1, ...value }))
    .digest()
    .subarray(0, LIMITS.fingerprintBytes)
    .toString("hex");
}

/** Domain-separated HMAC tag with the persisted key id; no key material is retained. */
export function fp_tag(
  event: EventInput & { occurred_at: string },
  environmentId: string,
  source: "public_browser" | "trusted_server",
  key: Readonly<{ kid: number; bytes: Uint8Array }>,
): Readonly<{ kid: number; tag_bytes16: Uint8Array }> {
  if (!Number.isInteger(key.kid) || key.kid < 0 || key.kid > 255)
    throw new Error("Invalid fingerprint key id");
  return {
    kid: key.kid,
    tag_bytes16: Buffer.from(fingerprintTag(event, environmentId, source, key.bytes), "hex"),
  };
}
