import { isIP } from "node:net";
import { LIMITS } from "./limits.js";
import type { EventInput, Property } from "./types.js";

function luhn(value: string): boolean {
  const total = [...value].reverse().reduce((sum, digit, index) => {
    const doubled = Number(digit) * (index % 2 ? 2 : 1);
    return sum + (doubled > 9 ? doubled - 9 : doubled);
  }, 0);
  return total % 10 === 0;
}
/** Some consecutive groups starting at `start` hold 13–19 digits and pass Luhn. */
function cardWindowAt(groups: readonly string[], start: number): boolean {
  let digits = "";
  for (let index = start; index < groups.length; index += 1) {
    const group = groups[index] ?? "";
    // A window never grows past 19 digits, so each start costs O(19): the
    // whole check is linear in the run, as in crates/ingestion/src/pii.rs.
    if (digits.length + group.length > 19) return false;
    digits += group;
    if (digits.length >= 13 && luhn(digits)) return true;
  }
  return false;
}
function card(value: string): boolean {
  for (const match of value.matchAll(/[0-9](?:[ -]?[0-9])*/g)) {
    const groups = match[0].split(/[ -]/);
    if (groups.some((_group, start) => cardWindowAt(groups, start))) return true;
  }
  return false;
}
function iban(value: string): boolean {
  const compact = value.replaceAll(" ", "");
  if (!/^[A-Z]{2}[0-9]{2}[A-Z0-9]{11,30}$/.test(compact)) return false;
  const rotated = compact.slice(4) + compact.slice(0, 4);
  const digits = [...rotated]
    .map((character) =>
      /[A-Z]/.test(character) ? String(character.charCodeAt(0) - 55) : character,
    )
    .join("");
  return [...digits].reduce((remainder, digit) => (remainder * 10 + Number(digit)) % 97, 0) === 1;
}
/*
 * Unanchored regular expressions retry from every start position, which is
 * quadratic on input such as `1-1-1-…` or `eyJeyJ…`. The email and JWT
 * checks below start only where a match can begin, so each is linear.
 */
const WHITESPACE_OR_AT = /[\s@]/;
const EMAIL_TAIL = /[^\s@]+\.[^\s@]{2,}/y;
/** A non-space, non-`@` character, an `@`, then EMAIL_TAIL — tried only at each `@`. */
function hasEmail(value: string): boolean {
  for (let at = value.indexOf("@"); at !== -1; at = value.indexOf("@", at + 1)) {
    const before = value[at - 1];
    if (before === undefined || WHITESPACE_OR_AT.test(before)) continue;
    EMAIL_TAIL.lastIndex = at + 1;
    if (EMAIL_TAIL.test(value)) return true;
  }
  return false;
}
const JWT_AT = /eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*/y;
const TOKEN_CHAR = /[A-Za-z0-9_-]/;
/**
 * Finds what JWT_AT finds anywhere in the value. A later `eyJ` in the same
 * run of token characters sees a shorter run before the same `.`, so once
 * the first one fails the rest of the run is skipped.
 */
function hasJwt(value: string): boolean {
  let start = value.indexOf("eyJ");
  while (start !== -1) {
    JWT_AT.lastIndex = start;
    if (JWT_AT.test(value)) return true;
    let end = start + 3;
    while (end < value.length && TOKEN_CHAR.test(value.charAt(end))) end += 1;
    start = value.indexOf("eyJ", end);
  }
  return false;
}
/** Strips trailing characters by a scan, not by a backtracking `$` regex. */
export function trimEnd(value: string, isTrimmed: (character: string) => boolean): string {
  let end = value.length;
  while (end > 0 && isTrimmed(value.charAt(end - 1))) end -= 1;
  return value.slice(0, end);
}
function trimControlAndSpace(value: string): string {
  const isTrimmed = (character: string): boolean => character.charCodeAt(0) <= 0x20;
  let start = 0;
  while (start < value.length && isTrimmed(value.charAt(start))) start += 1;
  return trimEnd(value.slice(start), isTrimmed);
}
const isDot = (character: string): boolean => character === ".";
/** First parts of common API-key shapes; such a value is never a slug. */
const KEY_PREFIXES = [
  "sk",
  "pk",
  "rk",
  "mlk",
  "whsec",
  "ghp",
  "gho",
  "ghs",
  "ghu",
  "ghr",
  "glpat",
  "pat",
  "xapp",
  "xoxa",
  "xoxb",
  "xoxp",
  "xoxs",
];
/** `jane-doe-at-gmail-com`: an e-mail address written as a slug. */
const MAIL_PROVIDERS = [
  "gmail",
  "yahoo",
  "outlook",
  "hotmail",
  "icloud",
  "proton",
  "protonmail",
  "yandex",
  "ukr",
  "mail",
];
const MAIL_DOMAINS = ["com", "net", "org", "ua", "ru", "me"];
function isSluggedEmail(parts: readonly string[]): boolean {
  return parts.some((part, index) => {
    if (part !== "at" || !MAIL_PROVIDERS.includes(parts[index + 1] ?? "")) return false;
    const domain = parts.slice(index + 2).find((next) => next !== "dot");
    return MAIL_DOMAINS.includes(domain ?? "");
  });
}
/** privacy.md «Читаемый slug»: exempt from the secret (entropy) heuristic only. */
function isReadableSlug(value: string): boolean {
  const parts = value.split("-");
  if (
    parts.length < 3 ||
    parts.some((part) => KEY_PREFIXES.includes(part)) ||
    isSluggedEmail(parts)
  )
    return false;
  let words = 0;
  let longWords = 0;
  let unhexed = 0;
  let tags = 0;
  let digits = 0;
  for (const part of parts) {
    if (/^[0-9]+$/.test(part)) {
      digits += part.length;
    } else if (/^[a-z]{1,24}$/.test(part)) {
      if (/[^aeiouy]{6}/.test(part)) return false;
      if (part.length > 1 && /[aeiouy]/.test(part)) {
        words += 1;
        if (part.length >= 5) longWords += 1;
        if (/[g-z]/.test(part)) unhexed += 1;
      }
    } else if (/^[a-z0-9]{1,4}$/.test(part)) {
      tags += 1;
      digits += part.replace(/[^0-9]/g, "").length;
    } else return false;
  }
  return digits <= 8 && tags <= 2 && unhexed >= 2 && longWords >= 2 && words * 2 >= parts.length;
}
export function pii(value: string): boolean {
  const digits = value.replace(/[^0-9]/g, "");
  const bytes = Buffer.from(value);
  const counts = new Map<number, number>();
  for (const byte of bytes) counts.set(byte, (counts.get(byte) ?? 0) + 1);
  const size = bytes.length;
  const entropy = [...counts.values()].reduce((sum, count) => {
    const probability = count / size;
    return sum - probability * Math.log2(probability);
  }, 0);
  return (
    hasEmail(value) ||
    hasJwt(value) ||
    /^Bearer /i.test(value) ||
    card(value) ||
    iban(value) ||
    (/^[+0-9 ().-]+$/.test(value) && digits.length >= 9) ||
    isIP(value) !== 0 ||
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value) ||
    /^[0-9a-f]{32,}$/i.test(value) ||
    (value.length >= 32 &&
      /^[A-Za-z0-9+/_=-]+$/.test(value) &&
      entropy >= 3 &&
      !isReadableSlug(value))
  );
}
function privateKey(key: string): boolean {
  const tokens = key.split("_").filter(Boolean);
  const exact = "name key auth authorization cookie session login address mobile pass".split(" ");
  const substrings =
    "email passw passphrase passcode apikey accesskey secretkey privatekey accesstoken refreshtoken authtoken firstname lastname fullname surname username userid phonenumber creditcard cardnumber nickname".split(
      " ",
    );
  const forbidden =
    "mail phone tel msisdn pwd secret token ssn iban cvv cvc passport dob birth birthday birthdate uid ip".split(
      " ",
    );
  const pairs = [
    "api key",
    "access key",
    "secret key",
    "private key",
    "auth token",
    "access token",
    "refresh token",
    "id token",
    "session id",
    "session token",
    "session key",
    "card number",
    "cc number",
    "credit card",
    "phone number",
    "mobile number",
    "mobile phone",
    "ip address",
    "cookie id",
    "cookie value",
    "auth header",
    "login name",
    "login id",
    "address line",
    "address line1",
    "address line2",
  ];
  const person =
    "first last full given family middle display nick user customer client contact person owner buyer recipient sender holder account member real".split(
      " ",
    );
  const subject =
    "user customer client account member person contact device visitor subscriber buyer patient employee profile player student".split(
      " ",
    );
  const place = "street home billing shipping postal mailing delivery residential email".split(" ");
  return (
    exact.includes(key) ||
    substrings.some((part) => key.includes(part)) ||
    tokens.some((token) => forbidden.includes(token)) ||
    tokens.some((token, index) => {
      const next = tokens[index + 1];
      return (
        (next !== undefined && pairs.includes(`${token} ${next}`)) ||
        (next === "name" && person.includes(token)) ||
        (next === "id" && subject.includes(token)) ||
        (next === "address" && place.includes(token))
      );
    })
  );
}
export function cleanProperties(
  properties: Readonly<Record<string, Property>> = {},
): Readonly<Record<string, Property>> {
  return Object.fromEntries(
    Object.entries(properties)
      .filter(([key]) => !privateKey(key))
      .map(([key, value]) => [key, typeof value === "string" && pii(value) ? "[redacted]" : value]),
  );
}
const queryKeys = [
  "utm_source",
  "utm_medium",
  "utm_campaign",
  "utm_term",
  "utm_content",
  "ref",
] as const;
export type CleanUrl = Readonly<
  { host: string | null; path: string } & Record<(typeof queryKeys)[number], string | null>
>;
function percentDecode(value: string): string {
  // Decode valid escapes even beside malformed ones; replace invalid UTF-8 like WHATWG.
  const bytes = value
    .split(/(%[0-9a-f]{2})/i)
    .flatMap((part) =>
      /^%[0-9a-f]{2}$/i.test(part)
        ? [Number.parseInt(part.slice(1), 16)]
        : [...new TextEncoder().encode(part)],
    );
  return new TextDecoder("utf-8", { ignoreBOM: true }).decode(Uint8Array.from(bytes));
}
/** Path normalization of privacy.md: escapes, case of %XX, repeated and trailing slashes. */
function canonicalPathOf(pathname: string): string {
  return (
    pathname
      .replaceAll("\\", "%5C")
      .replace(/%(?![a-f0-9]{2})/gi, "%25")
      .replace(/%([a-f0-9]{2})/gi, (_match, hex: string) => {
        const character = String.fromCharCode(Number.parseInt(hex, 16));
        return /[A-Za-z0-9._~-]/.test(character) ? character : `%${hex.toUpperCase()}`;
      })
      .replace(/\/{2,}/g, "/")
      .replace(/\/$/, "") || "/"
  );
}
function looksLikeIdentifier(decoded: string): boolean {
  return (
    decoded.startsWith("@") ||
    /^[0-9]{5,}$/.test(decoded) ||
    /^[0-9A-HJKMNP-TV-Z]{26}$/i.test(decoded) ||
    (/^[A-Za-z0-9]{16,}$/.test(decoded) && /[a-z]/i.test(decoded) && /[0-9]/.test(decoded)) ||
    (/^[A-Za-z0-9_-]{16,}$/.test(decoded) &&
      /[a-z]/.test(decoded) &&
      /[A-Z]/.test(decoded) &&
      /[0-9]/.test(decoded))
  );
}
function cleanSegment(segment: string): string {
  const decoded = percentDecode(segment);
  if (pii(decoded)) return ":redacted";
  return looksLikeIdentifier(decoded) ? ":id" : segment;
}
/** Drops trailing segments until the path with `/:truncated` fits its limit. */
function joinWithinLimit(segments: readonly string[]): string {
  const path = segments.join("/") || "/";
  if (Buffer.byteLength(path) <= LIMITS.pathBytes) return path;
  // Bytes of segments[0..count) joined by "/", kept as a running sum.
  const marker = Buffer.byteLength("/:truncated");
  let count = 0;
  let bytes = 0;
  for (const segment of segments.slice(0, -1)) {
    const next = bytes + (count > 0 ? 1 : 0) + Buffer.byteLength(segment);
    if (next + marker > LIMITS.pathBytes) break;
    bytes = next;
    count += 1;
  }
  return `${segments.slice(0, count).join("/")}/:truncated`;
}
function cleanQuery(params: URLSearchParams): Record<(typeof queryKeys)[number], string | null> {
  const cleaned = queryKeys.map((key) => {
    const raw = params.get(key);
    if (!raw || Buffer.byteLength(raw) > LIMITS.queryValueBytes) return [key, null] as const;
    return [key, pii(raw) ? "[redacted]" : raw] as const;
  });
  return Object.fromEntries(cleaned) as Record<(typeof queryKeys)[number], string | null>;
}
export function cleanUrl(input: string): CleanUrl {
  const value = trimControlAndSpace(input);
  const pathInput = value.startsWith("/");
  let parsed: URL;
  try {
    parsed = new URL(pathInput ? `https://placeholder.invalid${value}` : value);
  } catch {
    throw new Error("Invalid URL");
  }
  // WHATWG serialization resolves special schemes and strips URL input whitespace first.
  if (!pathInput && !/^[a-z][a-z0-9+.-]*:\//i.test(parsed.href)) throw new Error("Opaque URL");
  const strippedHost =
    !pathInput && ["http:", "https:"].includes(parsed.protocol)
      ? trimEnd(parsed.hostname.toLowerCase(), isDot)
      : "";
  // Removing dots may expose an IPv4 literal, which must pass the host parser again.
  const host = strippedHost ? new URL(`https://${strippedHost}/`).hostname : null;
  const segments = canonicalPathOf(parsed.pathname).split("/").map(cleanSegment);
  return { host, path: joinWithinLimit(segments), ...cleanQuery(parsed.searchParams) };
}
type Referrer = Readonly<{ host: string; wireHost: string; protocol: "https:" | "android-app:" }>;
function parseReferrer(value: string | undefined): Referrer | null {
  if (!value) return null;
  try {
    const url = new URL(value);
    if (url.protocol === "android-app:")
      return url.hostname
        ? { host: url.hostname, wireHost: url.hostname, protocol: "android-app:" }
        : null;
    if (!["http:", "https:"].includes(url.protocol)) return null;
    // Ingestion strips www exactly once, so keep the pre-strip host on the wire.
    const wireHost = trimEnd(url.hostname.toLowerCase(), isDot);
    const host = wireHost.replace(/^www\./, "");
    return host ? { host, wireHost, protocol: "https:" } : null;
  } catch {
    return null;
  }
}
export function cleanReferrer(value: string | undefined): string | null {
  return parseReferrer(value)?.host ?? null;
}
function transportValue(value: string): string {
  return [...value]
    .map((character) => {
      if (character === " ") return "+";
      if (/[%&#+\\\x00-\x1f\x7f-\x9f]/.test(character)) {
        return [...Buffer.from(character)]
          .map((byte) => `%${byte.toString(16).toUpperCase().padStart(2, "0")}`)
          .join("");
      }
      return character;
    })
    .join("");
}
function transportCandidate(url: CleanUrl): string {
  const query = queryKeys
    .flatMap((key) => (url[key] === null ? [] : [`${key}=${transportValue(url[key])}`]))
    .join("&");
  return `${url.host === null ? "" : `https://${url.host}`}${url.path}${query ? `?${query}` : ""}`;
}
export type UrlTransport = Readonly<{
  url: string | null;
  prepared: CleanUrl;
  droppedParameters: number;
}>;
/** Transport is independent of raw-input validation; only cleaned structures enter here. */
export function transportUrl(url: CleanUrl): UrlTransport {
  let prepared = { ...url };
  let droppedParameters = 0;
  for (const key of [null, ...[...queryKeys].reverse()]) {
    if (key !== null && prepared[key] !== null) {
      prepared = { ...prepared, [key]: null };
      droppedParameters += 1;
    }
    const candidate = transportCandidate(prepared);
    if (Buffer.byteLength(candidate) > LIMITS.urlBytes) continue;
    try {
      const repeated = cleanUrl(candidate);
      if (
        (["host", "path", ...queryKeys] as const).every(
          (field) => repeated[field] === prepared[field],
        )
      ) {
        return { url: candidate, prepared, droppedParameters };
      }
    } catch {
      /* Invalid transport cannot fall back to raw client context. */
    }
    return { url: null, prepared, droppedParameters };
  }
  return { url: null, prepared, droppedParameters };
}
export function prepareForWire(
  event: EventInput,
): Readonly<{ event: EventInput; droppedParameters: number; omittedUrl: boolean }> {
  const url = event.url === undefined ? undefined : transportUrl(cleanUrl(event.url));
  const referrer = parseReferrer(event.referrer);
  const { url: _originalUrl, ...withoutUrl } = event;
  return {
    event: {
      ...withoutUrl,
      ...(url?.url !== undefined && url.url !== null ? { url: url.url } : {}),
      ...(event.referrer !== undefined
        ? { referrer: referrer ? `${referrer.protocol}//${referrer.wireHost}/` : "" }
        : {}),
      ...(event.properties !== undefined ? { properties: cleanProperties(event.properties) } : {}),
    },
    droppedParameters: url?.droppedParameters ?? 0,
    omittedUrl: url?.url === null,
  };
}
export function cleanForWire(event: EventInput): EventInput {
  return prepareForWire(event).event;
}
