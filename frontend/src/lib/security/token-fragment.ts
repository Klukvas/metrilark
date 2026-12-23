/** Consume a mail-link fragment locally before any request or navigation. */
export function takeTokenFragment(
  location: Pick<Location, "hash" | "pathname" | "search">,
  history: Pick<History, "state" | "replaceState">,
): string | null {
  const fragment = location.hash;
  history.replaceState(history.state, "", `${location.pathname}${location.search}`);
  const values = new URLSearchParams(fragment.replace(/^#/, "")).getAll("t");
  // The API's RawToken is 32 bytes encoded as unpadded base64url.
  const token = values[0];
  return values.length === 1 && token !== undefined && /^[A-Za-z0-9_-]{43}$/.test(token) ? token : null;
}

export function tokenFailureText(code: string, hadUnavailableResponse: boolean): string | undefined {
  if (code !== "token_invalid") return undefined;
  return hadUnavailableResponse
    ? "Возможно, действие уже выполнено. Попробуйте войти или откройте ссылку из нового письма"
    : "Ссылка недействительна или срок её действия истёк. Откройте ссылку из нового письма.";
}
