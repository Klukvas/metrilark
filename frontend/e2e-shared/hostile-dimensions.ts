/**
 * The property dimensions of a `listDimensions` answer whose key carries a
 * raw `<`, `>` or `"`: a hostile key the registry should have refused. It
 * reads the parsed answer, not its JSON text, so the quote that closes an
 * ordinary `"prop:…"` string is never taken for one inside the key (4-10 Н-5).
 */
const HOSTILE_KEY_CHARACTER = /[<>"]/;

export function hostilePropertyDimensions(answer: unknown): readonly string[] {
  const items = typeof answer === "object" && answer !== null ? (answer as { items?: unknown }).items : undefined;
  if (!Array.isArray(items)) throw new Error("listDimensions answered without items");
  return items
    .map((item: unknown) => (typeof item === "object" && item !== null ? (item as { dimension?: unknown }).dimension : undefined))
    .filter((dimension): dimension is string => typeof dimension === "string" && dimension.startsWith("prop:"))
    .filter((dimension) => HOSTILE_KEY_CHARACTER.test(dimension.slice("prop:".length)));
}
