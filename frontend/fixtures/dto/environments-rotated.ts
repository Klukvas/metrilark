import type { components } from "@/lib/api/schema.gen";
import ids from "@fixtures/vectors/ids.json";

/**
 * `listEnvironments` after a rotation (4-03 S1, G5): production has a new
 * public id and the previous one stays valid for 24 h (`previous_public_id`);
 * staging was never rotated. Values are the valid public id vectors.
 */

type EnvironmentList = components["schemas"]["EnvironmentList"];

function vector(id: string): string {
  const found = ids.public_ids.find((item) => item.id === id && item.valid);
  if (found?.normalized === undefined) throw new Error(`The shared identifier vector ${id} is missing`);
  return found.normalized;
}

export const environmentsRotated: EnvironmentList = {
  items: [
    {
      name: "production", public_id: vector("pk-prod-ones"),
      previous_public_id: { public_id: vector("pk-prod-zero"), valid_until: "2026-11-12T09:30:00Z" },
      hostname_filter_enabled: true,
    },
    { name: "staging", public_id: vector("pk-stg-seq"), previous_public_id: null, hostname_filter_enabled: false },
  ],
};
