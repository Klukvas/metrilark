import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/property-keys.json";

/**
 * `listPropertyKeys` (4-02 S1; taken by 4-13). The shared registry case already
 * carries every status — allowed, pending_approval, denied, auto_denied,
 * excluded and deleted — so it is used as is. The local variant adds what the
 * corpus lacks: a project over the 100-key limit with keys removed by PII rules.
 */

type PropertyKeyList = components["schemas"]["PropertyKeyList"];

function contractCase(id: string): PropertyKeyList {
  const found = input.cases.find((item) => item.id === id);
  if (!found) throw new Error(`The shared property-keys fixture ${id} is missing`);
  return found.response as PropertyKeyList;
}

export const propertyKeyRegistry: PropertyKeyList = contractCase("property-keys-registry");
export const emptyPropertyKeys: PropertyKeyList = contractCase("property-keys-empty");
/** A key on hold after a restore (4-13 C1): hidden from the list, the registry says only that one is held. */
export const heldPropertyKeys: PropertyKeyList = contractCase("property-keys-held");

export const propertyKeysOverLimit: PropertyKeyList = {
  ...propertyKeyRegistry,
  registry_updated_at: "2026-11-11T09:00:00Z",
  over_project_limit: true,
  removed_keys: [{ key: "email", count: 14 }, { key: "phone", count: 3 }, { key: "(other)", count: 2 }],
};
