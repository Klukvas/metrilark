import type { AllowedPeriod, Role } from "@/lib/api/error-details";
import { accessLossOf, ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";

type ContractError = components["schemas"]["Error"];
export type ReportBlockName = NonNullable<ContractError["block"]>;
export type PeriodUnavailableCode = "range_too_large" | "raw_not_retained" | "history_not_retained";
/** `FromQuery` field codes at `query.from`, except `period_in_future`, which has its own state. */
export type PeriodFieldCode = "from_after_to" | "period_too_long";
export type DeletingEntity = "project" | "organization";

/**
 * What a failed report request means for the screen (docs/frontend/stage-4-screens.md,
 * «Общие состояния»). `retryAt` is an epoch millisecond, never earlier than `Retry-After`.
 */
export type ReportFailure =
  | { readonly kind: "unavailable"; readonly retryAt: number }
  | { readonly kind: "restoring"; readonly retryAt: number }
  | { readonly kind: "queued"; readonly retryAt: number }
  | { readonly kind: "rate_limited"; readonly retryAt: number }
  | { readonly kind: "period_unavailable"; readonly code: PeriodUnavailableCode; readonly allowedPeriod: AllowedPeriod | null }
  | { readonly kind: "period_in_future" }
  | { readonly kind: "period_invalid"; readonly fieldCode: PeriodFieldCode }
  | { readonly kind: "filter_not_allowed"; readonly filterIndex: number | null }
  | { readonly kind: "forbidden"; readonly requiredRole: Role | null }
  | { readonly kind: "access_lost"; readonly isHandledByShell: boolean }
  | { readonly kind: "not_found" }
  // A 409 does not say whether the entity is on registry hold or really being
  // deleted: the screen re-reads `Project` / `OrganizationSummary` and picks by `registry_hold` (D6, G3).
  | { readonly kind: "deleting"; readonly entity: DeletingEntity; readonly needsEntityReread: true }
  | { readonly kind: "server_error" }
  | { readonly kind: "offline" }
  | { readonly kind: "unknown" };

export interface FailureContext {
  /** When the error arrived (react-query `errorUpdatedAt`), so re-renders do not move `retryAt`. */
  readonly receivedAt: number;
  /** react-query `onlineManager.isOnline()`. */
  readonly isOnline: boolean;
}

const PERIOD_FIELD = "query.from";
const PERIOD_FIELD_CODES: ReadonlySet<string> = new Set<PeriodFieldCode>(["from_after_to", "period_too_long"]);
const FILTER_PATH = /^query\.filter\[(\d+)\]$/;

function periodFieldCodes(error: ApiError): string[] {
  return (error.details?.fields ?? []).filter((field) => field.path === PERIOD_FIELD).map((field) => field.code);
}

function classifyValidation(error: ApiError): ReportFailure {
  const codes = periodFieldCodes(error);
  if (codes.includes("period_in_future")) return { kind: "period_in_future" };
  const fieldCode = codes.find((code): code is PeriodFieldCode => PERIOD_FIELD_CODES.has(code));
  // Any other field is a request the client should never have built: a generic error.
  return fieldCode === undefined ? { kind: "unknown" } : { kind: "period_invalid", fieldCode };
}

function filterIndexOf(error: ApiError): number | null {
  for (const field of error.details?.fields ?? []) {
    const match = FILTER_PATH.exec(field.path);
    if (match?.[1] !== undefined) return Number(match[1]);
  }
  return null;
}

function classifyApiError(error: ApiError, receivedAt: number): ReportFailure {
  const retryAt = receivedAt + error.retryAfterMs;
  switch (error.code) {
    case "unauthorized":
    case "not_member":
      return { kind: "access_lost", isHandledByShell: accessLossOf(error) !== null };
    case "insufficient_role":
      return { kind: "forbidden", requiredRole: error.details?.required_role ?? null };
    case "not_found":
      return { kind: "not_found" };
    case "project_deleting":
      return { kind: "deleting", entity: "project", needsEntityReread: true };
    case "organization_deleting":
      return { kind: "deleting", entity: "organization", needsEntityReread: true };
    case "range_too_large":
    case "raw_not_retained":
    case "history_not_retained":
      return { kind: "period_unavailable", code: error.code, allowedPeriod: error.details?.allowed_period ?? null };
    case "validation_failed":
      return classifyValidation(error);
    case "filter_not_allowed":
      return { kind: "filter_not_allowed", filterIndex: filterIndexOf(error) };
    case "rate_limited":
      return error.scope === "organization" || error.scope === "user" ? { kind: "queued", retryAt } : { kind: "rate_limited", retryAt };
    case "temporarily_unavailable":
      return { kind: "unavailable", retryAt };
    case "reports_restoring":
      return { kind: "restoring", retryAt };
    case "internal_error":
      return { kind: "server_error" };
    default:
      // 503 with an unknown code stays generic: the contract treats a new code as a generic error.
      return error.status >= 500 && error.status !== 503 ? { kind: "server_error" } : { kind: "unknown" };
  }
}

/** One source of truth «API answer → report state» for every stage-4 screen. */
export function classifyReportFailure(error: unknown, context: FailureContext): ReportFailure {
  if (error instanceof ApiError) return classifyApiError(error, context.receivedAt);
  return context.isOnline ? { kind: "unknown" } : { kind: "offline" };
}

/**
 * A block of a 200 report that was not computed (`ReportEnvelope.errors[]`).
 * `temporary` can be retried; `period_not_retained` cannot; `server_error` is
 * `internal_error` of a comparison side (4-01 S0b); any other code means only
 * this side is unavailable, never that the whole report failed.
 */
export type BlockFailureReason = "temporary" | "period_not_retained" | "server_error" | "side_unavailable";

export interface BlockFailure {
  readonly block: ReportBlockName | null;
  readonly reason: BlockFailureReason;
}

const TEMPORARY_BLOCK_CODES: ReadonlySet<string> = new Set(["temporarily_unavailable", "reports_restoring", "rate_limited"]);
const PERIOD_BLOCK_CODES: ReadonlySet<string> = new Set<PeriodUnavailableCode>(["range_too_large", "raw_not_retained", "history_not_retained"]);

export function classifyBlockFailure(error: Pick<ContractError, "code" | "block">): BlockFailure {
  const block = error.block ?? null;
  if (TEMPORARY_BLOCK_CODES.has(error.code)) return { block, reason: "temporary" };
  if (PERIOD_BLOCK_CODES.has(error.code)) return { block, reason: "period_not_retained" };
  if (error.code === "internal_error") return { block, reason: "server_error" };
  return { block, reason: "side_unavailable" };
}
