import { readFileSync } from "node:fs";
import { describe, it, expect } from "vitest";
import { businessKeyTag, fingerprintObject, fingerprintTag, jcs } from "../src/fingerprint.js";
import {
  businessKeyErrors,
  prepareEvent,
  uuidv7,
  normalizeDiagnosticToken,
} from "../src/validation.js";
import { LIMITS } from "../src/limits.js";
import type { EventInput } from "../src/types.js";
import { DIAGNOSTIC, fixture } from "./helpers.js";

type Vector = {
  id: string;
  payload: EventInput & { occurred_at: string };
  context: { environment_id: string; source_class: "public_browser" | "trusted_server" };
  stage1_fingerprint_object: unknown;
  canonical_jcs: string;
  fp_tag: string;
};
const vectors = fixture<{
  hmac_key_hex: string;
  jcs_number_vectors: [number, string][];
  vectors: Vector[];
  bk_vectors: {
    object: { business_key: string; env: string; name: string };
    canonical_jcs: string;
    bk_tag: string;
  }[];
}>("vectors/fingerprint.json");
// The fixture's key never reaches SDK configuration or any logger.
const key = Buffer.from(vectors.hmac_key_hex, "hex");
describe("immutable cross-language fingerprint vectors", () => {
  for (const vector of vectors.vectors)
    it(vector.id, () => {
      const object = fingerprintObject(
        vector.payload,
        vector.context.environment_id,
        vector.context.source_class,
      );
      expect(object).toEqual(vector.stage1_fingerprint_object);
      expect(jcs(object)).toBe(vector.canonical_jcs);
      expect(
        fingerprintTag(
          vector.payload,
          vector.context.environment_id,
          vector.context.source_class,
          key,
        ),
      ).toBe(vector.fp_tag);
    });
  for (const [number, expected] of vectors.jcs_number_vectors)
    it(`JCS ${expected}`, () => expect(jcs(number)).toBe(expected));
  for (const vector of vectors.bk_vectors)
    it("business-key HMAC vector", () => {
      expect(jcs(vector.object)).toBe(vector.canonical_jcs);
      expect(businessKeyTag(vector.object, key)).toBe(vector.bk_tag);
    });
  it("sorts numeric-looking keys by UTF16 rather than JS enumeration order", () =>
    expect(jcs({ "2": "a", "10": "b", "😀": "c", "\ufffd": "d" })).toBe(
      '{"10":"b","2":"a","😀":"c","�":"d"}',
    ));
});
const business = fixture<{
  cases: {
    id: string;
    input: { source_class: string; event: EventInput };
    expected: { result: string; details?: { fields: { code: string }[] } };
  }[];
}>("privacy/business_key.json");
describe("all server business_key fixtures", () => {
  for (const vector of business.cases.filter(
    (entry) => entry.input.source_class === "trusted_server",
  ))
    it(vector.id, () => {
      const value = vector.input.event.business_key;
      if (typeof value === "string")
        expect(businessKeyErrors(value)).toEqual(
          vector.expected.details?.fields.map((field) => field.code) ?? [],
        );
      if (vector.expected.result === "accepted")
        expect(() => prepareEvent(vector.input.event, Date.now())).not.toThrow();
      else expect(() => prepareEvent(vector.input.event, Date.now())).toThrow();
    });
  it("does not accept JavaScript trailing-newline regex shortcuts", () =>
    expect(businessKeyErrors("order-1\n")).toEqual(["charset"]));
  it("validates JWT substrings and leading-zero E164", () => {
    expect(businessKeyErrors("prefixeyJabcde.a.suffix")).toContain("jwt");
    expect(businessKeyErrors("+01234567")).toEqual(["e164"]);
  });
  it("UUIDv7 uses timestamp/version/variant and fresh random bits", () => {
    const generated = Array.from({ length: 100 }, () => uuidv7(1_794_391_200_000));
    expect(new Set(generated).size).toBe(100);
    expect(
      generated.every((id) =>
        /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(id),
      ),
    ).toBe(true);
    expect(BigInt(`0x${generated[0]?.replaceAll("-", "").slice(0, 12)}`)).toBe(1_794_391_200_000n);
  });
});
describe("immutable DiagnosticTokenInput case and ASCII boundaries", () => {
  const identifiers = fixture<{
    public_ids: {
      id: string;
      kind: string;
      input: string;
      valid: boolean;
      input_schema_valid?: boolean;
      normalized?: string;
    }[];
  }>("vectors/ids.json");
  for (const vector of identifiers.public_ids.filter((value) => value.kind === "dt"))
    it(vector.id, () => {
      if (vector.valid || vector.input_schema_valid)
        expect(normalizeDiagnosticToken(vector.input)).toBe(
          vector.normalized ?? vector.input.toLowerCase(),
        );
      else
        expect(() => normalizeDiagnosticToken(vector.input)).toThrow(
          "Invalid diagnostic token format",
        );
    });
  it("rejects control characters before normalization", () => {
    for (const value of [
      `${DIAGNOSTIC}\n`,
      `${DIAGNOSTIC}\r`,
      `${DIAGNOSTIC}\0`,
      DIAGNOSTIC.replace("mlk", "mlK"),
    ])
      expect(() => normalizeDiagnosticToken(value)).toThrow();
  });
});

it("pins numeric warning threshold to privacy.md without applying numeric PII rewriting", () => {
  const privacy = readFileSync(
    new URL("../../../docs/contracts/privacy.md", import.meta.url),
    "utf8",
  );
  expect(privacy).toContain("SDK предупреждает о целых числах из 9 и более цифр");
  expect(LIMITS.numericIdentifierWarningThreshold).toBe(100_000_000);
});

it("exports fp_tag with kid and exactly sixteen bytes for every shared vector", async () => {
  const { fp_tag } = await import("../src/index.js");
  for (const vector of vectors.vectors) {
    const result = fp_tag(
      vector.payload,
      vector.context.environment_id,
      vector.context.source_class,
      { kid: 1, bytes: key },
    );
    expect(result.kid).toBe(1);
    expect(result.tag_bytes16).toHaveLength(16);
    expect(Buffer.from(result.tag_bytes16).toString("hex")).toBe(vector.fp_tag);
  }
  const first = vectors.vectors[0];
  if (!first) throw new Error("Missing fixture");
  expect(() =>
    fp_tag(first.payload, "env", "trusted_server", { kid: 1, bytes: new Uint8Array(31) }),
  ).toThrow();
});
it("matches every backend key CRC vector and strict diagnostic token vector", async () => {
  const { validBackendKey, validDiagnosticToken } = await import("../src/ids.js");
  const ids = fixture<{
    secret_keys: { input: string; valid: boolean }[];
    public_ids: { kind: string; input: string; valid: boolean }[];
  }>("vectors/ids.json");
  for (const vector of ids.secret_keys) expect(validBackendKey(vector.input)).toBe(vector.valid);
  for (const vector of ids.public_ids.filter((value) => value.kind === "dt"))
    expect(validDiagnosticToken(vector.input)).toBe(vector.valid);
  expect(validBackendKey(`mlk_prod_sk_${"z".repeat(49)}`)).toBe(false);
});

it("UUIDv7 allows deterministic entropy injection without changing clock/version/variant bits", () => {
  const now = 1794391200000;
  const id = uuidv7(now, (size) => new Uint8Array(size));
  expect(id).toBe(
    `${now.toString(16).padStart(12, "0").slice(0, 8)}-${now.toString(16).slice(-4)}-7000-8000-000000000000`,
  );
});
