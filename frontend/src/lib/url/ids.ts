import { z } from "@/lib/validation";

/** TypeID suffix: 26 Crockford base32 characters, first one 0–7 (OpenAPI `OrganizationId`). */
const TYPEID_SUFFIX = "[0-7][0-9a-hjkmnp-tv-z]{25}";

export const OrganizationIdSchema = z
  .string()
  .regex(new RegExp(`^org_${TYPEID_SUFFIX}$`))
  .brand<"OrganizationId">();

export const ProjectIdSchema = z
  .string()
  .regex(new RegExp(`^prj_${TYPEID_SUFFIX}$`))
  .brand<"ProjectId">();

export type OrganizationId = z.infer<typeof OrganizationIdSchema>;
export type ProjectId = z.infer<typeof ProjectIdSchema>;

export function parseOrganizationId(value: string): OrganizationId | null {
  const parsed = OrganizationIdSchema.safeParse(value);
  return parsed.success ? parsed.data : null;
}

export function parseProjectId(value: string): ProjectId | null {
  const parsed = ProjectIdSchema.safeParse(value);
  return parsed.success ? parsed.data : null;
}

export const GoalIdSchema = z
  .string()
  .regex(new RegExp(`^goal_${TYPEID_SUFFIX}$`))
  .brand<"GoalId">();

export type GoalId = z.infer<typeof GoalIdSchema>;

export function parseGoalId(value: string): GoalId | null {
  const parsed = GoalIdSchema.safeParse(value);
  return parsed.success ? parsed.data : null;
}

export const FunnelIdSchema = z
  .string()
  .regex(new RegExp(`^fnl_${TYPEID_SUFFIX}$`))
  .brand<"FunnelId">();

export type FunnelId = z.infer<typeof FunnelIdSchema>;

export function parseFunnelId(value: string): FunnelId | null {
  const parsed = FunnelIdSchema.safeParse(value);
  return parsed.success ? parsed.data : null;
}

/** `?checkout=` of the return from the payment provider (OpenAPI `CheckoutId`). */
export const CheckoutIdSchema = z
  .string()
  .regex(new RegExp(`^chk_${TYPEID_SUFFIX}$`))
  .brand<"CheckoutId">();

export type CheckoutId = z.infer<typeof CheckoutIdSchema>;

export function parseCheckoutId(value: string): CheckoutId | null {
  const parsed = CheckoutIdSchema.safeParse(value);
  return parsed.success ? parsed.data : null;
}

/** `?deletion=` of a property key deletion (OpenAPI `PropertyDeletionId`; 4-13 R7). */
export const PropertyDeletionIdSchema = z
  .string()
  .regex(new RegExp(`^pdl_${TYPEID_SUFFIX}$`))
  .brand<"PropertyDeletionId">();

export type PropertyDeletionId = z.infer<typeof PropertyDeletionIdSchema>;

export function parsePropertyDeletionId(value: string): PropertyDeletionId | null {
  const parsed = PropertyDeletionIdSchema.safeParse(value);
  return parsed.success ? parsed.data : null;
}
