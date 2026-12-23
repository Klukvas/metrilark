import { useState } from "react";

import { LiveRegion } from "@/components/live-region";
import type { ExportJob } from "@/lib/exports/export-queries";
import {
  EXPORT_ERROR_TEXTS, EXPORT_EXPIRED_TEXT, EXPORT_STATE_LABELS, exportDateTime, formatBytes, isDownloadable,
} from "@/lib/exports/export-texts";

/**
 * The state of one export job (4-13 S3): queued and running say that the
 * screen follows them; a ready file shows its size and the moment it stops
 * being served; a failed job says why per `error_code`; an expired file — by
 * time or destroyed with a deleted key — gets one text. A `ready` job past
 * its `expires_at` is shown as expired: the server would answer 410.
 */

const badgeClass = "inline-flex rounded-control border px-2 py-0.5 text-xs font-semibold";
const TONES = {
  queued: "border-border text-text-secondary",
  running: "border-border text-text-secondary",
  ready: "border-positive text-text-primary bg-positive-subtle",
  failed: "border-danger text-danger",
  expired: "border-border text-text-secondary",
} as const satisfies Record<ExportJob["state"], string>;

/**
 * `isAnnounced={false}` when the caller moves focus to this block for the
 * change: focus already reads the new state, a second announcement would repeat it.
 */
export function ExportStatus({ job, now, isAnnounced = true }: { readonly job: ExportJob; readonly now: number; readonly isAnnounced?: boolean }) {
  const state = job.state === "ready" && !isDownloadable(job, now) ? "expired" : job.state;
  // A change of state is said once through the always-present region; the first state is already on the page.
  const [seenState, setSeenState] = useState(state);
  const [announcement, setAnnouncement] = useState("");
  if (seenState !== state) {
    setSeenState(state);
    setAnnouncement(!isAnnounced ? "" : `Статус экспорта изменился: ${EXPORT_STATE_LABELS[state]}.`);
  }
  return <div className="relative flex flex-col gap-1 text-sm">
    <LiveRegion message={announcement} />
    <span className={`${badgeClass} ${TONES[state]} self-start`}>{EXPORT_STATE_LABELS[state]}</span>
    {state === "queued" || state === "running" ? <p className="text-text-secondary">Статус обновляется сам, страницу можно не перезагружать.</p> : null}
    {state === "ready" && job.expires_at ? <p className="text-text-secondary">
      Файл доступен до {exportDateTime(job.expires_at)}{typeof job.size_bytes === "number" ? <>, <span className="tabular-nums">{formatBytes(job.size_bytes)}</span></> : null}
    </p> : null}
    {state === "failed" ? <p>{EXPORT_ERROR_TEXTS[job.error_code ?? "internal_error"]}</p> : null}
    {state === "expired" ? <p>{EXPORT_EXPIRED_TEXT}</p> : null}
  </div>;
}
