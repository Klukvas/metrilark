/** What Google put into the return address (ADR-0014 п. 1). */
export type GoogleAnswer =
  | { readonly kind: "code"; readonly code: string; readonly state: string }
  /** The user refused on Google's page, or Google refused to ask. */
  | { readonly kind: "denied" }
  | { readonly kind: "missing" };

/** Reads the answer and removes it from the address before any request or navigation. */
export function takeGoogleAnswer(
  location: Pick<Location, "pathname" | "search">,
  history: Pick<History, "state" | "replaceState">,
): GoogleAnswer {
  const values = new URLSearchParams(location.search);
  history.replaceState(history.state, "", location.pathname);
  if (values.has("error")) return { kind: "denied" };
  const code = values.getAll("code");
  const state = values.getAll("state");
  if (code.length !== 1 || state.length !== 1 || !code[0] || !state[0]) return { kind: "missing" };
  return { kind: "code", code: code[0], state: state[0] };
}
