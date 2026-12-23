import type { components } from "@/lib/api/schema.gen";
import { OrganizationIdSchema } from "@/lib/url/ids";
import { z } from "@/lib/validation";

type Schemas = components["schemas"];
export type ErrorDetails = Schemas["ErrorDetails"];
export type ErrorScope = NonNullable<Schemas["Error"]["scope"]>;
export type AllowedPeriod = NonNullable<ErrorDetails["allowed_period"]>;
export type Role = Schemas["Role"];

/** Accepts the list only when it names every member of the contract's enum, so the two cannot drift apart. */
function contractEnum<Member extends string>() {
  return <const Listed extends readonly [Member, ...Member[]]>(values: Listed & ([Exclude<Member, Listed[number]>] extends [never] ? unknown : never)) => values;
}

const ERROR_SCOPES = contractEnum<ErrorScope>()(["project", "organization", "environment", "ip_prefix", "sender", "invitation", "user"]);
const ROLES = contractEnum<Role>()(["owner", "admin", "viewer"]);

const ScopeSchema = z.enum(ERROR_SCOPES);
const RoleSchema = z.enum(ROLES);
const FieldSchema = z.object({ path: z.string(), code: z.string() });
// OpenAPI promises `from ≤ to` and `max_days ≥ 1`; a period that breaks them would
// offer the user a button for a period the server rejects again.
const AllowedPeriodSchema = z
  .object({ from: z.iso.date(), to: z.iso.date(), max_days: z.number().int().min(1) })
  .refine((period) => period.from <= period.to);

function validItems<Item>(value: unknown, schema: z.ZodType<Item>): Item[] | undefined {
  if (!Array.isArray(value)) return undefined;
  return value.flatMap((item) => {
    const parsed = schema.safeParse(item);
    return parsed.success ? [parsed.data] : [];
  });
}

function validValue<Value>(value: unknown, schema: z.ZodType<Value>): Value | undefined {
  const parsed = schema.safeParse(value);
  return parsed.success ? parsed.data : undefined;
}

/**
 * Reads `Error.details` field by field: a malformed field is dropped and the
 * rest is kept, so a bad hint never turns a known error into a crash.
 */
export function parseErrorDetails(raw: unknown): ErrorDetails | undefined {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return undefined;
  const { fields, organizations, required_role: requiredRole, allowed_period: allowedPeriod } = raw as Record<string, unknown>;
  const validFields = validItems(fields, FieldSchema);
  const validOrganizations = validItems(organizations, OrganizationIdSchema);
  const validRole = validValue(requiredRole, RoleSchema);
  const validPeriod = validValue(allowedPeriod, AllowedPeriodSchema);
  return {
    ...(validFields === undefined ? {} : { fields: validFields }),
    ...(validOrganizations === undefined ? {} : { organizations: validOrganizations }),
    ...(validRole === undefined ? {} : { required_role: validRole }),
    ...(validPeriod === undefined ? {} : { allowed_period: validPeriod }),
  };
}

/** `Error.scope` says which limit answered a 429; an unknown value is no scope. */
export function parseErrorScope(raw: unknown): ErrorScope | undefined {
  return validValue(raw, ScopeSchema);
}
