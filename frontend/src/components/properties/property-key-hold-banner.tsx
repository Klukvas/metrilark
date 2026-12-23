import { KEY_HOLD_TEXT } from "@/lib/settings/property-texts";

/**
 * The registry's banner while a property key is on hold after a restore
 * (hold `property_key`; lifecycle.md). Shown by `property_key_hold` of
 * `listPropertyKeys` (contract amendment C1). It names no key and says
 * nothing about deletion: the operator's decision may be either way.
 */
export function PropertyKeyHoldBanner() {
  return <div role="note" aria-label="Ключ свойства на проверке" className="rounded-card border border-warning bg-warning-subtle p-4 text-sm">
    <p>{KEY_HOLD_TEXT}.</p>
  </div>;
}
