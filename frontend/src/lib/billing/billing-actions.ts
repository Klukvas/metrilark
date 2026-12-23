"use client";

import { useState } from "react";

import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { queryKeys } from "@/lib/query/keys";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import type { AppServices } from "@/lib/services";

/**
 * Payment mutations of the subscription screen (4-05). `createCheckout` and
 * `changePlan` carry an `Idempotency-Key` (OpenAPI `IdempotencyKey`): one
 * UUID per intent, so a repeat after a lost answer, a 503, a 429 or the
 * password window returns the first result instead of paying twice. A
 * settled answer ends the intent; the next deliberate click is a new one.
 */

type Schemas = components["schemas"];
type Services = Pick<AppServices, "api" | "queryClient">;

export interface PaymentIntents {
  /** The key of `intent` (for example `checkout:paid_1m`): the same until it settles, new for another intent. */
  readonly keyFor: (intent: string) => string;
  /** Ends `intent` unless `error` says the same request may still be repeated. */
  readonly settle: (intent: string, error?: unknown) => void;
}

/**
 * Whether a failed payment request may be repeated as the same intent: the
 * server may not have answered (network), asked to come back later (503,
 * 429), or wants the password first (403 `reauth_required`).
 */
export function isRepeatable(error: unknown): boolean {
  if (!(error instanceof ApiError)) return true;
  return error.status === 503 || error.status === 429 || (error.status === 403 && error.code === "reauth_required");
}

export function createPaymentIntents(newKey: () => string = () => crypto.randomUUID()): PaymentIntents {
  let current: { readonly intent: string; readonly key: string } | null = null;
  return {
    keyFor: (intent) => {
      if (current?.intent !== intent) current = { intent, key: newKey() };
      return current.key;
    },
    settle: (intent, error) => {
      if (current?.intent === intent && (error === undefined || !isRepeatable(error))) current = null;
    },
  };
}

async function asIntent<T>(intents: PaymentIntents, intent: string, send: (key: string) => Promise<T>): Promise<T> {
  try {
    const result = await send(intents.keyFor(intent));
    intents.settle(intent);
    return result;
  } catch (error) {
    intents.settle(intent, error);
    throw error;
  }
}

/** A new or the live `pending` checkout; the caller checks `url` before leaving (S-17). */
export function createCheckout(services: Services, intents: PaymentIntents, organizationId: string, planId: string): Promise<Schemas["Checkout"]> {
  return asIntent(intents, `checkout:${planId}`, async (key) => {
    const checkout = unwrap(await services.api.POST("/v1/orgs/{org_id}/subscription/checkout", {
      params: { path: { org_id: organizationId }, header: { "Idempotency-Key": key } }, body: { plan_id: planId },
    }));
    services.queryClient.setQueryData(queryKeys.checkout(organizationId, checkout.id), checkout);
    // A new checkout makes the subscription `pending` and may expire another one.
    await services.queryClient.invalidateQueries({ queryKey: queryKeys.subscription(organizationId) });
    return checkout;
  });
}

/**
 * `changePlan` with a plan, `cancel` or `resume`. 202 is the subscription as
 * it is now: the plan itself changes when the provider confirms (D-14), so
 * usage is read again too.
 */
export function changePlan(services: Services, intents: PaymentIntents, organizationId: string, planId: string): Promise<Schemas["Subscription"]> {
  return asIntent(intents, `change:${planId}`, async (key) => {
    const subscription = unwrap(await services.api.POST("/v1/orgs/{org_id}/subscription/change", {
      params: { path: { org_id: organizationId }, header: { "Idempotency-Key": key } }, body: { plan_id: planId },
    }));
    services.queryClient.setQueryData(queryKeys.subscription(organizationId), subscription);
    await refreshAfterWrite(services.queryClient, { queryKey: queryKeys.usage(organizationId) });
    return subscription;
  });
}

/** «Сохранить данные»: restarts the 90-day count; not a payment, no key, no step-up. */
export async function keepOrganizationData(services: Services, organizationId: string): Promise<Schemas["Subscription"]> {
  const subscription = unwrap(await services.api.POST("/v1/orgs/{org_id}/keep-data", { params: { path: { org_id: organizationId } } }));
  services.queryClient.setQueryData(queryKeys.subscription(organizationId), subscription);
  await refreshAfterWrite(services.queryClient, { queryKey: queryKeys.usage(organizationId) });
  return subscription;
}

/** The payment intents of one screen; they live as long as it does. */
export function usePaymentIntents(): PaymentIntents {
  const [intents] = useState(() => createPaymentIntents());
  return intents;
}
