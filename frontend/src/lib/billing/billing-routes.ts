/**
 * The billing screens (4-05 R1): one sidebar item, «Потребление и подписка»,
 * and «Тариф и оплата» under it, where the provider returns the owner with
 * `?checkout=<id>`. Plain values, so server pages can use them too.
 */

export const BILLING_TITLE = "Потребление и подписка";
export const PLAN_TITLE = "Тариф и оплата";

export const billingHref = (organizationId: string): string => `/o/${organizationId}/billing`;
export const planHref = (organizationId: string): string => `/o/${organizationId}/billing/plan`;
