import type { components } from "@/lib/api/schema.gen";

type Schemas = components["schemas"];
export type FilterOp = Schemas["AppliedFilter"]["op"];
export type DimensionUnavailableReason = NonNullable<Schemas["DimensionInfo"]["reason"]>;

/**
 * Russian names of the report dimensions, filter operators and the reasons a
 * dimension cannot be filtered by, shared by chips, the filter editor and the
 * detailed report tables (S8). Property keys pass the ingest schema
 * `[a-z][a-z0-9_]*`, so they are shown as they are.
 */

const BUILT_IN_LABELS: Readonly<Record<string, string>> = {
  path: "Страница", name: "Событие", referrer_host: "Сайт-источник", referrer_source: "Источник",
  utm_source: "UTM-источник", utm_medium: "UTM-канал", utm_campaign: "UTM-кампания", utm_term: "UTM-ключ", utm_content: "UTM-содержание",
  entry_path: "Страница входа", exit_path: "Страница выхода", browser: "Браузер", os: "ОС", device_type: "Тип устройства",
};

const PROPERTY_PREFIX = "prop:";

export function dimensionLabel(dimension: string): string {
  if (dimension.startsWith(PROPERTY_PREFIX)) return `Свойство ${dimension.slice(PROPERTY_PREFIX.length)}`;
  return BUILT_IN_LABELS[dimension] ?? dimension;
}

export const FILTER_OPS = ["is", "is_not", "contains", "not_contains"] as const satisfies readonly FilterOp[];

export const FILTER_OP_LABELS: Readonly<Record<FilterOp, string>> = { is: "равно", is_not: "не равно", contains: "содержит", not_contains: "не содержит" };

/** How several values of one chip combine (OpenAPI `FilterQuery`). */
export const FILTER_OP_HINTS: Readonly<Record<FilterOp, string>> = {
  is: "Подходит любое из значений.", contains: "Подходит любое из значений.",
  is_not: "Не подходит ни одно из значений; пустое значение подходит.", not_contains: "Не подходит ни одно из значений; пустое значение подходит.",
};

export const DIMENSION_REASON_LABELS: Readonly<Record<DimensionUnavailableReason, string>> = {
  probable_identifier: "похоже на идентификатор посетителя",
  excluded: "слишком много разных значений",
  denied: "ключ запрещён в реестре свойств",
};
