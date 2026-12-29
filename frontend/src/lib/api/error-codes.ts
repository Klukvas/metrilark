import type { ErrorCode } from "@/lib/api/errors";

/**
 * Runtime copy of the `Error.code` enum from the contract. The type check
 * below fails the build when the generated schema gains a code this list
 * lacks, so the two cannot drift apart silently.
 */
export const ERROR_CODES = [
  "invalid_payload",
  "payload_too_large",
  "unsupported_media_type",
  "request_timeout",
  "unauthorized",
  "forbidden",
  "wrong_key_type",
  "not_found",
  "event_conflict",
  "invalid_occurred_at",
  "event_too_old",
  "business_key_duplicate",
  "hostname_not_allowed",
  "diagnostic_token_invalid",
  "quota_exceeded",
  "rate_limited",
  "temporarily_unavailable",
  "invalid_query",
  "validation_failed",
  "not_member",
  "insufficient_role",
  "reauth_required",
  "csrf_invalid",
  "invalid_credentials",
  "token_invalid",
  "google_sign_in_failed",
  "google_account_conflict",
  "password_required",
  "invitation_email_mismatch",
  "already_exists",
  "limit_exceeded",
  "last_owner",
  "invalid_state",
  "version_conflict",
  "precondition_required",
  "filter_not_allowed",
  "range_too_large",
  "raw_not_retained",
  "history_not_retained",
  "project_deleting",
  "export_not_ready",
  "export_expired",
  "login_required",
  "event_name_blocked",
  "https_required",
  "project_unavailable",
  "organization_deleting",
  "deletion_not_cancellable",
  "invalid_lifecycle_state",
  "deletion_rate_limited",
  "sole_owner",
  "reports_restoring",
  "billing_restoring",
  "internal_error",
] as const satisfies readonly ErrorCode[];

type MissingCodes = Exclude<ErrorCode, (typeof ERROR_CODES)[number]>;
// Compile-time exhaustiveness: `true` only when no contract code is missing.
const everyCodeListed: [MissingCodes] extends [never] ? true : MissingCodes = true;
void everyCodeListed;

export const KNOWN_ERROR_CODES: ReadonlySet<string> = new Set(ERROR_CODES);
