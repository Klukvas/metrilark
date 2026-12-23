/** RFC 8785: JS number rendering, recursive UTF-16 key order, no Unicode normalization. */
export function jcs(value: unknown): string {
  if (typeof value === "string" && !value.isWellFormed())
    throw new Error("Invalid canonical string");
  if (value === null || typeof value === "string" || typeof value === "boolean")
    return JSON.stringify(value);
  if (typeof value === "number" && Number.isFinite(value)) return JSON.stringify(value);
  if (Array.isArray(value)) return `[${Array.from(value, jcs).join(",")}]`;
  if (typeof value === "object")
    return `{${Object.keys(value)
      .sort()
      .map((key) => `${jcs(key)}:${jcs((value as Record<string, unknown>)[key])}`)
      .join(",")}}`;
  throw new Error("Invalid canonical value");
}
