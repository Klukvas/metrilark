/** Cookies are read only inside the explicitly enabled mock build. */
export function referenceScenario(): string {
  if (typeof document === "undefined") return "standard";
  return /(?:^|;\s*)mlk_reference=([^;]+)/.exec(document.cookie)?.[1] ?? "standard";
}
