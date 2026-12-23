"use client";

import { SlowLoadHint } from "@/components/reports/slow-load-hint";

export { SLOW_LOAD_TEXT } from "@/components/reports/slow-load-hint";

export function ReportSkeleton({ kind, label, runKey }: { readonly kind: "portfolio" | "metrics" | "chart" | "diagnostics"; readonly label: string; readonly runKey?: string }) {
  return <div className="flex min-w-0 flex-col gap-2">
    <div role="status" aria-label={label} aria-busy="true" className={`report-skeleton skeleton-${kind}`}>
      {Array.from({ length: kind === "portfolio" ? 4 : kind === "metrics" ? 8 : 3 }, (_, index) => <div key={index} className="skeleton-cell rounded-control bg-surface-raised" />)}
    </div>
    <SlowLoadHint {...(runKey === undefined ? {} : { runKey })} />
  </div>;
}
