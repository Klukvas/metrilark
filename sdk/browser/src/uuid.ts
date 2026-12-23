import { invokeExternal } from './external';
/** RFC 9562 UUIDv7, ADR-0002 §12: independent CSPRNG random bits, no counter. */
export function uuidv7(now = Date.now()): string {
  const bytes = invokeExternal(() => crypto.getRandomValues(new Uint8Array(16)));
  if (!(bytes instanceof Uint8Array) || bytes.length !== 16) throw new Error('random_unavailable');
  let timestamp = Math.trunc(now);
  for (let index = 5; index >= 0; index -= 1) { bytes[index] = timestamp % 256; timestamp = Math.floor(timestamp / 256); }
  bytes[6] = ((bytes[6] ?? 0) & 15) | 0x70;
  bytes[8] = ((bytes[8] ?? 0) & 63) | 0x80;
  const hex = Array.from(bytes, value => value.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
