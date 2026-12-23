import type { components } from "@/lib/api/schema.gen";
import checkoutInput from "@fixtures/dto/checkout.json";
import previewInput from "@fixtures/dto/plan-change-preview.json";
import plansInput from "@fixtures/dto/plans.json";
import subscriptionInput from "@fixtures/dto/subscription.json";
import usageInput from "@fixtures/dto/usage.json";

type Schemas = components["schemas"];

/**
 * The 4-04 billing DTO cases (contract JSON shared with Rust), one shape for
 * all five files: `response` is the body of `status`, an `Error` outside 2xx.
 * Typed accessors refuse a case of the wrong kind, so a renamed or moved
 * fixture breaks the test that uses it instead of feeding it the wrong body.
 */
export interface BillingCase {
  readonly id: string;
  readonly title: string;
  readonly operation: string;
  readonly status: number;
  readonly headers: Readonly<Record<string, string>>;
  readonly body: unknown;
  readonly context: Readonly<Record<string, unknown>>;
  readonly response: unknown;
}

type RawCase = { readonly id: string; readonly title: string; readonly operation: string; readonly status: number; readonly response: unknown };

function normalize(item: RawCase): BillingCase {
  return {
    id: item.id, title: item.title, operation: item.operation, status: item.status, response: item.response,
    headers: "headers" in item ? (item.headers as Record<string, string>) : {},
    body: "body" in item ? item.body : undefined,
    context: "context" in item ? (item.context as Record<string, unknown>) : {},
  };
}

export const billingCases: readonly BillingCase[] = [usageInput, plansInput, subscriptionInput, checkoutInput, previewInput]
  .flatMap((input) => (input.cases as readonly RawCase[]).map(normalize));

export function billingCase(id: string): BillingCase {
  const found = billingCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The billing fixture ${id} is missing`);
  return found;
}

function successOf(id: string, operations: readonly string[]): unknown {
  const item = billingCase(id);
  if (!operations.includes(item.operation) || item.status < 200 || item.status >= 300) throw new Error(`${id} is not a successful ${operations.join("/")} case`);
  return item.response;
}

export const usageOf = (id: string) => successOf(id, ["getUsage"]) as Schemas["Usage"];
export const subscriptionOf = (id: string) => successOf(id, ["getSubscription", "changePlan"]) as Schemas["Subscription"];
export const checkoutOf = (id: string) => successOf(id, ["getCheckout", "createCheckout"]) as Schemas["Checkout"];
export const previewOf = (id: string) => successOf(id, ["previewPlanChange"]) as Schemas["PlanChangePreview"];
export const planCatalog = successOf("plans-catalog", ["listPlans"]) as Schemas["PlanList"];

export function billingErrorOf(id: string): Schemas["Error"] {
  const item = billingCase(id);
  if (item.status < 400) throw new Error(`${id} is not an error case`);
  return item.response as Schemas["Error"];
}
