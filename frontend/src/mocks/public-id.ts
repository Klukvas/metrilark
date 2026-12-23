import type { components } from "@/lib/api/schema.gen";

/**
 * Public ids for the mock build's rotations, packed like the API's
 * (`PublicId`; docs/contracts/fixtures/checks/ids.py): 16 bytes padded with two
 * zero bits to 26 Crockford base32 characters, then the CRC32 of those
 * characters padded with three zero bits to 7 more.
 */

const ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz";
const BODY_BITS = 130;
const CRC_BITS = 35;
const PREFIX: Readonly<Record<components["schemas"]["EnvironmentName"], string>> = { production: "mlk_prod_pk_", staging: "mlk_stg_pk_" };

const CRC_TABLE: readonly number[] = Array.from({ length: 256 }, (_, index) => {
  let value = index;
  for (let bit = 0; bit < 8; bit += 1) value = value & 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
  return value >>> 0;
});

/** CRC32 (IEEE 802.3) of ASCII text. */
function crc32(text: string): number {
  let crc = 0xffffffff;
  for (const char of text) crc = (CRC_TABLE[(crc ^ char.charCodeAt(0)) & 0xff] ?? 0) ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

function encodeBits(value: bigint, bits: number): string {
  let encoded = "";
  for (let shift = bits - 5; shift >= 0; shift -= 5) encoded += ALPHABET[Number((value >> BigInt(shift)) & 31n)] ?? "";
  return encoded;
}

export function mockPublicId(environment: components["schemas"]["EnvironmentName"], bytes: Uint8Array): string {
  if (bytes.length !== 16) throw new Error("A public id carries exactly 16 bytes");
  const value = bytes.reduce((accumulated, byte) => (accumulated << 8n) | BigInt(byte), 0n);
  const body = encodeBits(value << 2n, BODY_BITS);
  return `${PREFIX[environment]}${body}${encodeBits(BigInt(crc32(body)) << 3n, CRC_BITS)}`;
}
