/**
 * The return address after a session ends (QA D-10): the page the user was on
 * travels to the login page as `?next=` and back. It is user-controlled input,
 * so only a same-origin relative path passes; anything else falls back to the
 * default page.
 */

export const DEFAULT_RETURN_PATH = "/";
export const RETURN_PARAM = "next";
const MAX_LENGTH = 2048;
const DECODE_ROUNDS = 3;
const PLACEHOLDER_ORIGIN = "https://return-address.invalid";
const CONTROL_OR_BACKSLASH = /[\u0000-\u001f\u007f\\]/u;
/** Pages of the signed-out zone: returning to them would loop or mean nothing. */
const SIGNED_OUT_PREFIXES = ["/login", "/register", "/recovery", "/recover", "/invite", "/confirm-email", "/confirm-email-change", "/auth"];

function isHostileAfterDecoding(value: string): boolean {
  let current = value;
  for (let round = 0; round < DECODE_ROUNDS; round += 1) {
    if (CONTROL_OR_BACKSLASH.test(current) || !current.startsWith("/") || current.startsWith("//")) return true;
    let decoded: string;
    try {
      decoded = decodeURIComponent(current);
    } catch {
      return true;
    }
    if (decoded === current) return false;
    current = decoded;
  }
  return true;
}

const isSignedOutPage = (pathname: string): boolean =>
  SIGNED_OUT_PREFIXES.some((prefix) => pathname === prefix || pathname.startsWith(`${prefix}/`));

/** The value itself (path and query) when it is a safe same-origin path, else the default page. */
export function safeReturnPath(value: string | null | undefined): string {
  if (typeof value !== "string" || value.length === 0 || value.length > MAX_LENGTH) return DEFAULT_RETURN_PATH;
  if (isHostileAfterDecoding(value)) return DEFAULT_RETURN_PATH;
  const parsed = new URL(value, PLACEHOLDER_ORIGIN);
  if (parsed.origin !== PLACEHOLDER_ORIGIN || isSignedOutPage(parsed.pathname)) return DEFAULT_RETURN_PATH;
  const result = `${parsed.pathname}${parsed.search}`;
  // The parser has removed dot segments from `pathname`: `/.//host` became `//host`.
  // So the input checks above are not enough; the output has to prove itself.
  return isStablePath(result) && !isHostileAfterDecoding(result) ? result : DEFAULT_RETURN_PATH;
}

/** One leading slash, same origin, and a second pass changes nothing. */
function isStablePath(path: string): boolean {
  if (!path.startsWith("/") || path.startsWith("//") || path.startsWith("/\\")) return false;
  const again = new URL(path, PLACEHOLDER_ORIGIN);
  return again.origin === PLACEHOLDER_ORIGIN && `${again.pathname}${again.search}` === path;
}

/**
 * The sink's own check, independent of `safeReturnPath`: the address to
 * navigate to is on `origin`, or the default page of `origin`.
 */
export function returnUrlWithin(path: string, origin: string): string {
  try {
    const url = new URL(path, origin);
    if (url.origin === origin) return url.href;
  } catch {
    // An unparsable path is the same as a foreign one.
  }
  return new URL(DEFAULT_RETURN_PATH, origin).href;
}

/** `/login`, carrying the page the user was on when it is worth returning to. */
export function loginPathFor(currentPath: string | undefined): string {
  const target = safeReturnPath(currentPath);
  return target === DEFAULT_RETURN_PATH ? "/login" : `/login?${RETURN_PARAM}=${encodeURIComponent(target)}`;
}

/** Where the login form sends the user after a successful sign-in. */
export function returnPathFromSearch(search: string): string {
  return safeReturnPath(new URLSearchParams(search).get(RETURN_PARAM));
}
