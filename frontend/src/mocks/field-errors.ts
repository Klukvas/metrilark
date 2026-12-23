import type { z } from "@/lib/validation";
import { failure } from "./state";

/**
 * A 422 `validation_failed` with `details.fields` as the API answers it:
 * JSON-pointer paths and field codes, never the rejected values.
 */

type FieldCode = "required" | "too_long" | "invalid_format";

function codeOf(issue: z.core.$ZodIssue): FieldCode {
  if (issue.code === "invalid_type" || issue.code === "too_small") return "required";
  if (issue.code === "too_big") return "too_long";
  return "invalid_format";
}

export function fieldFailure(fields: readonly { readonly path: string; readonly code: string }[]): Response {
  return failure(422, "validation_failed", { fields: [...fields] });
}

export function schemaFailure(error: z.ZodError): Response {
  return fieldFailure(error.issues.map((issue) => ({ path: `/${issue.path.map(String).join("/")}`, code: codeOf(issue) })));
}
