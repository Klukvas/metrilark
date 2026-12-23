/**
 * Plain Russian names for the raw values the collector stores in some
 * dimensions (`desktop`, `unknown`). A value without a known name is shown as
 * it is — it is data, not ours to rename — and only an empty or `unknown` value
 * of a device, browser or system becomes «Не указано», the same words as a missing value of any other dimension.
 */

export const UNDEFINED_VALUE_LABEL = "Не указано";

const DEVICE_LABELS: Readonly<Record<string, string>> = { desktop: "Компьютер", mobile: "Телефон", tablet: "Планшет" };
const DIMENSIONS_WITH_UNDEFINED: ReadonlySet<string> = new Set(["device_type", "browser", "os"]);

/** The name of a known raw value, or null when the value should be shown as it came. */
export function knownValueLabel(dimension: string, value: string): string | null {
  const normalized = value.trim().toLowerCase();
  if (DIMENSIONS_WITH_UNDEFINED.has(dimension) && (normalized === "" || normalized === "unknown")) return UNDEFINED_VALUE_LABEL;
  if (dimension === "device_type") return DEVICE_LABELS[normalized] ?? null;
  return null;
}

/** The text of a value for a name or a label: its plain Russian name, else the value itself. */
export const valueText = (dimension: string, value: string): string => knownValueLabel(dimension, value) ?? value;
