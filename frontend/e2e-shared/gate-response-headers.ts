export type GateHeader = { readonly name: string; readonly value: string };
export type GateResponseKind = "api" | "html" | "rsc";

function values(headers: readonly GateHeader[], name: string): readonly string[] {
  return headers.filter((header) => header.name.toLowerCase() === name).map((header) => header.value);
}

function sessionCookieProblems(headers: readonly GateHeader[]): readonly string[] {
  return values(headers, "set-cookie").some((value) => /(?:^|[\n,])\s*__Host-mlk_session\s*=/i.test(value)) ? ["session Set-Cookie on Next response"] : [];
}

/** The narrow Next RSC hash normalization, not a generic document redirect. */
export function gateIsRscNormalization(url: string, status: number, headers: readonly GateHeader[], requestHeaders: readonly GateHeader[]): boolean {
  const locations = values(headers, "location");
  const rscHeaders = values(requestHeaders, "rsc");
  if (status !== 307 || rscHeaders.length !== 1 || rscHeaders[0] !== "1" || locations.length !== 1) return false;
  try {
    const original = new URL(url);
    const target = new URL(locations[0] ?? "", original);
    if (target.origin !== original.origin || target.pathname !== original.pathname || !target.searchParams.has("_rsc")
      || target.username || target.password || target.hash) return false;
    const queryPairs = (entry: URL, rsc: boolean): readonly string[] => (entry.search ? entry.search.slice(1).split("&") : [])
      .filter((pair) => pair.length > 0 && (pair.split("=", 1)[0] === "_rsc") === rsc);
    const targetRsc = queryPairs(target, true);
    return targetRsc.length === 1 && JSON.stringify(targetRsc) !== JSON.stringify(queryPairs(original, true))
      && JSON.stringify(queryPairs(original, false)) === JSON.stringify(queryPairs(target, false));
  } catch { return false; }
}

function hasUnambiguousEmptyBody(headers: readonly GateHeader[]): boolean {
  const lengths = values(headers, "content-length");
  return lengths.length === 1 && lengths[0]?.trim() === "0" && values(headers, "transfer-encoding").length === 0;
}

export function gateIsEmptyNormalization(status: number, headers: readonly GateHeader[], normalization: boolean,
  body?: string, redirectBodyUnavailable = false): boolean {
  // Available nonempty bytes override framing; unavailable bytes need an
  // unambiguous zero length and cannot borrow an empty representation.
  return normalization && status === 307 && (body === "" || (body === undefined && redirectBodyUnavailable && hasUnambiguousEmptyBody(headers)));
}

/** Empty normalization 307s may omit Cache-Control and Content-Type. */
export function gateRedirectProblems(status: number, headers: readonly GateHeader[], normalization: boolean, body?: string, redirectBodyUnavailable = false): {
  readonly headerProblems: readonly string[]; readonly bodyProblems: readonly string[];
} {
  const redirect = status >= 300 && status < 400;
  const emptyNormalization = gateIsEmptyNormalization(status, headers, normalization, body, redirectBodyUnavailable)
    && values(headers, "cache-control").length === 0;
  return { headerProblems: redirect ? gateHeaderProblems("html", headers)
    .filter((problem) => !emptyNormalization || (problem !== "missing no-store" && problem !== "missing private")) : [],
    bodyProblems: normalization && status === 307 && body !== undefined && body.length > 0 ? ["nonempty Next RSC normalization redirect body"] : [] };
}

/** Classify the actual representation; an RSC request returning HTML is HTML. */
export function gateResponseKind(path: string, headers: readonly GateHeader[]): GateResponseKind | null {
  if (path.startsWith("/api/")) return "api";
  const contentType = values(headers, "content-type").join(";").toLowerCase();
  if (contentType.split(";")[0]?.trim() === "text/x-component") return "rsc";
  if (contentType.split(";")[0]?.trim() === "text/html") return "html";
  return null;
}

export function gateIsPrefetch(headers: readonly GateHeader[]): boolean {
  return values(headers, "next-router-prefetch").includes("1")
    || [...values(headers, "purpose"), ...values(headers, "sec-purpose")].some((value) => /(?:^|[,;\s])prefetch(?:$|[,;\s])/i.test(value));
}

/** Return only safe diagnostics; never include a cookie or raw header value. */
export function gateHeaderProblems(kind: GateResponseKind, headers: readonly GateHeader[]): readonly string[] {
  const directives = new Set(values(headers, "cache-control").flatMap((value) => value.split(",")).map((value) => value.split("=")[0]?.trim().toLowerCase()));
  return [
    ...(!directives.has("no-store") ? ["missing no-store"] : []),
    ...(directives.has("public") ? ["public cache directive"] : []),
    ...(directives.has("s-maxage") ? ["shared cache lifetime"] : []),
    ...(kind !== "api" && !directives.has("private") ? ["missing private"] : []),
    ...(kind !== "api" ? sessionCookieProblems(headers) : []),
  ];
}
