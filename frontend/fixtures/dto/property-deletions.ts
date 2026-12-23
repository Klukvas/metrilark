import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/property-deletions.json";

/** `requestPropertyDeletion` (202) and `getPropertyDeletion` in every state (4-13 S1). */

type PropertyDeletion = components["schemas"]["PropertyDeletion"];

export interface PropertyDeletionCase {
  readonly id: string;
  readonly title: string;
  readonly operation: "requestPropertyDeletion" | "getPropertyDeletion";
  readonly status: number;
  readonly response: PropertyDeletion;
}

export const propertyDeletionCases: readonly PropertyDeletionCase[] = input.cases.map((item) => ({
  id: item.id, title: item.title, operation: item.operation as PropertyDeletionCase["operation"], status: item.status,
  response: item.response as PropertyDeletion,
}));

export function propertyDeletionOf(id: string): PropertyDeletion {
  const found = propertyDeletionCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The property deletion fixture ${id} is missing`);
  return found.response;
}
