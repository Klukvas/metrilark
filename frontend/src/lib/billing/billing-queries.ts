"use client";

import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { useCallback, useEffect, useState } from "react";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { useOrganizationRole } from "@/lib/session/project-role";

/**
 * Reads of the usage and subscription screens (4-05). Everything an
 * organization owns lives under its key prefix, so losing the organization
 * (403 `not_member`) drops it with the rest. Every query runs under the epoch
 * guard.
 */

type Schemas = components["schemas"];
export type Usage = Schemas["Usage"];
export type Plan = Schemas["Plan"];
export type Subscription = Schemas["Subscription"];
export type Checkout = Schemas["Checkout"];
export type PlanChangePreview = Schemas["PlanChangePreview"];

/** How often a pending checkout is asked about, and for how long (4-05 R5). */
export const CHECKOUT_POLL_MS = 3_000;
export const CHECKOUT_POLL_WINDOW_MS = 10 * 60_000;

const orgPath = (organizationId: string) => ({ org_id: organizationId });

export function useUsage(organizationId: string, { enabled = true }: { readonly enabled?: boolean } = {}): UseQueryResult<Usage> {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.usage(organizationId),
    enabled,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/usage", { params: { path: orgPath(organizationId) }, signal }))),
  });
}

export function usePlans(): UseQueryResult<Schemas["PlanList"]> {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.plans(),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/plans", { signal }))),
  });
}

export interface SubscriptionRead {
  /** Only an owner reads the subscription; null while the role is unknown. */
  readonly isOwner: boolean | null;
  readonly query: UseQueryResult<Subscription>;
}

/**
 * `getSubscription` for an owner only (решение координатора 2026-12-10, Q-8):
 * for an admin, a viewer or a role still loading no request is sent at all,
 * so the payment date and price never reach them, not even as a 403.
 */
export function useSubscription(organizationId: string): SubscriptionRead {
  const { api, epoch } = useServices();
  const role = useOrganizationRole(organizationId);
  const query = useQuery({
    queryKey: queryKeys.subscription(organizationId),
    enabled: role === "owner",
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/subscription", { params: { path: orgPath(organizationId) }, signal }))),
  });
  return { isOwner: role === null ? null : role === "owner", query };
}

export function usePlanPreview(organizationId: string, planId: string | null): UseQueryResult<PlanChangePreview> {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.planPreview(organizationId, planId ?? ""),
    enabled: planId !== null,
    // A preview carries a provider price and a date: it is read fresh for every dialog.
    staleTime: 0,
    gcTime: 0,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/subscription/change-preview", {
      params: { path: orgPath(organizationId), query: { plan_id: planId ?? "" } }, signal,
    }))),
  });
}

/** One 10-minute polling window; `restart` opens the next one. */
function usePollingWindow(): { readonly stopped: boolean; readonly restart: () => void } {
  const [generation, setGeneration] = useState(0);
  const [expired, setExpired] = useState<number | null>(null);
  useEffect(() => {
    const timer = setTimeout(() => setExpired(generation), CHECKOUT_POLL_WINDOW_MS);
    return () => clearTimeout(timer);
  }, [generation]);
  const restart = useCallback(() => setGeneration((current) => current + 1), []);
  return { stopped: expired === generation, restart };
}

export interface CheckoutStatus {
  readonly query: UseQueryResult<Checkout>;
  /** Still `pending` after 10 minutes: the screen offers «Проверить ещё раз». */
  readonly stopped: boolean;
  /** Asks at once and polls for another 10 minutes. */
  readonly restart: () => void;
}

/**
 * The checkout the owner returned from (`?checkout=<id>`): the return itself
 * activates nothing, so the screen asks `getCheckout` every 3 s until the
 * backend settles it (`completed`, `failed`, `expired`). A hidden tab is not
 * polled; after 10 minutes the polling stops until `restart`.
 */
export function useCheckoutStatus(organizationId: string, checkoutId: string | null): CheckoutStatus {
  const { api, epoch } = useServices();
  const window = usePollingWindow();
  const query = useQuery<Checkout>({
    queryKey: queryKeys.checkout(organizationId, checkoutId ?? ""),
    enabled: checkoutId !== null,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/subscription/checkouts/{checkout_id}", {
      params: { path: { ...orgPath(organizationId), checkout_id: checkoutId ?? "" } }, signal,
    }))),
    refetchInterval: window.stopped ? false : (current) => (current.state.data?.state === "pending" ? CHECKOUT_POLL_MS : false),
    refetchIntervalInBackground: false,
  });
  const { restart: restartWindow } = window;
  const { refetch } = query;
  const restart = useCallback(() => { restartWindow(); void refetch(); }, [restartWindow, refetch]);
  return { query, stopped: window.stopped && query.data?.state === "pending", restart };
}
