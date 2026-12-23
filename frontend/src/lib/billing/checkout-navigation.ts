import type { components } from "@/lib/api/schema.gen";

import { checkoutTarget, type CheckoutRefusal } from "./checkout-url";
import type { ProviderOrigin } from "./provider-origins";

/**
 * Leaving for the provider's checkout page (4-05 S6; находка S-17, second
 * line over S1): only to the `href` that `checkoutTarget` returned, and only
 * after the return address carries `?checkout=<id>`, so the owner comes back
 * to the status of this very checkout. A refusal is logged by its reason —
 * never with the URL, which is what failed the check.
 */

type Checkout = components["schemas"]["Checkout"];

export const CHECKOUT_PARAM = "checkout";

export interface CheckoutNavigation {
  /** Puts `?checkout=<id>` into the current address without a new history entry. */
  readonly markReturn: (checkoutId: string) => void;
  readonly assign: (href: string) => void;
  readonly reportRefusal: (reason: CheckoutRefusal) => void;
}

export const browserNavigation: CheckoutNavigation = {
  markReturn: (checkoutId) => {
    const url = new URL(window.location.href);
    url.searchParams.set(CHECKOUT_PARAM, checkoutId);
    window.history.replaceState(window.history.state, "", url);
  },
  assign: (href) => window.location.assign(href),
  reportRefusal: (reason) => console.warn(`checkout redirect refused: ${reason}`),
};

/** Leaves for the checkout page, or says why not (and logs the reason). */
export function leaveForCheckout(checkout: Checkout, origins: readonly ProviderOrigin[], navigation: CheckoutNavigation): CheckoutRefusal | null {
  const target = checkoutTarget(checkout.url, origins);
  if (!target.ok) {
    navigation.reportRefusal(target.reason);
    return target.reason;
  }
  navigation.markReturn(checkout.id);
  navigation.assign(target.href);
  return null;
}
