"use client";

import { TimedRetry } from "@/components/reports/failure-view";
import type { ReportFailure } from "@/lib/reports/report-failure";
import type { AutoRetryPolicy } from "@/lib/reports/use-retry-after";

/**
 * A background refetch of a report that already has successful data of the same
 * scope failed for a temporary reason: the data stays on screen under a narrow
 * banner with the same Retry-After timer. Any other failure replaces the data.
 */
export type TemporaryFailure = Extract<ReportFailure, { readonly kind: "unavailable" | "restoring" | "queued" | "rate_limited" | "offline" }>;

const TEMPORARY_POLICY: Readonly<Record<TemporaryFailure["kind"], AutoRetryPolicy>> = {
  unavailable: "limited",
  restoring: "while_visible",
  // The organization queue was already repeated by the query (D5); offline queries resume with the network.
  queued: "none",
  rate_limited: "none",
  offline: "none",
};

export function temporaryFailureOf(failure: ReportFailure): TemporaryFailure | null {
  return failure.kind in TEMPORARY_POLICY ? (failure as TemporaryFailure) : null;
}

export interface RefreshFailedBannerProps {
  readonly failure: TemporaryFailure;
  /** When the error arrived; an offline failure has no Retry-After and may be repeated at once. */
  readonly receivedAt: number;
  readonly onRetry: () => void;
  readonly isRetrying: boolean;
}

export function RefreshFailedBanner({ failure, receivedAt, onRetry, isRetrying }: RefreshFailedBannerProps) {
  const retryAt = failure.kind === "offline" ? receivedAt : failure.retryAt;
  return <div className="flex flex-col gap-2 rounded-control border border-warning bg-warning-subtle p-3 text-sm">
    <p role="alert" className="font-semibold">Не удалось обновить данные</p>
    <TimedRetry retryAt={retryAt} policy={TEMPORARY_POLICY[failure.kind]} onRetry={onRetry} isRetrying={isRetrying} />
  </div>;
}
