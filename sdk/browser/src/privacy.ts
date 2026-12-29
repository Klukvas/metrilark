import { byteLength, LIMITS } from './limits';
import type { Properties } from './types';
const PARAMETERS = ['utm_source', 'utm_medium', 'utm_campaign', 'utm_term', 'utm_content', 'ref'] as const;
const UUID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i;
function isEmail(value: string): boolean {
  // Split each run once: an unanchored greedy email regexp retries every start.
  return value.split(/\s/u).some(word => {
    const parts = word.split('@');
    return parts.some((domain, index) => {
      if (!index || !parts[index - 1]) return false;
      const dot = domain.indexOf('.', 1);
      // The original /u expression requires two code points after the dot.
      return dot >= 0 && [...domain.slice(dot + 1)].length >= 2;
    });
  });
}
function isJwt(value: string): boolean {
  let headerEnd = -2;
  // Consume alphabet runs once instead of retrying each embedded eyJ prefix.
  for (const match of value.matchAll(/[A-Za-z0-9_-]+/g)) {
    const token = match[0]; const end = match.index + token.length;
    if (value[end] === '.' && match.index === headerEnd + 1) return true;
    const prefix = token.indexOf('eyJ');
    headerEnd = value[end] === '.' && prefix >= 0 && token.length - prefix >= 8 ? end : -2;
  }
  return false;
}
function luhn(value: string): boolean {
  const digits = [...value].reverse().map(Number);
  return digits.reduce((sum, digit, index) => { const doubled = index % 2 ? digit * 2 : digit; return sum + (doubled > 9 ? doubled - 9 : doubled); }, 0) % 10 === 0;
}
function isCard(value: string): boolean {
  return (value.match(/[0-9](?:[ -]?[0-9])*/g) ?? []).some(series => {
    const groups = series.split(/[ -]/);
    return groups.some((_, start) => {
      let candidate = '';
      for (let end = start; end < groups.length; end += 1) {
        const group = groups[end];
        // Every group adds digits, so a longer window cannot become a card again.
        if (group === undefined || candidate.length + group.length > 19) break;
        candidate += group;
        if (candidate.length >= 13 && luhn(candidate)) return true;
      }
      return false;
    });
  });
}
function isIban(value: string): boolean {
  const compact = value.replaceAll(' ', '');
  if (!/^[A-Z]{2}[0-9]{2}[A-Z0-9]{11,30}$/.test(compact)) return false;
  const rotated = compact.slice(4) + compact.slice(0, 4);
  return [...rotated].flatMap(character => /[A-Z]/.test(character) ? [...String(character.charCodeAt(0) - 55)] : [character]).reduce((mod, digit) => (mod * 10 + Number(digit)) % 97, 0) === 1;
}
function isIp(value: string): boolean {
  if (/^\d+\.\d+\.\d+\.\d+$/.test(value)) return value.split('.').every(part => Number(part) <= 255);
  if (!value.includes(':')) return false;
  try { return new URL(`http://[${value}]/`).hostname.startsWith('['); } catch { return false; }
}
/** First parts of common API-key shapes; such a value is never a slug. */
const KEY_PREFIXES = ['sk', 'pk', 'rk', 'mlk', 'whsec', 'ghp', 'gho', 'ghs', 'ghu', 'ghr', 'glpat', 'pat', 'xapp', 'xoxa', 'xoxb', 'xoxp', 'xoxs'];
/** `jane-doe-at-gmail-com`: an e-mail address written as a slug. */
const MAIL_PROVIDERS = ['gmail', 'yahoo', 'outlook', 'hotmail', 'icloud', 'proton', 'protonmail', 'yandex', 'ukr', 'mail'];
const MAIL_DOMAINS = ['com', 'net', 'org', 'ua', 'ru', 'me'];
function isSluggedEmail(parts: readonly string[]): boolean {
  return parts.some((part, index) => {
    if (part !== 'at' || !MAIL_PROVIDERS.includes(parts[index + 1] ?? '')) return false;
    const domain = parts.slice(index + 2).find((next) => next !== 'dot');
    return MAIL_DOMAINS.includes(domain ?? '');
  });
}
/** privacy.md «Читаемый slug»: exempt from the secret (entropy) heuristic only. */
function isReadableSlug(value: string): boolean {
  const parts = value.split('-');
  if (parts.length < 3 || parts.some((part) => KEY_PREFIXES.includes(part)) || isSluggedEmail(parts)) return false;
  let words = 0; let longWords = 0; let unhexed = 0; let tags = 0; let digits = 0;
  for (const part of parts) {
    if (/^[0-9]+$/.test(part)) {
      digits += part.length;
    } else if (/^[a-z]{1,24}$/.test(part)) {
      if (/[^aeiouy]{6}/.test(part)) return false;
      if (part.length > 1 && /[aeiouy]/.test(part)) { words += 1; if (part.length >= 5) longWords += 1; if (/[g-z]/.test(part)) unhexed += 1; }
    } else if (/^[a-z0-9]{1,4}$/.test(part)) { tags += 1; digits += part.replace(/[^0-9]/g, '').length; }
    else return false;
  }
  return digits <= 8 && tags <= 2 && unhexed >= 2 && longWords >= 2 && words * 2 >= parts.length;
}
export function isPii(value: string): boolean {
  const decoded = value;
  const encoded = new TextEncoder().encode(decoded);
  const counts = new Map<number, number>();
  for (const byte of encoded) counts.set(byte, (counts.get(byte) ?? 0) + 1);
  const entropy = [...counts.values()].reduce((total, count) => { const probability = count / encoded.length; return total - probability * Math.log2(probability); }, 0);
  return isEmail(decoded) || isJwt(decoded)
    || /^Bearer /i.test(decoded) || isCard(decoded) || isIban(decoded)
    || /^[+0-9 ().-]+$/.test(decoded) && (decoded.match(/[0-9]/g)?.length ?? 0) >= 9
    || isIp(decoded) || UUID.test(decoded) || /^[a-f0-9]{32,}$/i.test(decoded)
    || decoded.length >= 32 && /^[A-Za-z0-9+/_=-]+$/.test(decoded) && entropy >= 3 && !isReadableSlug(decoded);
}
function percentDecode(value: string): string {
  // Decode valid escapes even beside malformed ones; replace invalid UTF-8 like WHATWG.
  const bytes = value.split(/(%[0-9a-f]{2})/i).flatMap(part => /^%[0-9a-f]{2}$/i.test(part)
    ? [Number.parseInt(part.slice(1), 16)] : [...new TextEncoder().encode(part)]);
  return new TextDecoder('utf-8', { ignoreBOM: true }).decode(Uint8Array.from(bytes));
}
function segment(value: string): string {
  const decoded = percentDecode(value);
  if (isPii(decoded)) return ':redacted';
  if (decoded.startsWith('@') || /^\d{5,}$/.test(decoded) || /^[0-9A-HJKMNP-TV-Z]{26}$/i.test(decoded)
    || decoded.length >= 16 && /^[A-Za-z0-9]+$/.test(decoded) && /[a-z]/i.test(decoded) && /\d/.test(decoded)
    || decoded.length >= 16 && /^[A-Za-z0-9_-]+$/.test(decoded) && /[a-z]/.test(decoded) && /[A-Z]/.test(decoded) && /\d/.test(decoded)) return ':id';
  return value;
}
export type CleanedUrl = Readonly<{ host: string | null; path: string } & Record<typeof PARAMETERS[number], string | null>>;
export function cleanUrlStructure(value: string): CleanedUrl {
  let start = 0; let end = value.length;
  while (start < end && value.charCodeAt(start) <= 0x20) start += 1;
  while (end > start && value.charCodeAt(end - 1) <= 0x20) end -= 1;
  const input = value.slice(start, end);
  const relative = input.startsWith('/');
  const parsed = new URL(relative ? `https://relative.invalid${input}` : input);
  if (!relative && !['http:', 'https:', 'ftp:', 'file:', 'ws:', 'wss:'].includes(parsed.protocol) && !/^[A-Za-z][A-Za-z0-9+.-]*:\//.test(input)) throw new Error('invalid_url');
  let path = parsed.pathname.replaceAll('\\', '%5C').replace(/%(?![0-9a-f]{2})/gi, '%25').replace(/%[0-9a-f]{2}/gi, code => {
    const character = String.fromCharCode(Number.parseInt(code.slice(1), 16));
    return /^[A-Za-z0-9._~-]$/.test(character) ? character : code.toUpperCase();
  }).replace(/\/{2,}/g, '/').replace(/\/$/, '') || '/';
  path = path.split('/').map(segment).join('/');
  if (byteLength(path) > LIMITS.pathBytes) {
    let prefix = '';
    for (const part of path.split('/').slice(1)) {
      const candidate = `${prefix}/${part}`;
      if (byteLength(`${candidate}/:truncated`) > LIMITS.pathBytes) break;
      prefix = candidate;
    }
    path = `${prefix}/:truncated`;
  }
  const query = Object.fromEntries(PARAMETERS.map(parameter => {
    const candidate = parsed.searchParams.get(parameter);
    return [parameter, candidate && byteLength(candidate) <= LIMITS.queryBytes ? isPii(candidate) ? '[redacted]' : candidate : null];
  })) as Record<typeof PARAMETERS[number], string | null>;
  let host: string | null = null;
  if (!relative && ['http:', 'https:'].includes(parsed.protocol)) {
    const hostname = parsed.hostname.toLowerCase();
    let end = hostname.length;
    while (end && hostname[end - 1] === '.') end -= 1;
    // Removing dots can expose an IPv4 address or an invalid numeric host.
    host = end ? new URL(`https://${hostname.slice(0, end)}/`).hostname : null;
  }
  return { host, path, ...query };
}
function serializeUrl(structure: CleanedUrl, encode: (value: string) => string): string {
  const query = PARAMETERS.filter(parameter => structure[parameter] !== null).map(parameter => `${parameter}=${encode(structure[parameter] ?? '')}`).join('&');
  return `${structure.host ? `https://${structure.host}` : ''}${structure.path}${query ? `?${query}` : ''}`;
}
/** Canonical fingerprint representation; SDK transport has a different encoding. */
export function cleanUrl(value: string): string {
  return serializeUrl(cleanUrlStructure(value), candidate => new URLSearchParams({ value: candidate }).toString().slice(6));
}
function transportValue(value: string): string {
  return [...value].map(character => {
    if (character === ' ') return '+';
    const point = character.codePointAt(0) ?? 0;
    return '%&#+\\'.includes(character) || point <= 0x1f || point >= 0x7f && point <= 0x9f
      ? [...new TextEncoder().encode(character)].map(byte => `%${byte.toString(16).toUpperCase().padStart(2, '0')}`).join('') : character;
  }).join('');
}
export type PreparedUrl = Readonly<{ url?: string; prepared: CleanedUrl; excludedParameters: number }>;
export function transportUrl(structure: CleanedUrl): PreparedUrl {
  let prepared = structure; let excludedParameters = 0;
  for (const parameter of [undefined, ...[...PARAMETERS].reverse()]) {
    if (parameter !== undefined && prepared[parameter] !== null) {
      prepared = { ...prepared, [parameter]: null }; excludedParameters += 1;
    }
    const candidate = serializeUrl(prepared, transportValue);
    if (byteLength(candidate) > LIMITS.urlBytes) continue;
    try {
      const repeated = cleanUrlStructure(candidate);
      if (repeated.host === prepared.host && repeated.path === prepared.path && PARAMETERS.every(name => repeated[name] === prepared[name])) {
        return { url: candidate, prepared, excludedParameters };
      }
    } catch { /* A transport that cannot repeat stage 1 must never reach the wire. */ }
    return { prepared, excludedParameters };
  }
  return { prepared, excludedParameters };
}
export function cleanReferrer(value: string): string | undefined {
  try {
    const parsed = new URL(value);
    if (!['https:', 'http:', 'android-app:'].includes(parsed.protocol) || !parsed.hostname) return undefined;
    const host = parsed.protocol === 'android-app:' ? parsed.hostname : parsed.hostname.toLowerCase().replace(/\.$/, '').replace(/^www\./, '');
    if (!host) return undefined;
    return `${parsed.protocol === 'android-app:' ? 'android-app' : 'https'}://${host}/`;
  } catch { return undefined; }
}
/** privacy.md PII key table; token matching preserves page_name/order_id etc. */
export function isPiiKey(key: string): boolean {
  const lower = key.toLowerCase();
  const tokens = lower.split(/[_\-\s]+/).filter(Boolean);
  const exact = ['name', 'key', 'auth', 'authorization', 'cookie', 'session', 'login', 'address', 'mobile', 'pass'];
  const contains = ['email', 'passw', 'passphrase', 'passcode', 'apikey', 'accesskey', 'secretkey', 'privatekey', 'accesstoken', 'refreshtoken', 'authtoken', 'firstname', 'lastname', 'fullname', 'surname', 'username', 'userid', 'phonenumber', 'creditcard', 'cardnumber', 'nickname'];
  const singles = ['mail', 'phone', 'tel', 'msisdn', 'pwd', 'secret', 'token', 'ssn', 'iban', 'cvv', 'cvc', 'passport', 'dob', 'birth', 'birthday', 'birthdate', 'uid', 'ip'];
  const pairs = ['api key', 'access key', 'secret key', 'private key', 'auth token', 'access token', 'refresh token', 'id token', 'session id', 'session token', 'session key', 'card number', 'cc number', 'credit card', 'phone number', 'mobile number', 'mobile phone', 'ip address', 'cookie id', 'cookie value', 'auth header', 'login name', 'login id', 'address line', 'address line1', 'address line2'];
  const people = ['first', 'last', 'full', 'given', 'family', 'middle', 'display', 'nick', 'user', 'customer', 'client', 'contact', 'person', 'owner', 'buyer', 'recipient', 'sender', 'holder', 'account', 'member', 'real'];
  const subjects = ['user', 'customer', 'client', 'account', 'member', 'person', 'contact', 'device', 'visitor', 'subscriber', 'buyer', 'patient', 'employee', 'profile', 'player', 'student'];
  const places = ['street', 'home', 'billing', 'shipping', 'postal', 'mailing', 'delivery', 'residential', 'email'];
  return exact.includes(lower) || contains.some(fragment => lower.includes(fragment)) || tokens.some(token => singles.includes(token))
    || tokens.some((token, index) => { const next = tokens[index + 1]; return pairs.includes(`${token} ${next}`) || next === 'name' && people.includes(token) || next === 'id' && subjects.includes(token) || next === 'address' && places.includes(token); });
}
export function cleanProperties(properties: Properties): Properties {
  if (Object.keys(properties).length > LIMITS.propertyCount) throw new Error('invalid_properties');
  const entries = Object.entries(properties).filter(([key]) => !isPiiKey(key)).map(([key, value]) => {
    if (!/^[a-z][a-z0-9_]{0,63}$/.test(key) || typeof value === 'number' && !Number.isFinite(value)
      || !['string', 'number', 'boolean'].includes(typeof value) || typeof value === 'string' && byteLength(value) > LIMITS.propertyValueBytes) throw new Error('invalid_properties');
    return [key, typeof value === 'string' && isPii(value) ? '[redacted]' : value] as const;
  });
  const result = Object.fromEntries(entries);
  if (byteLength(JSON.stringify(result)) > LIMITS.propertyBytes) throw new Error('invalid_properties');
  return result;
}
