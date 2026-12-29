/** Input fields shared by the tools. None of them names an organization. */
import * as z from "zod";

export const DEFAULT_ROWS = 20;
export const MAX_ROWS = 100;

const DIMENSION =
  "(path|name|referrer_host|referrer_source|utm_source|utm_medium|utm_campaign|utm_term|utm_content|entry_path|exit_path|browser|os|device_type|prop:[a-z][a-z0-9_]{0,63})";

const typeId = (prefix: string) =>
  z
    .string()
    .regex(new RegExp(`^${prefix}_[0-7][0-9a-hjkmnp-tv-z]{25}$`), `must be a ${prefix}_ id`);

export const projectId = typeId("prj").describe("Project id from list_projects.");
export const goalId = typeId("goal").describe("Goal id from list_goals.");
export const funnelId = typeId("fnl").describe("Funnel id from list_funnels.");

export const environment = z
  .enum(["production", "staging"])
  .default("production")
  .describe("Project environment.");

export const from = z.iso
  .date()
  .optional()
  .describe("First day, YYYY-MM-DD. Default: 30 days ending at `to`.");

export const to = z.iso
  .date()
  .optional()
  .describe("Last day, inclusive. Default: today. The period is at most 366 days.");

export const timezone = z
  .string()
  .max(64)
  .optional()
  .describe("IANA timezone of the report. Default: the project's timezone.");

export const compare = (byDefault: "previous_period" | "none") =>
  z
    .enum(["previous_period", "none"])
    .default(byDefault)
    .describe("Compare with the previous period of the same length.");

export const filter = z
  .array(
    z
      .string()
      .max(600)
      .regex(new RegExp(`^${DIMENSION}:(is|is_not|contains|not_contains):.+$`)),
  )
  .max(10)
  .optional()
  .describe(
    'Filters "<dimension>:<is|is_not|contains|not_contains>:<value>", e.g. "path:is:/pricing".',
  );

export const dimension = z
  .string()
  .regex(new RegExp(`^${DIMENSION}$`), "unknown dimension; see list_dimensions")
  .describe(
    "path (pages), referrer_source (traffic sources), referrer_host, utm_source, utm_medium, " +
      "utm_campaign, utm_term, utm_content, entry_path, exit_path, browser, os, device_type, " +
      "name (event names) or prop:<key>.",
  );

export const rowLimit = z
  .number()
  .int()
  .min(1)
  .max(MAX_ROWS)
  .default(DEFAULT_ROWS)
  .describe("Maximum number of rows.");

export const metricKey = z.enum([
  "visitors",
  "visits",
  "pageviews",
  "events",
  "server_events",
  "views_per_visit",
  "bounce_rate",
  "visit_duration",
  "conversion_rate",
  "goal_events",
]);
