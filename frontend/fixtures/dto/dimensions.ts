import type { components } from "@/lib/api/schema.gen";

type DimensionInfo = components["schemas"]["DimensionInfo"];

/**
 * `listDimensions` of the demo project (4-01 S0, G6: the contract corpus has no
 * DimensionList). Every built-in dimension, one filterable property and one
 * property excluded by cardinality, so the editor can explain an unavailable key.
 */

const EVENT_DIMENSIONS = ["path", "name"] as const;
const VISIT_DIMENSIONS = [
  "referrer_host", "referrer_source", "utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "entry_path", "exit_path", "browser", "os", "device_type",
] as const;

export const BUILT_IN_DIMENSIONS: readonly string[] = [...EVENT_DIMENSIONS, ...VISIT_DIMENSIONS];

export const filterablePropertyDimension: DimensionInfo = { dimension: "prop:plan", scope: "event", filterable: true, funnel_filterable: true };
export const excludedPropertyDimension: DimensionInfo = { dimension: "prop:session_hash", scope: "event", filterable: false, funnel_filterable: false, reason: "excluded" };

export const dimensionList: components["schemas"]["DimensionList"] = {
  items: [
    ...EVENT_DIMENSIONS.map((dimension): DimensionInfo => ({ dimension, scope: "event", filterable: true, funnel_filterable: true })),
    ...VISIT_DIMENSIONS.map((dimension): DimensionInfo => ({ dimension, scope: "visit", filterable: true, funnel_filterable: true })),
    filterablePropertyDimension,
    excludedPropertyDimension,
  ],
};
