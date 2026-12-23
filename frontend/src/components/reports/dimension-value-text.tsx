import { DataText } from "@/components/data/data-text";
import { knownValueLabel } from "@/lib/reports/dimension-values";

/**
 * A dimension's value in the table or a chip: a known raw value by its Russian
 * name, any other as safe data text. Our own names are short words, so they wrap
 * only between words, never inside one (`className` is for data strings).
 */
export function DimensionValueText({ dimension, value, className }: { readonly dimension: string; readonly value: string; readonly className?: string }) {
  const label = knownValueLabel(dimension, value);
  return label === null ? <DataText value={value} {...(className === undefined ? {} : { className })} /> : <span>{label}</span>;
}
