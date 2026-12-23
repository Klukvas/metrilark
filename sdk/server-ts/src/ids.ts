import { randomBytes } from "node:crypto";

export function uuidv7(
  now = Date.now(),
  entropy: (size: number) => Uint8Array = randomBytes,
): string {
  if (!Number.isSafeInteger(now) || now < 0 || now > 0xffffffffffff)
    throw new Error("Invalid event time");
  const bytes = Buffer.from(entropy(16));
  if (bytes.length !== 16) throw new Error("Invalid random source");
  bytes.writeUIntBE(now, 0, 6);
  bytes[6] = ((bytes[6] ?? 0) & 15) | 0x70;
  bytes[8] = ((bytes[8] ?? 0) & 63) | 0x80;
  const hex = bytes.toString("hex");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

const BASE62 = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BASE32 = "0123456789abcdefghjkmnpqrstvwxyz";
function crc32(value: string): number {
  return (
    ~[...Buffer.from(value)].reduce((crc, byte) => {
      let next = crc ^ byte;
      for (let bit = 0; bit < 8; bit += 1) next = (next >>> 1) ^ (next & 1 ? 0xedb88320 : 0);
      return next;
    }, 0xffffffff) >>> 0
  );
}
function base62Checksum(body: string): string {
  let value = crc32(body);
  return Array.from({ length: 6 }, () => {
    const digit = BASE62[value % 62];
    value = Math.floor(value / 62);
    return digit;
  })
    .reverse()
    .join("");
}
/** The complete backend format includes CRC32 and a 256-bit base62 body. */
export function validBackendKey(value: unknown): value is string {
  if (
    typeof value !== "string" ||
    !/^mlk_(?:prod|stg)_sk_[A-Za-z0-9]{49}$/.test(value) ||
    value.includes("\n")
  )
    return false;
  const payload = value.slice(value.indexOf("_sk_") + 4);
  const body = payload.slice(0, 43);
  const integer = [...body].reduce(
    (total, digit) => total * 62n + BigInt(BASE62.indexOf(digit)),
    0n,
  );
  return integer < 1n << 256n && base62Checksum(body) === payload.slice(43);
}
function encodeBits(bytes: Uint8Array): string {
  return Array.from({ length: Math.ceil((bytes.length * 8) / 5) }, (_, group) => {
    let value = 0;
    for (let bit = 0; bit < 5; bit += 1) {
      const offset = group * 5 + bit;
      value = (value << 1) | (((bytes[Math.floor(offset / 8)] ?? 0) >> (7 - (offset % 8))) & 1);
    }
    return BASE32[value];
  }).join("");
}
/** Strict diagnostic codec used by fixture/interop checks. Input syntax remains server-validated. */
export function validDiagnosticToken(value: unknown): boolean {
  if (typeof value !== "string" || /[^\x00-\x7f]/.test(value)) return false;
  const token = value.toLowerCase();
  if (!/^mlk_(?:prod|stg)_dt_[0-9a-hjkmnp-tv-z]{33}$/.test(token) || token.includes("\n"))
    return false;
  const payload = token.slice(token.indexOf("_dt_") + 4);
  const body = payload.slice(0, 26);
  const checksum = Buffer.alloc(4);
  checksum.writeUInt32BE(crc32(body));
  return (BASE32.indexOf(body[25] ?? "") & 3) === 0 && encodeBits(checksum) === payload.slice(26);
}
